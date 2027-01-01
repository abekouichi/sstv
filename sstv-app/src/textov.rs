//! 文字の描画(画像に植え込む文字)。システムのフォントを fontdb で探し、ab_glyph で描く。

use std::collections::HashMap;
use std::sync::Arc;

use ab_glyph::{point, Font, FontVec, OutlinedGlyph, PxScale, ScaleFont};

/// 太字・斜体を選んだ書体。その書体に実物の太字・斜体がなければ、描くときに擬似的に太くする/傾ける
#[derive(Clone)]
pub struct Face {
    pub font: Arc<FontVec>,
    pub synth_bold: bool,
    pub synth_italic: bool,
}

pub struct Fonts {
    db: fontdb::Database,
    families: Vec<String>,
    cache: HashMap<(String, bool, bool), Option<Face>>,
}

/// 擬似的に傾けるときの傾き(横ずれ / 高さ)
const SLANT: f32 = 0.21;

/// 擬似の太字で、横に足す画素数
pub fn bold_extra(size: f32) -> i32 {
    (size / 28.0).round().max(1.0) as i32
}

/// 擬似の太字・斜体で増える、文字列の幅[px]
pub fn extra_width(size: f32, synth_bold: bool, synth_italic: bool) -> f32 {
    (if synth_bold { bold_extra(size) as f32 } else { 0.0 }) + (if synth_italic { size * SLANT } else { 0.0 })
}

impl Fonts {
    pub fn load() -> Self {
        let mut db = fontdb::Database::new();
        db.load_system_fonts();
        let mut families: Vec<String> = db
            .faces()
            .filter_map(|f| f.families.first().map(|(n, _)| n.clone()))
            .collect();
        families.sort();
        families.dedup();
        Self { db, families, cache: HashMap::new() }
    }

    pub fn families(&self) -> &[String] {
        &self.families
    }

    /// 既定のフォント(日本語が出せるものを優先して探す)
    pub fn default_index(&self) -> usize {
        for want in ["Meiryo", "Yu Gothic", "MS Gothic", "Arial", "Noto Sans CJK JP", "DejaVu Sans", "Liberation Sans"] {
            if let Some(i) = self.families.iter().position(|f| f == want) {
                return i;
            }
        }
        0
    }

    /// 太字・斜体を指定した書体。実物の太字・斜体の書体があれば、それを使う
    pub fn get_face(&mut self, family: &str, bold: bool, italic: bool) -> Option<Face> {
        let key = (family.to_string(), bold, italic);
        if let Some(c) = self.cache.get(&key) {
            return c.clone();
        }
        let q = fontdb::Query {
            families: &[fontdb::Family::Name(family)],
            weight: if bold { fontdb::Weight::BOLD } else { fontdb::Weight::NORMAL },
            style: if italic { fontdb::Style::Italic } else { fontdb::Style::Normal },
            ..Default::default()
        };
        let face = self.db.query(&q).and_then(|id| {
            let info = self.db.face(id)?;
            let real_bold = info.weight.0 >= 600;
            let real_italic = !matches!(info.style, fontdb::Style::Normal);
            let font = self
                .db
                .with_face_data(id, |data, index| FontVec::try_from_vec_and_index(data.to_vec(), index).ok())
                .flatten()?;
            Some(Face { font: Arc::new(font), synth_bold: bold && !real_bold, synth_italic: italic && !real_italic })
        });
        self.cache.insert(key, face.clone());
        face
    }
}

/// 1行の文字の大きさ (幅, 高さ)[px]
pub fn measure(font: &FontVec, text: &str, size: f32) -> (f32, f32) {
    let sc = font.as_scaled(PxScale::from(size));
    let (mut w, mut prev) = (0.0, None);
    for c in text.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            w += sc.kern(p, id);
        }
        w += sc.h_advance(id);
        prev = Some(id);
    }
    (w, sc.height())
}

#[allow(clippy::too_many_arguments)]
fn blend(img: &mut [u8], w: usize, h: usize, og: &OutlinedGlyph, dx: i32, dy: i32, col: [u8; 3], shear: f32, baseline: f32) {
    let b = og.px_bounds();
    og.draw(|gx, gy, cov| {
        let py = b.min.y as i32 + gy as i32;
        // 擬似の斜体: 基準線より上の画素ほど、右へずらす
        let sx = if shear > 0.0 { ((baseline - py as f32) * shear).round() as i32 } else { 0 };
        let x = b.min.x as i32 + gx as i32 + dx + sx;
        let y = py + dy;
        if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || cov <= 0.0 {
            return;
        }
        let o = (y as usize * w + x as usize) * 3;
        for c in 0..3 {
            let cur = img[o + c] as f32;
            img[o + c] = (cur + (col[c] as f32 - cur) * cov.min(1.0)).round() as u8;
        }
    });
}

/// (x, y) を左上として文字を描く。どんな背景でも読めるように、縁取りをつける
/// (文字が明るい色なら黒、暗い色なら白の縁取り)
#[allow(clippy::too_many_arguments)]
pub fn draw(img: &mut [u8], w: usize, h: usize, face: &Face, text: &str, size: f32, x: f32, y: f32, col: [u8; 3]) {
    let font: &FontVec = &face.font;
    let lum = 0.299 * col[0] as f32 + 0.587 * col[1] as f32 + 0.114 * col[2] as f32;
    let edge = if lum < 110.0 { [255, 255, 255] } else { [0, 0, 0] };
    let sc = font.as_scaled(PxScale::from(size));
    let ascent = sc.ascent();
    let mut glyphs = Vec::new();
    let (mut cx, mut prev) = (x, None);
    for c in text.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            cx += sc.kern(p, id);
        }
        let g = id.with_scale_and_position(PxScale::from(size), point(cx, y + ascent));
        cx += sc.h_advance(id);
        prev = Some(id);
        if let Some(og) = font.outline_glyph(g) {
            glyphs.push(og);
        }
    }
    let r = (size / 18.0).round().max(1.0) as i32;
    let shear = if face.synth_italic { SLANT } else { 0.0 };
    let baseline = y + ascent;
    // 擬似の太字: 文字を横に少しずつずらして重ねる
    let bolds: Vec<i32> = if face.synth_bold { (0..=bold_extra(size)).collect() } else { vec![0] };
    for dy in -r..=r {
        for dx in -r..=r {
            if (dx == 0 && dy == 0) || dx * dx + dy * dy > r * r + r {
                continue;
            }
            for og in &glyphs {
                for bo in &bolds {
                    blend(img, w, h, og, dx + bo, dy, edge, shear, baseline);
                }
            }
        }
    }
    for og in &glyphs {
        for bo in &bolds {
            blend(img, w, h, og, *bo, 0, col, shear, baseline);
        }
    }
}

/// (x, y) を左上として、縁取りなしで文字を描く(画面の案内用。送信する画像には使わない)
#[allow(clippy::too_many_arguments)]
pub fn draw_plain(img: &mut [u8], w: usize, h: usize, face: &Face, text: &str, size: f32, x: f32, y: f32, col: [u8; 3]) {
    let font: &FontVec = &face.font;
    let sc = font.as_scaled(PxScale::from(size));
    let baseline = y + sc.ascent();
    let (mut cx, mut prev) = (x, None);
    for c in text.chars() {
        let id = font.glyph_id(c);
        if let Some(p) = prev {
            cx += sc.kern(p, id);
        }
        let g = id.with_scale_and_position(PxScale::from(size), point(cx, baseline));
        cx += sc.h_advance(id);
        prev = Some(id);
        if let Some(og) = font.outline_glyph(g) {
            blend(img, w, h, &og, 0, 0, col, 0.0, baseline);
        }
    }
}
