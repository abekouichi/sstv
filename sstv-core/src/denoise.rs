//! 受信画像のノイズ低減(弱い信号向け)。
//! 輪郭を残して平らな部分だけならす「バイラテラルフィルタ」。信号が弱いほど強くかける。
//! きれいな画像(sync_quality が高い)には何もしない。

/// 同期の品質(StreamDecoder::sync_quality)から、フィルタの強さ(色の差の許容。0 = かけない)を決める
pub fn strength_for_quality(quality: f32) -> f32 {
    let noise = (1.0 - quality).max(0.0);
    // きれい(noise < 0.005 ≒ SNR 25dB以上)ではかけない。雑音が増えるほど強く(上限あり)
    if noise < 0.005 {
        0.0
    } else {
        (25.0 + 700.0 * noise).min(90.0)
    }
}

/// RGB(w*h*3バイト)に、5x5 のバイラテラルフィルタをかけて返す。
/// sigma_r = 色の差の許容(0..255 の目盛り)。0 以下なら、そのまま返す
pub fn bilateral(rgb: &[u8], w: usize, h: usize, sigma_r: f32) -> Vec<u8> {
    if sigma_r <= 0.0 || rgb.len() != w * h * 3 || w < 3 || h < 3 {
        return rgb.to_vec();
    }
    const R: i32 = 2;
    const SIGMA_S: f32 = 1.4;
    let mut wsp = [[0f32; 5]; 5];
    for (dy, row) in wsp.iter_mut().enumerate() {
        for (dx, v) in row.iter_mut().enumerate() {
            let (x, y) = (dx as f32 - 2.0, dy as f32 - 2.0);
            *v = (-(x * x + y * y) / (2.0 * SIGMA_S * SIGMA_S)).exp();
        }
    }
    let inv = 1.0 / (2.0 * sigma_r * sigma_r);
    let mut out = vec![0u8; rgb.len()];
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let c = (y as usize * w + x as usize) * 3;
            let (cr, cg, cb) = (rgb[c] as f32, rgb[c + 1] as f32, rgb[c + 2] as f32);
            let (mut sr, mut sg, mut sb, mut sw) = (0f32, 0f32, 0f32, 0f32);
            for dy in -R..=R {
                let yy = y + dy;
                if yy < 0 || yy >= h as i32 {
                    continue;
                }
                for dx in -R..=R {
                    let xx = x + dx;
                    if xx < 0 || xx >= w as i32 {
                        continue;
                    }
                    let p = (yy as usize * w + xx as usize) * 3;
                    let (pr, pg, pb) = (rgb[p] as f32, rgb[p + 1] as f32, rgb[p + 2] as f32);
                    let d2 = (pr - cr).powi(2) + (pg - cg).powi(2) + (pb - cb).powi(2);
                    let wt = wsp[(dy + R) as usize][(dx + R) as usize] * (-d2 * inv).exp();
                    sr += wt * pr;
                    sg += wt * pg;
                    sb += wt * pb;
                    sw += wt;
                }
            }
            out[c] = (sr / sw).round().clamp(0.0, 255.0) as u8;
            out[c + 1] = (sg / sw).round().clamp(0.0, 255.0) as u8;
            out[c + 2] = (sb / sw).round().clamp(0.0, 255.0) as u8;
        }
    }
    out
}


/// 雑音の多さ(同期品質 sync_quality から)を 0..1 にする。きれいなら 0、ひどいほど 1
pub fn noise_level(quality: f32) -> f32 {
    (((1.0 - quality).max(0.0) - 0.005) / 0.04).clamp(0.0, 1.0)
}

/// 色ノイズ(RGBがばらばらに乗る色付きの点)を重点的に消す平滑化。
/// 明るさ(Y)は輪郭を残して軽くならし、色(Cb/Cr)は明るさが近い画素どうしで広い範囲(7x7)を平均する。
/// amt = 0..1。0 以下ならそのまま返す
pub fn smooth(rgb: &[u8], w: usize, h: usize, amt: f32) -> Vec<u8> {
    if amt <= 0.0 || rgb.len() != w * h * 3 || w < 3 || h < 3 {
        return rgb.to_vec();
    }
    let amt = amt.min(1.0);
    let n = w * h;
    let (mut y, mut cb, mut cr) = (vec![0f32; n], vec![0f32; n], vec![0f32; n]);
    for i in 0..n {
        let (r, g, b) = (rgb[i * 3] as f32, rgb[i * 3 + 1] as f32, rgb[i * 3 + 2] as f32);
        y[i] = 0.299 * r + 0.587 * g + 0.114 * b;
        cb[i] = -0.168736 * r - 0.331264 * g + 0.5 * b;
        cr[i] = 0.5 * r - 0.418688 * g - 0.081312 * b;
    }
    // 色: 明るさが近い画素だけで平均(7x7)
    let rad = 3i32;
    let sig_s = 1.5 + 1.5 * amt;
    let inv_y = 1.0 / (2.0 * (18.0 + 30.0 * amt).powi(2));
    let (mut cb2, mut cr2) = (cb.clone(), cr.clone());
    for yy in 0..h as i32 {
        for xx in 0..w as i32 {
            let c = yy as usize * w + xx as usize;
            let (mut sb, mut sr, mut sw) = (0f32, 0f32, 0f32);
            for dy in -rad..=rad {
                let y2 = yy + dy;
                if y2 < 0 || y2 >= h as i32 {
                    continue;
                }
                for dx in -rad..=rad {
                    let x2 = xx + dx;
                    if x2 < 0 || x2 >= w as i32 {
                        continue;
                    }
                    let p = y2 as usize * w + x2 as usize;
                    let ds = (dx * dx + dy * dy) as f32;
                    let wt = (-ds / (2.0 * sig_s * sig_s)).exp() * (-(y[p] - y[c]).powi(2) * inv_y).exp();
                    sb += wt * cb[p];
                    sr += wt * cr[p];
                    sw += wt;
                }
            }
            cb2[c] = sb / sw;
            cr2[c] = sr / sw;
        }
    }
    // 明るさ: 輪郭を残して軽く(5x5)
    let inv_r = 1.0 / (2.0 * (8.0 + 40.0 * amt).powi(2));
    let mut y2v = y.clone();
    for yy in 0..h as i32 {
        for xx in 0..w as i32 {
            let c = yy as usize * w + xx as usize;
            let (mut s, mut sw) = (0f32, 0f32);
            for dy in -2i32..=2 {
                let y2 = yy + dy;
                if y2 < 0 || y2 >= h as i32 {
                    continue;
                }
                for dx in -2i32..=2 {
                    let x2 = xx + dx;
                    if x2 < 0 || x2 >= w as i32 {
                        continue;
                    }
                    let p = y2 as usize * w + x2 as usize;
                    let wt = (-((dx * dx + dy * dy) as f32) / (2.0 * 1.4 * 1.4)).exp() * (-(y[p] - y[c]).powi(2) * inv_r).exp();
                    s += wt * y[p];
                    sw += wt;
                }
            }
            y2v[c] = s / sw;
        }
    }
    let mut out = vec![0u8; rgb.len()];
    for i in 0..n {
        let (yv, b, r) = (y2v[i], cb2[i], cr2[i]);
        out[i * 3] = (yv + 1.402 * r).round().clamp(0.0, 255.0) as u8;
        out[i * 3 + 1] = (yv - 0.344136 * b - 0.714136 * r).round().clamp(0.0, 255.0) as u8;
        out[i * 3 + 2] = (yv + 1.772 * b).round().clamp(0.0, 255.0) as u8;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_images_are_left_alone() {
        assert_eq!(strength_for_quality(0.997), 0.0);
        assert!(strength_for_quality(0.98) > 0.0);
        let img: Vec<u8> = (0..8 * 8 * 3).map(|i| (i * 7 % 256) as u8).collect();
        assert_eq!(bilateral(&img, 8, 8, 0.0), img);
    }

    #[test]
    fn flat_areas_are_smoothed_and_edges_kept() {
        let (w, h) = (16, 16);
        let mut img = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let base = if x < 8 { 40 } else { 200 };
                let noise = ((x * 31 + y * 17) % 9) as i32 - 4; // ±4 の決まった雑音
                for c in 0..3 {
                    img[(y * w + x) * 3 + c] = (base + noise) as u8;
                }
            }
        }
        let out = bilateral(&img, w, h, 30.0);
        // 平らな部分の「ばらつき」が減る
        let var = |v: &[u8], x0: usize| {
            let px: Vec<f32> = (0..h).flat_map(|y| (x0..x0 + 4).map(move |x| (y, x))).map(|(y, x)| v[(y * w + x) * 3] as f32).collect();
            let m = px.iter().sum::<f32>() / px.len() as f32;
            px.iter().map(|p| (p - m).powi(2)).sum::<f32>() / px.len() as f32
        };
        assert!(var(&out, 1) < var(&img, 1) * 0.5);
        // 輪郭は保たれる(左は暗いまま、右は明るいまま)
        assert!(out[(8 * w + 6) * 3] < 70 && out[(8 * w + 9) * 3] > 170);
    }
}
