//! ノイズの中でも受信できること(回帰テスト)。雑音は白色雑音を 300〜2700Hz の帯域フィルタに通したもの。
//! SNR = 信号電力 / フィルタ後の雑音電力。測定は examples/noise_bench.rs を使う。
use sstv_core::{AbortReason, AbortRules, encode, DspConfig, Event, Mode, StreamDecoder};
use std::f64::consts::TAU;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
    fn gauss(&mut self) -> f64 {
        let (a, b) = (self.next().max(1e-12), self.next());
        (-2.0 * a.ln()).sqrt() * (TAU * b).cos()
    }
}

struct Bq { b: [f64; 3], a: [f64; 2], z: [f64; 2] }
impl Bq {
    fn new(fs: f64, fc: f64, q: f64, high: bool) -> Self {
        let w = TAU * fc / fs;
        let (s, c) = w.sin_cos();
        let al = s / (2.0 * q);
        let a0 = 1.0 + al;
        let (b0, b1, b2) = if high { ((1.0 + c) / 2.0, -(1.0 + c), (1.0 + c) / 2.0) } else { ((1.0 - c) / 2.0, 1.0 - c, (1.0 - c) / 2.0) };
        Bq { b: [b0 / a0, b1 / a0, b2 / a0], a: [-2.0 * c / a0, (1.0 - al) / a0], z: [0.0; 2] }
    }
    fn p(&mut self, x: f64) -> f64 {
        let y = self.b[0] * x + self.z[0];
        self.z[0] = self.b[1] * x - self.a[0] * y + self.z[1];
        self.z[1] = self.b[2] * x - self.a[1] * y;
        y
    }
}
fn rig_filter(x: &[f64], fs: f64) -> Vec<f64> {
    let mut f = [Bq::new(fs, 300.0, 0.7071, true), Bq::new(fs, 300.0, 0.7071, true), Bq::new(fs, 2700.0, 0.5412, false), Bq::new(fs, 2700.0, 1.3066, false)];
    x.iter().map(|&v| f.iter_mut().fold(v, |a, b| b.p(a))).collect()
}

fn test_image(w: usize, h: usize) -> Vec<u8> {
    let mut v = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let (fx, fy) = (x as f64 / w as f64, y as f64 / h as f64);
            let rgb = if fy < 0.25 {
                const BARS: [[u8; 3]; 8] = [[255, 255, 255], [255, 255, 0], [0, 255, 255], [0, 255, 0], [255, 0, 255], [255, 0, 0], [0, 0, 255], [0, 0, 0]];
                BARS[(fx * 8.0) as usize % 8]
            } else if fy < 0.5 {
                let g = (fx * 255.0) as u8;
                [g, g, g]
            } else {
                let (dx, dy) = (fx - 0.5, (fy - 0.75) * 2.0);
                let r = (dx * dx + dy * dy).sqrt();
                let stripe = (((fx + fy) * 24.0) as i32 & 1) as u8 * 90;
                if r < 0.3 { [220, (100.0 + 300.0 * r) as u8, 60] } else { [40 + stripe, 80 + stripe, 160 - stripe / 2] }
            };
            v[(y * w + x) * 3..][..3].copy_from_slice(&rgb);
        }
    }
    v
}



/// 戻り値: (画像完了, 受信行数, VIS拒否の回数, 画像の誤差(平均絶対差), モニター)
fn run(mode: Mode, snr_db: f64, seed: u64, beat: f64, cfg: DspConfig) -> (bool, usize, usize, f64, sstv_core::SyncMonitor) {
    run_pad(mode, snr_db, seed, beat, cfg, 1.5)
}

fn run_pad(mode: Mode, snr_db: f64, seed: u64, beat: f64, cfg: DspConfig, pad_s: f64) -> (bool, usize, usize, f64, sstv_core::SyncMonitor) {
    let (a, b, c, out, img, m) = run_full(mode, snr_db, seed, beat, cfg, pad_s);
    let err = out.iter().zip(&img).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / img.len() as f64;
    (a, b, c, err, m)
}

fn run_full(mode: Mode, snr_db: f64, seed: u64, beat: f64, cfg: DspConfig, pad_s: f64) -> (bool, usize, usize, Vec<u8>, Vec<u8>, sstv_core::SyncMonitor) {
    let fs = 48000u32;
    let fsd = fs as f64;
    let img = test_image(mode.width(), mode.height());
    let enc = encode(mode, &img, fs);
    let pad = (pad_s * fsd) as usize;
    let mut x: Vec<f64> = vec![0.0; pad];
    x.extend(enc.samples.iter().map(|&v| v as f64));
    x.extend(vec![0.0; pad]);
    let sig_p = enc.samples.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / enc.samples.len() as f64;
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let white: Vec<f64> = (0..x.len()).map(|_| rng.gauss()).collect();
    let wf = rig_filter(&white, fsd);
    let np = wf.iter().map(|v| v * v).sum::<f64>() / wf.len() as f64;
    let g = (sig_p / 10f64.powf(snr_db / 10.0) / np).sqrt();
    let amp = (2.0 * sig_p).sqrt() * beat; // beat = 信号の実効値に対する妨害波の振幅比
    let noisy: Vec<f64> = x.iter().enumerate().map(|(n, s)| s + g * white[n] + amp * (TAU * std::env::var("BEAT_HZ").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(1750.0) * n as f64 / fsd).sin() + 0.05).collect();
    let samples: Vec<f32> = rig_filter(&noisy, fsd).iter().map(|&v| v as f32).collect();

    let mut dec = StreamDecoder::new(fs as f32);
    dec.set_dsp(cfg);
    let mut ev = Vec::new();
    let (mut done, mut lines, mut rej) = (false, 0usize, 0usize);
    let mut out = vec![0u8; img.len()];
    let mut mon = dec.monitor();
    for ch in samples.chunks(1000) {
        dec.push(ch, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::Line { y, rgb } => {
                    lines += 1;
                    if y < mode.height() {
                        out[y * mode.width() * 3..(y + 1) * mode.width() * 3].copy_from_slice(&rgb);
                    }
                }
                Event::ImageDone => done = true,
                Event::VisRejected { vis, reason, detail } => { rej += 1; if std::env::var("V").is_ok() { println!("   rej vis={vis} {reason} {detail}"); } }
                _ => {}
            }
        }
        if dec.is_receiving() {
            mon = dec.monitor();
        }
    }
    (done, lines, rej, out, img, mon)
}

fn encode_m2() -> (Vec<f32>, Vec<u8>) {
    let img = test_image(Mode::MartinM2.width(), Mode::MartinM2.height());
    (encode(Mode::MartinM2, &img, 48000).samples, img)
}

fn pad(x: &[f32]) -> Vec<f32> {
    let mut v = vec![0.0f32; 72000];
    v.extend_from_slice(x);
    v.extend(vec![0.0f32; 72000]);
    v
}

fn feed(samples: &[f32], cfg: DspConfig) -> (bool, usize, sstv_core::VisStatus) {
    let mut dec = StreamDecoder::new(48000.0);
    dec.set_dsp(cfg);
    let mut ev = Vec::new();
    let (mut done, mut rej) = (false, 0);
    let mut vis = sstv_core::VisStatus::None;
    for ch in samples.chunks(1000) {
        dec.push(ch, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::ImageDone => done = true,
                Event::VisRejected { .. } => rej += 1,
                Event::ImageStart { .. } => vis = dec.monitor().vis,
                _ => {}
            }
        }
    }
    (done, rej, vis)
}

#[test]
fn vis_soft_decision_corrects_one_ambiguous_bit() {
    // Martin M2 (VIS=40)。データの4ビット目(k=4, 本来 1300Hz=0)を、1100Hz 寄りのあいまいなトーンに差し替える
    let (mut x, _) = encode_m2();
    let fs = 48000.0f64;
    let k = 4;
    let a = ((0.640 + 0.030 * k as f64) * fs) as usize;
    for n in a..a + (0.030 * fs) as usize {
        let t = n as f64 / fs;
        x[n] = (0.55 * (TAU * 1100.0 * t).sin() + 0.45 * (TAU * 1300.0 * t).sin()) as f32 * 0.5;
    }
    let x = pad(&x);
    let off = feed(&x, DspConfig::off());
    assert!(!off.0 && off.1 >= 1, "オフでは、パリティ不正で拒否される {off:?}");
    let on = feed(&x, DspConfig { vis_soft: true, ..DspConfig::off() });
    assert!(on.0, "オンなら訂正して最後まで受信できる {on:?}");
    assert_eq!(on.2, sstv_core::VisStatus::Corrected(1));
}

#[test]
fn vis_soft_does_not_fix_confident_bits() {
    // はっきり間違ったビット(自信が高い)は、訂正しない
    let (mut x, _) = encode_m2();
    let fs = 48000.0f64;
    let a = ((0.640 + 0.030 * 4.0) * fs) as usize;
    for n in a..a + (0.030 * fs) as usize {
        x[n] = (0.5 * (TAU * 1100.0 * n as f64 / fs).sin()) as f32;
    }
    let r = feed(&pad(&x), DspConfig { vis_soft: true, ..DspConfig::off() });
    assert!(!r.0);
}

#[test]
fn lms_notch_rescues_reception_under_strong_steady_beat() {
    // 信号より強い定常ビート音(1750Hz)。数秒で学習して消す(リーダーの前に12秒の助走)
    let on = DspConfig { lms: true, lms_amt: 0.3, ..DspConfig::off() };
    let off = DspConfig::off();
    for seed in 1..=2 {
        let a = run_pad(Mode::MartinM2, 15.0, seed, 2.0, off, 12.0);
        let b = run_pad(Mode::MartinM2, 15.0, seed, 2.0, on, 12.0);
        assert!(!a.0, "オフでは受信できない");
        assert!(b.0 && b.1 == 256, "LMSオンなら最後まで受信できる: {:?}", (b.0, b.1));
    }
}

#[test]
fn lms_leaves_clean_reception_alone() {
    let on = DspConfig { dc: true, lms: true, lms_amt: 0.5, ..DspConfig::off() };
    let r = run(Mode::MartinM2, 30.0, 1, 0.0, on);
    assert!(r.0 && r.1 == 256);
}

#[test]
fn adaptive_pll_pll_factor_levels() {
    let c = DspConfig::default();
    assert_eq!(c.pll_factor(0.95), 1.0);
    assert_eq!(c.pll_factor(0.5), 0.0);
    let mid = c.pll_factor(0.72);
    assert!(mid > 0.0 && mid < 1.0);
    // 慎重にすると、同じ相関値でも追従が弱くなる
    let careful = DspConfig { pll_amt: 1.0, ..c };
    assert!(careful.pll_factor(0.8) < c.pll_factor(0.8));
}

#[test]
fn monitor_reports_lock_and_numbers() {
    let r = run(Mode::MartinM2, 20.0, 1, 0.0, DspConfig::default());
    let m = r.4;
    println!("{m:?}");
    assert_eq!(m.state, sstv_core::MonState::Lock);
    assert!(m.detect_rate > 0.9 && m.confidence > 0.8);
    assert!((m.period_ms - 226.8).abs() < 0.5, "{}", m.period_ms);
    assert!(m.jitter_ms < 0.2 && m.snr_db > 8.0);
}




fn mae(a: &[u8], b: &[u8]) -> f64 {
    a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
}

#[test]
fn averaging_and_smoothing_reduce_pixel_noise_when_weak() {
    use sstv_core::denoise;
    let w = Mode::MartinM2.width();
    let h = Mode::MartinM2.height();
    let (mut e_off, mut e_on, mut e_smooth) = (0.0, 0.0, 0.0);
    for seed in 1..=3 {
        let off = DspConfig { avg: false, ..DspConfig::default() };
        let on = DspConfig { avg: true, avg_amt: 1.0, ..DspConfig::default() };
        let a = run_full(Mode::MartinM2, 3.0, seed, 0.0, off, 1.5);
        let b = run_full(Mode::MartinM2, 3.0, seed, 0.0, on, 1.5);
        assert!(a.0 && b.0);
        e_off += mae(&a.3, &a.4);
        e_on += mae(&b.3, &b.4);
        let sm = denoise::smooth(&b.3, w, h, 1.0);
        e_smooth += mae(&sm, &b.4);
    }
    println!("pixel error: off {e_off:.1} / averaging {e_on:.1} / +smoothing {e_smooth:.1}");
    assert!(e_on < e_off, "積算窓を広げると誤差が減る");
    assert!(e_smooth < e_on * 0.9, "平滑化でさらに減る");
}

#[test]
fn keeps_receiving_to_last_line_after_dropout() {
    // Martin M2 の途中(100行め付近)で 20行ぶん(約4.5秒)の無音。信頼度PLLがオンなら予測位置のまま最後まで受信し、
    // 後半の画像は元の位置に出る。オフなら打ち切られる
    let (mut x, img) = encode_m2();
    let fs = 48000.0f64;
    let line = 0.226798f64;
    let a = ((0.92 + 100.0 * line) * fs) as usize;
    let b = ((0.92 + 120.0 * line) * fs) as usize;
    for v in &mut x[a..b] {
        *v = 0.0;
    }
    let x = pad(&x);
    let mut lines_on = 0usize;
    let mut done_on = false;
    {
        let mut dec = StreamDecoder::new(48000.0);
        dec.set_dsp(DspConfig::default());
        let mut ev = Vec::new();
        let mut out = vec![0u8; img.len()];
        for ch in x.chunks(1000) {
            dec.push(ch, &mut ev);
            for e in ev.drain(..) {
                match e {
                    Event::Line { y, rgb } => {
                        lines_on += 1;
                        let w3 = Mode::MartinM2.width() * 3;
                        if y < Mode::MartinM2.height() {
                            out[y * w3..(y + 1) * w3].copy_from_slice(&rgb);
                        }
                    }
                    Event::ImageDone => done_on = true,
                    _ => {}
                }
            }
        }
        let w3 = Mode::MartinM2.width() * 3;
        let tail = 150 * w3..250 * w3;
        assert!(mae(&out[tail.clone()], &img[tail]) < 20.0, "無音のあとも、元の位置に画像が出る");
    }
    // 打ち切りは、中断の条件(同期の連続途絶の秒数)で決まる
    let mut dec = StreamDecoder::new(48000.0);
    dec.set_dsp(DspConfig::off());
    dec.set_abort(AbortRules { other_signal: true, sync_loss_s: Some(1.0) });
    let mut ev = Vec::new();
    dec.push(&x, &mut ev);
    assert!(done_on && lines_on >= 255, "{done_on} {lines_on}");
    assert!(ev.iter().any(|e| matches!(e, Event::ImageAborted { reason: AbortReason::SyncLost, .. })), "1秒の途絶で打ち切られる");
}

#[test]
fn lms_does_not_eat_flat_image_areas() {
    // 左半分が白(2300Hz)、右半分が黒(1500Hz)の画像。同じ周波数が長く続く部分を、LMSが消してはいけない
    let (w, h) = (Mode::MartinM2.width(), Mode::MartinM2.height());
    let mut img = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w / 2 {
            for c in 0..3 {
                img[(y * w + x) * 3 + c] = 255;
            }
        }
    }
    let x = pad(&encode(Mode::MartinM2, &img, 48000).samples);
    let run1 = |cfg: DspConfig| {
        let mut dec = StreamDecoder::new(48000.0);
        dec.set_dsp(cfg);
        let mut ev = Vec::new();
        let mut out = vec![0u8; img.len()];
        for ch in x.chunks(1000) {
            dec.push(ch, &mut ev);
            for e in ev.drain(..) {
                if let Event::Line { y, rgb } = e {
                    if y < h {
                        out[y * w * 3..(y + 1) * w * 3].copy_from_slice(&rgb);
                    }
                }
            }
        }
        mae(&out[20 * w * 3..230 * w * 3], &img[20 * w * 3..230 * w * 3])
    };
    let off = run1(DspConfig::off());
    for amt in [0.15, 0.5, 1.0] {
        let on = run1(DspConfig { lms: true, lms_amt: amt, ..DspConfig::off() });
        assert!(on < off + 5.0, "LMS {amt}: オフ {off:.1} / オン {on:.1}");
    }
}

fn decode_shifted(shift: f64, cfg: DspConfig) -> (f64, usize, f32) {
    let mode = Mode::MartinM2;
    let img = test_image(mode.width(), mode.height());
    let x = pad(&sstv_core::encode_shifted(mode, &img, 48000, shift).samples);
    let mut dec = StreamDecoder::new(48000.0);
    dec.set_dsp(cfg);
    let mut ev = Vec::new();
    let mut out = vec![0u8; img.len()];
    let (mut lines, mut off) = (0usize, 0f32);
    for ch in x.chunks(1000) {
        dec.push(ch, &mut ev);
        for e in ev.drain(..) {
            if let Event::Line { y, rgb } = e {
                lines += 1;
                let w3 = mode.width() * 3;
                if y < mode.height() {
                    out[y * w3..(y + 1) * w3].copy_from_slice(&rgb);
                }
            }
        }
        if dec.is_receiving() {
            off = dec.monitor().freq_off_hz;
        }
    }
    (mae(&out, &img), lines, off)
}

#[test]
fn frequency_offset_is_detected_and_corrected() {
    for shift in [-60.0, -30.0, 30.0] {
        let off = decode_shifted(shift, DspConfig { fo: false, ..DspConfig::off() });
        let on = decode_shifted(shift, DspConfig { fo: true, fo_amt: 1.0, ..DspConfig::off() });
        println!("shift {shift}: 補正なし 誤差{:.1} / あり 誤差{:.1} 検出 {:+.1}Hz", off.0, on.0, on.2);
        assert!(off.1 >= 250 && on.1 >= 250);
        assert!((on.2 as f64 - shift).abs() < 5.0, "ずれの検出値 {}", on.2);
        assert!(on.0 < off.0 * 0.5, "補正で誤差が大きく減る: {} -> {}", off.0, on.0);
    }
    // 半分だけ補正(スライダー 50%)
    let half = decode_shifted(-60.0, DspConfig { fo: true, fo_amt: 0.5, ..DspConfig::off() });
    let none = decode_shifted(-60.0, DspConfig { fo: false, ..DspConfig::off() });
    let full = decode_shifted(-60.0, DspConfig { fo: true, fo_amt: 1.0, ..DspConfig::off() });
    assert!(full.0 < half.0 && half.0 < none.0);
}

#[test]
fn frequency_correction_does_not_hurt_correctly_tuned_signal() {
    let a = decode_shifted(0.0, DspConfig { fo: false, ..DspConfig::off() });
    let b = decode_shifted(0.0, DspConfig { fo: true, fo_amt: 1.0, ..DspConfig::off() });
    assert!(b.0 < a.0 + 1.0, "{} {}", a.0, b.0);
    assert!(b.2.abs() < 5.0);
}

