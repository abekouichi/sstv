//! ノイズ耐性の測定: 合成画像を送信 → 雑音を加える → デコード → 元画像とのPSNRを出す。
//!   cargo run --release -p sstv-core --example noise_bench -- [mode] [seeds]
//! 雑音は白色雑音を 300〜2700Hz の帯域フィルタ(無線機のSSBフィルタ相当)に通したもの。
//! SNR = 信号電力 / フィルタ後の雑音電力。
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

struct Result { lines: usize, psnr: f64, psnr_dn: f64, started: bool, done: bool }

fn run(mode: Mode, img: &[u8], clean: &[f32], fs: u32, snr_db: Option<f64>, seed: u64) -> Result {
    let fsd = fs as f64;
    let pad = (1.5 * fsd) as usize;
    let mut x: Vec<f64> = vec![0.0; pad];
    x.extend(clean.iter().map(|&v| v as f64));
    x.extend(vec![0.0; pad]);
    let sig_p = clean.iter().map(|&v| (v as f64).powi(2)).sum::<f64>() / clean.len() as f64;
    if let Some(db) = snr_db {
        let mut rng = Rng(seed.wrapping_mul(0x9E3779B97F4A7C15) | 1);
        let white: Vec<f64> = (0..x.len()).map(|_| rng.gauss()).collect();
        let wf = rig_filter(&white, fsd);
        let np = wf.iter().map(|v| v * v).sum::<f64>() / wf.len() as f64;
        let g = (sig_p / 10f64.powf(db / 10.0) / np).sqrt();
        let noisy: Vec<f64> = x.iter().zip(&white).map(|(s, n)| s + g * n).collect();
        x = rig_filter(&noisy, fsd);
    } else {
        x = rig_filter(&x, fsd);
    }
    let samples: Vec<f32> = x.iter().map(|&v| v as f32).collect();
    let mut dec = StreamDecoder::new(fs as f32);
    dec.set_mode(Some(mode));
    let (w, h) = (mode.width(), mode.height());
    let mut out = vec![0u8; w * h * 3];
    let mut got = vec![false; h];
    let (mut started, mut done) = (false, false);
    let mut ev = Vec::new();
    for ch in samples.chunks(1024) {
        dec.push(ch, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::ImageStart { .. } => started = true,
                Event::Line { y, rgb } if y < h => {
                    out[y * w * 3..(y + 1) * w * 3].copy_from_slice(&rgb);
                    got[y] = true;
                }
                Event::ImageDone => done = true,
                other => {
                    if std::env::var("NB_DEBUG").is_ok() {
                        eprintln!("  [{:?} dB] {:?}", snr_db, other);
                    }
                }
            }
        }
    }
    let lines = got.iter().filter(|&&g| g).count();
    let psnr_of = |o: &[u8]| {
        let mse = img.iter().zip(o).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum::<f64>() / img.len() as f64;
        if mse > 0.0 { 10.0 * (255.0 * 255.0 / mse).log10() } else { 99.0 }
    };
    let dn = sstv_core::denoise::bilateral(&out, w, h, sstv_core::denoise::strength_for_quality(dec.sync_quality()));
    Result { lines, psnr: psnr_of(&out), psnr_dn: psnr_of(&dn), started, done }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mode = Mode::ALL.iter().copied().find(|m| args.get(1).is_some_and(|a| m.name().replace(' ', "").eq_ignore_ascii_case(&a.replace(' ', "")))).unwrap_or(Mode::MartinM1);
    let seeds: u64 = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(3);
    let fs = 48000;
    let img = test_image(mode.width(), mode.height());
    let enc = encode(mode, &img, fs);
    println!("mode={}  seeds={}  (SNR=信号/帯域内雑音[dB], PSNR[dB]は欠けた行を黒として計算)", mode.name(), seeds);
    println!("{:>6} {:>8} {:>9} {:>9} {:>11}", "SNR", "完了率", "平均行数", "平均PSNR", "ノイズ低減後");
    let base = run(mode, &img, &enc.samples, fs, None, 1);
    println!("{:>6} {:>7}% {:>9} {:>9.1}", "なし", if base.done { 100 } else { 0 }, base.lines, base.psnr);
    for db in [30.0, 20.0, 15.0, 12.0, 9.0, 6.0, 3.0, 0.0, -3.0, -6.0] {
        let (mut dn, mut ln, mut ps, mut pd) = (0, 0.0, 0.0, 0.0);
        for s in 0..seeds {
            let r = run(mode, &img, &enc.samples, fs, Some(db), s + 1);
            dn += (r.started && r.done) as u32;
            ln += r.lines as f64;
            ps += r.psnr;
            pd += r.psnr_dn;
        }
        let n = seeds as f64;
        println!("{:>6} {:>7.0}% {:>9.0} {:>9.1} {:>11.1}", db, 100.0 * dn as f64 / n, ln / n, ps / n, pd / n);
    }
}
