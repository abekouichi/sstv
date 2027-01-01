//! 受信: デコーダ + 受信画像バッファ + 周波数グラフ + UI更新(間引き)

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI32, AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use slint::{Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel};
use sstv_core::{AbortReason, DspConfig, Event, MonState, Mode, StreamDecoder, SweepKind, SweepPart, SyncMonitor, VisStatus, SWEEP_COLS};

use crate::mainpic::{self, MainPic};
use crate::savedlg::{self, Pending};
use crate::settings::Settings;
use crate::GraphPart;
use crate::view;
use crate::MainWindow;

const BG: u8 = 24;
const DEF_W: usize = 320;
const DEF_H: usize = 256;

/// 音声を保存するときの、リーダー検出より前に遡る秒数
const PRE_ROLL_S: f32 = 2.5;

/// 周波数グラフ: 横650px、縦は 1000〜2500Hz を 12.5Hz/px で 120px
pub const GW: usize = SWEEP_COLS;
pub const GH: usize = 120;
const F_MIN: f32 = 1000.0;
const F_MAX: f32 = 2500.0;
const HZ_PER_PX: f32 = (F_MAX - F_MIN) / GH as f32;

/// UIから受信ワーカーへ渡す設定(受信中でも変更できる)
#[derive(Default)]
pub struct Ctl {
    /// 0 = Auto、1.. = Mode::ALL の順
    pub mode: AtomicUsize,
    /// 0 = ライン(同期から3色分)、1 = 色ごと
    pub sweep: AtomicUsize,
    /// 設定(保存先など)。受信が終わった画像の保存時に読む
    pub settings: Mutex<Settings>,
    /// ノイズ対策(DC除去・LMS・VISソフト判定・信頼度PLL)。受信中でも変えられる
    pub dsp: Mutex<DspConfig>,
    /// 受信の入力レベル[dB×10](0 = そのまま)。受信中でも変えられる
    pub rx_gain_db10: AtomicI32,
    /// 送信の出力レベル・モニター(送信中でも変えられる)
    pub tx: std::sync::Arc<crate::tx::TxLive>,
}

/// 入力レベルのスライダー(0..1)→ dB×10。0.5 = 0 dB、±20 dB
pub fn level_to_db10(v: f32) -> i32 {
    (((v.clamp(0.0, 1.0) - 0.5) * 400.0).round()) as i32
}

/// 同期モニターの表示用の文字列
#[derive(Clone, Debug, PartialEq)]
pub struct MonTexts {
    pub vis: String,
    pub state: String,
    /// 0 = 待機、1 = VIS読み取り中、2 = ロック、3 = 予測で継続
    pub state_code: i32,
    pub conf: String,
    pub conf_val: f32,
    pub rate: String,
    pub snr: String,
    pub period: String,
    pub diff: String,
    pub jitter: String,
    pub missed: String,
    pub foff: String,
}

pub fn mon_texts(m: &SyncMonitor) -> MonTexts {
    let (state, state_code) = match m.state {
        MonState::Idle => ("待機", 0),
        MonState::Vis => ("VIS読取", 1),
        MonState::Lock => ("LOCK", 2),
        MonState::Coast => ("予測で継続", 3),
    };
    let vis = match m.vis {
        VisStatus::None => "-".to_string(),
        VisStatus::Reading => "読み取り中".to_string(),
        VisStatus::Confirmed => "確定".to_string(),
        VisStatus::Corrected(n) => format!("訂正して確定({n}bit)"),
        VisStatus::Rejected => "不一致(拒否)".to_string(),
    };
    let has = m.period_ms > 0.0;
    MonTexts {
        vis,
        state: state.to_string(),
        state_code,
        conf: format!("{:.0}%", m.confidence * 100.0),
        conf_val: m.confidence,
        rate: format!("{:.0}%", m.detect_rate * 100.0),
        snr: if has { format!("{:+.1} dB", m.snr_db) } else { "-".into() },
        period: if has { format!("{:.1} ms", m.period_ms) } else { "-".into() },
        diff: if has { format!("{:+.2} ms", m.period_diff_ms) } else { "-".into() },
        jitter: if has { format!("{:.2} ms", m.jitter_ms) } else { "-".into() },
        missed: format!("{}", m.missed),
        foff: format!("{:+.0}Hz", m.freq_off_hz),
    }
}

pub fn blank_image() -> Image {
    let mut b = SharedPixelBuffer::<Rgb8Pixel>::new((DEF_W * 2) as u32, (DEF_H * 2) as u32);
    b.make_mut_bytes().fill(BG);
    Image::from_rgb8(b)
}

pub fn blank_graph() -> Image {
    Image::from_rgb8(render_graph(&[], [90, 255, 120], &[]))
}

/// UIのモード番号(0 = Auto、1.. = Mode::ALL の順) → モード
pub fn mode_from_index(i: usize) -> Option<Mode> {
    if i == 0 {
        None
    } else {
        Mode::ALL.get(i - 1).copied()
    }
}

fn sweep_kind(i: usize) -> SweepKind {
    if i == 0 {
        SweepKind::Line
    } else {
        SweepKind::Color
    }
}

fn graph_row(f: f32) -> usize {
    (((F_MAX - f.clamp(F_MIN, F_MAX)) / HZ_PER_PX).round() as usize).min(GH - 1)
}

/// 周波数トレースを 650x120 の画像にする(縦軸 1000〜2500Hz、12.5Hz/px)
fn render_graph(freqs: &[f32], color: [u8; 3], parts: &[SweepPart]) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(GW as u32, GH as u32);
    let px = buf.make_mut_slice();
    px.fill(Rgb8Pixel { r: 16, g: 16, b: 22 });
    // 縦の目盛り線(全幅の1/4ごと)
    for k in 1..4 {
        let x = k * GW / 4;
        for y in 0..GH {
            px[y * GW + x] = Rgb8Pixel { r: 40, g: 40, b: 52 };
        }
    }
    // 横の目盛り線: 500Hzごとに薄く、1200Hz(同期)は赤み、1500Hz(黒)と2300Hz(白)は強め
    for f in (2..=5).map(|i| i as f32 * 500.0) {
        let y = graph_row(f);
        for x in 0..GW {
            px[y * GW + x] = Rgb8Pixel { r: 30, g: 30, b: 40 };
        }
    }
    for (f, c) in [
        (1200.0, Rgb8Pixel { r: 120, g: 50, b: 50 }),
        (1500.0, Rgb8Pixel { r: 70, g: 70, b: 84 }),
        (2300.0, Rgb8Pixel { r: 70, g: 70, b: 84 }),
    ] {
        let y = graph_row(f);
        for x in 0..GW {
            px[y * GW + x] = c;
        }
    }
    // 区間(Sync・G・B・R・Y・R-Y・B-Y)の区切り: 各区間の境目に、縦線(2px、1500Hzの横線と同じ濃さ)を引く。名前は画面側が上部に書く
    for p in parts {
        for x in [p.x0, p.x1] {
            let xi = ((x * GW as f32).round() as usize).min(GW - 2);
            for yy in 0..GH {
                px[yy * GW + xi..yy * GW + xi + 2].fill(Rgb8Pixel { r: 70, g: 70, b: 84 });
            }
        }
    }
    // トレース(隣の列と縦につないで描く)
    let c = Rgb8Pixel { r: color[0], g: color[1], b: color[2] };
    let mut prev: Option<usize> = None;
    for (x, &f) in freqs.iter().enumerate().take(GW) {
        let y = graph_row(f);
        let (a, b) = match prev {
            Some(p) => (p.min(y), p.max(y)),
            None => (y, y),
        };
        for yy in a..=b {
            px[yy * GW + x] = c;
        }
        prev = Some(y);
    }
    buf
}

pub struct Session {
    dec: StreamDecoder,
    ctl: Arc<Ctl>,
    cur_mode: usize,
    cur_sweep: usize,
    cur_dsp: DspConfig,
    mon: Option<MonTexts>,
    scale: usize,
    /// 受信音声の保存用: 直近の音声(リーダー検出より前の分)と、画像1枚ぶんの録音
    fs: f32,
    pre: VecDeque<f32>,
    rec: Option<Vec<f32>>,
    width: usize,
    height: usize,
    rgb: Vec<u8>,
    lines: usize,
    mode_name: &'static str,
    dirty: bool,
    graph: Option<(Vec<f32>, f64, [u8; 3], Vec<SweepPart>)>,
    level: f32,
    status: String,
    last_ui: Instant,
    ui: slint::Weak<MainWindow>,
    stop: Arc<AtomicBool>,
}

impl Session {
    pub fn new(fs: f32, ui: slint::Weak<MainWindow>, stop: Arc<AtomicBool>, ctl: Arc<Ctl>, info: String) -> Self {
        let _ = ui.upgrade_in_event_loop(move |ui| ui.set_info(info.into()));
        let cur_mode = ctl.mode.load(Ordering::Relaxed);
        let cur_sweep = ctl.sweep.load(Ordering::Relaxed);
        let mut dec = StreamDecoder::new(fs);
        dec.set_mode(mode_from_index(cur_mode));
        dec.set_sweep(Some(sweep_kind(cur_sweep)));
        let cur_dsp = ctl.dsp.lock().map(|d| *d).unwrap_or_default();
        dec.set_dsp(cur_dsp);
        if let Ok(st) = ctl.settings.lock() {
            dec.set_abort(st.abort_rules());
        }
        let mut s = Self {
            dec,
            ctl,
            cur_mode,
            cur_sweep,
            cur_dsp,
            mon: None,
            scale: 2,
            fs,
            pre: VecDeque::new(),
            rec: None,
            width: DEF_W,
            height: DEF_H,
            rgb: vec![BG; DEF_W * DEF_H * 3],
            lines: 0,
            mode_name: "",
            dirty: true,
            graph: None,
            level: 0.0,
            status: "待機中: リーダートーン(1900Hz)待ち".into(),
            last_ui: Instant::now() - Duration::from_secs(1),
            ui,
            stop,
        };
        s.flush(true);
        s
    }

    pub fn is_receiving(&self) -> bool {
        self.dec.is_receiving()
    }

    /// モノラル音声を渡す(任意の長さでよい)
    pub fn feed(&mut self, samples: &[f32]) {
        if samples.is_empty() {
            return;
        }
        // モードと掃引方式の選択は受信中でも切り替えられる
        let m = self.ctl.mode.load(Ordering::Relaxed);
        if m != self.cur_mode {
            self.cur_mode = m;
            self.dec.set_mode(mode_from_index(m));
        }
        let sw = self.ctl.sweep.load(Ordering::Relaxed);
        if sw != self.cur_sweep {
            self.cur_sweep = sw;
            self.dec.set_sweep(Some(sweep_kind(sw)));
        }

        // ノイズ対策の設定も、受信中に切り替えられる
        if let Ok(d) = self.ctl.dsp.lock() {
            if *d != self.cur_dsp {
                self.cur_dsp = *d;
                self.dec.set_dsp(*d);
            }
        }

        // 中断の条件も、受信中に切り替えられる(設定の保存中は、次の回に反映する)
        if let Ok(st) = self.ctl.settings.try_lock() {
            self.dec.set_abort(st.abort_rules());
        }

        // 音声の記録(入力そのまま)用に、元の音声を取っておく。デコードとレベルメーターは、入力レベルを掛けた音声で行う
        let raw = samples;
        let db10 = self.ctl.rx_gain_db10.load(Ordering::Relaxed);
        let scaled: Vec<f32>;
        let samples: &[f32] = if db10 != 0 {
            let g = 10f32.powf(db10 as f32 / 200.0);
            scaled = raw.iter().map(|x| x * g).collect();
            &scaled
        } else {
            raw
        };

        let rms = (samples.iter().map(|x| x * x).sum::<f32>() / samples.len() as f32).sqrt();
        let lvl = ((20.0 * (rms + 1e-9).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
        self.level = self.level * 0.6 + lvl * 0.4;

        // 音声の記録(入力そのまま)。画像1枚ぶんを、保存時にwavにする
        if let Some(r) = self.rec.as_mut() {
            r.extend_from_slice(raw);
        }
        self.pre.extend(raw.iter().copied());
        let cap = (PRE_ROLL_S * self.fs) as usize;
        if self.pre.len() > cap {
            self.pre.drain(..self.pre.len() - cap);
        }

        let mut events = Vec::new();
        self.dec.push(samples, &mut events);
        self.mon = Some(mon_texts(&self.dec.monitor()));
        let mut force = false;
        for e in events {
            match e {
                Event::LeaderDetected => {
                    if self.rec.is_none() && self.audio_on() {
                        self.rec = Some(self.pre.iter().copied().collect());
                    }
                    self.status = "リーダー検出: VISを読み取り中...".into();
                    force = true;
                }
                Event::VisRejected { vis, reason, detail } => {
                    self.rec = None;
                    self.status = format!("VIS={vis} を拒否: {reason} [{detail}]。待機中");
                    force = true;
                }
                Event::ImageStart { mode } => {
                    if self.rec.is_none() && self.audio_on() {
                        self.rec = Some(self.pre.iter().copied().collect());
                    }
                    self.width = mode.width();
                    self.height = mode.height();
                    self.rgb = vec![BG; self.width * self.height * 3];
                    self.lines = 0;
                    self.mode_name = mode.name();
                    self.scale = view::scale_for(mode);
                    self.dirty = true;
                    self.status = format!("受信中: {} (0/{}行)", self.mode_name, self.height);
                    force = true;
                }
                Event::Line { y, rgb } => {
                    if y < self.height && rgb.len() == self.width * 3 {
                        self.rgb[y * self.width * 3..(y + 1) * self.width * 3].copy_from_slice(&rgb);
                        self.lines = self.lines.max(y + 1);
                        self.dirty = true;
                        self.status = format!("受信中: {} ({}/{}行)", self.mode_name, self.lines, self.height);
                    }
                }
                Event::ImageDone => {
                    self.status = format!("受信完了: {} (ファイル名を入力してください)", self.mode_name);
                    self.start_finish(false);
                    force = true;
                }
                Event::ImageAborted { lines, reason } => {
                    let why = match reason {
                        AbortReason::NewHeader => "新しいリーダーを受信".to_string(),
                        AbortReason::OtherMode(m) => format!("{} の信号を受信", m.name()),
                        AbortReason::SyncLost => "同期が途絶".to_string(),
                    };
                    self.status = format!("受信中断: {} {why} ({lines}同期) (ファイル名を入力してください)", self.mode_name);
                    self.start_finish(true);
                    force = true;
                }
                Event::Sweep { freqs, span_s, color, parts } => {
                    // 1ライン(または1色)ぶんがそろった時点で、グラフを一気に書き換える
                    self.graph = Some((freqs, span_s, color, parts));
                    force = true;
                }
            }
        }
        // 受信中は、同期が途絶している秒数を状態欄に出す(中断までの経過が分かるように)
        if self.dec.is_receiving() && self.lines > 0 {
            let limit = self.ctl.settings.try_lock().ok().and_then(|s| s.abort_rules().sync_loss_s);
            let lost = self.dec.sync_lost_s();
            self.status = format!("受信中: {} ({}/{}行)", self.mode_name, self.lines, self.height);
            if let (true, Some(limit)) = (lost >= 2.0, limit) {
                self.status.push_str(&format!(" 同期途絶 {lost:.0}/{limit:.0}秒"));
            }
        }
        self.flush(force);
    }

    /// 入力終了時などに、状態文字列を指定して強制更新する。
    /// 画像の途中で入力が終わった場合は、そこまでを保存して一覧にも加える
    pub fn finish(&mut self, msg: &str) {
        if self.dec.is_receiving() && self.lines > 0 {
            self.start_finish(true);
            self.status = format!(
                "{msg} / 受信途中で終了: {} ({}/{}行) (ファイル名を入力してください)",
                self.mode_name, self.lines, self.height
            );
        } else if self.lines == 0 {
            self.status = msg.to_string();
        } else {
            self.status = format!("{msg} / {}", self.status);
        }
        self.level = 0.0;
        self.flush(true);
    }

    /// 受信した1枚を、ファイル名入力窓(savedlg)へ渡す。保存は、名前が決まってから(入力、または10秒待ち)
    fn start_finish(&mut self, partial: bool) {
        let settings = self.ctl.settings.lock().map(|s| s.clone()).unwrap_or_default();
        // 弱い信号(雑音が多い)のときだけ、輪郭を残すノイズ低減をかけてから保存する。表示も差し替える
        let dsp = self.cur_dsp;
        // メニュー「ノイズ低減」がオフなら、保存時の後処理(平滑化・ノイズ低減)は一切かけない
        if !settings.denoise || self.width == 0 || self.height == 0 {
            // かけない
        } else if dsp.avg {
            // 画素積算・平滑化がオン: 雑音の多さに応じて、色ノイズを重点的に消す平滑化をかける(スライダーの強さ × 雑音の多さ)
            let amt = dsp.avg_amt * sstv_core::denoise::noise_level(self.dec.sync_quality());
            if amt > 0.02 {
                self.rgb = sstv_core::denoise::smooth(&self.rgb, self.width, self.height, amt);
                self.dirty = true;
                self.status.push_str(" [平滑化あり]");
            }
        } else {
            let strength = sstv_core::denoise::strength_for_quality(self.dec.sync_quality());
            if strength > 0.0 {
                self.rgb = sstv_core::denoise::bilateral(&self.rgb, self.width, self.height, strength);
                self.dirty = true;
                self.status.push_str(" [ノイズ低減あり]");
            }
        }
        let p = Pending {
            thumb: view::thumb_buffer(&self.rgb, self.width, self.height, crate::history::THUMB_W, crate::history::THUMB_H, BG),
            rgb: self.rgb.clone(),
            w: self.width,
            h: self.height,
            mode_name: self.mode_name,
            partial,
            manual: false,
            when: chrono::Local::now(),
            settings,
            wav: self.rec.take().map(|v| (v, self.fs as u32)),
        };
        let _ = self.ui.upgrade_in_event_loop(move |ui| savedlg::enqueue(&ui, p));
    }

    /// 設定で「受信した音声を保存する」になっているか
    fn audio_on(&self) -> bool {
        self.ctl.settings.lock().map(|s| s.save_audio).unwrap_or(true)
    }

    fn flush(&mut self, force: bool) {
        if self.stop.load(Ordering::Relaxed) {
            return;
        }
        if !force && self.last_ui.elapsed() < Duration::from_millis(50) {
            return;
        }
        self.last_ui = Instant::now();

        let buf = if self.dirty {
            self.dirty = false;
            let pic = MainPic { rgb: self.rgb.clone(), w: self.width, h: self.height, mode_name: self.mode_name };
            Some((view::display_buffer(&self.rgb, self.width, self.height, self.scale, None), pic))
        } else {
            None
        };
        // グラフは新しい掃引が届いたときだけ作り直す
        let graph = self.graph.take().map(|(f, span, color, parts)| (render_graph(&f, color, &parts), span * 1000.0, parts));
        let status = self.status.clone();
        let level = self.level;
        let mon = self.mon.take();
        let _ = self.ui.upgrade_in_event_loop(move |ui| {
            if let Some(m) = mon {
                ui.set_mon_vis(m.vis.into());
                ui.set_mon_state(m.state.into());
                ui.set_mon_state_code(m.state_code);
                ui.set_mon_conf(m.conf.into());
                ui.set_mon_conf_val(m.conf_val);
                ui.set_mon_rate(m.rate.into());
                ui.set_mon_snr(m.snr.into());
                ui.set_mon_period(m.period.into());
                ui.set_mon_diff(m.diff.into());
                ui.set_mon_jitter(m.jitter.into());
                ui.set_mon_missed(m.missed.into());
                ui.set_mon_foff(m.foff.into());
            }
            if let Some((b, pic)) = buf {
                ui.set_picture(Image::from_rgb8(b));
                mainpic::set(pic);
            }
            if let Some((g, span_ms, parts)) = graph {
                ui.set_graph(Image::from_rgb8(g));
                let model: Vec<GraphPart> = parts
                    .iter()
                    .map(|p| GraphPart { x: p.x0 * GW as f32, w: (p.x1 - p.x0) * GW as f32, name: p.name.into() })
                    .collect();
                ui.set_graph_parts(ModelRc::new(VecModel::from(model)));
                ui.set_span_end(format!("{span_ms:.1} ms").into());
                ui.set_span_mid(format!("{:.1} ms", span_ms / 2.0).into());
            }
            ui.set_status(status.into());
            ui.set_level(level);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_rows_are_12_5hz_per_pixel() {
        assert_eq!(GH, 120);
        assert_eq!(graph_row(2500.0), 0);
        assert_eq!(graph_row(1000.0), GH - 1);
        assert_eq!(graph_row(2300.0), 16);
        assert_eq!(graph_row(1900.0), 48);
        assert_eq!(graph_row(1500.0), 80);
        assert_eq!(graph_row(1200.0), 104);
        assert_eq!(graph_row(3000.0), 0); // 範囲外は端に張り付く
        assert_eq!(graph_row(0.0), GH - 1);
    }

    #[test]
    fn monitor_texts_are_readable() {
        let m = SyncMonitor {
            state: MonState::Lock,
            vis: VisStatus::Corrected(1),
            confidence: 0.87,
            detect_rate: 0.94,
            period_ms: 446.2,
            period_diff_ms: 0.12,
            jitter_ms: 0.08,
            snr_db: 8.5,
            missed: 3,
            freq_off_hz: -18.0,
        };
        let t = mon_texts(&m);
        assert_eq!((t.state.as_str(), t.state_code), ("LOCK", 2));
        assert_eq!(t.vis, "訂正して確定(1bit)");
        assert_eq!((t.conf.as_str(), t.rate.as_str()), ("87%", "94%"));
        assert_eq!((t.period.as_str(), t.diff.as_str(), t.jitter.as_str()), ("446.2 ms", "+0.12 ms", "0.08 ms"));
        assert_eq!((t.snr.as_str(), t.missed.as_str()), ("+8.5 dB", "3"));
        assert_eq!(t.foff, "-18Hz");
    }

    #[test]
    fn rx_level_slider_maps_to_db() {
        assert_eq!(level_to_db10(0.5), 0);
        assert_eq!(level_to_db10(1.0), 200);
        assert_eq!(level_to_db10(0.0), -200);
    }

    #[test]
    fn part_boundaries_are_drawn_as_lines() {
        let f = vec![1900.0f32; 650];
        let parts = vec![SweepPart { x0: 0.0, x1: 0.1, name: "Sync" }, SweepPart { x0: 0.1, x1: 0.5, name: "G" }];
        let g = render_graph(&f, [90, 255, 120], &parts);
        let px = g.as_slice();
        // 0.1 → 65列め、0.5 → 325列め に、縦の薄い線(トレースのない高さで確かめる)
        assert_eq!(px[(GH - 1) * GW + 65], Rgb8Pixel { r: 70, g: 70, b: 84 });
        assert_eq!(px[(GH - 1) * GW + 325], Rgb8Pixel { r: 70, g: 70, b: 84 });
        assert_ne!(px[(GH - 1) * GW + 100], Rgb8Pixel { r: 70, g: 70, b: 84 });
    }

    #[test]
    fn graph_draws_trace_at_frequency() {
        let c = [10, 200, 30];
        let g = render_graph(&[1200.0, 1200.0, 2500.0], c, &[]);
        let px = g.as_slice();
        let col = Rgb8Pixel { r: 10, g: 200, b: 30 };
        assert_eq!(px[104 * GW], col); // x=0, 1200Hz
        assert_eq!(px[104 * GW + 1], col);
        assert_eq!(px[2], col); // x=2 は 2500Hz = 最上段
        assert_eq!(px[100 * GW + 2], col); // 1200→2500 は縦につながる
    }
}
