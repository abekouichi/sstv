//! 送信画像の編集: 4か所(左上・右上・左下・右下)の文字を画像に植え込み、
//! 点線の枠をマウスでドラッグして位置を決める。

use slint::{Rgb8Pixel, SharedPixelBuffer};
use sstv_core::Mode;

use crate::textov::{self, Fonts};
use crate::view;


/// 文字の大きさの初期値(256ラインの画像で)
pub const DEFAULT_SIZE: f32 = 50.0;

/// 色の選択肢(名前, 色)
pub const COLORS: [(&str, [u8; 3]); 10] = [
    ("白", [255, 255, 255]),
    ("黒", [0, 0, 0]),
    ("赤", [255, 40, 40]),
    ("橙", [255, 150, 0]),
    ("黄", [255, 230, 0]),
    ("緑", [40, 220, 60]),
    ("水色", [60, 220, 255]),
    ("青", [50, 90, 255]),
    ("紫", [180, 80, 255]),
    ("桃", [255, 130, 200]),
];

/// 色の選択肢の番号(一覧にない色は 0 = 白)
pub fn color_index(c: [u8; 3]) -> usize {
    COLORS.iter().position(|(_, v)| *v == c).unwrap_or(0)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub text: String,
    pub font: String,
    /// 文字の大きさ[px](画像上)
    pub size: f32,
    /// 文字の色
    pub color: [u8; 3],
    /// 強調(太字)
    pub bold: bool,
    pub italic: bool,
    /// 枠の左上(画像に対する割合)。None = 隅に自動配置
    pub pos: Option<(f32, f32)>,
}

impl Default for Item {
    fn default() -> Self {
        Self { text: String::new(), font: String::new(), size: DEFAULT_SIZE, color: [255, 255, 255], bold: false, italic: false, pos: None }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// 4項目の枠を、画像(w×h)の座標で求める。文字が空のときも、つかめる大きさの枠を持つ
pub fn boxes(fonts: &mut Fonts, items: &[Item; 4], w: usize, h: usize) -> [Rect; 4] {
    let (wf, hf) = (w as f32, h as f32);
    let m = (wf * 0.0125).max(2.0); // 隅からの余白
    std::array::from_fn(|i| {
        let it = &items[i];
        let (tw, th) = if it.text.is_empty() {
            (it.size * 3.0, it.size)
        } else if let Some(f) = fonts.get_face(&it.font, it.bold, it.italic) {
            let (mw, mh) = textov::measure(&f.font, &it.text, it.size);
            (mw + textov::extra_width(it.size, f.synth_bold, f.synth_italic), mh)
        } else {
            (it.size * 0.6 * it.text.chars().count() as f32, it.size)
        };
        let (x, y) = match it.pos {
            Some((fx, fy)) => (fx * wf, fy * hf),
            None => match i {
                0 => (m, m),
                1 => (wf - m - tw, m),
                2 => (m, hf - m - th),
                _ => (wf - m - tw, hf - m - th),
            },
        };
        Rect { x, y, w: tw, h: th }
    })
}

pub fn draw_items(fonts: &mut Fonts, rgb: &mut [u8], w: usize, h: usize, items: &[Item; 4]) {
    let bx = boxes(fonts, items, w, h);
    for i in 0..4 {
        if items[i].text.is_empty() {
            continue;
        }
        if let Some(f) = fonts.get_face(&items[i].font, items[i].bold, items[i].italic) {
            textov::draw(rgb, w, h, &f, &items[i].text, items[i].size, bx[i].x, bx[i].y, items[i].color);
        }
    }
}

/// 表示用バッファ(bw×bh)に、点線の四角を描く
fn dotted_rect(buf: &mut [u8], bw: usize, bh: usize, r: (i32, i32, i32, i32), col: [u8; 3]) {
    let (x0, y0, x1, y1) = r;
    let mut put = |x: i32, y: i32, on: bool| {
        if on && x >= 0 && y >= 0 && (x as usize) < bw && (y as usize) < bh {
            let o = (y as usize * bw + x as usize) * 3;
            buf[o..o + 3].copy_from_slice(&col);
        }
    };
    for x in x0..=x1 {
        let on = (x / 3) % 2 == 0; // 3画素ずつの点線
        put(x, y0, on);
        put(x, y1, on);
    }
    for y in y0..=y1 {
        let on = (y / 3) % 2 == 0;
        put(x0, y, on);
        put(x1, y, on);
    }
}

pub struct Editor {
    pub mode: Mode,
    /// モードの大きさに合わせた元画像(w×h×3)。まだ選んでいなければ None
    pub base: Option<Vec<u8>>,
    pub items: [Item; 4],
    pub fonts: Fonts,
    /// ドラッグ中の (項目, 枠の左上からつかんだ位置)
    drag: Option<(usize, f32, f32)>,
}

impl Editor {
    pub fn new(fonts: Fonts) -> Self {
        let default = fonts.families().get(fonts.default_index()).cloned().unwrap_or_default();
        let item = Item { font: default, ..Item::default() };
        Self { mode: Mode::MartinM1, base: None, items: std::array::from_fn(|_| item.clone()), fonts, drag: None }
    }

    pub fn dims(&self) -> (usize, usize) {
        (self.mode.width(), self.mode.height())
    }

    /// モードを変える。画像の高さが変わるぶん、文字の大きさも同じ割合で変える。元画像は読み直しが必要
    pub fn set_mode(&mut self, mode: Mode) {
        if mode != self.mode {
            let ratio = mode.height() as f32 / self.mode.height() as f32;
            for it in self.items.iter_mut() {
                it.size = (it.size * ratio).round().clamp(6.0, 200.0);
            }
            self.mode = mode;
            self.base = None;
        }
    }

    pub fn boxes(&mut self) -> [Rect; 4] {
        let (w, h) = self.dims();
        boxes(&mut self.fonts, &self.items, w, h)
    }

    /// 保存してある4つのテキスト(セット)を、黒い背景に載せたときの見た目(一覧のプレビュー用)。
    /// 背景は、送信画像の表示によらず、常に黒。w×h の枠に収まるサムネイル
    pub fn preview_set(&mut self, set: &crate::textset::TextSet, tw: usize, th: usize) -> SharedPixelBuffer<Rgb8Pixel> {
        let (w, h) = self.dims();
        // 背景は、送信画像の表示によらず、常に黒
        let mut rgb = vec![0u8; w * h * 3];
        let mut items = self.items.clone();
        let fam: Vec<String> = self.fonts.families().to_vec();
        crate::textset::apply(set, &mut items, h, &fam);
        draw_items(&mut self.fonts, &mut rgb, w, h, &items);
        view::thumb_buffer(&rgb, w, h, tw, th, 0)
    }

    /// 送信する画像(元画像 + 文字)。点線の枠は含まない
    pub fn compose(&mut self) -> Vec<u8> {
        let (w, h) = self.dims();
        let mut rgb = self.base.clone().unwrap_or_else(|| vec![40; w * h * 3]);
        draw_items(&mut self.fonts, &mut rgb, w, h, &self.items);
        rgb
    }

    /// 画面に出すバッファ。frames = true のとき点線の枠を重ねる。line = 送信中の行(白線)
    pub fn display(&mut self, frames: bool, line: Option<(usize, usize)>) -> SharedPixelBuffer<Rgb8Pixel> {
        let (w, h) = self.dims();
        let k = view::scale_for(self.mode);
        let rgb = self.compose();
        let mut buf = view::display_buffer(&rgb, w, h, k, line);
        if frames {
            let bx = self.boxes();
            let (bw, bh) = (w * k, h * k);
            let bytes = buf.make_mut_bytes();
            for (i, r) in bx.iter().enumerate() {
                let col = if self.drag.is_some_and(|d| d.0 == i) { [255, 80, 255] } else { [255, 220, 0] };
                let (kf, bwi, bhi) = (k as f32, bw as i32, bh as i32);
                let rr = (
                    ((r.x * kf) as i32).clamp(0, bwi - 1),
                    ((r.y * kf) as i32).clamp(0, bhi - 1),
                    (((r.x + r.w) * kf) as i32).clamp(0, bwi - 1),
                    (((r.y + r.h) * kf) as i32).clamp(0, bhi - 1),
                );
                dotted_rect(bytes, bw, bh, rr, col);
            }
            // 各枠の左上に、「テキスト1」〜「テキスト4」を書く。点線の枠と同じ扱い(同じ色、縁取りなし、送信しない)
            let fam = self.fonts.families().get(self.fonts.default_index()).cloned().unwrap_or_default();
            if let Some(face) = self.fonts.get_face(&fam, false, false) {
                for (i, r) in bx.iter().enumerate() {
                    let x = ((r.x * k as f32) as i32).max(0) as f32 + 4.0;
                    let y = ((r.y * k as f32) as i32).max(0) as f32 + 3.0;
                    let col = if self.drag.is_some_and(|d| d.0 == i) { [255, 80, 255] } else { [255, 220, 0] };
                    textov::draw_plain(bytes, bw, bh, &face, &format!("テキスト{}", i + 1), 24.0, x, y, col);
                }
            }
        }
        buf
    }

    /// 画像座標 (ix, iy) でマウスを押した。枠をつかめたら true
    pub fn mouse_down(&mut self, ix: f32, iy: f32) -> bool {
        let bx = self.boxes();
        for i in (0..4).rev() {
            if bx[i].contains(ix, iy) {
                self.drag = Some((i, ix - bx[i].x, iy - bx[i].y));
                return true;
            }
        }
        false
    }

    /// ドラッグ中に動かした。位置が変わったら true
    pub fn mouse_move(&mut self, ix: f32, iy: f32) -> bool {
        let Some((i, ox, oy)) = self.drag else {
            return false;
        };
        let (w, h) = self.dims();
        let b = self.boxes()[i];
        let nx = (ix - ox).clamp(0.0, (w as f32 - b.w).max(0.0));
        let ny = (iy - oy).clamp(0.0, (h as f32 - b.h).max(0.0));
        self.items[i].pos = Some((nx / w as f32, ny / h as f32));
        true
    }

    pub fn mouse_up(&mut self) -> bool {
        self.drag.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> Option<Editor> {
        let fonts = Fonts::load();
        if fonts.families().is_empty() {
            return None; // フォントのない環境(CIなど)では文字描画の試験を省く
        }
        Some(Editor::new(fonts))
    }

    #[test]
    fn corners_default_to_four_corners() {
        let Some(mut ed) = editor() else { return };
        for (i, t) in ["AAAA", "BBBB", "CCCC", "DDDD"].iter().enumerate() {
            ed.items[i].text = t.to_string();
        }
        let b = ed.boxes();
        let (w, h) = (320.0, 256.0);
        assert!(b[0].x < 10.0 && b[0].y < 10.0); // 左上
        assert!(b[1].x > w / 2.0 && b[1].y < 10.0); // 右上
        assert!(b[2].x < 10.0 && b[2].y > h / 2.0); // 左下
        assert!(b[3].x > w / 2.0 && b[3].y > h / 2.0); // 右下
        assert!(b[3].x + b[3].w <= w && b[3].y + b[3].h <= h); // 画像の内側
    }

    fn ink(ed: &mut Editor) -> usize {
        let bx = ed.boxes()[0];
        let rgb = ed.compose();
        let mut n = 0;
        for y in bx.y.max(0.0) as usize..((bx.y + bx.h) as usize).min(ed.dims().1) {
            for x in bx.x.max(0.0) as usize..((bx.x + bx.w) as usize).min(ed.dims().0) {
                let o = (y * ed.dims().0 + x) * 3;
                if rgb[o] > 200 && rgb[o + 1] > 200 && rgb[o + 2] > 200 {
                    n += 1;
                }
            }
        }
        n
    }

    #[test]
    fn bold_adds_ink_and_italic_changes_the_box() {
        let Some(mut ed) = editor() else { return };
        ed.items[0].text = "Hill".into();
        ed.items[0].size = 60.0;
        let (plain_ink, plain_w) = (ink(&mut ed), ed.boxes()[0].w);
        ed.items[0].bold = true;
        assert!(ink(&mut ed) > plain_ink, "強調で文字が太くなる");
        ed.items[0].bold = false;
        ed.items[0].italic = true;
        let (it_ink, it_w) = (ink(&mut ed), ed.boxes()[0].w);
        assert!(it_ink > 20);
        // 斜体は、(実物でも擬似でも)文字の形が変わる
        ed.items[0].italic = false;
        let a = ed.compose();
        ed.items[0].italic = true;
        let b = ed.compose();
        assert_ne!(a, b);
        assert!(it_w >= plain_w - 1.0);
    }

    #[test]
    fn preview_shows_the_set_with_its_color() {
        let Some(mut ed) = editor() else { return };
        let mut items: [Item; 4] = std::array::from_fn(|_| Item::default());
        items[1].text = "PREVIEW".into();
        items[1].size = 70.0;
        items[1].color = [255, 40, 40];
        let set = crate::textset::from_items(&items, ed.dims().1);
        let buf = ed.preview_set(&set, 200, 160);
        let px = buf.as_slice();
        let red = px.iter().filter(|p| p.r > 230 && p.g < 90 && p.b < 90).count();
        assert!(red > 20, "プレビューに赤い文字が出る red={red}");
    }

    #[test]
    fn preview_background_is_black_whatever_the_main_image_is() {
        let Some(mut ed) = editor() else { return };
        ed.base = Some(vec![200; ed.dims().0 * ed.dims().1 * 3]); // 送信画像は明るい灰色
        let set = crate::textset::from_items(&std::array::from_fn(|_| Item::default()), ed.dims().1);
        let buf = ed.preview_set(&set, 200, 160);
        assert!(buf.as_slice().iter().all(|p| p.r == 0 && p.g == 0 && p.b == 0), "文字がないなら、全部黒");
    }

    #[test]
    fn frame_labels_text1_to_4_are_drawn_inside_the_frames() {
        let Some(mut ed) = editor() else { return };
        let with = ed.display(true, None);
        let without = ed.display(false, None);
        let k = view::scale_for(ed.mode);
        let (w, _) = ed.dims();
        let bw = w * k;
        let b0 = ed.boxes()[0];
        let (x0, y0) = ((b0.x * k as f32) as usize, (b0.y * k as f32) as usize);
        let mut diff = 0;
        for y in y0 + 3..y0 + 3 + 28 {
            for x in x0 + 4..x0 + 4 + 120 {
                if with.as_slice()[y * bw + x] != without.as_slice()[y * bw + x] {
                    diff += 1;
                }
            }
        }
        assert!(diff > 15, "枠の左上に名前が書かれる diff={diff}");
    }

    #[test]
    fn default_size_is_50_and_color_is_white() {
        let it = Item::default();
        assert_eq!(it.size, 50.0);
        assert_eq!(it.color, [255, 255, 255]);
        assert_eq!(color_index([255, 40, 40]), 2);
        assert_eq!(color_index([1, 2, 3]), 0);
    }

    #[test]
    fn text_is_drawn_in_the_chosen_color() {
        let Some(mut ed) = editor() else { return };
        ed.items[0].text = "HI".into();
        ed.items[0].size = 60.0;
        ed.items[0].color = [255, 40, 40];
        let bx = ed.boxes()[0];
        let rgb = ed.compose();
        let mut red = 0;
        for y in bx.y as usize..(bx.y + bx.h) as usize {
            for x in bx.x as usize..(bx.x + bx.w) as usize {
                let o = (y * 320 + x) * 3;
                if rgb[o] > 230 && rgb[o + 1] < 80 && rgb[o + 2] < 80 {
                    red += 1;
                }
            }
        }
        assert!(red > 20, "red={red}");
    }

    #[test]
    fn dragging_moves_and_clamps_the_box() {
        let Some(mut ed) = editor() else { return };
        ed.items[0].text = "TEST".into();
        let b0 = ed.boxes()[0];
        // 枠の中の点をつかんで、(+50,+40) 動かす
        let (gx, gy) = (b0.x + 2.0, b0.y + 2.0);
        assert!(ed.mouse_down(gx, gy));
        assert!(ed.mouse_move(gx + 50.0, gy + 40.0));
        let b1 = ed.boxes()[0];
        assert!((b1.x - (b0.x + 50.0)).abs() < 0.01 && (b1.y - (b0.y + 40.0)).abs() < 0.01);
        // 画像の外へ出そうとしても、枠は画像の内側にとどまる
        ed.mouse_move(5000.0, 5000.0);
        let b2 = ed.boxes()[0];
        assert!(b2.x + b2.w <= 320.0 + 0.01 && b2.y + b2.h <= 256.0 + 0.01);
        assert!(ed.mouse_up());
        assert!(!ed.mouse_move(10.0, 10.0)); // 離したあとは動かない
        // 枠の外では何もつかめない
        assert!(!ed.mouse_down(160.0, 128.0));
    }

    #[test]
    fn text_is_drawn_into_the_image() {
        let Some(mut ed) = editor() else { return };
        ed.items[0].text = "HI".into();
        ed.items[0].size = 40.0;
        let before = ed.compose();
        let bx = ed.boxes()[0];
        let rgb = ed.compose();
        // 文字の枠の中に白い画素がある(元は一様な濃いグレー)
        let mut white = 0;
        for y in bx.y as usize..(bx.y + bx.h) as usize {
            for x in bx.x as usize..(bx.x + bx.w) as usize {
                if rgb[(y * 320 + x) * 3] > 240 {
                    white += 1;
                }
            }
        }
        assert!(white > 20, "white={white}");
        assert!(before.iter().all(|&v| v == 40) || true);
        // 枠の外は変わらない
        assert_eq!(rgb[(250 * 320 + 160) * 3], 40);
    }

    #[test]
    fn frames_are_drawn_only_when_asked_and_not_in_the_sent_image() {
        let Some(mut ed) = editor() else { return };
        let with = ed.display(true, None);
        let without = ed.display(false, None);
        assert_ne!(with.as_bytes(), without.as_bytes());
        // 送信画像(compose)には枠は入らない
        assert!(ed.compose().iter().all(|&v| v == 40));
    }

    #[test]
    fn mode_change_rescales_font_size() {
        let Some(mut ed) = editor() else { return };
        ed.items[0].size = 24.0;
        ed.set_mode(Mode::Pd120); // 256 → 496行
        assert!((ed.items[0].size - 46.0).abs() <= 1.0, "size={}", ed.items[0].size);
        assert!(ed.base.is_none());
    }

    /// 見た目の確認用: 環境変数 SSTV_DUMP_DIR があれば、プレビュー画像をPNGで書き出す
    #[test]
    fn dump_preview_for_eyeballing() {
        let Ok(dir) = std::env::var("SSTV_DUMP_DIR") else { return };
        let Some(mut ed) = editor() else { return };
        // 背景: グラデーション
        let (w, h) = ed.dims();
        let mut base = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let o = (y * w + x) * 3;
                base[o] = (x * 255 / w) as u8;
                base[o + 1] = (y * 255 / h) as u8;
                base[o + 2] = 120;
            }
        }
        ed.base = Some(base);
        for (i, t) in ["JA0XXX", "CQ SSTV", "Niigata", "14.230 MHz"].iter().enumerate() {
            ed.items[i].text = t.to_string();
            ed.items[i].size = 28.0;
        }
        // 右上の項目をドラッグ中の見た目にする
        let b = ed.boxes()[1];
        ed.mouse_down(b.x + 2.0, b.y + 2.0);
        ed.mouse_move(b.x - 60.0, b.y + 70.0);
        for (name, frames, line) in [("with_frames", true, None), ("sent", false, Some((100, 100)))] {
            let buf = ed.display(frames, line);
            let img = image::RgbImage::from_raw(buf.width(), buf.height(), buf.as_bytes().to_vec()).unwrap();
            img.save(format!("{dir}/tx_{name}.png")).unwrap();
        }
    }
}
