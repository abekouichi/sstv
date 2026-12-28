//! 画像の表示用バッファ(拡大 + 送信中ラインの白線)

use slint::{Rgb8Pixel, SharedPixelBuffer};
use sstv_core::Mode;

/// 受信/送信1画素あたりの表示画素数。PD(640幅)は等倍、それ以外は2倍
pub fn scale_for(mode: Mode) -> usize {
    match mode {
        Mode::Pd120 | Mode::Pd180 => 1,
        _ => 2,
    }
}

/// rgb(w×h) を k 倍(最近傍)にしたバッファにする。
/// line = Some((a, b)) のとき、元画像の行 a..=b を白い横線にする
pub fn display_buffer(
    rgb: &[u8],
    w: usize,
    h: usize,
    k: usize,
    line: Option<(usize, usize)>,
) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new((w * k) as u32, (h * k) as u32);
    let out = buf.make_mut_bytes();
    let row_bytes = w * k * 3;
    let mut row = vec![0u8; row_bytes];
    for y in 0..h {
        let white = line.is_some_and(|(a, b)| y >= a && y <= b);
        if white {
            row.fill(255);
        } else {
            for x in 0..w {
                let p = &rgb[(y * w + x) * 3..(y * w + x) * 3 + 3];
                for dx in 0..k {
                    row[(x * k + dx) * 3..(x * k + dx) * 3 + 3].copy_from_slice(p);
                }
            }
        }
        for dy in 0..k {
            let o = (y * k + dy) * row_bytes;
            out[o..o + row_bytes].copy_from_slice(&row);
        }
    }
    buf
}

/// 画像(w×h)を tw×th に収まる大きさへ縮小(縦横比を保つ)し、中央に置いたバッファにする。
/// 縮小は平均(ボックスフィルタ)。余白は bg で埋める
pub fn thumb_buffer(rgb: &[u8], w: usize, h: usize, tw: usize, th: usize, bg: u8) -> SharedPixelBuffer<Rgb8Pixel> {
    let mut buf = SharedPixelBuffer::<Rgb8Pixel>::new(tw as u32, th as u32);
    let out = buf.make_mut_bytes();
    out.fill(bg);
    if w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return buf;
    }
    let scale = (tw as f32 / w as f32).min(th as f32 / h as f32);
    let nw = ((w as f32 * scale).round() as usize).clamp(1, tw);
    let nh = ((h as f32 * scale).round() as usize).clamp(1, th);
    let (ox, oy) = ((tw - nw) / 2, (th - nh) / 2);
    for y in 0..nh {
        let (y0, y1) = (y * h / nh, ((y + 1) * h / nh).max(y * h / nh + 1).min(h));
        for x in 0..nw {
            let (x0, x1) = (x * w / nw, ((x + 1) * w / nw).max(x * w / nw + 1).min(w));
            let mut sum = [0u32; 3];
            for sy in y0..y1 {
                for sx in x0..x1 {
                    for c in 0..3 {
                        sum[c] += rgb[(sy * w + sx) * 3 + c] as u32;
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)) as u32;
            let o = ((oy + y) * tw + ox + x) * 3;
            for c in 0..3 {
                out[o + c] = (sum[c] / n) as u8;
            }
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_rule() {
        assert_eq!(scale_for(Mode::Pd120), 1);
        assert_eq!(scale_for(Mode::Pd180), 1);
        assert_eq!(scale_for(Mode::MartinM1), 2);
        assert_eq!(scale_for(Mode::Robot36), 2);
    }

    #[test]
    fn doubles_pixels_and_draws_white_line() {
        // 2x2 画像: 赤 緑 / 青 黒
        let rgb = [255, 0, 0, 0, 255, 0, 0, 0, 255, 0, 0, 0];
        let b = display_buffer(&rgb, 2, 2, 2, Some((1, 1)));
        let px = b.as_slice();
        assert_eq!(b.width(), 4);
        assert_eq!(b.height(), 4);
        assert_eq!(px[0], Rgb8Pixel { r: 255, g: 0, b: 0 }); // (0,0)
        assert_eq!(px[1], Rgb8Pixel { r: 255, g: 0, b: 0 }); // 横に2倍
        assert_eq!(px[4], Rgb8Pixel { r: 255, g: 0, b: 0 }); // 縦に2倍
        assert_eq!(px[2], Rgb8Pixel { r: 0, g: 255, b: 0 });
        // 元の行1 → 表示行2,3 が白
        assert_eq!(px[8], Rgb8Pixel { r: 255, g: 255, b: 255 });
        assert_eq!(px[15], Rgb8Pixel { r: 255, g: 255, b: 255 });
    }

    #[test]
    fn thumb_fits_and_centers() {
        // 320x256(5:4)を200x160へ → 余白なし。320x240(4:3)は 200x150 で上下に5pxずつ余白
        let img = vec![200u8; 320 * 240 * 3];
        let b = thumb_buffer(&img, 320, 240, 200, 160, 10);
        let px = b.as_slice();
        assert_eq!(px[0], Rgb8Pixel { r: 10, g: 10, b: 10 }); // 上の余白
        assert_eq!(px[5 * 200 + 100], Rgb8Pixel { r: 200, g: 200, b: 200 }); // 画像の最初の行
        assert_eq!(px[154 * 200 + 100], Rgb8Pixel { r: 200, g: 200, b: 200 });
        assert_eq!(px[156 * 200 + 100], Rgb8Pixel { r: 10, g: 10, b: 10 }); // 下の余白
    }
}
