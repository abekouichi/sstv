//! ノイズの中でも受信できること(回帰テスト)。雑音は白色雑音を 300〜2700Hz の帯域フィルタに通したもの。
//! SNR = 信号電力 / フィルタ後の雑音電力。測定は examples/noise_bench.rs を使う。
use sstv_core::{encode, Event, Mode, StreamDecoder};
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


fn decode_with_noise(mode: Mode, snr_db: f64, seed: u64) -> (bool, usize, f32) {
    let fs = 48000u32;
    let fsd = fs as f64;
    let img = test_image(mode.width(), mode.height());
    let enc = encode(mode, &img, fs);
    let pad = (1.5 * fsd) as usize;
    let mut x: Vec<f64> = vec![0.0; pad];
    x.extend(enc.samples.iter().map(|&v| v as f64));
    x.extend(vec![0.0; pad]);
    let sig_p = enc.samples.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / enc.samples.len() as f64;
    let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
    let white: Vec<f64> = (0..x.len()).map(|_| rng.gauss()).collect();
    let wf = rig_filter(&white, fsd);
    let np = wf.iter().map(|v| v * v).sum::<f64>() / wf.len() as f64;
    let g = (sig_p / 10f64.powf(snr_db / 10.0) / np).sqrt();
    let noisy: Vec<f64> = x.iter().zip(&white).map(|(s, n)| s + g * n).collect();
    let samples: Vec<f32> = rig_filter(&noisy, fsd).iter().map(|&v| v as f32).collect();

    let mut dec = StreamDecoder::new(fs as f32);
    let mut ev = Vec::new();
    let (mut done, mut lines) = (false, 0usize);
    for ch in samples.chunks(1000) {
        dec.push(ch, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::Line { .. } => lines += 1,
                Event::ImageDone => done = true,
                _ => {}
            }
        }
    }
    (done, lines, dec.sync_quality())
}

#[test]
fn martin_m2_locks_at_9db_snr_with_mode_auto() {
    // 以前の実装は SNR 15dB でもリーダーを見つけられなかった
    let (done, lines, q) = decode_with_noise(Mode::MartinM2, 9.0, 1);
    assert!(done, "画像が最後まで受信できる");
    assert_eq!(lines, Mode::MartinM2.height());
    assert!((0.85..0.99).contains(&q), "雑音が多いと品質の値が下がる: {q}");
}

#[test]
fn robot36_locks_at_6db_snr() {
    let (done, lines, _) = decode_with_noise(Mode::Robot36, 6.0, 2);
    assert!(done);
    assert!(lines >= 238, "{lines}");
}

#[test]
fn clean_signal_reports_high_quality() {
    // 雑音なし相当(SNR 40dB)
    let (done, _, q) = decode_with_noise(Mode::MartinM2, 40.0, 3);
    assert!(done);
    assert!(q > 0.99, "{q}");
}

#[test]
fn noise_only_never_triggers_detection() {
    // 雑音だけを2分流しても、リーダー検出・VISの誤検出が出ない(誤って受信を始めない)
    let fs = 48000u32;
    let mut rng = Rng(12345);
    let white: Vec<f64> = (0..(fs as usize * 120)).map(|_| rng.gauss() * 0.2).collect();
    let samples: Vec<f32> = rig_filter(&white, fs as f64).iter().map(|&v| v as f32).collect();
    let mut dec = StreamDecoder::new(fs as f32);
    let mut ev = Vec::new();
    let mut events = 0;
    for ch in samples.chunks(1000) {
        dec.push(ch, &mut ev);
        events += ev.drain(..).filter(|e| !matches!(e, Event::Sweep { .. })).count();
    }
    assert_eq!(events, 0);
}
