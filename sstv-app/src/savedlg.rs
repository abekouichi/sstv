//! 受信が終わった画像の「ファイル名入力窓」。
//! 受信完了(または途中終了)のたびに窓を出し、名前を入力して保存する。
//! AUTO_SAVE_SECS 秒のあいだ何も入力がなければ、自動の名前(Callsign_モード名)で保存する。
//! 続けて受信が終わったときは、待ち行列に並べて1枚ずつ出す。

use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::PathBuf;

use chrono::{DateTime, Local};
use image::ImageEncoder;
use slint::{ComponentHandle, Rgb8Pixel, SharedPixelBuffer};

use crate::history::{self, HistEntry};
use crate::settings::Settings;
use crate::MainWindow;

/// 入力がないときに自動保存するまでの秒数
pub const AUTO_SAVE_SECS: i32 = 10;

/// 保存待ちの1枚
pub struct Pending {
    pub rgb: Vec<u8>,
    pub w: usize,
    pub h: usize,
    pub mode_name: &'static str,
    pub partial: bool,
    /// 右クリックの「保存」(受信完了ではない)
    pub manual: bool,
    pub when: DateTime<Local>,
    pub settings: Settings,
    pub thumb: SharedPixelBuffer<Rgb8Pixel>,
    /// 受信した音声(モノラル f32、サンプルレート)。画像と同じ名前のwavで保存する
    pub wav: Option<(Vec<f32>, u32)>,
}

thread_local! {
    /// 先頭が、いま窓に出している1枚(UIスレッドだけで使う)
    static QUEUE: RefCell<VecDeque<Pending>> = const { RefCell::new(VecDeque::new()) };
}

/// 名前の末尾にモードの略称を付ける(入力した名前にすでに付いていれば、そのまま)
pub fn with_mode(stem: &str, mode_name: &str) -> String {
    let token = history::mode_token(mode_name);
    if token.is_empty() || stem.split('_').skip(1).any(|p| p.eq_ignore_ascii_case(&token)) {
        stem.to_string()
    } else {
        format!("{stem}_{token}")
    }
}

/// 自動の名前(拡張子なし): Callsign_モード略称、途中までなら _partial 付き。同名があれば保存時に _2, _3 …
pub fn default_stem(mode_name: &str, partial: bool) -> String {
    format!("{}{}", with_mode("Callsign", mode_name), if partial { "_partial" } else { "" })
}

/// 入力された名前を、ファイル名(拡張子なし)に直す。使えない文字は除き、.jpg/.png は取る。空なら None
pub fn typed_stem(typed: &str) -> Option<String> {
    let t = typed.trim();
    let lower = t.to_ascii_lowercase();
    let t = [".jpg", ".jpeg", ".png"].iter().find(|e| lower.ends_with(*e)).map_or(t, |e| &t[..t.len() - e.len()]);
    let s = history::sanitize(t);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// 受信が終わった1枚を待ち行列に加える。窓が出ていなければ、すぐ出す
pub fn enqueue(ui: &MainWindow, p: Pending) {
    QUEUE.with(|q| q.borrow_mut().push_back(p));
    if !ui.get_save_open() {
        show_next(ui);
    }
}

/// 待ち行列の先頭を窓に出す。空なら窓を閉じる
fn show_next(ui: &MainWindow) {
    let front = QUEUE.with(|q| {
        q.borrow().front().map(|p| {
            let info = format!(
                "{}  {}{}",
                history::format_time(p.when),
                p.mode_name,
                if p.partial { "(途中まで)" } else { "" }
            );
            (default_stem(p.mode_name, p.partial), info, p.thumb.clone(), p.settings.ext())
        })
    });
    match front {
        Some((stem, info, thumb, ext)) => {
            ui.set_save_text("".into());
            ui.set_save_default(format!("{stem}.{ext}").into());
            ui.set_save_info(info.into());
            ui.set_save_thumb(slint::Image::from_rgb8(thumb));
            ui.set_save_left(AUTO_SAVE_SECS);
            ui.set_save_counting(true);
            ui.set_save_open(true);
        }
        None => {
            ui.set_save_counting(false);
            ui.set_save_open(false);
        }
    }
}

/// 窓の「保存しない」: 先頭の1枚を、保存せずに捨てる(音声も保存しない)
pub fn discard(ui: &MainWindow) {
    let p = QUEUE.with(|q| q.borrow_mut().pop_front());
    if let Some(p) = p {
        ui.set_status(format!("保存しませんでした: {}{}", p.mode_name, if p.partial { "(途中まで)" } else { "" }).into());
    }
    show_next(ui);
}

/// 窓の「保存」(Enter)・「自動の名前で保存」・10秒の時間切れ。typed が空なら自動の名前
pub fn commit(ui: &MainWindow, typed: &str) {
    let Some(p) = QUEUE.with(|q| q.borrow_mut().pop_front()) else {
        show_next(ui);
        return;
    };
    let stem = typed_stem(typed).map_or_else(|| default_stem(p.mode_name, p.partial), |s| with_mode(&s, p.mode_name));
    let weak = ui.as_weak();
    std::thread::spawn(move || save_image(p, stem, weak));
    show_next(ui);
}

/// 受信した音声を 16bit モノラルの wav に書く
pub fn write_wav(path: &std::path::Path, samples: &[f32], fs: u32) -> Result<(), String> {
    let spec = hound::WavSpec { channels: 1, sample_rate: fs, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| e.to_string())?;
    for &s in samples {
        w.write_sample((s.clamp(-1.0, 1.0) * 32767.0).round() as i16).map_err(|e| e.to_string())?;
    }
    w.finalize().map_err(|e| e.to_string())
}

/// 画像をファイルに書き、履歴の先頭に加える(別スレッド)
fn save_image(p: Pending, stem: String, ui: slint::Weak<MainWindow>) {
    let Pending { rgb, w, h, mode_name, partial, manual, when, settings, thumb, wav } = p;
    let dir = PathBuf::from(&settings.save_dir);
    let ext = settings.ext();
    let saved = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| {
        let path = history::unique_path(&dir, &stem, ext);
        let file = std::fs::File::create(&path).map_err(|e| e.to_string())?;
        let out = std::io::BufWriter::new(file);
        let color = image::ExtendedColorType::Rgb8;
        if ext == "png" {
            image::codecs::png::PngEncoder::new(out)
                .write_image(&rgb, w as u32, h as u32, color)
                .map_err(|e| e.to_string())?;
        } else {
            image::codecs::jpeg::JpegEncoder::new_with_quality(out, 92)
                .encode(&rgb, w as u32, h as u32, color)
                .map_err(|e| e.to_string())?;
        }
        Ok(path)
    });

    // 画像と同じ名前で、受信した音声もwavで保存する
    let wav_note = match (&saved, wav) {
        (Ok(path), Some((samples, fs))) if settings.save_audio => {
            let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
            let wpath = history::unique_path(&dir, &stem, "wav");
            match write_wav(&wpath, &samples, fs) {
                Ok(()) => format!(" + {}", wpath.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
                Err(e) => format!("(wavを保存できません: {e})"),
            }
        }
        _ => String::new(),
    };

    let msg = match &saved {
        Ok(path) => format!(
            "{}: {} → {}{}",
            if manual { "保存しました" } else if partial { "受信中断(途中まで)" } else { "受信完了" },
            mode_name,
            path.display(),
            wav_note
        ),
        Err(e) => format!("画像を保存できません: {e}"),
    };
    let entry = saved.ok().map(|path| {
        let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let (name, _) = history::parse_stem(&stem);
        HistEntry { path, when: history::format_time(when), mode: mode_name.to_string(), callsign: name }
    });
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if let Some(e) = entry {
            history::insert(&ui, e, thumb);
        }
        ui.set_status(msg.into());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_is_written_and_readable() {
        let p = std::env::temp_dir().join("sstv_test_rec.wav");
        let x: Vec<f32> = (0..4800).map(|n| (n as f32 * 0.1).sin() * 0.5).collect();
        write_wav(&p, &x, 48000).unwrap();
        let r = hound::WavReader::open(&p).unwrap();
        assert_eq!((r.spec().channels, r.spec().sample_rate, r.len()), (1, 48000, 4800));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn default_name_keeps_the_old_scheme() {
        assert_eq!(default_stem("Martin 1", false), "Callsign_M1");
        assert_eq!(default_stem("Scottie DX", true), "Callsign_SDX_partial");
        assert_eq!(default_stem("", false), "Callsign");
        assert_eq!(with_mode("JA1ABC", "Martin 2"), "JA1ABC_M2");
        assert_eq!(with_mode("JA1ABC_M2", "Martin 2"), "JA1ABC_M2");
    }

    #[test]
    fn typed_names_are_cleaned_or_empty() {
        assert_eq!(typed_stem("JA1ABC"), Some("JA1ABC".into()));
        assert_eq!(typed_stem("  JA1ABC.JPG "), Some("JA1ABC".into()));
        assert_eq!(typed_stem("JA1/ABC:x.png"), Some("JA1-ABC-x".into()));
        assert_eq!(typed_stem("   "), None);
        assert_eq!(typed_stem(".jpg"), None);
    }
}
