//! 受信のメイン画面に出している画像(原寸)。右クリックの「保存」「ノイズ低減」で使う。UIスレッドだけで使う

use std::cell::RefCell;

use crate::{view, MainWindow};

/// 「ノイズ低減」1回ぶんの強さ(色の差の許容。0..255 の目盛り)
const DENOISE_STRENGTH: f32 = 45.0;

#[derive(Clone)]
pub struct MainPic {
    pub rgb: Vec<u8>,
    pub w: usize,
    pub h: usize,
    /// "Martin 2" など。分からなければ空
    pub mode_name: &'static str,
}

thread_local! {
    static CURRENT: RefCell<Option<MainPic>> = const { RefCell::new(None) };
}

pub fn set(p: MainPic) {
    CURRENT.with(|c| *c.borrow_mut() = Some(p));
}

pub fn get() -> Option<MainPic> {
    CURRENT.with(|c| c.borrow().clone())
}

/// 画面の枠(650x520)に入る、整数の倍率
pub fn fit_scale(w: usize, h: usize) -> usize {
    (650 / w.max(1)).min(520 / h.max(1)).max(1)
}

/// いまの画像にノイズ低減をかけて、表示し直す。画像がなければ false。重ねてかけられる
pub fn denoise(ui: &MainWindow) -> bool {
    let Some(mut p) = get() else { return false };
    p.rgb = sstv_core::denoise::bilateral(&p.rgb, p.w, p.h, DENOISE_STRENGTH);
    let buf = view::display_buffer(&p.rgb, p.w, p.h, fit_scale(p.w, p.h), None);
    ui.set_picture(slint::Image::from_rgb8(buf));
    set(p);
    true
}
