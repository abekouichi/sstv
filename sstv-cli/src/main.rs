//! WAV → PNG(全モード対応)。使い方: sstv-cli <input.wav> <output.png> [mode]
//! mode: auto(既定) m1 m2 s1 s2 dx r36 r72 pd120 pd180

use std::{env, error::Error};

use sstv_core::{Event, Mode, StreamDecoder};

fn parse_mode(s: &str) -> Result<Option<Mode>, String> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "auto" => None,
        "m1" => Some(Mode::MartinM1),
        "m2" => Some(Mode::MartinM2),
        "s1" => Some(Mode::ScottieS1),
        "s2" => Some(Mode::ScottieS2),
        "dx" => Some(Mode::ScottieDx),
        "r36" => Some(Mode::Robot36),
        "r72" => Some(Mode::Robot72),
        "pd120" => Some(Mode::Pd120),
        "pd180" => Some(Mode::Pd180),
        other => return Err(format!("不明なモード: {other}")),
    })
}

fn save(path: &str, idx: usize, mode: Mode, rgb: &[u8]) -> Result<String, Box<dyn Error>> {
    let out = if idx == 0 {
        path.to_string()
    } else {
        match path.rsplit_once('.') {
            Some((stem, ext)) => format!("{stem}_{}.{ext}", idx + 1),
            None => format!("{path}_{}", idx + 1),
        }
    };
    image::RgbImage::from_raw(mode.width() as u32, mode.height() as u32, rgb.to_vec())
        .ok_or("画像バッファのサイズが不正です")?
        .save(&out)?;
    Ok(out)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = env::args().collect();
    if args.len() < 3 {
        eprintln!("使い方: sstv-cli <input.wav> <output.png> [auto|m1|m2|s1|s2|dx|r36|r72|pd120|pd180]");
        std::process::exit(1);
    }
    let selected = parse_mode(args.get(3).map(String::as_str).unwrap_or("auto"))?;

    let mut reader = hound::WavReader::open(&args[1])?;
    let spec = reader.spec();
    let ch = spec.channels as usize;
    let samples: Vec<f32> = match spec.sample_format {
        hound::SampleFormat::Float => reader.samples::<f32>().collect::<Result<_, _>>()?,
        hound::SampleFormat::Int => {
            let max = (1i64 << (spec.bits_per_sample - 1)) as f32;
            reader.samples::<i32>().map(|s| s.map(|v| v as f32 / max)).collect::<Result<_, _>>()?
        }
    };
    // 先頭チャンネルだけ使う
    let mut mono: Vec<f32> = samples.chunks(ch).map(|c| c[0]).collect();
    println!("{} Hz, {} ch, {:.1} s", spec.sample_rate, ch, mono.len() as f32 / spec.sample_rate as f32);
    // 最後の行を確定させるため無音を足す
    mono.extend(std::iter::repeat(0.0).take(spec.sample_rate as usize * 2));

    let mut dec = StreamDecoder::new(spec.sample_rate as f32);
    dec.set_mode(selected);

    let mut cur: Option<(Mode, Vec<u8>, usize)> = None; // (mode, rgb, 受信行数)
    let mut saved = 0usize;
    let mut events = Vec::new();
    for chunk in mono.chunks(4800) {
        events.clear();
        dec.push(chunk, &mut events);
        for e in events.drain(..) {
            match e {
                Event::ImageStart { mode } => {
                    println!("受信開始: {}", mode.name());
                    cur = Some((mode, vec![0; mode.width() * mode.height() * 3], 0));
                }
                Event::Line { y, rgb } => {
                    if let Some((mode, buf, n)) = cur.as_mut() {
                        if y < mode.height() {
                            let w = mode.width() * 3;
                            buf[y * w..(y + 1) * w].copy_from_slice(&rgb);
                            *n += 1;
                        }
                    }
                }
                Event::ImageDone | Event::ImageAborted { .. } => {
                    if let Some((mode, buf, n)) = cur.take() {
                        let out = save(&args[2], saved, mode, &buf)?;
                        println!("完了: {} / {}行 → {}", mode.name(), n, out);
                        saved += 1;
                    }
                }
                Event::VisRejected { vis, reason, detail } => println!("VIS={vis} を拒否: {reason} [{detail}]"),
                Event::LeaderDetected | Event::Sweep { .. } => {}
            }
        }
    }
    // 途中で終わった画像も保存する
    if let Some((mode, buf, n)) = cur.take() {
        let out = save(&args[2], saved, mode, &buf)?;
        println!("入力終了(途中): {} / {}行 → {}", mode.name(), n, out);
        saved += 1;
    }
    if saved == 0 {
        println!("画像を検出できませんでした");
    }
    Ok(())
}
