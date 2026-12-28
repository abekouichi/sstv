//! エンコーダ → デコーダ(Auto)の往復で、全モードの画像が復元できること

use sstv_core::{encode, Event, Mode, StreamDecoder};

fn test_image(w: usize, h: usize) -> Vec<u8> {
    let mut v = vec![0u8; w * h * 3];
    for y in 0..h {
        for x in 0..w {
            let p = &mut v[(y * w + x) * 3..(y * w + x) * 3 + 3];
            p[0] = (x * 255 / (w - 1)) as u8;
            p[1] = (y * 255 / (h - 1)) as u8;
            p[2] = if (x / 40 + y / 40) % 2 == 0 { 60 } else { 200 };
        }
    }
    v
}

fn roundtrip(mode: Mode, fs: u32, tol: f64) {
    let (w, h) = (mode.width(), mode.height());
    let src = test_image(w, h);
    let enc = encode(mode, &src, fs);
    assert_eq!(enc.row_starts.len(), h);
    assert!(enc.row_starts.windows(2).all(|p| p[0] <= p[1]));

    let mut dec = StreamDecoder::new(fs as f32);
    let mut out = vec![0u8; w * h * 3];
    let mut rows = vec![false; h];
    let mut got_mode = None;
    let mut done = false;
    let mut ev = Vec::new();
    // 最後の行を確定させるため、末尾に無音を足す
    let mut sig = enc.samples.clone();
    sig.extend(std::iter::repeat(0.0).take(fs as usize * 2));
    for c in sig.chunks(1000) {
        ev.clear();
        dec.push(c, &mut ev);
        for e in ev.drain(..) {
            match e {
                Event::ImageStart { mode } => got_mode = Some(mode),
                Event::Line { y, rgb } => {
                    out[y * w * 3..(y + 1) * w * 3].copy_from_slice(&rgb);
                    rows[y] = true;
                }
                Event::ImageDone => done = true,
                _ => {}
            }
        }
    }
    assert_eq!(got_mode, Some(mode), "{} のVISが判別できません", mode.name());
    assert!(done, "{} が完了しません", mode.name());
    assert!(rows.iter().all(|&r| r), "{} で欠けた行があります", mode.name());

    // 端の列は除く
    let (mut sum, mut cnt) = (0.0, 0.0);
    for y in 0..h {
        for x in 8..w - 8 {
            for c in 0..3 {
                sum += (out[(y * w + x) * 3 + c] as f64 - src[(y * w + x) * 3 + c] as f64).abs();
                cnt += 1.0;
            }
        }
    }
    let err = sum / cnt;
    println!("{:12} fs={fs} err={err:.2}", mode.name());
    assert!(err < tol, "{} の誤差が大きい: {err}", mode.name());
}

#[test]
fn martin() {
    roundtrip(Mode::MartinM1, 48_000, 4.0);
    roundtrip(Mode::MartinM2, 48_000, 6.0);
}

#[test]
fn scottie() {
    roundtrip(Mode::ScottieS1, 48_000, 5.0);
    roundtrip(Mode::ScottieS2, 48_000, 6.0);
    roundtrip(Mode::ScottieDx, 32_000, 5.0);
}

#[test]
fn robot() {
    roundtrip(Mode::Robot36, 48_000, 12.0);
    roundtrip(Mode::Robot72, 48_000, 10.0);
}

#[test]
fn pd() {
    roundtrip(Mode::Pd120, 32_000, 12.0);
    roundtrip(Mode::Pd180, 32_000, 12.0);
}
