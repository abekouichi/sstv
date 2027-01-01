//! 送信: 画像 → SSTV音声 → LINEアウト(またはWAVファイル)。WAV入力はそのまま再生/保存。
//! 画像入力のときは、いま送信している行に白い横線を重ねて表示する。

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample};
use slint::{Image, Rgb8Pixel, SharedPixelBuffer};
use sstv_core::{encode, Mode};

use crate::ptt::{self, PttCfg, PttOn, Rig};
use crate::view;
use crate::MainWindow;

pub enum TxInput {
    /// モードの大きさに合わせ、文字も植え込み済みの画像(RGB)
    Image(Vec<u8>),
    Wav(PathBuf),
}

pub enum TxOutput {
    /// 出力デバイス名
    Line(String),
    Wav(PathBuf),
}

/// 送信中でも変えられる設定(出力レベル・モニター)
pub struct TxLive {
    /// モニターの出力デバイス名(空 = 標準)。送信を始めるときに読む
    pub monitor_dev: std::sync::Mutex<String>,
    /// 出力レベル 0..1(f32 のビット列)
    gain: AtomicU32,
    pub monitor: AtomicBool,
    /// モニターの音量 0..1(出力レベルとは独立)
    monitor_gain: AtomicU32,
}

impl Default for TxLive {
    fn default() -> Self {
        Self { monitor_dev: std::sync::Mutex::new(String::new()), gain: AtomicU32::new(1.0f32.to_bits()), monitor: AtomicBool::new(false), monitor_gain: AtomicU32::new(1.0f32.to_bits()) }
    }
}

impl TxLive {
    pub fn set_gain(&self, g: f32) {
        self.gain.store(g.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn gain(&self) -> f32 {
        f32::from_bits(self.gain.load(Ordering::Relaxed))
    }
    pub fn set_monitor_gain(&self, g: f32) {
        self.monitor_gain.store(g.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
    }
    pub fn monitor_gain(&self) -> f32 {
        f32::from_bits(self.monitor_gain.load(Ordering::Relaxed))
    }
}

pub struct TxJob {
    pub input: TxInput,
    pub mode: Mode,
    pub output: TxOutput,
    /// LINEアウトのときだけ使う。None なら PTT は手動
    pub ptt: Option<PttCfg>,
    pub live: Arc<TxLive>,
}

/// 画像を読み込み、モードの大きさに合わせる(中央を切り出して縦横比を保つ)
pub fn load_fitted(path: &Path, mode: Mode) -> Result<Vec<u8>, String> {
    let img = image::open(path).map_err(|e| format!("画像を開けません: {e}"))?.to_rgb8();
    let (w, h) = (mode.width() as u32, mode.height() as u32);
    let (iw, ih) = img.dimensions();
    let target = w as f32 / h as f32;
    let (cw, ch) = if iw as f32 / ih as f32 > target {
        (((ih as f32) * target) as u32, ih)
    } else {
        (iw, ((iw as f32) / target) as u32)
    };
    let cropped = image::imageops::crop_imm(&img, (iw - cw) / 2, (ih - ch) / 2, cw.max(1), ch.max(1)).to_image();
    let resized = image::imageops::resize(&cropped, w, h, image::imageops::FilterType::Lanczos3);
    Ok(resized.into_raw())
}

/// 送信プレビュー用の表示バッファ(白線は元画像の行範囲で指定)
pub fn preview_buffer(rgb: &[u8], mode: Mode, line: Option<(usize, usize)>) -> SharedPixelBuffer<Rgb8Pixel> {
    view::display_buffer(rgb, mode.width(), mode.height(), view::scale_for(mode), line)
}

fn read_wav(path: &Path) -> Result<(Vec<f32>, u32), String> {
    let mut r = hound::WavReader::open(path).map_err(|e| format!("WAVを開けません: {e}"))?;
    let spec = r.spec();
    let ch = spec.channels.max(1) as usize;
    let all: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => r.samples::<f32>().collect::<Result<_, _>>().map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    Ok((all.chunks(ch).map(|c| c[0]).collect(), spec.sample_rate))
}

/// 線形補間でサンプルレートを変える(SSTVは2.3kHz以下なので十分)
fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || x.is_empty() {
        return x.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = (x.len() as f64 / ratio) as usize;
    (0..n)
        .map(|i| {
            let p = i as f64 * ratio;
            let i0 = p as usize;
            let fr = (p - i0 as f64) as f32;
            let a = x[i0.min(x.len() - 1)];
            let b = x[(i0 + 1).min(x.len() - 1)];
            a + (b - a) * fr
        })
        .collect()
}

/// 送信位置(サンプル) → 白線を引く元画像の行範囲。ヘッダ送信中は None
fn current_rows(starts: &[usize], pos: usize, mode: Mode) -> Option<(usize, usize)> {
    let idx = starts.partition_point(|&s| s <= pos);
    if idx == 0 {
        return None;
    }
    let cur = idx - 1;
    Some(if matches!(mode, Mode::Pd120 | Mode::Pd180) {
        (cur & !1, (cur & !1) + 1) // PDは2行ずつ同時に送る
    } else {
        (cur, cur)
    })
}

type Ui = slint::Weak<MainWindow>;

/// モニターの状態(下の「モニター出力」の行の上に、送信中の表示とは別に出る)。空の文字なら、ふだんの表示に戻る
fn post_monitor(ui: &Ui, note: String, warn: bool) {
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.set_tx_mon_note(note.into());
        ui.set_tx_mon_warn(warn);
    });
}

/// marker = 送信中のラインの位置(送信画像の上端から、表示画素で)。None なら三角形を隠す
fn post(ui: &Ui, buf: Option<SharedPixelBuffer<Rgb8Pixel>>, status: String, progress: f32, marker: Option<f32>) {
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if let Some(b) = buf {
            ui.set_tx_picture(Image::from_rgb8(b));
        }
        ui.set_tx_status(status.into());
        ui.set_tx_progress(progress);
        ui.set_tx_marker_y(marker.unwrap_or(0.0));
        ui.set_tx_marker_visible(marker.is_some());
    });
}

/// 行の範囲 → 三角形の頂点を置く高さ(その行の中央)。表示倍率 k を掛けた表示画素
fn marker_y(rows: (usize, usize), k: usize) -> f32 {
    (rows.0 as f32 + (rows.1 - rows.0 + 1) as f32 / 2.0) * k as f32
}

pub fn run(job: TxJob, stop: Arc<AtomicBool>, ui: Ui) {
    let res = run_inner(&job, &stop, &ui);
    post_monitor(&ui, String::new(), false); // 送信が終わったら、モニターの表示はふだんに戻す
    if stop.load(Ordering::Relaxed) {
        return; // ユーザーが停止した。表示は停止ハンドラが更新済み
    }
    let _ = ui.upgrade_in_event_loop(move |ui| {
        match res {
            Ok(msg) => ui.set_tx_status(msg.into()),
            Err(e) => ui.set_tx_status(format!("エラー: {e}").into()),
        }
        ui.set_tx_marker_visible(false);
        ui.set_tx_running(false);
    });
}

/// 再生/書き込みの進み具合をUIに出す
struct Progress<'a> {
    ui: &'a Ui,
    mode: Mode,
    base: Option<Vec<u8>>,
    starts: Option<Vec<usize>>,
    total: usize,
    rate: u32,
    last: Instant,
    verb: &'static str,
}

impl Progress<'_> {
    fn update(&mut self, pos: usize, force: bool) {
        if !force && self.last.elapsed() < Duration::from_millis(50) {
            return;
        }
        self.last = Instant::now();
        let secs = pos as f64 / self.rate as f64;
        let all = self.total as f64 / self.rate as f64;
        let (buf, row_text, marker) = match (&self.base, &self.starts) {
            (Some(rgb), Some(st)) => {
                let rows = current_rows(st, pos, self.mode);
                let text = match rows {
                    Some((a, _)) => format!(" 行 {}/{}", a + 1, self.mode.height()),
                    None => " ヘッダ".to_string(),
                };
                // いま送っているラインに白い横線を引いた画像(左右の三角形と併用)
                let buf = Some(preview_buffer(rgb, self.mode, rows));
                (buf, text, rows.map(|r| marker_y(r, view::scale_for(self.mode))))
            }
            _ => (None, String::new(), None),
        };
        let status = format!("{}:{row_text}  {secs:.0}s / {all:.0}s", self.verb);
        post(self.ui, buf, status, (pos as f32 / self.total.max(1) as f32).clamp(0.0, 1.0), marker);
    }
}

fn run_inner(job: &TxJob, stop: &Arc<AtomicBool>, ui: &Ui) -> Result<String, String> {
    post(ui, None, "準備中...".into(), 0.0, None);

    // 出力先から、音声のサンプルレートを決める
    let line = match &job.output {
        TxOutput::Line(name) => {
            let dev = cpal::default_host()
                .output_devices()
                .map_err(|e| e.to_string())?
                .find(|d| d.name().ok().as_deref() == Some(name.as_str()))
                .ok_or("出力デバイスが見つかりません")?;
            let cfg = dev.default_output_config().map_err(|e| e.to_string())?;
            Some((dev, cfg))
        }
        TxOutput::Wav(_) => None,
    };
    let rate = line.as_ref().map_or(48_000, |(_, c)| c.sample_rate().0);

    // 音声を作る
    let (samples, starts, base, out_rate) = match &job.input {
        TxInput::Image(rgb) => {
            let enc = encode(job.mode, rgb, rate);
            (enc.samples, Some(enc.row_starts), Some(rgb.clone()), rate)
        }
        TxInput::Wav(path) => {
            let (s, r) = read_wav(path)?;
            if line.is_some() {
                (resample(&s, r, rate), None, None, rate)
            } else {
                (s, None, None, r)
            }
        }
    };
    if samples.is_empty() {
        return Err("送信する音声がありません".into());
    }
    let total = samples.len();
    let mut prog = Progress {
        ui,
        mode: job.mode,
        base,
        starts,
        total,
        rate: out_rate,
        last: Instant::now() - Duration::from_secs(1),
        verb: if matches!(job.input, TxInput::Image(_)) { "送信中" } else { "再生中" },
    };

    match &job.output {
        TxOutput::Wav(path) => {
            prog.verb = "書き出し中";
            let spec = hound::WavSpec {
                channels: 1,
                sample_rate: out_rate,
                bits_per_sample: 16,
                sample_format: hound::SampleFormat::Int,
            };
            let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("WAVを作れません: {e}"))?;
            let mut pos = 0;
            for chunk in samples.chunks((out_rate as usize / 20).max(1)) {
                if stop.load(Ordering::Relaxed) {
                    return Ok("停止しました".into());
                }
                for &s in chunk {
                    w.write_sample((s.clamp(-1.0, 1.0) * 32767.0) as i16).map_err(|e| e.to_string())?;
                }
                pos += chunk.len();
                prog.update(pos, false);
            }
            w.finalize().map_err(|e| e.to_string())?;
            prog.update(total, true);
            Ok(format!("書き出し完了: {}", path.display()))
        }
        TxOutput::Line(_) => {
            let (dev, supported) = line.unwrap();
            let fmt = supported.sample_format();
            let cfg: cpal::StreamConfig = supported.into();
            let ch = cfg.channels as usize;
            let data = Arc::new(samples);
            let pos = Arc::new(AtomicUsize::new(0));
            // PTTが入るまで(armed になるまで)は無音を出し続ける
            let armed = Arc::new(AtomicBool::new(false));
            let live = job.live.clone();
            let stream = match fmt {
                SampleFormat::F32 => build_output::<f32>(&dev, &cfg, ch, data.clone(), pos.clone(), armed.clone(), live.clone(), None),
                SampleFormat::I16 => build_output::<i16>(&dev, &cfg, ch, data.clone(), pos.clone(), armed.clone(), live.clone(), None),
                SampleFormat::U16 => build_output::<u16>(&dev, &cfg, ch, data.clone(), pos.clone(), armed.clone(), live.clone(), None),
                SampleFormat::I32 => build_output::<i32>(&dev, &cfg, ch, data.clone(), pos.clone(), armed.clone(), live.clone(), None),
                other => return Err(format!("未対応のサンプル形式: {other:?}")),
            }
            .map_err(|e| format!("出力ストリームを開けません: {e}"))?;
            stream.play().map_err(|e| e.to_string())?;
            // モニター: 送信と同じ音を、選んだ出力デバイス(スピーカー・ヘッドホン。空なら標準)でも鳴らす。
            // 送信先と同じデバイスにすると、無線機へ音が二重に入るので鳴らさない。オン/オフは送信中でも切り替えられる
            let want = live.monitor_dev.lock().map(|s| s.clone()).unwrap_or_default();
            // モニターの状態は、「送信中: 行 / 秒」の表示とは別に、モニター出力の上に常に出す
            let _monitor = match open_monitor(&dev, &want, &data, rate, &pos, &armed, &live) {
                Ok((s, name)) => {
                    post_monitor(ui, format!("{name} で出力中"), false);
                    Some(s)
                }
                Err(e) => {
                    post_monitor(ui, e, true);
                    None
                }
            };

            // USB制御で PTT ON。以降は正常終了・停止・エラーのどれでも、ptt が Drop されて受信に戻る
            let ptt = match &job.ptt {
                Some(cfg) => {
                    post(ui, None, format!("PTT ON ({} / {} bps)...", cfg.port, cfg.baud), 0.0, None);
                    let guard = PttOn::new(Rig::open(cfg)?)?;
                    let t0 = Instant::now();
                    while t0.elapsed() < ptt::LEAD {
                        if stop.load(Ordering::Relaxed) {
                            return Ok("停止しました".into());
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Some(guard)
                }
                None => None,
            };
            armed.store(true, Ordering::Relaxed);

            loop {
                if stop.load(Ordering::Relaxed) {
                    return Ok("停止しました".into());
                }
                let p = pos.load(Ordering::Relaxed).min(total);
                prog.update(p, false);
                if p >= total {
                    break;
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            prog.update(total, true);
            std::thread::sleep(Duration::from_millis(400)); // デバイス側のバッファが鳴り終わるのを待つ
            if ptt.is_some() {
                std::thread::sleep(ptt::TAIL);
            }
            drop(ptt); // 受信に戻す
            Ok("送信完了".into())
        }
    }
}

/// モニター用の出力ストリームを開く(開けなければ None。送信には影響しない)。
/// 位置は、送信側の再生位置(pos)に、サンプルレートの比を掛けて合わせる
fn open_monitor(
    main_dev: &cpal::Device,
    want: &str,
    data: &Arc<Vec<f32>>,
    rate: u32,
    pos: &Arc<AtomicUsize>,
    armed: &Arc<AtomicBool>,
    live: &Arc<TxLive>,
) -> Result<(cpal::Stream, String), String> {
    let host = cpal::default_host();
    let dev = if want.is_empty() {
        host.default_output_device().ok_or("標準の出力デバイスがありません")?
    } else {
        host.output_devices()
            .map_err(|e| e.to_string())?
            .find(|d| d.name().ok().as_deref() == Some(want))
            .ok_or_else(|| format!("デバイスが見つかりません({want})"))?
    };
    if dev.name().ok() == main_dev.name().ok() {
        return Err("送信先と同じデバイスです。設定でスピーカーなど別のデバイスを選んでください".into());
    }
    let supported = dev.default_output_config().map_err(|e| e.to_string())?;
    let mrate = supported.sample_rate().0;
    let fmt = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();
    let ch = cfg.channels as usize;
    let mdata = Arc::new(resample(data, rate, mrate));
    let mon = Some(MonitorSync { main_pos: pos.clone(), main_rate: rate, my_rate: mrate });
    let s = match fmt {
        SampleFormat::F32 => build_output::<f32>(&dev, &cfg, ch, mdata, Arc::new(AtomicUsize::new(0)), armed.clone(), live.clone(), mon),
        SampleFormat::I16 => build_output::<i16>(&dev, &cfg, ch, mdata, Arc::new(AtomicUsize::new(0)), armed.clone(), live.clone(), mon),
        SampleFormat::U16 => build_output::<u16>(&dev, &cfg, ch, mdata, Arc::new(AtomicUsize::new(0)), armed.clone(), live.clone(), mon),
        SampleFormat::I32 => build_output::<i32>(&dev, &cfg, ch, mdata, Arc::new(AtomicUsize::new(0)), armed.clone(), live.clone(), mon),
        other => return Err(format!("未対応のサンプル形式: {other:?}")),
    }
    .map_err(|e| format!("開けません: {e}"))?;
    s.play().map_err(|e| e.to_string())?;
    Ok((s, dev.name().unwrap_or_default()))
}

/// モニター側が、送信側の再生位置に合わせるための情報
struct MonitorSync {
    main_pos: Arc<AtomicUsize>,
    main_rate: u32,
    my_rate: u32,
}

#[allow(clippy::too_many_arguments)]
fn build_output<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    ch: usize,
    data: Arc<Vec<f32>>,
    pos: Arc<AtomicUsize>,
    armed: Arc<AtomicBool>,
    live: Arc<TxLive>,
    monitor: Option<MonitorSync>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample + cpal::FromSample<f32>,
{
    dev.build_output_stream(
        cfg,
        move |out: &mut [T], _| {
            if !armed.load(Ordering::Relaxed) || (monitor.is_some() && !live.monitor.load(Ordering::Relaxed)) {
                out.iter_mut().for_each(|o| *o = T::from_sample(0.0));
                return;
            }
            let gain = if monitor.is_some() { live.monitor_gain() } else { live.gain() };
            // 送信側(monitor = None)は自分で位置を進める。モニター側は、送信側の位置から決める
            let mut p = match &monitor {
                Some(m) => (m.main_pos.load(Ordering::Relaxed) as u64 * m.my_rate as u64 / m.main_rate.max(1) as u64) as usize,
                None => pos.load(Ordering::Relaxed),
            };
            for frame in out.chunks_mut(ch) {
                let v = if p < data.len() {
                    let v = data[p] * gain;
                    p += 1;
                    v
                } else {
                    0.0
                };
                let s = T::from_sample(v);
                for o in frame.iter_mut() {
                    *o = s;
                }
            }
            if monitor.is_none() {
                pos.store(p, Ordering::Relaxed);
            }
        },
        |e| eprintln!("audio error: {e}"),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_follow_playback_position() {
        let starts = vec![1000, 2000, 3000];
        assert_eq!(current_rows(&starts, 500, Mode::MartinM1), None); // ヘッダ中
        assert_eq!(current_rows(&starts, 1000, Mode::MartinM1), Some((0, 0)));
        assert_eq!(current_rows(&starts, 2500, Mode::MartinM1), Some((1, 1)));
        assert_eq!(current_rows(&starts, 9999, Mode::MartinM1), Some((2, 2)));
    }

    #[test]
    fn pd_draws_two_rows() {
        let starts = vec![1000, 1000, 2000, 2000];
        assert_eq!(current_rows(&starts, 1500, Mode::Pd120), Some((0, 1)));
        assert_eq!(current_rows(&starts, 2500, Mode::Pd120), Some((2, 3)));
    }

    #[test]
    fn live_gain_is_clamped() {
        let l = TxLive::default();
        assert_eq!(l.gain(), 1.0);
        l.set_gain(0.4);
        assert_eq!(l.gain(), 0.4);
        l.set_gain(3.0);
        assert_eq!(l.gain(), 1.0);
        // モニターの音量は、出力レベルと独立
        l.set_gain(0.2);
        l.set_monitor_gain(0.7);
        assert_eq!((l.gain(), l.monitor_gain()), (0.2, 0.7));
        assert!(!l.monitor.load(Ordering::Relaxed));
        assert!(l.monitor_dev.lock().unwrap().is_empty()); // 空 = 標準の出力デバイス
    }

    #[test]
    fn resample_changes_length() {
        let x: Vec<f32> = (0..4800).map(|i| (i as f32 * 0.1).sin()).collect();
        let y = resample(&x, 48_000, 44_100);
        assert!((y.len() as i64 - 4410).abs() <= 1);
    }

    #[test]
    fn marker_points_at_the_middle_of_the_row() {
        assert_eq!(marker_y((0, 0), 2), 1.0); // 2倍表示の0行目 → 表示の高さ1の位置(行の中央)
        assert_eq!(marker_y((10, 10), 2), 21.0);
        assert_eq!(marker_y((4, 5), 1), 5.0); // PD(等倍)は2行の境目
    }
}
