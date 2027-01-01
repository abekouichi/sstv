//! 送信するテンプレート画像: 設定で指定したフォルダの画像を、200×160 のサムネイルで一覧にする。

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use slint::{Rgb8Pixel, SharedPixelBuffer};

use crate::MainWindow;

const THUMB_W: usize = 200;
const THUMB_H: usize = 160;

/// フォルダ内の画像ファイル(名前順)
pub fn list_images(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .map(|e| e.path())
                .filter(|p| {
                    p.extension().is_some_and(|x| {
                        ["png", "jpg", "jpeg", "bmp", "gif"].iter().any(|e| x.eq_ignore_ascii_case(e))
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    v.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    v
}

thread_local! {
    static PATHS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// いまの一覧のファイル名(並べ替えの保存用)
pub fn current_names() -> Vec<String> {
    PATHS.with(|p| crate::order::names(&p.borrow()))
}

/// i 番目のテンプレート画像のパス(UIスレッドから)
pub fn path_of(i: usize) -> Option<PathBuf> {
    PATHS.with(|p| p.borrow().get(i).cloned())
}

/// フォルダを読んで、一覧を入れ替える。大きな画像が多くても画面が止まらないよう、別スレッドで読む
pub fn load_async(dir: PathBuf, order: Vec<String>, ui: slint::Weak<MainWindow>) {
    std::thread::spawn(move || {
        let items: Vec<(PathBuf, SharedPixelBuffer<Rgb8Pixel>)> = crate::order::apply_order(list_images(&dir), &order)
            .into_iter()
            .filter_map(|p| {
                let img = image::open(&p).ok()?.to_rgb8();
                let (w, h) = img.dimensions();
                Some((p, crate::view::thumb_buffer(img.as_raw(), w as usize, h as usize, THUMB_W, THUMB_H, 24)))
            })
            .collect();
        let _ = ui.upgrade_in_event_loop(move |ui| {
            PATHS.with(|p| *p.borrow_mut() = items.iter().map(|(p, _)| p.clone()).collect());
            let imgs: Vec<slint::Image> = items.into_iter().map(|(_, b)| slint::Image::from_rgb8(b)).collect();
            ui.set_templates(slint::ModelRc::new(slint::VecModel::from(imgs)));
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_images_sorted_by_name() {
        let dir = std::env::temp_dir().join(format!("sstv_tpl_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for n in ["b.PNG", "a.jpg", "c.txt", "d.bmp", "A2.jpeg"] {
            std::fs::write(dir.join(n), b"x").unwrap();
        }
        let names: Vec<String> = list_images(&dir).iter().map(|p| p.file_name().unwrap().to_string_lossy().to_string()).collect();
        assert_eq!(names, vec!["a.jpg", "A2.jpeg", "b.PNG", "d.bmp"]);
        assert!(list_images(&dir.join("nothing")).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
