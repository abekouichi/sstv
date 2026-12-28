//! 文字の描画(画像に植え込む文字)。システムのフォントを fontdb で探し、ab_glyph で描く。

use std::collections::HashMap;
use std::sync::Arc;

use ab_glyph::{point, Font, FontVec, OutlinedGlyph, PxScale, ScaleFont};

pub struct Fonts {
    db: fontdb::Database,
    families: Vec<String>,
    cache: HashMap<String, Option<Arc<FontVec>>>,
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

    pub fn get(&mut self, family: &str) -> Option<Arc<FontVec>> {
        if let Some(c) = self.cache.get(family) {
            return c.clone();
        }
        let q = fontdb::Query { families: &[fontdb::Family::Name(family)], ..Default::default() };
        let font = self
            .db
            .query(&q)
            .and_then(|id| {
                self.db
                    .with_face_data(id, |data, index| FontVec::try_from_vec_and_index(data.to_vec(), index).ok())
                    .flatten()
            })
            .map(Arc::new);
        self.cache.insert(family.to_string(), font.clone());
        font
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

fn blend(img: &mut [u8], w: usize, h: usize, og: &OutlinedGlyph, dx: i32, dy: i32, col: [u8; 3]) {
    let b = og.px_bounds();
    og.draw(|gx, gy, cov| {
        let x = b.min.x as i32 + gx as i32 + dx;
        let y = b.min.y as i32 + gy as i32 + dy;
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

/// (x, y) を左上として文字を描く。どんな背景でも読めるように、白い文字に黒い縁取りをつける
pub fn draw(img: &mut [u8], w: usize, h: usize, font: &FontVec, text: &str, size: f32, x: f32, y: f32) {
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
    for dy in -r..=r {
        for dx in -r..=r {
            if (dx == 0 && dy == 0) || dx * dx + dy * dy > r * r + r {
                continue;
            }
            for og in &glyphs {
                blend(img, w, h, og, dx, dy, [0, 0, 0]);
            }
        }
    }
    for og in &glyphs {
        blend(img, w, h, og, 0, 0, [255, 255, 255]);
    }
}
