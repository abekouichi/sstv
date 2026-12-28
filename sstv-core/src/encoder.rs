//! SSTV エンコーダ(RGB画像 → 音声)
//!
//! 位相連続のFSK。時間は「累積時間 → サンプル数」で管理するので、1画素(約0.2ms)が
//! サンプル数の端数になっても誤差がたまらない。

use std::f64::consts::TAU;

use crate::stream::{Mode, MARTIN_SEP, PD_PORCH, PD_SYNC, SCOTTIE_SEP, SCOTTIE_SYNC};

const AMP: f32 = 0.8;

pub struct Encoded {
    /// モノラル音声(-1.0..1.0)
    pub samples: Vec<f32>,
    pub fs: u32,
    /// 各画像行の送信開始位置(サンプル)。PDは2行ずつ同じ位置
    pub row_starts: Vec<usize>,
}

struct Tx {
    fs: f64,
    phase: f64,
    t: f64,
    n: usize,
    out: Vec<f32>,
    /// 全部の音に足す周波数[Hz](受信機のチューニングずれの再現。テスト用)
    shift: f64,
}

impl Tx {
    fn new(fs: f64) -> Self {
        Self { fs, phase: 0.0, t: 0.0, n: 0, out: Vec::new(), shift: 0.0 }
    }

    fn tone(&mut self, hz: f64, dur: f64) {
        self.t += dur;
        let target = (self.t * self.fs).round() as usize;
        let step = TAU * (hz + self.shift) / self.fs;
        while self.n < target {
            self.phase += step;
            if self.phase > TAU {
                self.phase -= TAU;
            }
            self.out.push(self.phase.sin() as f32 * AMP);
            self.n += 1;
        }
    }

    /// 画素値 0..255 を 1500..2300Hz にして、全体で dur 秒かけて送る
    fn scan(&mut self, vals: &[u8], dur: f64) {
        let d = dur / vals.len() as f64;
        for &v in vals {
            self.tone(1500.0 + v as f64 / 255.0 * 800.0, d);
        }
    }
}

fn header(tx: &mut Tx, vis: u8) {
    tx.tone(1900.0, 0.300);
    tx.tone(1200.0, 0.010);
    tx.tone(1900.0, 0.300);
    tx.tone(1200.0, 0.030); // VISスタート
    let mut ones = 0;
    for k in 0..7 {
        let b = (vis >> k) & 1;
        ones += b;
        tx.tone(if b == 1 { 1100.0 } else { 1300.0 }, 0.030);
    }
    tx.tone(if ones % 2 == 1 { 1100.0 } else { 1300.0 }, 0.030); // 偶数パリティ
    tx.tone(1200.0, 0.030); // ストップ
}

fn q(v: f32) -> u8 {
    v.round().clamp(0.0, 255.0) as u8
}

/// 1行ぶんの1チャンネル(0=R,1=G,2=B)
fn chan(rgb: &[u8], w: usize, y: usize, c: usize) -> Vec<u8> {
    (0..w).map(|x| rgb[(y * w + x) * 3 + c]).collect()
}

/// ITU-R BT.601(Y=16..235)の順変換。戻り値は (Y, Cb, Cr)
fn ycc(r: f32, g: f32, b: f32) -> (f32, f32, f32) {
    (
        16.0 + 0.003906 * (65.738 * r + 129.057 * g + 25.064 * b),
        128.0 + 0.003906 * (-37.945 * r - 74.494 * g + 112.439 * b),
        128.0 + 0.003906 * (112.439 * r - 94.154 * g - 18.285 * b),
    )
}

/// 1行ぶんの (Y, Cb, Cr) 配列
fn row_ycc(rgb: &[u8], w: usize, y: usize) -> (Vec<f32>, Vec<f32>, Vec<f32>) {
    let (mut yy, mut cb, mut cr) = (Vec::with_capacity(w), Vec::with_capacity(w), Vec::with_capacity(w));
    for x in 0..w {
        let p = &rgb[(y * w + x) * 3..(y * w + x) * 3 + 3];
        let (a, b, c) = ycc(p[0] as f32, p[1] as f32, p[2] as f32);
        yy.push(a);
        cb.push(b);
        cr.push(c);
    }
    (yy, cb, cr)
}

/// 複数行・横 step 画素を平均して、横が 1/step の色差行にする
fn avg_chroma(rows: &[&Vec<f32>], step: usize) -> Vec<u8> {
    let w = rows[0].len() / step;
    (0..w)
        .map(|x| {
            let mut sum = 0.0;
            for r in rows {
                for k in 0..step {
                    sum += r[x * step + k];
                }
            }
            q(sum / (rows.len() * step) as f32)
        })
        .collect()
}

/// rgb は mode.width() × mode.height() × 3 バイト
pub fn encode(mode: Mode, rgb: &[u8], fs: u32) -> Encoded {
    encode_shifted(mode, rgb, fs, 0.0)
}

/// 全部の音を shift_hz だけずらして作る(受信機のチューニングずれをシミュレートする。テスト用)
pub fn encode_shifted(mode: Mode, rgb: &[u8], fs: u32, shift_hz: f64) -> Encoded {
    let (w, h) = (mode.width(), mode.height());
    assert_eq!(rgb.len(), w * h * 3, "画像サイズがモードと合いません");
    let mut tx = Tx::new(fs as f64);
    tx.shift = shift_hz;
    header(&mut tx, mode.vis());
    let mut starts = Vec::with_capacity(h);

    match mode {
        Mode::MartinM1 | Mode::MartinM2 => {
            let s = mode.scan();
            for y in 0..h {
                starts.push(tx.n);
                tx.tone(1200.0, mode.sync_len());
                tx.tone(1500.0, MARTIN_SEP);
                for c in [1usize, 2, 0] {
                    // G, B, R の順
                    tx.scan(&chan(rgb, w, y, c), s);
                    tx.tone(1500.0, MARTIN_SEP);
                }
            }
        }
        Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => {
            let s = mode.scan();
            // 画像先頭の同期(多くの送信ソフトが付ける)
            tx.tone(1200.0, SCOTTIE_SYNC);
            tx.tone(1500.0, SCOTTIE_SEP);
            for y in 0..h {
                starts.push(tx.n);
                tx.tone(1500.0, SCOTTIE_SEP);
                tx.scan(&chan(rgb, w, y, 1), s); // G
                tx.tone(1500.0, SCOTTIE_SEP);
                tx.scan(&chan(rgb, w, y, 2), s); // B
                tx.tone(1200.0, SCOTTIE_SYNC); // 同期は行の途中
                tx.tone(1500.0, SCOTTIE_SEP);
                tx.scan(&chan(rgb, w, y, 0), s); // R
            }
        }
        Mode::Robot36 => {
            for y in 0..h {
                starts.push(tx.n);
                let (yy, _, _) = row_ycc(rgb, w, y);
                let y0 = y & !1;
                let (_, cb0, cr0) = row_ycc(rgb, w, y0);
                let (_, cb1, cr1) = row_ycc(rgb, w, y0 + 1);
                let odd = y % 2 == 1;
                tx.tone(1200.0, 0.009);
                tx.tone(1500.0, 0.003);
                tx.scan(&yy.iter().map(|&v| q(v)).collect::<Vec<_>>(), 0.088);
                tx.tone(if odd { 2300.0 } else { 1500.0 }, 0.0045);
                tx.tone(1900.0, 0.0015);
                // 色差は2行の平均。偶数行が R-Y、奇数行が B-Y
                let c = if odd { avg_chroma(&[&cb0, &cb1], 2) } else { avg_chroma(&[&cr0, &cr1], 2) };
                tx.scan(&c, 0.044);
            }
        }
        Mode::Robot72 => {
            for y in 0..h {
                starts.push(tx.n);
                let (yy, cb, cr) = row_ycc(rgb, w, y);
                tx.tone(1200.0, 0.009);
                tx.tone(1500.0, 0.003);
                tx.scan(&yy.iter().map(|&v| q(v)).collect::<Vec<_>>(), 0.138);
                tx.tone(1500.0, 0.0045);
                tx.tone(1900.0, 0.0015);
                tx.scan(&avg_chroma(&[&cr], 2), 0.069);
                tx.tone(2300.0, 0.0045);
                tx.tone(1900.0, 0.0015);
                tx.scan(&avg_chroma(&[&cb], 2), 0.069);
            }
        }
        Mode::Pd120 | Mode::Pd180 => {
            let s = mode.scan();
            for n in 0..h / 2 {
                starts.push(tx.n);
                starts.push(tx.n);
                let (ye, cbe, cre) = row_ycc(rgb, w, 2 * n);
                let (yo, cbo, cro) = row_ycc(rgb, w, 2 * n + 1);
                tx.tone(1200.0, PD_SYNC);
                tx.tone(1500.0, PD_PORCH);
                tx.scan(&ye.iter().map(|&v| q(v)).collect::<Vec<_>>(), s);
                tx.scan(&avg_chroma(&[&cre, &cro], 1), s); // R-Y(2行の平均)
                tx.scan(&avg_chroma(&[&cbe, &cbo], 1), s); // B-Y(2行の平均)
                tx.scan(&yo.iter().map(|&v| q(v)).collect::<Vec<_>>(), s);
            }
        }
    }

    // 終わりに少し無音を置く
    let tail = (0.2 * fs as f64) as usize;
    tx.out.extend(std::iter::repeat(0.0).take(tail));
    Encoded { samples: tx.out, fs, row_starts: starts }
}
