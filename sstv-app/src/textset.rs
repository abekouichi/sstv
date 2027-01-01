//! 4つのテキスト(文字・フォント・大きさ・色・位置)を、1組(セット)にして、テンプレートのフォルダに保存する。
//! 保存先は、画像のテンプレートと同じフォルダ。拡張子は .txtset(中身はJSON)。

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::txedit::{Editor, Item};
use crate::MainWindow;

pub const EXT: &str = "txtset";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SetItem {
    pub text: String,
    pub font: String,
    /// 256ラインの画像での大きさ。モードの高さに合わせて換算して使う
    pub size: f32,
    pub color: [u8; 3],
    #[serde(default)]
    pub bold: bool,
    #[serde(default)]
    pub italic: bool,
    /// 枠の左上(画像に対する割合)。None = 隅に自動配置
    pub pos: Option<(f32, f32)>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct TextSet {
    pub version: u32,
    pub items: Vec<SetItem>,
}

/// いまの4項目(height = 画像の高さ)から、セットを作る
pub fn from_items(items: &[Item; 4], height: usize) -> TextSet {
    let k = 256.0 / height.max(1) as f32;
    TextSet {
        version: 1,
        items: items
            .iter()
            .map(|it| SetItem { text: it.text.clone(), font: it.font.clone(), size: (it.size * k).round(), color: it.color, bold: it.bold, italic: it.italic, pos: it.pos })
            .collect(),
    }
}

/// セットを4項目に反映する。フォントは、この環境にあるときだけ使う(なければ、いまのまま)
pub fn apply(set: &TextSet, items: &mut [Item; 4], height: usize, families: &[String]) {
    let k = height as f32 / 256.0;
    for (i, it) in items.iter_mut().enumerate() {
        let Some(s) = set.items.get(i) else { continue };
        it.text = s.text.clone();
        if families.iter().any(|f| *f == s.font) {
            it.font = s.font.clone();
        }
        if s.size.is_finite() && s.size >= 1.0 {
            it.size = (s.size * k).round().clamp(6.0, 200.0);
        }
        it.color = s.color;
        it.bold = s.bold;
        it.italic = s.italic;
        it.pos = s.pos.map(|(x, y)| (x.clamp(0.0, 1.0), y.clamp(0.0, 1.0)));
    }
}

/// 短い説明(空でない文字を、1行ずつ)
#[allow(dead_code)]
pub fn summary(set: &TextSet) -> String {
    let v: Vec<&str> = set.items.iter().map(|s| s.text.trim()).filter(|t| !t.is_empty()).collect();
    if v.is_empty() {
        "(文字なし)".to_string()
    } else {
        v.join("\n")
    }
}

/// フォルダへ保存する。ファイル名は「テキスト_日付_時刻.txtset」(同じ名前があれば _2, _3 …)
pub fn save(dir: &Path, set: &TextSet, stamp: &str) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("フォルダを作れません: {e}"))?;
    let mut path = dir.join(format!("テキスト_{stamp}.{EXT}"));
    let mut n = 2;
    while path.exists() {
        path = dir.join(format!("テキスト_{stamp}_{n}.{EXT}"));
        n += 1;
    }
    let json = serde_json::to_string_pretty(set).map_err(|e| e.to_string())?;
    std::fs::write(&path, json).map_err(|e| format!("保存できません: {e}"))?;
    Ok(path)
}

pub fn load(path: &Path) -> Result<TextSet, String> {
    let s = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
    let set: TextSet = serde_json::from_str(&s).map_err(|e| format!("読めません: {e}"))?;
    if set.items.is_empty() {
        return Err("中身がありません".into());
    }
    Ok(set)
}

/// フォルダの .txtset を、新しい順(ファイル名の逆順)に
pub fn list(dir: &Path) -> Vec<(PathBuf, TextSet)> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case(EXT)))
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|p| std::cmp::Reverse(p.file_name().map(|n| n.to_string_lossy().to_lowercase())));
    v.into_iter().filter_map(|p| load(&p).ok().map(|s| (p, s))).collect()
}

thread_local! {
    static SETS: RefCell<Vec<(PathBuf, TextSet)>> = const { RefCell::new(Vec::new()) };
    static ORDER: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 覚えてある表示順(ファイル名)を設定する
pub fn set_order(v: Vec<String>) {
    ORDER.with(|o| *o.borrow_mut() = v);
}

/// いまの一覧のファイル名(並べ替えの保存用)
pub fn current_names() -> Vec<String> {
    SETS.with(|s| s.borrow().iter().map(|(p, _)| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).collect())
}

/// from 番目を to 番目へ動かす(一覧の中だけ。見た目は、あとで refresh で描き直す)
pub fn move_to(from: usize, to: usize) {
    SETS.with(|s| crate::order::move_item(&mut s.borrow_mut(), from, to));
}

/// i 番目のセットのパス(UIスレッドから)
pub fn path_of(i: usize) -> Option<PathBuf> {
    SETS.with(|s| s.borrow().get(i).map(|(p, _)| p.clone()))
}

/// フォルダを読み直して、一覧を入れ替える
pub fn reload(dir: &Path, ui: &MainWindow, ed: &mut Editor) {
    let mut sets = list(dir);
    let order = ORDER.with(|o| o.borrow().clone());
    sets.sort_by_key(|(p, _)| order.iter().position(|n| p.file_name().is_some_and(|f| f.to_string_lossy() == n.as_str())).unwrap_or(usize::MAX));
    SETS.with(|s| *s.borrow_mut() = sets);
    refresh(ui, ed);
}

/// 一覧のプレビューだけを描き直す(送信画像やモードが変わったとき)。
/// プレビューは、いまの送信画像に、各セットの文字(フォント・大きさ・色・強調・斜体・位置)を載せた、実際の見た目
pub fn refresh(ui: &MainWindow, ed: &mut Editor) {
    let items: Vec<crate::TextTpl> = SETS.with(|s| {
        s.borrow()
            .iter()
            .map(|(p, set)| {
                let stem = p.file_stem().map(|n| n.to_string_lossy().replace("テキスト_", "")).unwrap_or_default();
                crate::TextTpl { label: stem.into(), preview: slint::Image::from_rgb8(ed.preview_set(set, PREVIEW_W, PREVIEW_H)) }
            })
            .collect()
    });
    ui.set_text_templates(slint::ModelRc::new(slint::VecModel::from(items)));
}

pub const PREVIEW_W: usize = 200;
pub const PREVIEW_H: usize = 160;

#[cfg(test)]
mod tests {
    use super::*;

    fn items() -> [Item; 4] {
        let mut v: [Item; 4] = std::array::from_fn(|_| Item::default());
        v[0].text = "JA0XXX".into();
        v[0].size = 50.0;
        v[0].color = [255, 40, 40];
        v[0].pos = Some((0.1, 0.2));
        v[2].text = "Niigata".into();
        v[2].font = "Arial".into();
        v
    }

    #[test]
    fn set_round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("sstv_txtset_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let set = from_items(&items(), 256);
        let p = save(&dir, &set, "20261230_153000").unwrap();
        assert!(p.file_name().unwrap().to_string_lossy().ends_with(".txtset"));
        assert_eq!(load(&p).unwrap(), set);
        // 同じ名前があれば番号が付く
        let p2 = save(&dir, &set, "20261230_153000").unwrap();
        assert_ne!(p, p2);
        // 一覧は新しい順
        let p3 = save(&dir, &set, "20261231_000000").unwrap();
        let l = list(&dir);
        assert_eq!(l.len(), 3);
        assert_eq!(l[0].0, p3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn apply_rescales_size_and_keeps_missing_fonts_out() {
        let set = from_items(&items(), 256);
        let mut target: [Item; 4] = std::array::from_fn(|_| Item::default());
        apply(&set, &mut target, 496, &["Arial".to_string()]); // PD の高さ
        assert_eq!(target[0].text, "JA0XXX");
        assert!((target[0].size - 97.0).abs() <= 1.0, "{}", target[0].size); // 50 × 496/256
        assert_eq!(target[0].color, [255, 40, 40]);
        assert_eq!(target[0].pos, Some((0.1, 0.2)));
        assert_eq!(target[2].font, "Arial");
        assert_eq!(target[0].font, Item::default().font); // 環境にないフォントは使わない
    }

    #[test]
    fn old_files_without_bold_italic_still_load() {
        let json = r#"{"version":1,"items":[{"text":"A","font":"X","size":50.0,"color":[1,2,3],"pos":null}]}"#;
        let set: TextSet = serde_json::from_str(json).unwrap();
        assert!(!set.items[0].bold && !set.items[0].italic);
    }

    #[test]
    fn bold_and_italic_are_saved() {
        let mut it = items();
        it[1].bold = true;
        it[3].italic = true;
        let set = from_items(&it, 256);
        let mut target: [Item; 4] = std::array::from_fn(|_| Item::default());
        apply(&set, &mut target, 256, &[]);
        assert!(target[1].bold && !target[1].italic);
        assert!(target[3].italic && !target[3].bold);
    }

    #[test]
    fn summary_lists_only_nonempty_texts() {
        let set = from_items(&items(), 256);
        assert_eq!(summary(&set), "JA0XXX\nNiigata");
        assert_eq!(summary(&from_items(&std::array::from_fn(|_| Item::default()), 256)), "(文字なし)");
    }

    #[test]
    fn broken_files_are_skipped() {
        let dir = std::env::temp_dir().join(format!("sstv_txtset_bad_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("x.txtset"), b"not json").unwrap();
        assert!(list(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
