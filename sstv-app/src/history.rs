//! 受信履歴: 保存した画像(コールサイン_モード.jpg)の一覧。ファイル名の決め方・読み込み・削除・名前の変更。

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Local};
use slint::{Model, Rgb8Pixel, SharedPixelBuffer, VecModel};
use sstv_core::Mode;

use crate::{HistItem, MainWindow};

pub const MAX_ITEMS: usize = 30;
pub const THUMB_W: usize = 200;
pub const THUMB_H: usize = 160;

#[derive(Clone, Debug, PartialEq)]
pub struct HistEntry {
    pub path: PathBuf,
    /// "YYYY/MM/DD HH:MM"
    pub when: String,
    /// 表示用のモード名(Martin 1 など)
    pub mode: String,
    pub callsign: String,
}

impl HistEntry {
    /// 画像の下の2行目に出すファイル名(1行目は when)
    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()
    }
}

/// ファイル名に使うモードの略称: M1、M2、S1、S2、SDX、R36、R72、PD120、PD180
pub fn mode_token(name: &str) -> String {
    match name.split_once(' ') {
        Some((family @ ("Martin" | "Scottie" | "Robot"), n)) => format!("{}{n}", &family[..1]),
        _ => name.replace(' ', ""),
    }
}

fn mode_display(token: &str) -> String {
    Mode::ALL
        .iter()
        // 以前の名前(Martin1 など)のファイルも読めるようにする
        .find(|m| mode_token(m.name()) == token || m.name().replace(' ', "") == token)
        .map(|m| m.name().to_string())
        .unwrap_or_else(|| token.to_string())
}

/// ファイル名(拡張子なし)から (コールサイン, モード表示名) を取り出す。
/// 形: コールサイン_モード、末尾の _partial や _2 は無視する
pub fn parse_stem(stem: &str) -> (String, String) {
    let mut parts = stem.splitn(2, '_');
    let call = parts.next().unwrap_or("").to_string();
    let rest = parts.next().unwrap_or("");
    let token = rest.split('_').next().unwrap_or("");
    (call, mode_display(token))
}

/// ファイル名に使えない文字を除く(/ は - にする)
pub fn sanitize(name: &str) -> String {
    let s: String = name
        .trim()
        .chars()
        .map(|c| match c {
            '/' | '\\' => '-',
            ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            c if c.is_control() => '-',
            c => c,
        })
        .collect();
    s.trim_matches('.').trim().to_string()
}

/// dir/stem.ext が既にあれば、stem_2.ext、stem_3.ext … にする
pub fn unique_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let first = dir.join(format!("{stem}.{ext}"));
    if !first.exists() {
        return first;
    }
    (2..)
        .map(|n| dir.join(format!("{stem}_{n}.{ext}")))
        .find(|p| !p.exists())
        .unwrap()
}

pub fn format_time(t: DateTime<Local>) -> String {
    t.format("%Y/%m/%d %H:%M").to_string()
}

fn mtime_string(p: &Path) -> String {
    let t = std::fs::metadata(p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
    format_time(DateTime::<Local>::from(t))
}

pub fn entry_for_file(path: &Path) -> HistEntry {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let (callsign, mode) = parse_stem(&stem);
    HistEntry { path: path.to_path_buf(), when: mtime_string(path), mode, callsign }
}

/// 保存フォルダの jpg / png を新しい順に(最大 limit 件)
pub fn scan_dir(dir: &Path, limit: usize) -> Vec<HistEntry> {
    let mut files: Vec<(SystemTime, PathBuf)> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| ["jpg", "jpeg", "png"].iter().any(|e| x.eq_ignore_ascii_case(e)))
                })
                .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), p))
                .collect()
        })
        .unwrap_or_default();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().take(limit).map(|(_, p)| entry_for_file(&p)).collect()
}

pub fn thumb_of_file(path: &Path) -> Option<SharedPixelBuffer<Rgb8Pixel>> {
    let img = image::open(path).ok()?.to_rgb8();
    let (w, h) = img.dimensions();
    Some(crate::view::thumb_buffer(img.as_raw(), w as usize, h as usize, THUMB_W, THUMB_H, 24))
}

/// 保存フォルダの内容を読み込んで、履歴を入れ替える(別スレッドで読み、UIスレッドで反映)
pub fn load_dir_async(dir: PathBuf, ui: slint::Weak<MainWindow>) {
    std::thread::spawn(move || {
        let items: Vec<(HistEntry, SharedPixelBuffer<Rgb8Pixel>)> = scan_dir(&dir, MAX_ITEMS)
            .into_iter()
            .filter_map(|e| thumb_of_file(&e.path).map(|t| (e, t)))
            .collect();
        let _ = ui.upgrade_in_event_loop(move |ui| replace_all(&ui, items));
    });
}

// ---------------------------------------------------------------- UIスレッド側(画面の一覧と同じ並び)

thread_local! {
    static STORE: RefCell<Vec<HistEntry>> = const { RefCell::new(Vec::new()) };
}

fn with_model<R>(ui: &MainWindow, f: impl FnOnce(&VecModel<HistItem>) -> R) -> Option<R> {
    let m = ui.get_thumbs();
    m.as_any().downcast_ref::<VecModel<HistItem>>().map(f)
}

fn item(entry: &HistEntry, thumb: SharedPixelBuffer<Rgb8Pixel>) -> HistItem {
    HistItem { image: slint::Image::from_rgb8(thumb), when: entry.when.as_str().into(), name: entry.file_name().into() }
}

pub fn replace_all(ui: &MainWindow, items: Vec<(HistEntry, SharedPixelBuffer<Rgb8Pixel>)>) {
    STORE.with(|s| *s.borrow_mut() = items.iter().map(|(e, _)| e.clone()).collect());
    with_model(ui, |m| {
        while m.row_count() > 0 {
            m.remove(0);
        }
        for (e, t) in items {
            m.push(item(&e, t));
        }
    });
}

/// 新しく受信した画像を先頭に加える
pub fn insert(ui: &MainWindow, entry: HistEntry, thumb: SharedPixelBuffer<Rgb8Pixel>) {
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        s.insert(0, entry.clone());
        s.truncate(MAX_ITEMS);
    });
    with_model(ui, |m| {
        m.insert(0, item(&entry, thumb));
        while m.row_count() > MAX_ITEMS {
            m.remove(m.row_count() - 1);
        }
    });
}

pub fn get(i: usize) -> Option<HistEntry> {
    STORE.with(|s| s.borrow().get(i).cloned())
}

/// 履歴から外す。with_file = true ならファイルも削除する
pub fn remove(ui: &MainWindow, i: usize, with_file: bool) -> Result<(), String> {
    let e = get(i).ok_or("履歴がありません")?;
    if with_file {
        std::fs::remove_file(&e.path).map_err(|err| format!("ファイルを削除できません: {err}"))?;
    }
    STORE.with(|s| {
        let mut s = s.borrow_mut();
        if i < s.len() {
            s.remove(i);
        }
    });
    with_model(ui, |m| {
        if i < m.row_count() {
            m.remove(i);
        }
    });
    Ok(())
}

/// ファイル名を変える(拡張子 .jpg は保つ)。変えたあとの名前から、コールサインとモードの表示も更新する
pub fn rename(ui: &MainWindow, i: usize, new_stem: &str) -> Result<(), String> {
    let mut e = get(i).ok_or("履歴がありません")?;
    let stem = sanitize(new_stem.trim_end_matches(".jpg").trim_end_matches(".JPG").trim_end_matches(".png").trim_end_matches(".PNG"));
    if stem.is_empty() {
        return Err("ファイル名が空です".into());
    }
    let ext = e.path.extension().map(|x| x.to_string_lossy().to_string()).unwrap_or_else(|| "jpg".into());
    let new_path = e.path.with_file_name(format!("{stem}.{ext}"));
    if new_path != e.path {
        if new_path.exists() {
            return Err(format!("同じ名前のファイルがあります: {}", new_path.display()));
        }
        std::fs::rename(&e.path, &new_path).map_err(|err| format!("名前を変更できません: {err}"))?;
    }
    let (call, mode) = parse_stem(&stem);
    e.path = new_path;
    e.callsign = call;
    e.mode = mode;
    STORE.with(|s| {
        if let Some(x) = s.borrow_mut().get_mut(i) {
            *x = e.clone();
        }
    });
    with_model(ui, |m| {
        if let Some(mut row) = m.row_data(i) {
            row.name = e.file_name().into();
            m.set_row_data(i, row);
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_names_in_files() {
        assert_eq!(mode_token("Martin 2"), "M2");
        assert_eq!(mode_token("Scottie DX"), "SDX");
        assert_eq!(mode_token("Robot 36"), "R36");
        assert_eq!(parse_stem("JA0XXX_M2"), ("JA0XXX".into(), "Martin 2".into()));
        assert_eq!(mode_token("PD 120"), "PD120");
        assert_eq!(parse_stem("JA0XXX_Martin1"), ("JA0XXX".into(), "Martin 1".into()));
        assert_eq!(parse_stem("JA0XXX_ScottieDX_2"), ("JA0XXX".into(), "Scottie DX".into()));
        assert_eq!(parse_stem("NOCALL_Robot36_partial"), ("NOCALL".into(), "Robot 36".into()));
        assert_eq!(parse_stem("friend"), ("friend".into(), "".into())); // 規則外の名前でも壊れない
    }

    #[test]
    fn sanitize_removes_bad_characters() {
        assert_eq!(sanitize("JA0XXX/P_Martin1"), "JA0XXX-P_Martin1");
        assert_eq!(sanitize("a:b*c?.jpg "), "a-b-c-.jpg");
        assert_eq!(sanitize("  .."), "");
    }

    #[test]
    fn unique_names_get_a_counter() {
        let dir = std::env::temp_dir().join(format!("sstv_hist_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let p1 = unique_path(&dir, "JA0XXX_Martin1", "jpg");
        assert_eq!(p1.file_name().unwrap(), "JA0XXX_Martin1.jpg");
        std::fs::write(&p1, b"x").unwrap();
        let p2 = unique_path(&dir, "JA0XXX_Martin1", "jpg");
        assert_eq!(p2.file_name().unwrap(), "JA0XXX_Martin1_2.jpg");
        std::fs::write(&p2, b"x").unwrap();
        assert_eq!(unique_path(&dir, "JA0XXX_Martin1", "jpg").file_name().unwrap(), "JA0XXX_Martin1_3.jpg");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn scan_dir_lists_jpgs_newest_first() {
        let dir = std::env::temp_dir().join(format!("sstv_hist2_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("A_Martin1.jpg"), b"x").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        std::fs::write(dir.join("B_PD120.png"), b"x").unwrap(); // png も対象
        std::fs::write(dir.join("memo.txt"), b"x").unwrap();
        let l = scan_dir(&dir, 10);
        assert_eq!(l.len(), 2);
        assert_eq!(l[0].callsign, "B");
        assert_eq!(l[0].mode, "PD 120");
        assert_eq!(l[1].callsign, "A");
        assert_eq!(l[0].when.len(), "2026/12/15 14:32".len());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn caption_lines() {
        let e = HistEntry { path: "x.jpg".into(), when: "2026/12/15 14:32".into(), mode: "Martin 1".into(), callsign: "JA0XXX".into() };
        assert_eq!((e.when.as_str(), e.file_name().as_str()), ("2026/12/15 14:32", "x.jpg"));
    }
}
