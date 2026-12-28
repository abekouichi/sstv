//! Martin M1 デコーダ(WAV全体を一括処理するオフライン版)
//!
//! 流れ: 復調 → リーダー+VIS検出 → 各行の同期パルスで時刻を再補正 → 画素サンプリング

use crate::demod::demodulate;
use std::fmt;

pub const WIDTH: usize = 320;
pub const HEIGHT: usize = 256;

const VIS_MARTIN_M1: u8 = 44;
const SYNC_S: f64 = 0.004862;
const SEP_S: f64 = 0.000572;
const SCAN_S: f64 = 0.146432;
const LINE_S: f64 = SYNC_S + SEP_S + 3.0 * (SCAN_S + SEP_S); // 0.446446

#[derive(Debug)]
pub enum DecodeError {
    LeaderNotFound,
    BadVisStart,
    BadParity(u8),
    UnsupportedMode(u8),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LeaderNotFound => write!(f, "リーダートーン(1900Hz)が見つかりません"),
            Self::BadVisStart => write!(f, "VISスタートビットが不正です"),
            Self::BadParity(v) => write!(f, "VISパリティエラー (VIS={v})"),
            Self::UnsupportedMode(v) => write!(f, "未対応モード VIS={v}"),
        }
    }
}
impl std::error::Error for DecodeError {}

pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgb: Vec<u8>,
    pub vis: u8,
    pub lines_decoded: usize,
    pub sync_missed: usize,
}

/// 周波数列の区間平均を O(1) で取るための累積和
struct Track {
    prefix: Vec<f64>,
    fs: f64,
}

impl Track {
    fn new(f: &[f32], fs: f64) -> Self {
        let mut prefix = Vec::with_capacity(f.len() + 1);
        prefix.push(0.0);
        let mut acc = 0.0;
        for &v in f {
            acc += v as f64;
            prefix.push(acc);
        }
        Self { prefix, fs }
    }

    fn len(&self) -> usize {
        self.prefix.len() - 1
    }

    /// サンプル位置 [a, b) の平均周波数
    fn mean(&self, a: f64, b: f64) -> f64 {
        let n = self.len();
        if n == 0 {
            return 0.0;
        }
        let ia = (a.round().max(0.0) as usize).min(n - 1);
        let ib = (b.round().max(0.0) as usize).min(n);
        if ib > ia {
            (self.prefix[ib] - self.prefix[ia]) / (ib - ia) as f64
        } else {
            self.prefix[ia + 1] - self.prefix[ia]
        }
    }

    /// 秒指定版
    fn mean_s(&self, a: f64, b: f64) -> f64 {
        self.mean(a * self.fs, b * self.fs)
    }
}

/// リーダー(1900Hz) → ブレーク → リーダー → VIS を探し、(VISコード, 画像開始時刻[s]) を返す
fn find_vis(tr: &Track) -> Result<(u8, f64), DecodeError> {
    let fs = tr.fs;
    let n = tr.len();
    let w = 0.001 * fs; // 1ms 平均
    let min_run = (0.15 * fs) as usize;

    let mut runs: Vec<(usize, usize)> = Vec::new();
    let mut start: Option<usize> = None;
    for i in 0..n {
        let a = i as f64 - 0.5 * w;
        let m = tr.mean(a, a + w);
        let hit = (m - 1900.0).abs() < 60.0;
        match (hit, start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                if i - s >= min_run {
                    runs.push((s, i));
                }
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        if n - s >= min_run {
            runs.push((s, n));
        }
    }

    // 1900Hz長尺ランが 3〜30ms 間隔で2つ並ぶ箇所 = リーダー/ブレーク/リーダー の候補。
    // デジタル無音は 1900Hz と復調されるため偽の候補ができうる。
    // そこで候補を順に試し、VIS(スタートビットとパリティ)が成立した最初のものを採用する。
    let mut last_err = DecodeError::LeaderNotFound;
    for p in runs.windows(2) {
        let gap = (p[1].0 - p[0].1) as f64 / fs;
        if !(gap > 0.003 && gap < 0.030) {
            continue;
        }
        // 判定幅(±60Hz)ぶん早く切れるので約0.4ms補正
        let t0 = p[1].1 as f64 / fs + 0.0004;
        match read_vis(tr, t0) {
            // スタート(1) + データ/パリティ(8) + ストップ(1) = 300ms
            Ok(vis) => return Ok((vis, t0 + 0.300)),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// t0(VISスタートビット開始位置[s])から VIS を読む
fn read_vis(tr: &Track, t0: f64) -> Result<u8, DecodeError> {
    // スタートビット(1200Hz, 30ms)
    let start_f = tr.mean_s(t0 + 0.0075, t0 + 0.0225);
    if (start_f - 1200.0).abs() > 100.0 {
        return Err(DecodeError::BadVisStart);
    }

    // 7bit(LSBファースト) + 偶数パリティ。1=1100Hz, 0=1300Hz
    let mut vis = 0u8;
    let mut ones = 0u8;
    for k in 0..8 {
        let b = t0 + 0.030 * (1.0 + k as f64);
        let f = tr.mean_s(b + 0.0075, b + 0.0225);
        let bit = (f < 1200.0) as u8;
        if k < 7 {
            vis |= bit << k;
        }
        ones += bit;
    }
    if ones % 2 != 0 {
        return Err(DecodeError::BadParity(vis));
    }
    Ok(vis)
}

/// 同期パルス終端(1200→1500Hz の立ち上がり)を探す。サンプル位置(小数)を返す
fn find_sync_end(tr: &Track, lo: f64, hi: f64) -> Option<f64> {
    let fs = tr.fs;
    let h = 0.0001 * fs;
    let g = |n: usize| tr.mean(n as f64 - h, n as f64 + h);
    let low_len = (0.002 * fs) as usize;
    let lo = lo.max(low_len as f64 + 1.0) as usize;
    let hi = (hi.max(0.0) as usize).min(tr.len());

    for n in lo..hi {
        let (a, b) = (g(n - 1), g(n));
        if a < 1350.0 && b >= 1350.0 && tr.mean((n - low_len) as f64, n as f64) < 1350.0 {
            return Some((n - 1) as f64 + (1350.0 - a) / (b - a)); // 線形補間
        }
    }
    None
}

pub fn decode_martin_m1(samples: &[f32], fs: f32) -> Result<Image, DecodeError> {
    let freq = demodulate(samples, fs);
    let fs = fs as f64;
    let tr = Track::new(&freq, fs);

    let (vis, image_start) = find_vis(&tr)?;
    if vis != VIS_MARTIN_M1 {
        return Err(DecodeError::UnsupportedMode(vis));
    }

    let mut rgb = vec![0u8; WIDTH * HEIGHT * 3];
    let mut lines = 0;
    let mut missed = 0;
    let mut prev_end = 0.0;
    let px = SCAN_S * fs / WIDTH as f64;

    for y in 0..HEIGHT {
        // 行ごとに同期パルス終端を探して時刻を再補正(スラント対策)
        let (exp, tol) = if y == 0 {
            ((image_start + SYNC_S) * fs, 0.020 * fs)
        } else {
            (prev_end + LINE_S * fs, 0.003 * fs)
        };
        let e = match find_sync_end(&tr, exp - tol, exp + tol) {
            Some(e) => e,
            None => {
                missed += 1;
                exp
            }
        };
        prev_end = e;

        let g0 = e + SEP_S * fs;
        if g0 + (3.0 * SCAN_S + 2.0 * SEP_S) * fs > tr.len() as f64 {
            break;
        }

        // Martin の走査順は G, B, R。RGB配列上のチャネル位置は G=1, B=2, R=0
        for (k, ch) in [1usize, 2, 0].into_iter().enumerate() {
            let start = g0 + k as f64 * (SCAN_S + SEP_S) * fs;
            for x in 0..WIDTH {
                let c = start + (x as f64 + 0.5) * px;
                let f = tr.mean(c - 0.3 * px, c + 0.3 * px);
                let v = ((f - 1500.0) / 800.0 * 255.0).clamp(0.0, 255.0) as u8;
                rgb[(y * WIDTH + x) * 3 + ch] = v;
            }
        }
        lines += 1;
    }

    Ok(Image {
        width: WIDTH,
        height: HEIGHT,
        rgb,
        vis,
        lines_decoded: lines,
        sync_missed: missed,
    })
}
