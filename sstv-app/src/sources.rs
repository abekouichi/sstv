//! 入力ソース(WAVファイル / ライン入力 / PC再生音(ループバック) / URLストリーム)

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, SizedSample};

use crate::session::{Ctl, Session};
use crate::MainWindow;

pub enum Source {
    Wav { path: PathBuf, fast: bool },
    Line { device: String },
    Loopback { device: String },
    Stream { url: String },
}

type Ui = slint::Weak<MainWindow>;

pub fn list_input_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.input_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

pub fn list_output_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|it| it.filter_map(|d| d.name().ok()).collect())
        .unwrap_or_default()
}

pub fn default_output_device() -> Option<String> {
    cpal::default_host().default_output_device().and_then(|d| d.name().ok())
}

pub fn default_input_device() -> Option<String> {
    cpal::default_host().default_input_device().and_then(|d| d.name().ok())
}

/// ワーカースレッドの本体
pub fn run(source: Source, stop: Arc<AtomicBool>, ui: Ui, mode: Arc<Ctl>) {
    let res = match source {
        Source::Wav { path, fast } => run_wav(path, fast, &stop, &ui, &mode),
        Source::Line { device } => run_line(&device, &stop, &ui, &mode),
        Source::Loopback { device } => run_loopback(&device, &stop, &ui, &mode),
        Source::Stream { url } => run_stream(&url, &stop, &ui, &mode),
    };
    if stop.load(Ordering::Relaxed) {
        return; // ユーザーが停止/再開始した。UIは触らない
    }
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if let Err(msg) = res {
            ui.set_status(format!("エラー: {msg}").into());
        }
        ui.set_running(false);
    });
}

// ---------------------------------------------------------------- WAV

fn run_wav(path: PathBuf, fast: bool, stop: &Arc<AtomicBool>, ui: &Ui, mode: &Arc<Ctl>) -> Result<(), String> {
    let mut reader = hound::WavReader::open(&path).map_err(|e| format!("WAVを開けません: {e}"))?;
    let spec = reader.spec();
    let ch = spec.channels.max(1) as usize;

    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader
            .samples::<f32>()
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader
                .samples::<i32>()
                .map(|s| s.map(|v| v as f32 / max))
                .collect::<Result<_, _>>()
                .map_err(|e| e.to_string())?
        }
    };
    let mono: Vec<f32> = samples.chunks(ch).map(|c| c[0]).collect();
    let fs = spec.sample_rate as f32;

    let mut sess = Session::new(fs, ui.clone(), stop.clone(), mode.clone(), format!("{} Hz / WAV", spec.sample_rate));
    let chunk = ((fs / 20.0) as usize).max(1); // 50ms
    let t0 = Instant::now();
    let mut pos = 0usize;
    for c in mono.chunks(chunk) {
        if stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        sess.feed(c);
        pos += c.len();
        if !fast {
            let target = Duration::from_secs_f64(pos as f64 / fs as f64);
            if let Some(d) = target.checked_sub(t0.elapsed()) {
                std::thread::sleep(d);
            }
        }
    }
    // 最後の行を確定させるため、無音を流す
    let silence = vec![0.0f32; chunk];
    for _ in 0..30 {
        sess.feed(&silence);
    }
    sess.finish("WAV再生終了");
    Ok(())
}

// ---------------------------------------------------------------- ライン入力 / PC再生音

fn build_input<T>(
    dev: &cpal::Device,
    cfg: &cpal::StreamConfig,
    ch: usize,
    tx: mpsc::Sender<Vec<f32>>,
) -> Result<cpal::Stream, cpal::BuildStreamError>
where
    T: SizedSample,
    f32: cpal::FromSample<T>,
{
    dev.build_input_stream(
        cfg,
        move |data: &[T], _| {
            let mono: Vec<f32> = data
                .chunks(ch)
                .map(|f| f.iter().map(|s| (*s).to_sample::<f32>()).sum::<f32>() / ch as f32)
                .collect();
            let _ = tx.send(mono);
        },
        |e| eprintln!("audio error: {e}"),
        None,
    )
}

fn run_line(name: &str, stop: &Arc<AtomicBool>, ui: &Ui, mode: &Arc<Ctl>) -> Result<(), String> {
    let host = cpal::default_host();
    let dev = host
        .input_devices()
        .map_err(|e| e.to_string())?
        .find(|d| d.name().ok().as_deref() == Some(name))
        .ok_or("入力デバイスが見つかりません")?;
    let supported = dev.default_input_config().map_err(|e| e.to_string())?;
    capture(dev, supported, "ライン入力", stop, ui, mode)
}

/// PCで再生している音(ブラウザ、SDRソフトなど)を取り込む。
/// 出力デバイスに対して入力ストリームを開くと、WASAPI(Windows)ではループバック録音になる。
fn run_loopback(name: &str, stop: &Arc<AtomicBool>, ui: &Ui, mode: &Arc<Ctl>) -> Result<(), String> {
    let host = cpal::default_host();
    let dev = host
        .output_devices()
        .map_err(|e| e.to_string())?
        .find(|d| d.name().ok().as_deref() == Some(name))
        .ok_or("出力デバイスが見つかりません")?;
    let supported = dev.default_output_config().map_err(|e| e.to_string())?;
    capture(dev, supported, "PC再生音", stop, ui, mode).map_err(|e| {
        format!("{e}(PC再生音の取り込みはWindows向けです。他のOSでは「ライン入力」でモニター入力/仮想デバイスを選んでください)")
    })
}

fn capture(
    dev: cpal::Device,
    supported: cpal::SupportedStreamConfig,
    label: &str,
    stop: &Arc<AtomicBool>,
    ui: &Ui,
    mode: &Arc<Ctl>,
) -> Result<(), String> {
    let fmt = supported.sample_format();
    let cfg: cpal::StreamConfig = supported.into();
    let fs = cfg.sample_rate.0;
    let ch = cfg.channels as usize;

    let (tx, rx) = mpsc::channel::<Vec<f32>>();
    let stream = match fmt {
        SampleFormat::F32 => build_input::<f32>(&dev, &cfg, ch, tx),
        SampleFormat::I16 => build_input::<i16>(&dev, &cfg, ch, tx),
        SampleFormat::U16 => build_input::<u16>(&dev, &cfg, ch, tx),
        SampleFormat::I32 => build_input::<i32>(&dev, &cfg, ch, tx),
        other => return Err(format!("未対応のサンプル形式: {other:?}")),
    }
    .map_err(|e| format!("入力ストリームを開けません: {e}"))?;
    stream.play().map_err(|e| e.to_string())?;

    let mut sess = Session::new(fs as f32, ui.clone(), stop.clone(), mode.clone(), format!("{fs} Hz / {ch}ch / {label}"));
    // 最後に音声が届いた(または無音で埋めた)時刻
    let mut last = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(buf) => {
                sess.feed(&buf);
                last = Instant::now();
            }
            // PC再生音は、再生が止まると何も届かない。受信中にそうなったら、経過した時間ぶんの無音を渡して、
            // 途絶の秒数が進むようにする
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let gap = last.elapsed();
                if gap >= Duration::from_millis(500) && sess.is_receiving() {
                    last = Instant::now();
                    sess.feed(&vec![0.0; (gap.as_secs_f64() * fs as f64) as usize]);
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    Ok(())
}

// ---------------------------------------------------------------- URLストリーム

fn run_stream(url: &str, stop: &Arc<AtomicBool>, ui: &Ui, mode: &Arc<Ctl>) -> Result<(), String> {
    use symphonia::core::audio::SampleBuffer;
    use symphonia::core::codecs::DecoderOptions;
    use symphonia::core::errors::Error as SymErr;
    use symphonia::core::formats::FormatOptions;
    use symphonia::core::io::{MediaSourceStream, ReadOnlySource};
    use symphonia::core::meta::MetadataOptions;
    use symphonia::core::probe::Hint;

    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(15))
        .build();
    let resp = agent
        .get(url)
        .set("Icy-MetaData", "0")
        .set("User-Agent", "sstv-app/0.1")
        .call()
        .map_err(|e| format!("接続できません: {e}"))?;

    let ctype = resp.content_type().to_ascii_lowercase();
    let mut hint = Hint::new();
    let lower_url = url.to_ascii_lowercase();
    if ctype.contains("mpeg") || lower_url.contains(".mp3") {
        hint.with_extension("mp3");
    } else if ctype.contains("aac") || lower_url.contains(".aac") {
        hint.with_extension("aac");
    } else if ctype.contains("ogg") || lower_url.contains(".ogg") {
        hint.with_extension("ogg");
    }

    let mss = MediaSourceStream::new(Box::new(ReadOnlySource::new(resp.into_reader())), Default::default());
    let probed = symphonia::default::get_probe()
        .format(&hint, mss, &FormatOptions::default(), &MetadataOptions::default())
        .map_err(|e| format!("音声形式を判別できません: {e}"))?;
    let mut format = probed.format;
    let track = format.default_track().ok_or("音声トラックがありません")?;
    let track_id = track.id;
    let params = track.codec_params.clone();
    let mut decoder = symphonia::default::get_codecs()
        .make(&params, &DecoderOptions::default())
        .map_err(|e| format!("デコーダを作れません: {e}"))?;

    let mut sess: Option<Session> = None;
    while !stop.load(Ordering::Relaxed) {
        let packet = match format.next_packet() {
            Ok(p) => p,
            Err(SymErr::IoError(_)) | Err(SymErr::ResetRequired) => break, // 切断・終端
            Err(e) => return Err(format!("ストリーム読み込みエラー: {e}")),
        };
        if packet.track_id() != track_id {
            continue;
        }
        match decoder.decode(&packet) {
            Ok(audio) => {
                let spec = *audio.spec();
                let ch = spec.channels.count().max(1);
                let mut sb = SampleBuffer::<f32>::new(audio.capacity() as u64, spec);
                sb.copy_interleaved_ref(audio);
                let mono: Vec<f32> = sb
                    .samples()
                    .chunks(ch)
                    .map(|f| f.iter().sum::<f32>() / ch as f32)
                    .collect();
                let s = sess.get_or_insert_with(|| {
                    Session::new(spec.rate as f32, ui.clone(), stop.clone(), mode.clone(), format!("{} Hz / {ch}ch / ストリーム", spec.rate))
                });
                s.feed(&mono);
            }
            Err(SymErr::DecodeError(_)) => continue, // 壊れたパケットは読み飛ばす
            Err(e) => return Err(format!("デコードエラー: {e}")),
        }
    }
    if let Some(s) = sess.as_mut() {
        if !stop.load(Ordering::Relaxed) {
            s.finish("ストリーム終了");
        }
    }
    Ok(())
}
