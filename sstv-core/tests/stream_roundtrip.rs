//! 合成した Martin M1 信号を作ってデコードし、元画像と比べるテスト

use sstv_core::{decode_martin_m1, Event, StreamDecoder, HEIGHT, WIDTH};
use std::f64::consts::TAU;

struct Tx {
    fs: f64,
    phase: f64,
    t: f64,   // これまでに出力すべき累積時間[s]
    n: usize, // 実際に出力したサンプル数
    out: Vec<f32>,
}

impl Tx {
    fn new(fs: f64) -> Self {
        Self { fs, phase: 0.0, t: 0.0, n: 0, out: vec![] }
    }
    fn tone(&mut self, hz: f64, dur: f64) {
        self.t += dur;
        let target = (self.t * self.fs).round() as usize;
        while self.n < target {
            self.phase += TAU * hz / self.fs;
            self.out.push((self.phase.sin() * 0.5) as f32);
            self.n += 1;
        }
    }
}

fn px_hz(v: u8) -> f64 {
    1500.0 + v as f64 / 255.0 * 800.0
}

/// 元画像: R = x, G = y, B = (x+y) の周期パターン
fn src_pixel(x: usize, y: usize) -> [u8; 3] {
    [(x * 255 / (WIDTH - 1)) as u8, (y * 255 / (HEIGHT - 1)) as u8, if (x / 32 + y / 32) % 2 == 0 { 40 } else { 220 }]
}

fn synth(fs: f64, lead_silence: f64, tail_silence: f64) -> Vec<f32> {
    let mut tx = Tx::new(fs);
    tx.tone(1900.0, lead_silence); // 先頭に余白(1900Hzのまま)
    tx.tone(1900.0, 0.3);
    tx.tone(1200.0, 0.01);
    tx.tone(1900.0, 0.3);
    // VIS = 44 (LSBファースト) + 偶数パリティ
    tx.tone(1200.0, 0.03);
    let vis = 44u8;
    let mut ones = 0;
    for k in 0..7 {
        let b = (vis >> k) & 1;
        ones += b;
        tx.tone(if b == 1 { 1100.0 } else { 1300.0 }, 0.03);
    }
    tx.tone(if ones % 2 == 1 { 1100.0 } else { 1300.0 }, 0.03);
    tx.tone(1200.0, 0.03); // ストップビット
    for y in 0..HEIGHT {
        tx.tone(1200.0, 0.004862);
        tx.tone(1500.0, 0.000572);
        for ch in [1usize, 2, 0] {
            for x in 0..WIDTH {
                tx.tone(px_hz(src_pixel(x, y)[ch]), 0.146432 / WIDTH as f64);
            }
            tx.tone(1500.0, 0.000572);
        }
    }
    tx.tone(1900.0, tail_silence);
    tx.out
}

fn mean_abs_err(rgb: &[u8], rows: &[usize]) -> f64 {
    let mut sum = 0.0;
    let mut cnt = 0.0;
    for &y in rows {
        for x in 8..WIDTH - 8 {
            let s = src_pixel(x, y);
            for c in 0..3 {
                sum += (rgb[(y * WIDTH + x) * 3 + c] as f64 - s[c] as f64).abs();
                cnt += 1.0;
            }
        }
    }
    sum / cnt
}

#[test]
fn offline_decodes_synthetic() {
    let fs = 48_000.0;
    let sig = synth(fs, 0.5, 1.0);
    let img = decode_martin_m1(&sig, fs as f32).expect("decode");
    assert_eq!(img.vis, 44);
    assert_eq!(img.lines_decoded, HEIGHT);
    let rows: Vec<usize> = (0..HEIGHT).collect();
    let err = mean_abs_err(&img.rgb, &rows);
    println!("offline mean abs err = {err:.2}, missed = {}", img.sync_missed);
    assert!(err < 12.0);
}

fn stream_run(fs: f64, chunk: usize) -> (Vec<u8>, usize, bool, bool) {
    let sig = synth(fs, 2.0, 1.5);
    let mut dec = StreamDecoder::new(fs as f32);
    let mut rgb = vec![0u8; WIDTH * HEIGHT * 3];
    let (mut lines, mut started, mut done) = (0, false, false);
    let mut ev = Vec::new();
    for c in sig.chunks(chunk) {
        ev.clear();
        dec.push(c, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::ImageStart { mode } => { assert_eq!(mode, sstv_core::Mode::MartinM1); started = true }
                Event::Line { y, rgb: row } => {
                    rgb[y * WIDTH * 3..(y + 1) * WIDTH * 3].copy_from_slice(&row);
                    lines += 1;
                }
                Event::ImageDone => done = true,
                _ => {}
            }
        }
    }
    (rgb, lines, started, done)
}

#[test]
fn stream_decodes_synthetic_48k() {
    let (rgb, lines, started, done) = stream_run(48_000.0, 480);
    let rows: Vec<usize> = (0..HEIGHT).collect();
    let err = mean_abs_err(&rgb, &rows);
    println!("stream48k lines={lines} err={err:.2}");
    assert!(started && done);
    assert_eq!(lines, HEIGHT);
    assert!(err < 12.0);
}

#[test]
fn stream_decodes_synthetic_44k1_odd_chunks() {
    let (rgb, lines, started, done) = stream_run(44_100.0, 1013);
    let rows: Vec<usize> = (0..HEIGHT).collect();
    let err = mean_abs_err(&rgb, &rows);
    println!("stream44k lines={lines} err={err:.2}");
    assert!(started && done);
    assert_eq!(lines, HEIGHT);
    assert!(err < 12.0);
}

/// 実録音(YouTube)の再現: 先頭がデジタル無音(復調すると1900Hz扱い)で、
/// 直後の微小なクリックを挟んで本物のリーダーが始まる。
/// 「無音 + クリック + リーダー1」が偽のリーダー組になり、本物の組を取り逃がしていた。
fn with_silent_prefix(fs: f64) -> Vec<f32> {
    let mut sig = vec![0.0f32; (fs * 0.22) as usize];
    for n in 0..(fs * 0.003) as usize {
        sig.push((TAU * 1000.0 * n as f64 / fs).sin() as f32 * 0.002);
    }
    sig.extend(std::iter::repeat(0.0f32).take((fs * 0.002) as usize));
    sig.extend(synth(fs, 0.0, 1.5));
    sig
}

#[test]
fn offline_survives_silence_prefix() {
    let fs = 48_000.0;
    let sig = with_silent_prefix(fs);
    let img = decode_martin_m1(&sig, fs as f32).expect("decode");
    assert_eq!(img.lines_decoded, HEIGHT);
}

#[test]
fn stream_survives_silence_prefix() {
    let fs = 48_000.0;
    let sig = with_silent_prefix(fs);
    let mut dec = StreamDecoder::new(fs as f32);
    let mut ev = Vec::new();
    let mut lines = 0;
    for c in sig.chunks(480) {
        ev.clear();
        dec.push(c, &mut ev);
        lines += ev.iter().filter(|e| matches!(e, Event::Line { .. })).count();
    }
    assert_eq!(lines, HEIGHT);
}

/// グラフ用の掃引: 同期でトリガし、1ライン分そろってから出る
#[test]
fn sweep_line_is_triggered_by_sync_and_complete() {
    let fs = 48_000.0;
    let sig = synth(fs, 0.5, 1.0);
    let mut dec = StreamDecoder::new(fs as f32);
    dec.set_sweep(Some(sstv_core::SweepKind::Line));
    let mut ev = Vec::new();
    let mut sweeps = Vec::new();
    for c in sig.chunks(480).take(48_000 * 6 / 480) {
        ev.clear();
        dec.push(c, &mut ev);
        for e in ev.drain(..) {
            if let Event::Sweep { freqs, span_s, .. } = e {
                sweeps.push((freqs, span_s));
            }
        }
    }
    assert!(sweeps.len() >= 5, "sweeps={}", sweeps.len());
    for (f, span) in &sweeps {
        assert_eq!(f.len(), sstv_core::SWEEP_COLS); // 1ライン全体 = 全幅
        assert!((span - 0.446446).abs() < 1e-6);
    }
    let (f, _) = &sweeps[2];
    assert!((f[2] - 1200.0).abs() < 80.0, "sync f={}", f[2]); // 先頭は同期パルス
    assert!(f[20] > 1400.0, "f={}", f[20]);
}

#[test]
fn sweep_color_gives_three_segments_per_line() {
    let fs = 48_000.0;
    let sig = synth(fs, 0.5, 1.0);
    let mut dec = StreamDecoder::new(fs as f32);
    dec.set_sweep(Some(sstv_core::SweepKind::Color));
    let mut ev = Vec::new();
    let mut colors = Vec::new();
    let mut lens = Vec::new();
    for c in sig.chunks(480).take(48_000 * 5 / 480) {
        ev.clear();
        dec.push(c, &mut ev);
        for e in ev.drain(..) {
            if let Event::Sweep { freqs, color, .. } = e {
                colors.push(color);
                lens.push(freqs.len());
            }
        }
    }
    assert!(colors.len() >= 6, "n={}", colors.len());
    // 1周目は G, B, R の順
    let g = [90, 255, 90];
    let b = [100, 160, 255];
    let r = [255, 90, 90];
    let first = colors.iter().position(|c| *c == g).unwrap();
    assert_eq!(&colors[first..first + 3], &[g, b, r]);
    // 同期つきのG区間が最長(= 全幅)、B/R はそれより短い
    assert_eq!(lens[first], sstv_core::SWEEP_COLS);
    assert!(lens[first + 1] < lens[first]);
}
