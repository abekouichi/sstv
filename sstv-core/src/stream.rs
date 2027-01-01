//! ストリーミング SSTV デコーダ(複数モード対応)
//!
//! サンプルを少しずつ `push` すると、行が完成するたびに `Event::Line` を返す。
//! 流れ: 復調 → リーダー/VIS検出 → 行ごとの同期パルスで時刻を再補正 → 画素サンプリング。
//! 各モードは「同期パルス終端(1200→1500Hz の立ち上がり)」を基準に、各チャンネルの位置を決める。

use std::collections::VecDeque;

use crate::demod::FmDemod;
use crate::dsp::{DspConfig, Front};

/// 受信中に新しいヘッダ(リーダー+VIS)とみなす、リーダー音1つの最短の長さ[s]
const NEW_LEADER_MIN: f64 = 0.25;
/// 同じく、VISの各ビットに求める 1100/1300Hz の偏り(画像を誤ってヘッダとみなさないため)
const NEW_VIS_CONF: f64 = 0.3;
/// 別モードとみなすのに必要な、等間隔の同期パルスの間隔の数
const OTHER_INTERVALS: usize = 5;

/// 同期パルスが実際にあるとみなす、1200Hz の単一トーンらしさの下限(0..1)。
/// 実測: ノイズだけなら平均 0.02〜0.13、信号は S/N -3dB でもおおむね 0.3 以上
const SYNC_PURITY: f64 = 0.25;

/// 受信を途中で打ち切る条件
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AbortRules {
    /// 受信中に、新しいリーダー+VISや、明らかに別のモードの同期を受けたら中断する
    pub other_signal: bool,
    /// 同期信号がこの秒数だけ連続して見つからなければ中断する(None = 中断しない)
    pub sync_loss_s: Option<f32>,
}

impl Default for AbortRules {
    fn default() -> Self {
        Self { other_signal: true, sync_loss_s: Some(10.0) }
    }
}

/// 受信を中断した理由
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AbortReason {
    /// 新しいヘッダ(リーダー+VIS)を受けた
    NewHeader,
    /// 別のモードの周期の同期が続いた
    OtherMode(Mode),
    /// 同期が連続して途絶えた
    SyncLost,
}

/// リーダー検出: 平均をとる窓[s]と、1900Hz からの許容[Hz]、単一トーンらしさ(コヒーレンス)の下限
const LEADER_WIN: f64 = 0.008;
const LEADER_TOL: f64 = 200.0; // 平均周波数は雑音で 1900Hz からずれる(最大約100Hz)ので、ここは緩く
const LEADER_EDGE_FRAC: f64 = 0.1; // 窓の何割が別のトーンに掛かると切れるか(検出位置の補正用)
const LEADER_COH: f64 = 0.3; // 実質の判定はこちら: 1900Hz±約70Hz の単一トーンなら 0.3 以上

/// 同期パルス検出: 見本波形(1200Hz SYNC_LB[s] → 1500Hz SYNC_LA[s])との相関の下限(0..1)。エッジ位置の補正[s]
const SYNC_LB: f64 = 0.003;
const SYNC_LA: f64 = 0.0005;
const SYNC_MIN_SCORE: f64 = 0.4;
const SYNC_EDGE_OFFSET: f64 = 0.0;
/// 最初の行の同期を探す範囲(±[s])。リーダー終端の推定誤差より十分大きく、ストップビット(30ms)より十分小さく
const FIRST_SYNC_TOL: f64 = 0.004;

/// 画素の平均窓の半幅(画素幅に対する割合): きれいな信号 / 雑音が多い信号
const PIXEL_HW_CLEAN: f64 = 0.3;
const PIXEL_HW_NOISY: f64 = 0.5;

/// 行の同期位置を滑らかにする(α-βフィルタ)。α: 位置、β: 1行の長さ(クロックのずれ)
const PLL_ALPHA: f64 = 0.5;
const PLL_ALPHA_FAR: f64 = 0.15; // 予想から0.5ms以上ずれたとき(偽の同期かもしれない)
const PLL_BETA: f64 = 0.04;

pub(crate) const MARTIN_SEP: f64 = 0.000572;
pub(crate) const SCOTTIE_SEP: f64 = 0.0015;
pub(crate) const SCOTTIE_SYNC: f64 = 0.009;
pub(crate) const PD_SYNC: f64 = 0.020;
pub(crate) const PD_PORCH: f64 = 0.00208;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    MartinM1,
    MartinM2,
    ScottieS1,
    ScottieS2,
    ScottieDx,
    Robot36,
    Robot72,
    Pd120,
    Pd180,
}

impl Mode {
    pub const ALL: [Mode; 9] = [
        Mode::MartinM1,
        Mode::MartinM2,
        Mode::ScottieS1,
        Mode::ScottieS2,
        Mode::ScottieDx,
        Mode::Robot36,
        Mode::Robot72,
        Mode::Pd120,
        Mode::Pd180,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Mode::MartinM1 => "Martin 1",
            Mode::MartinM2 => "Martin 2",
            Mode::ScottieS1 => "Scottie 1",
            Mode::ScottieS2 => "Scottie 2",
            Mode::ScottieDx => "Scottie DX",
            Mode::Robot36 => "Robot 36",
            Mode::Robot72 => "Robot 72",
            Mode::Pd120 => "PD 120",
            Mode::Pd180 => "PD 180",
        }
    }

    pub fn vis(self) -> u8 {
        match self {
            Mode::MartinM1 => 44,
            Mode::MartinM2 => 40,
            Mode::ScottieS1 => 60,
            Mode::ScottieS2 => 56,
            Mode::ScottieDx => 76,
            Mode::Robot36 => 8,
            Mode::Robot72 => 12,
            Mode::Pd120 => 95,
            Mode::Pd180 => 96,
        }
    }

    pub fn from_vis(vis: u8) -> Option<Mode> {
        Mode::ALL.into_iter().find(|m| m.vis() == vis)
    }

    pub fn width(self) -> usize {
        match self {
            Mode::Pd120 | Mode::Pd180 => 640,
            _ => 320,
        }
    }

    pub fn height(self) -> usize {
        match self {
            Mode::Robot36 | Mode::Robot72 => 240,
            Mode::Pd120 | Mode::Pd180 => 496,
            _ => 256,
        }
    }

    /// 画像1枚あたりの同期パルス数(PDは2行で1回)
    pub(crate) fn syncs(self) -> usize {
        match self {
            Mode::Pd120 | Mode::Pd180 => self.height() / 2,
            _ => self.height(),
        }
    }

    /// 1色(または1輝度)の走査時間[s]。Robot は使わない
    pub(crate) fn scan(self) -> f64 {
        match self {
            Mode::MartinM1 => 0.146432,
            Mode::MartinM2 => 0.073216,
            Mode::ScottieS1 => 0.13824,
            Mode::ScottieS2 => 0.088064,
            Mode::ScottieDx => 0.3456,
            Mode::Pd120 => 0.1216,
            Mode::Pd180 => 0.18304,
            Mode::Robot36 | Mode::Robot72 => 0.0,
        }
    }

    /// 同期パルスの長さ[s]
    pub(crate) fn sync_len(self) -> f64 {
        match self {
            Mode::MartinM1 | Mode::MartinM2 => 0.004862,
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => SCOTTIE_SYNC,
            Mode::Robot36 | Mode::Robot72 => 0.009,
            Mode::Pd120 | Mode::Pd180 => PD_SYNC,
        }
    }

    /// 同期パルス1回ぶんの周期[s]
    pub(crate) fn line_len(self) -> f64 {
        match self {
            Mode::MartinM1 | Mode::MartinM2 => self.sync_len() + MARTIN_SEP + 3.0 * (self.scan() + MARTIN_SEP),
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => 3.0 * self.scan() + 3.0 * SCOTTIE_SEP + SCOTTIE_SYNC,
            Mode::Robot36 => 0.150,
            Mode::Robot72 => 0.300,
            Mode::Pd120 | Mode::Pd180 => PD_SYNC + PD_PORCH + 4.0 * self.scan(),
        }
    }

    /// 同期パルス終端より後ろで必要なデータの長さ[s]
    pub(crate) fn after_sync(self) -> f64 {
        match self {
            Mode::MartinM1 | Mode::MartinM2 => 3.0 * self.scan() + 3.0 * MARTIN_SEP,
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => SCOTTIE_SEP + self.scan(),
            Mode::Robot36 => 0.141,
            Mode::Robot72 => 0.291,
            Mode::Pd120 | Mode::Pd180 => PD_PORCH + 4.0 * self.scan(),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Event {
    /// リーダー(1900Hz)を検出。VISを読み取り中
    LeaderDetected,
    /// VISを読んだが受信しない(未対応モード、選択モードと不一致、パリティ/スタートビット不正)
    VisRejected { vis: u8, reason: String, detail: String },
    /// 画像受信開始
    ImageStart { mode: Mode },
    /// 1行完成(rgb は mode.width()*3 バイト)
    Line { y: usize, rgb: Vec<u8> },
    /// 全行受信完了
    ImageDone,
    /// 途中で中断(条件は AbortRules)
    ImageAborted { lines: usize, reason: AbortReason },
    /// 周波数グラフ用の掃引1回ぶん(set_sweep で有効にしたときだけ出る)。
    /// freqs は SWEEP_COLS 列を全幅とした左詰めの平均周波数、span_s は全幅の時間
    /// parts = 区間の名前と位置(グラフの全幅に対する割合)。同期・G・B・R・Y・R-Y・B-Y の区切り表示用
    Sweep { freqs: Vec<f32>, span_s: f64, color: [u8; 3], parts: Vec<SweepPart> },
}

/// 同期モニター用: 受信の状態
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonState {
    /// リーダー待ち
    Idle,
    /// VIS読み取り中
    Vis,
    /// 同期ロック(直近の同期パルスを見つけている)
    Lock,
    /// 同期が欠落中。予測した位置で受信を続けている
    Coast,
}

/// 同期モニター用: VISの判定結果
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VisStatus {
    None,
    Reading,
    Confirmed,
    /// 自信のないビットを訂正して確定した(訂正したビット数)
    Corrected(u8),
    Rejected,
}

/// 同期モニター: 画面に出す、同期の状態の数値
#[derive(Clone, Debug)]
pub struct SyncMonitor {
    /// 検出した周波数ずれ[Hz](リーダー音の実測周波数 − 1900Hz)。補正のオン/オフに関係なく、測った値
    pub freq_off_hz: f32,
    pub state: MonState,
    pub vis: VisStatus,
    /// 1200Hz 同期パルスの検出信頼度(見本波形との相関の移動平均。0..1)
    pub confidence: f32,
    /// 直近32回の同期のうち、見つかった割合(0..1)
    pub detect_rate: f32,
    /// 推定したライン(同期)周期[ms]
    pub period_ms: f32,
    /// 標準の周期との差[ms]
    pub period_diff_ms: f32,
    /// 同期位置の予想とのずれの RMS[ms]
    pub jitter_ms: f32,
    /// 音声S/Nの目安[dB](同期の相関値からの推定)
    pub snr_db: f32,
    /// この画像で同期が見つからなかった回数
    pub missed: usize,
}

/// 同期の相関値(0..1) → S/N[dB] の目安(実測の対応表を線形補間)
fn snr_from_quality(q: f64) -> f64 {
    const T: [(f64, f64); 8] = [(0.0, -12.0), (0.5, -6.0), (0.7, 0.0), (0.82, 3.0), (0.89, 6.0), (0.94, 9.0), (0.97, 15.0), (0.995, 25.0)];
    if q >= T[T.len() - 1].0 {
        return T[T.len() - 1].1;
    }
    for w in T.windows(2) {
        if q < w[1].0 {
            let t = (q - w[0].0) / (w[1].0 - w[0].0);
            return w[0].1 + t * (w[1].1 - w[0].1);
        }
    }
    T[0].1
}

/// VISの7ビット(+パリティ)から値を作る
fn vis_of(bits: &[u8; 8]) -> u8 {
    (0..7).fold(0u8, |v, k| v | (bits[k] << k))
}

/// 自信のないビットを反転して、有効なVISにできるか試す。
///  - パリティ不一致: 最も自信のないビットを1つ反転
///  - パリティは合うのに有効なモードでない: 自信のない2ビットを反転(パリティは保たれる)
/// 反転してよいのは、自信(1100/1300Hzの強さの差の比)が thr 未満のビットだけ。
/// 戻り値 = (訂正後のVIS, 反転したビット数)
fn soft_fix(bits: &[u8; 8], conf: &[f64; 8], thr: f64, parity_ok: bool, ok: &dyn Fn(u8) -> bool) -> Option<(u8, u8)> {
    let mut order: Vec<usize> = (0..8).collect();
    order.sort_by(|&a, &b| conf[a].partial_cmp(&conf[b]).unwrap());
    let cand: Vec<usize> = order.into_iter().take(3).filter(|&k| conf[k] < thr).collect();
    let flip = |ks: &[usize]| {
        let mut b = *bits;
        for &k in ks {
            b[k] ^= 1;
        }
        b
    };
    if !parity_ok {
        for &k in &cand {
            let v = vis_of(&flip(&[k]));
            if ok(v) {
                return Some((v, 1));
            }
        }
    } else {
        for i in 0..cand.len() {
            for j in i + 1..cand.len() {
                let v = vis_of(&flip(&[cand[i], cand[j]]));
                if ok(v) {
                    return Some((v, 2));
                }
            }
        }
    }
    None
}

/// グラフの横幅(列数)
pub const SWEEP_COLS: usize = 650;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SweepKind {
    /// 水平同期から1水平時間(3色分)を1回で掃引
    Line,
    /// 水平同期(またはセパレータ)から始めて、色ごとに掃引
    Color,
}

/// グラフ上の区間(同期・G・B・R・Y・R-Y・B-Y)の名前と位置。x0, x1 = 全幅に対する割合(0..1)
#[derive(Clone, Debug, PartialEq)]
pub struct SweepPart {
    pub x0: f32,
    pub x1: f32,
    pub name: &'static str,
}

/// 1行の各部分(名前, 開始, 長さ)。時刻は、同期パルスの先頭を 0 とした秒。
/// Scottie は、同期が行の途中(B のあと、R の前)にあるので、G・B の開始が負になる。
/// odd = Robot36 の奇数行(色差が B-Y)
fn line_parts(mode: Mode, odd: bool) -> Vec<(&'static str, f64, f64)> {
    let sync = mode.sync_len();
    let s = mode.scan();
    match mode {
        Mode::MartinM1 | Mode::MartinM2 => vec![
            ("Sync", 0.0, sync),
            ("G", sync + MARTIN_SEP, s),
            ("B", sync + 2.0 * MARTIN_SEP + s, s),
            ("R", sync + 3.0 * MARTIN_SEP + 2.0 * s, s),
        ],
        Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => vec![
            ("G", -(2.0 * s + SCOTTIE_SEP), s),
            ("B", -s, s),
            ("Sync", 0.0, SCOTTIE_SYNC),
            ("R", SCOTTIE_SYNC + SCOTTIE_SEP, s),
        ],
        Mode::Robot36 => vec![("Sync", 0.0, sync), ("Y", sync + 0.003, 0.088), (if odd { "B-Y" } else { "R-Y" }, sync + 0.097, 0.044)],
        Mode::Robot72 => vec![("Sync", 0.0, sync), ("Y", sync + 0.003, 0.138), ("R-Y", sync + 0.147, 0.069), ("B-Y", sync + 0.222, 0.069)],
        Mode::Pd120 | Mode::Pd180 => {
            let y0 = PD_SYNC + PD_PORCH;
            vec![("Sync", 0.0, PD_SYNC), ("Y", y0, s), ("R-Y", y0 + s, s), ("B-Y", y0 + 2.0 * s, s), ("Y", y0 + 3.0 * s, s)]
        }
    }
}

/// 1ラインの表示の始まり(同期パルスの先頭から見た秒)。Scottie だけ、同期の前から始める
fn line_start(mode: Mode) -> f64 {
    match mode {
        Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => -(2.0 * (mode.scan() + SCOTTIE_SEP)),
        _ => 0.0,
    }
}

struct Seg {
    off: f64,
    len: f64,
    color: [u8; 3],
}

const C_LINE: [u8; 3] = [90, 255, 120];
const C_G: [u8; 3] = [90, 255, 90];
const C_B: [u8; 3] = [100, 160, 255];
const C_R: [u8; 3] = [255, 90, 90];
const C_Y: [u8; 3] = [235, 235, 235];
const C_C: [u8; 3] = [220, 170, 255];

/// トリガ(同期パルスの先頭)からの区間の分け方と、横軸の全幅[s]
fn segments(mode: Mode, kind: SweepKind) -> (Vec<Seg>, f64) {
    let line = mode.line_len();
    if kind == SweepKind::Line {
        return (vec![Seg { off: line_start(mode), len: line, color: C_LINE }], line);
    }
    let s = mode.scan();
    let g = |off: f64, len: f64, color: [u8; 3]| Seg { off, len, color };
    let segs = match mode {
        Mode::MartinM1 | Mode::MartinM2 => {
            let a = mode.sync_len() + MARTIN_SEP + s; // 同期+区切り+G
            let b = MARTIN_SEP + s; // 区切り+色
            vec![g(0.0, a, C_G), g(a, b, C_B), g(a + b, b, C_R)]
        }
        Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => {
            // 行の順(G → B → 同期 → R)で、同期の前の G・B から始める
            let b = SCOTTIE_SEP + s;
            vec![g(-2.0 * b, b, C_G), g(-b, b, C_B), g(0.0, SCOTTIE_SYNC + SCOTTIE_SEP + s, C_R)]
        }
        Mode::Robot36 => vec![g(0.0, 0.100, C_Y), g(0.100, 0.050, C_C)],
        Mode::Robot72 => vec![g(0.0, 0.150, C_Y), g(0.150, 0.075, C_R), g(0.225, 0.075, C_B)],
        Mode::Pd120 | Mode::Pd180 => {
            let a = PD_SYNC + PD_PORCH + s;
            vec![g(0.0, a, C_Y), g(a, s, C_R), g(a + s, s, C_B), g(a + 2.0 * s, s, C_Y)]
        }
    };
    let axis = segs.iter().map(|x| x.len).fold(0.0, f64::max);
    (segs, axis)
}

/// 復調した信号の履歴。累積和を持つので、任意の区間の統計を O(1) で取れる。
///  - cross/dot: 位相の進み(区間の周波数 = 合計してから atan2。雑音・クリックに強い)
///  - z(複素ベースバンド)の合計・電力: 「その区間が1900Hzの単一トーンか」(コヒーレンス)の判定用
struct Track {
    fs: f64,
    base: usize,
    total: usize,
    pc: Vec<f64>,  // cross の累積和
    pd: Vec<f64>,  // dot の累積和
    pzr: Vec<f64>, // z の累積和(実部)
    pzi: Vec<f64>, // 同(虚部)
    pe: Vec<f64>,  // |z|^2 の累積和
    z: Vec<[f32; 2]>, // z そのもの(VISのトーン判定用)。z[k] は サンプル base+k
}

impl Track {
    fn new(fs: f64) -> Self {
        Self {
            fs,
            base: 0,
            total: 0,
            pc: vec![0.0],
            pd: vec![0.0],
            pzr: vec![0.0],
            pzi: vec![0.0],
            pe: vec![0.0],
            z: Vec::new(),
        }
    }

    fn push(&mut self, cross: f32, dot: f32, i: f32, q: f32) {
        fn add(v: &mut Vec<f64>, x: f64) {
            let l = *v.last().unwrap();
            v.push(l + x);
        }
        add(&mut self.pc, cross as f64);
        add(&mut self.pd, dot as f64);
        let (zr, zi) = (i as f64, q as f64);
        add(&mut self.pzr, zr);
        add(&mut self.pzi, zi);
        add(&mut self.pe, zr * zr + zi * zi);
        self.z.push([i, q]);
        self.total += 1;
    }

    fn trim(&mut self, keep_from: usize) {
        let k = keep_from.saturating_sub(self.base).min(self.total - self.base);
        if k > 0 {
            for v in [&mut self.pc, &mut self.pd, &mut self.pzr, &mut self.pzi, &mut self.pe] {
                v.drain(..k);
            }
            self.z.drain(..k);
            self.base += k;
        }
    }

    fn range(&self, a: f64, b: f64) -> (usize, usize) {
        let clamp = |x: f64| (x.round().max(self.base as f64) as usize).min(self.total);
        (clamp(a), clamp(b))
    }

    /// 絶対サンプル位置 [a, b) の平均周波数
    fn mean(&self, a: f64, b: f64) -> f64 {
        let (ia, ib) = self.range(a, b);
        let sums = |i0: usize, i1: usize| (self.pc[i1 - self.base] - self.pc[i0 - self.base], self.pd[i1 - self.base] - self.pd[i0 - self.base]);
        let (c, d) = if ib > ia {
            sums(ia, ib)
        } else if ia < self.total {
            sums(ia, ia + 1)
        } else if self.total > self.base {
            sums(self.total - 1, self.total)
        } else {
            (0.0, 0.0)
        };
        crate::demod::to_hz(c, d, self.fs)
    }

    /// 区間 [a, b) が「1つのトーン」らしい度合い(0..1)。|Σz|² / (N·Σ|z|²)。
    /// 1900Hz の単一トーンなら 1、雑音だけなら 1/N 程度。周波数が1900からずれると下がる
    fn coherence_1900(&self, a: f64, b: f64) -> f64 {
        let (ia, ib) = self.range(a, b);
        if ib <= ia {
            return 0.0;
        }
        let g = |v: &Vec<f64>| v[ib - self.base] - v[ia - self.base];
        let (re, im, e) = (g(&self.pzr), g(&self.pzi), g(&self.pe));
        if e <= 1e-18 {
            return 0.0;
        }
        (re * re + im * im) / ((ib - ia) as f64 * e)
    }

    /// 区間 [a, b) が周波数 f[Hz] の単一トーンである度合い(0..1)
    fn tone_purity(&self, a: f64, b: f64, f: f64) -> f64 {
        let (ia, ib) = self.range(a, b);
        if ib <= ia {
            return 0.0;
        }
        let e = self.pe[ib - self.base] - self.pe[ia - self.base];
        if e <= 1e-18 {
            return 0.0;
        }
        let m = self.tone_mag(a, b, f) * (ib - ia) as f64;
        m * m / ((ib - ia) as f64 * e)
    }

    /// 区間 [a, b) の周波数 f[Hz] の成分の大きさ(直接計算。VISのビット判定用)
    fn tone_mag(&self, a: f64, b: f64, f: f64) -> f64 {
        let (ia, ib) = self.range(a, b);
        if ib <= ia {
            return 0.0;
        }
        let w = std::f64::consts::TAU * (f - 1900.0) / self.fs;
        let (mut re, mut im) = (0.0, 0.0);
        for n in ia..ib {
            let [zr, zi] = self.z[n - self.base];
            let (s, c) = (-w * (n - ia) as f64).sin_cos();
            re += zr as f64 * c - zi as f64 * s;
            im += zr as f64 * s + zi as f64 * c;
        }
        (re * re + im * im).sqrt() / (ib - ia) as f64
    }

    /// 同期パルスの終端 = 1200→1500Hz の立ち上がりを探す(lo..hi はサンプル位置)。
    /// 受信した複素信号 z を、「1200Hz を SYNC_LB[s]、続けて 1500Hz を SYNC_LA[s]」の
    /// 見本波形と相関して、いちばん合う位置を取る(整合フィルタ。雑音に埋もれていても、
    /// 約3msぶんの信号を丸ごと使うので、しきい値越えより桁違いに強い)。
    /// 画像の信号は 1500Hz 以上なので、画像の中の変化とは間違えない。見つからなければ None
    fn find_sync(&self, lo: f64, hi: f64, refs: &SyncRef) -> Option<(f64, f64)> {
        let (lb, la) = (refs.lb, refs.la);
        let nref = lb + la;
        let lo = (lo.max((self.base + lb + 1) as f64)).ceil() as usize;
        let hi = (hi.max(0.0) as usize).min(self.total.saturating_sub(la + 2));
        if lo + 2 >= hi {
            return None;
        }
        let score = |n: usize| -> f64 {
            // z[n-lb .. n+la) と見本の相関。正規化 = |Σ z·conj(ref)|² / (N · Σ|z|²)  (0..1)
            let i0 = n - lb - self.base;
            let (mut re, mut im) = (0.0f64, 0.0f64);
            for k in 0..nref {
                let [zr, zi] = self.z[i0 + k];
                let [rr, ri] = refs.r[k];
                re += (zr * rr + zi * ri) as f64;
                im += (zi * rr - zr * ri) as f64;
            }
            let e = self.pe[n + la - self.base] - self.pe[n - lb - self.base];
            if e <= 1e-18 {
                0.0
            } else {
                (re * re + im * im) / (nref as f64 * e)
            }
        };
        let (mut best, mut best_n) = (f64::MIN, lo);
        for n in lo..hi {
            let v = score(n);
            if v > best {
                best = v;
                best_n = n;
            }
        }
        if best < SYNC_MIN_SCORE {
            return None;
        }
        // 放物線で1サンプル未満まで補間
        let (y0, y1, y2) = (score(best_n.max(lo + 1) - 1), best, score((best_n + 1).min(hi)));
        let den = y0 - 2.0 * y1 + y2;
        let off = if den < -1e-12 { (0.5 * (y0 - y2) / den).clamp(-0.5, 0.5) } else { 0.0 };
        Some((best_n as f64 + off + SYNC_EDGE_OFFSET * self.fs, best))
    }
}

/// 同期パルス終端の見本波形(複素ベースバンド)。1200Hz → 1500Hz(位相は連続)
struct SyncRef {
    lb: usize,
    la: usize,
    r: Vec<[f32; 2]>,
}

impl SyncRef {
    fn new(fs: f64) -> Self {
        let (lb, la) = ((SYNC_LB * fs).round() as usize, (SYNC_LA * fs).round() as usize);
        let mut ph = 0.0f64;
        let mut r = Vec::with_capacity(lb + la);
        for k in 0..lb + la {
            r.push([ph.cos() as f32, ph.sin() as f32]);
            let f = if k < lb { 1200.0 } else { 1500.0 };
            ph += std::f64::consts::TAU * (f - 1900.0) / fs;
        }
        Self { lb, la, r }
    }
}

#[derive(Clone, Copy)]
enum State {
    /// リーダー(1900Hz)探索中
    Idle,
    /// リーダー検出済み。t0 = VISスタートビット開始位置(サンプル)
    Vis { t0: f64 },
    /// 画像受信中。n = 何回目の同期か、exp_end = 次の同期パルス終端の予想位置(サンプル)
    Image { mode: Mode, n: usize, exp_end: f64, per: f64, missed: usize },
}

pub struct StreamDecoder {
    fs: f64,
    demod: FmDemod,
    sync_ref: SyncRef,
    /// 雑音の多さ(同期の見本との相関の低下 1-score の移動平均)。0 = きれい
    noise: f64,
    tr: Track,
    state: State,
    scan_pos: usize,
    run_start: Option<usize>,
    dip_start: Option<usize>,
    prev_run: Option<(usize, usize)>,
    /// None = Auto(VISで判別)
    selected: Option<Mode>,
    // Robot 36: 偶数行(R-Y)を保持して、奇数行(B-Y)が来てから2行まとめて出力する
    r36_pending: Option<(usize, Vec<u8>)>,
    r36_cr: Vec<u8>,
    r36_cb: Vec<u8>,
    // 周波数グラフ用: 同期パルス(1200Hz)でトリガ
    trig_scan: usize,
    trig_low: Option<usize>,
    trig_pos: Option<usize>,
    sweep: Option<SweepKind>,
    /// (現在のサイクルのトリガ位置, 次に出す区間の番号)
    sweep_cycle: Option<(usize, usize)>,
    // 補助処理(DC除去・LMS)と、同期モニター用の記録
    front: Front,
    vis_status: VisStatus,
    conf_ema: f64,
    sync_hist: VecDeque<bool>,
    resid_ms: VecDeque<f64>,
    missed_total: usize,
    per_now: f64,
    mon_mode: Option<Mode>,
    /// 周波数ずれの推定値[Hz](リーダー音から)と、直近の同期の相関値
    fo_est: f64,
    fo_n: usize,
    last_score: f64,
    // 中断の条件と、受信中の監視
    rules: AbortRules,
    /// 受信中に見つけた新しいヘッダの候補(VISのデータがそろうのを待つ)
    new_header: Option<f64>,
    pulse_scan: usize,
    pulse_low: Option<usize>,
    /// 受信中の同期パルス(1200Hz)の開始位置
    pulses: VecDeque<usize>,
    /// 直近の行の、同期区間の 1200Hz の純度
    purity: VecDeque<f64>,
    /// 同期が途絶している行数(同期の周期の数)
    lost: usize,
}


impl StreamDecoder {
    pub fn new(fs: f32) -> Self {
        Self {
            fs: fs as f64,
            demod: FmDemod::new(fs),
            sync_ref: SyncRef::new(fs as f64),
            noise: 0.0,
            tr: Track::new(fs as f64),
            state: State::Idle,
            scan_pos: 0,
            run_start: None,
            dip_start: None,
            prev_run: None,
            selected: None,
            r36_pending: None,
            r36_cr: vec![128; 160],
            r36_cb: vec![128; 160],
            trig_scan: 0,
            trig_low: None,
            trig_pos: None,
            sweep: None,
            sweep_cycle: None,
            front: Front::new(fs, DspConfig::default()),
            vis_status: VisStatus::None,
            conf_ema: 0.0,
            sync_hist: VecDeque::new(),
            resid_ms: VecDeque::new(),
            missed_total: 0,
            per_now: 0.0,
            mon_mode: None,
            fo_est: 0.0,
            fo_n: 0,
            last_score: 0.0,
            rules: AbortRules::default(),
            new_header: None,
            pulse_scan: 0,
            pulse_low: None,
            pulses: VecDeque::new(),
            purity: VecDeque::new(),
            lost: 0,
        }
    }

    /// 受信中に、同期が途絶している秒数
    pub fn sync_lost_s(&self) -> f32 {
        match self.state {
            State::Image { per, .. } => (self.lost as f64 * per / self.fs) as f32,
            _ => 0.0,
        }
    }

    /// 受信を中断する条件。受信中でも変えられる
    pub fn set_abort(&mut self, rules: AbortRules) {
        self.rules = rules;
    }

    /// 補助処理(DC除去・LMSノッチ・VISソフト判定・信頼度PLL)の設定。受信中でも変えられる
    pub fn set_dsp(&mut self, cfg: DspConfig) {
        self.front.set_config(cfg);
    }

    pub fn dsp_config(&self) -> DspConfig {
        self.front.config()
    }

    /// 同期モニターの数値
    pub fn monitor(&self) -> SyncMonitor {
        let state = match self.state {
            State::Idle => MonState::Idle,
            State::Vis { .. } => MonState::Vis,
            State::Image { missed, .. } => {
                if missed == 0 && self.detect_rate() >= 0.6 {
                    MonState::Lock
                } else {
                    MonState::Coast
                }
            }
        };
        let period_ms = self.per_now / self.fs * 1000.0;
        let std_ms = self.mon_mode.map_or(period_ms, |m| m.line_len() * 1000.0);
        let jitter = if self.resid_ms.is_empty() {
            0.0
        } else {
            (self.resid_ms.iter().map(|r| r * r).sum::<f64>() / self.resid_ms.len() as f64).sqrt()
        };
        SyncMonitor {
            freq_off_hz: self.fo_est as f32,
            state,
            vis: self.vis_status,
            confidence: self.conf_ema.clamp(0.0, 1.0) as f32,
            detect_rate: self.detect_rate() as f32,
            period_ms: period_ms as f32,
            period_diff_ms: (period_ms - std_ms) as f32,
            jitter_ms: jitter as f32,
            snr_db: snr_from_quality(self.sync_quality() as f64) as f32,
            missed: self.missed_total,
        }
    }

    fn detect_rate(&self) -> f64 {
        if self.sync_hist.is_empty() {
            0.0
        } else {
            self.sync_hist.iter().filter(|&&f| f).count() as f64 / self.sync_hist.len() as f64
        }
    }

    /// グラフ用の掃引イベントを有効にする(None = 出さない)
    pub fn set_sweep(&mut self, kind: Option<SweepKind>) {
        if self.sweep != kind {
            self.sweep = kind;
            self.sweep_cycle = None;
        }
    }

    /// None = Auto。指定した場合は、VISがそのモードのときだけ受信する
    pub fn set_mode(&mut self, mode: Option<Mode>) {
        self.selected = mode;
    }

    /// 受信の品質(0..1)。同期の見本との相関の移動平均。きれいな信号で約1、雑音が増えるほど下がる
    /// (目安: 0.97 ≒ SNR 15dB、0.94 ≒ 9dB、0.89 ≒ 6dB、0.82 ≒ 3dB。SNRは帯域2.4kHz内の信号/雑音)
    pub fn sync_quality(&self) -> f32 {
        (1.0 - self.noise).clamp(0.0, 1.0) as f32
    }

    /// 画素1個の周波数を平均する窓の半幅(画素幅に対する割合)。
    /// きれいな信号は狭く(境目のにじみを避ける)、雑音が多いほど広く(平均で雑音を減らす)
    fn pixel_half_width(&self) -> f64 {
        let noisy = self.front.config().avg_hw_noisy(PIXEL_HW_NOISY);
        PIXEL_HW_CLEAN + (noisy - PIXEL_HW_CLEAN) * ((self.noise - 0.008) / 0.03).clamp(0.0, 1.0)
    }

    pub fn is_receiving(&self) -> bool {
        matches!(self.state, State::Image { .. })
    }

    /// モノラル音声を渡す。完成した行などを events に追加する
    pub fn push(&mut self, samples: &[f32], events: &mut Vec<Event>) {
        // LMSの係数は、受信待機中(リーダーが来る前)だけ学習する。リーダー・VIS・画像の間は凍結する。
        // 画像には、白(2300Hz)や黒(1500Hz)の広い塗りつぶしのように「同じ周波数が長く続く」部分があり、
        // 学習し続けると、それを妨害波と取り違えて画像信号そのものを消してしまうため
        let hold = match self.state {
            State::Idle => self.run_start.is_some(),
            State::Vis { .. } | State::Image { .. } => true,
        };
        self.front.set_lms_hold(hold);
        for &x in samples {
            let x = self.front.process(x);
            let (c, d, i, q) = self.demod.process_full(x);
            self.tr.push(c, d, i, q);
        }
        self.update_trigger();
        self.emit_sweeps(events);
        loop {
            let progressed = match self.state {
                State::Idle => self.scan_leader(events),
                State::Vis { t0 } => self.read_vis(t0, events),
                State::Image { .. } => self.step_line(events),
            };
            if !progressed {
                break;
            }
        }
        self.trim();
    }

    /// グラフの対象モード(受信中ならそのモード、なければ選択中、それもなければ Martin 1)
    fn trace_mode(&self) -> Mode {
        match self.state {
            State::Image { mode, .. } => mode,
            _ => self.selected.unwrap_or(Mode::MartinM1),
        }
    }

    /// 1200Hz(1350Hz未満)が3ms以上続いたパルスの立ち下がりをトリガ位置にする。
    /// 前回のトリガから水平時間の0.8倍は次のトリガを受け付けない(ホールドオフ)
    fn update_trigger(&mut self) {
        let fs = self.fs;
        let h = 0.0001 * fs;
        let half = h.ceil() as usize + 1;
        let min_len = (0.003 * fs) as usize;
        if self.trig_scan < self.tr.base {
            self.trig_scan = self.tr.base;
        }
        while self.trig_scan + half < self.tr.total {
            let n = self.trig_scan;
            self.trig_scan += 1;
            let low = self.tr.mean(n as f64 - h, n as f64 + h) < 1350.0;
            match (low, self.trig_low) {
                (true, None) => self.trig_low = Some(n),
                (false, Some(start)) => {
                    self.trig_low = None;
                    if n - start >= min_len {
                        let hold = (0.8 * self.trace_mode().line_len() * fs) as usize;
                        if self.trig_pos.map_or(true, |t| start >= t + hold) {
                            self.trig_pos = Some(start);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// 区間(同期から1ライン分、または色ごと)のデータがそろったら Sweep を出す
    fn emit_sweeps(&mut self, events: &mut Vec<Event>) {
        let Some(kind) = self.sweep else {
            self.sweep_cycle = None;
            return;
        };
        let (segs, axis) = segments(self.trace_mode(), kind);
        if let Some(newt) = self.trig_pos {
            let same = matches!(self.sweep_cycle, Some((t, _)) if t == newt);
            if !same {
                // 新しい同期が来た。前のサイクルの取りこぼしがあれば先に出す
                self.drain_sweeps(&segs, axis, events);
                self.sweep_cycle = Some((newt, 0));
            }
        }
        self.drain_sweeps(&segs, axis, events);
    }

    fn drain_sweeps(&mut self, segs: &[Seg], axis: f64, events: &mut Vec<Event>) {
        let Some((t, mut next)) = self.sweep_cycle else {
            return;
        };
        let fs = self.fs;
        let mode = self.trace_mode();
        while next < segs.len() {
            let sg = &segs[next];
            let start = t as f64 + sg.off * fs;
            let end = start + sg.len * fs;
            if (self.tr.total as f64) <= end + 1.0 {
                break;
            }
            if start < self.tr.base as f64 {
                next += 1; // 古すぎてデータが残っていない
                continue;
            }
            let colw = axis * fs / SWEEP_COLS as f64;
            let n = (((sg.len / axis) * SWEEP_COLS as f64).round() as usize).clamp(1, SWEEP_COLS);
            let freqs: Vec<f32> = (0..n)
                .map(|i| self.tr.mean(start + i as f64 * colw, start + (i + 1) as f64 * colw) as f32)
                .collect();
            // 区間の名前と位置(この区間に入る部分だけ)
            let odd = mode == Mode::Robot36 && self.tr.mean(t as f64 + (0.009 + 0.092) * fs, t as f64 + (0.009 + 0.0945) * fs) - self.fo_corr() > 1900.0;
            let parts: Vec<SweepPart> = line_parts(mode, odd)
                .into_iter()
                .filter_map(|(name, p0, plen)| {
                    let (a, b) = (p0.max(sg.off), (p0 + plen).min(sg.off + sg.len));
                    (b - a > 1e-6).then(|| SweepPart { x0: ((a - sg.off) / axis) as f32, x1: ((b - sg.off) / axis) as f32, name })
                })
                .collect();
            events.push(Event::Sweep { freqs, span_s: axis, color: sg.color, parts });
            next += 1;
        }
        self.sweep_cycle = Some((t, next));
    }

    /// リーダー・ブレーク・リーダーを探す。見つかって Vis に遷移したら true
    fn scan_leader(&mut self, events: &mut Vec<Event>) -> bool {
        let Some((t0, _)) = self.next_leader_pair(self.tr.total) else {
            return false;
        };
        self.state = State::Vis { t0 };
        events.push(Event::LeaderDetected);
        self.vis_status = VisStatus::Reading;
        true
    }

    /// limit(サンプル位置)までを調べて、次の「リーダー・ブレーク・リーダー」を返す。
    /// 戻り値 = (VISのスタートビットの位置, 短いほうのリーダーの長さ[s])
    fn next_leader_pair(&mut self, limit: usize) -> Option<(f64, f64)> {
        let fs = self.fs;
        // 判定は LEADER_WIN[s] の窓の平均周波数で行う(雑音に強くするため長めの窓)。
        // 窓が長いほど、ブレイク(1200Hz 10ms)や終端でラン(連続して1900Hzの区間)が早く切れる:
        //   窓の一部(割合 p)が 1200Hz に掛かると平均は 1900-700p なので、許容 LEADER_TOL[Hz] を超える
        //   p = TOL/700 のところで切れる。切れる位置は、本当の終端より (窓/2 - 窓*p) だけ早い。
        let w = LEADER_WIN * fs;
        let early = LEADER_WIN * (0.5 - LEADER_EDGE_FRAC);
        let min_run = (0.15 * fs) as usize;
        let max_dip = (0.003 * fs) as usize; // これより短い途切れ(雑音)はランの中に含める
        let half = (0.5 * w).ceil() as usize + 1;
        self.scan_pos = self.scan_pos.max(self.tr.base);
        while self.scan_pos < limit && self.scan_pos + half < self.tr.total {
            let i = self.scan_pos;
            self.scan_pos += 1;
            let a = i as f64 - 0.5 * w;
            let hit = (self.tr.mean(a, a + w) - 1900.0).abs() < LEADER_TOL && self.tr.coherence_1900(a, a + w) > LEADER_COH;
            if hit {
                self.dip_start = None;
                if self.run_start.is_none() {
                    self.run_start = Some(i);
                }
                continue;
            }
            let Some(s) = self.run_start else { continue };
            let miss = *self.dip_start.get_or_insert(i);
            if i - miss < max_dip {
                continue; // 短い途切れ。まだランは続いているかもしれない
            }
            // ランの終わり = 途切れの始まり
            self.run_start = None;
            self.dip_start = None;
            let end = miss;
            if end - s >= min_run {
                if let Some(p) = self.prev_run {
                    let gap = (s - p.1) as f64 / fs;
                    // ブレイク(10ms)は、窓が長いぶん見かけ上 約 窓-2*early だけ長くなる
                    if gap > 0.003 && gap < 0.030 + LEADER_WIN {
                        // このランは次の組の「リーダー1」になりうるので覚えておく
                        // (偽の組だった場合に、本物の組を取り逃がさないため)
                        self.prev_run = Some((s, end));
                        let shorter = (p.1 - p.0).min(end - s) as f64 / fs;
                        return Some((end as f64 + early * fs, shorter));
                    }
                }
                self.prev_run = Some((s, end));
            }
        }
        None
    }

    /// t0 から始まる VIS が、まちがいなく正しい形か(受信中の誤判定を防ぐため、厳しく調べる)
    fn is_clear_header(&self, t0: f64) -> bool {
        let fs = self.fs;
        let tone = |a: f64, f: f64| self.tr.tone_mag(t0 + (a + 0.005) * fs, t0 + (a + 0.025) * fs, f);
        // スタートビットとストップビットは 1200Hz
        let is_1200 = |a: f64| [1500.0, 1900.0, 2300.0].iter().all(|&f| tone(a, 1200.0) > tone(a, f));
        if !is_1200(0.0) || !is_1200(0.270) {
            return false;
        }
        let mut bits = [0u8; 8];
        for (k, bit) in bits.iter_mut().enumerate() {
            let a = 0.030 * (1.0 + k as f64);
            let (one, zero) = (tone(a, 1100.0), tone(a, 1300.0));
            if (one - zero).abs() / (one + zero + 1e-12) < NEW_VIS_CONF || one.max(zero) < tone(a, 1900.0) {
                return false;
            }
            *bit = (one > zero) as u8;
        }
        bits.iter().sum::<u8>() % 2 == 0 && Mode::from_vis(vis_of(&bits)).is_some()
    }

    /// limit までの同期パルス(1200Hz が 3〜25ms)の位置を記録する
    fn collect_pulses(&mut self, limit: usize) {
        let fs = self.fs;
        let h = 0.0008 * fs;
        let half = h.ceil() as usize + 1;
        self.pulse_scan = self.pulse_scan.max(self.tr.base);
        while self.pulse_scan < limit && self.pulse_scan + half < self.tr.total {
            let n = self.pulse_scan;
            self.pulse_scan += 1;
            let low = self.tr.mean(n as f64 - h, n as f64 + h) < 1350.0 + self.fo_est;
            match (low, self.pulse_low) {
                (true, None) => self.pulse_low = Some(n),
                (false, Some(start)) => {
                    self.pulse_low = None;
                    let len = (n - start) as f64 / fs;
                    if (0.003..0.025).contains(&len) {
                        self.pulses.push_back(start);
                        while self.pulses.len() > OTHER_INTERVALS + 1 {
                            self.pulses.pop_front();
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// 直近の同期パルスが、いまのモードとは明らかに違う周期で並んでいれば、そのモード
    fn other_mode(&self, cur: Mode) -> Option<Mode> {
        // いまのモードの同期が取れている間は、判定しない
        let recent: Vec<bool> = self.sync_hist.iter().rev().take(8).copied().collect();
        if recent.len() < 8 || recent.iter().filter(|&&f| f).count() > 3 {
            return None;
        }
        if self.pulses.len() <= OTHER_INTERVALS {
            return None;
        }
        let gaps: Vec<f64> = self.pulses.iter().zip(self.pulses.iter().skip(1)).map(|(a, b)| (b - a) as f64 / self.fs).collect();
        Mode::ALL.into_iter().find(|m| {
            let len = m.line_len();
            (len / cur.line_len() - 1.0).abs() > 0.03 && gaps.iter().all(|g| (g / len - 1.0).abs() < 0.01)
        })
    }

    /// 受信中の監視。新しいヘッダや別モードがあれば中断して Some(進んだか) を返す
    fn watch_other(&mut self, mode: Mode, n: usize, limit: usize, events: &mut Vec<Event>) -> Option<bool> {
        while self.new_header.is_none() {
            let Some((t0, shorter)) = self.next_leader_pair(limit) else { break };
            if shorter >= NEW_LEADER_MIN {
                // 画像の中の一様な灰色も 1900Hz なので、VISまで確かめる
                if (self.tr.total as f64) < t0 + 0.305 * self.fs {
                    self.new_header = Some(t0);
                } else if self.is_clear_header(t0) {
                    self.new_header = Some(t0);
                }
            }
        }
        if let Some(t0) = self.new_header {
            if (self.tr.total as f64) < t0 + 0.305 * self.fs {
                return Some(false); // VISがそろうまで待つ
            }
            self.new_header = None;
            if self.is_clear_header(t0) {
                self.abort(n, AbortReason::NewHeader, events);
                // 新しい画像を、そのまま受信する
                self.scan_pos = t0 as usize;
                self.state = State::Vis { t0 };
                events.push(Event::LeaderDetected);
                self.vis_status = VisStatus::Reading;
                return Some(true);
            }
        }
        self.collect_pulses(limit);
        if let Some(other) = self.other_mode(mode) {
            self.abort(n, AbortReason::OtherMode(other), events);
            return Some(true);
        }
        None
    }

    fn abort(&mut self, lines: usize, reason: AbortReason, events: &mut Vec<Event>) {
        self.flush_robot36(events);
        events.push(Event::ImageAborted { lines, reason });
        self.back_to_idle();
    }

    /// VISを読む。データが揃うまでは false を返して待つ
    fn read_vis(&mut self, t0: f64, events: &mut Vec<Event>) -> bool {
        let fs = self.fs;
        if (self.tr.total as f64) < t0 + 0.305 * fs {
            return false;
        }
        let m = |a: f64, b: f64| self.tr.mean(t0 + a * fs, t0 + b * fs);
        // ビットの判定は、窓(20ms)に含まれるトーンの強さの比較(整合フィルタ)。
        // 平均周波数より雑音に強い(平均は雑音が多いほど 1900Hz 寄りにずれる)
        let tone = |a: f64, b: f64, f: f64| self.tr.tone_mag(t0 + a * fs, t0 + b * fs, f);

        let start_f = m(0.0075, 0.0225);
        let e12 = tone(0.005, 0.025, 1200.0).max(tone(0.005, 0.025, 1100.0)).max(tone(0.005, 0.025, 1300.0));
        let start_ok = [1500.0, 1900.0, 2300.0].iter().all(|&f| e12 > tone(0.005, 0.025, f));
        let mut bits = [0u8; 8];
        let mut conf = [0f64; 8];
        let mut bit_f = Vec::with_capacity(8);
        for k in 0..8 {
            let b = 0.030 * (1.0 + k as f64);
            let fq = m(b + 0.0075, b + 0.0225);
            bit_f.push(fq.round() as i32);
            let (a, c) = (tone(b + 0.005, b + 0.025, 1100.0), tone(b + 0.005, b + 0.025, 1300.0));
            bits[k] = (a > c) as u8;
            // ソフト判定: どちらがどれだけ優勢だったか(0 = 五分五分、1 = 片方だけ)
            conf[k] = (a - c).abs() / (a + c + 1e-12);
        }
        let mut vis = vis_of(&bits);
        let mut ones: u8 = bits.iter().sum();
        let mut flipped = 0u8;
        let cfg = self.front.config();
        if cfg.vis_soft && start_ok {
            let sel = self.selected;
            let ok = |v: u8| Mode::from_vis(v).map_or(false, |md| sel.map_or(true, |s| s == md));
            if !(ones % 2 == 0 && ok(vis)) {
                if let Some((v2, n)) = soft_fix(&bits, &conf, cfg.vis_threshold(), ones % 2 == 0, &ok) {
                    vis = v2;
                    flipped = n;
                    // 訂正後は、パリティが合う(偶数)ので ones を偶数にそろえる
                    ones = ones.wrapping_add(if n == 1 { 1 } else { 0 });
                }
            }
        }

        let reject = |reason: String, events: &mut Vec<Event>| {
            let detail = format!("開始ビット {:.0}Hz / 各ビット {:?}", start_f, bit_f);
            events.push(Event::VisRejected { vis, reason, detail });
        };

        // ソフト判定オンのときは、スタートビットが雑音で崩れていても、読んだコードがそのまま
        // 「パリティ一致 + 対応モードあり」なら受け入れる(符号全体の整合性で確かめる)
        let start_pass = start_ok || (cfg.vis_soft && flipped == 0 && ones % 2 == 0 && Mode::from_vis(vis).is_some());
        if !start_pass {
            reject("スタートビット不正".into(), events);
            self.state = State::Idle;
        } else if ones % 2 != 0 {
            reject("パリティ不正".into(), events);
            self.state = State::Idle;
        } else {
            match Mode::from_vis(vis) {
                None => {
                    reject("未対応のモード".into(), events);
                    self.state = State::Idle;
                }
                Some(mode) if self.selected.is_some_and(|s| s != mode) => {
                    let sel = self.selected.unwrap();
                    reject(format!("選択中の {} と違う ({})", sel.name(), mode.name()), events);
                    self.state = State::Idle;
                }
                Some(mode) => {
                    self.vis_status = if flipped > 0 { VisStatus::Corrected(flipped) } else { VisStatus::Confirmed };
                    self.sync_hist.clear();
                    self.resid_ms.clear();
                    self.missed_total = 0;
                    self.conf_ema = 0.0;
                    self.per_now = mode.line_len() * fs;
                    self.mon_mode = Some(mode);
                    self.fo_est = 0.0;
                    self.fo_n = 0;
                    self.measure_freq_offset(t0);
                    events.push(Event::ImageStart { mode });
                    self.r36_pending = None;
                    self.r36_cr = vec![128; 160];
                    self.r36_cb = vec![128; 160];
                    let t_img = t0 + 0.300 * fs; // VIS(スタート+データ+パリティ+ストップ) = 300ms
                    let exp_end = match mode {
                        // Scottie は同期が行の途中(B と R の間)。画像先頭に追加の同期があるか
                        // どうかで±12ms ずれるので、中間にずらして許容幅を広く取る
                        Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => {
                            t_img + (2.0 * mode.scan() + 0.012 + 0.006) * fs
                        }
                        _ => t_img + mode.sync_len() * fs,
                    };
                    self.state = State::Image { mode, n: 0, exp_end, per: mode.line_len() * fs, missed: 0 };
                    // 受信中の監視は、画像の始まりから
                    self.scan_pos = t_img as usize;
                    self.run_start = None;
                    self.dip_start = None;
                    self.prev_run = None;
                    self.new_header = None;
                    self.pulse_scan = t_img as usize;
                    self.pulse_low = None;
                    self.pulses.clear();
                    self.purity.clear();
                    self.lost = 0;
                }
            }
        }
        if matches!(self.state, State::Idle) {
            self.vis_status = VisStatus::Rejected;
        }
        true
    }

    /// 1回ぶんの同期周期のデータが揃っていればデコードして true
    fn step_line(&mut self, events: &mut Vec<Event>) -> bool {
        let State::Image { mode, n, exp_end, per, missed } = self.state else {
            return false;
        };
        let fs = self.fs;
        // 最初の同期は、VISの終わり(= 画像の始まり)から予想できる。直前のVISのストップビットも
        // 1200Hz なので、探す範囲を広げると、その途中を同期の終端と取り違えやすい(特に雑音が多いとき)。
        // Scottie は画像の先頭に同期があるかどうかで±12msずれるので、そこだけ広く取る
        let first_tol = match mode {
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => 0.020,
            _ => FIRST_SYNC_TOL,
        };
        let tol = if n == 0 { first_tol } else { 0.003 } * fs;
        let need = exp_end + tol + (mode.after_sync() + 0.002) * fs;
        if (self.tr.total as f64) < need {
            return false;
        }
        if self.rules.other_signal {
            if let Some(progressed) = self.watch_other(mode, n, need as usize, events) {
                return progressed;
            }
        }

        // 測った同期位置を、予想(前の行 + 1行の長さ)と混ぜて滑らかにする。
        // 雑音で同期が少しぶれても、行ごとの位置は揺れない。1行の長さも追従する(サウンドカードのクロック差)
        let (e, per, found) = match self.tr.find_sync(exp_end - tol, exp_end + tol, &self.sync_ref) {
            Some((meas, score)) => {
                // 見本との相関の低下 = 雑音の多さ。画素を平均する幅を決めるのに使う
                self.noise = if n == 0 { 1.0 - score } else { 0.9 * self.noise + 0.1 * (1.0 - score) };
                self.conf_ema = if n == 0 { score } else { 0.8 * self.conf_ema + 0.2 * score };
                self.last_score = score;
                if n == 0 {
                    (meas, per, true)
                } else {
                    let resid = meas - exp_end;
                    push_cap(&mut self.resid_ms, resid / fs * 1000.0);
                    let far = resid.abs() > 0.0005 * fs;
                    let alpha = if far { PLL_ALPHA_FAR } else { PLL_ALPHA };
                    let beta = if far { 0.0 } else { PLL_BETA };
                    // 信頼度に応じた追従: 同期が弱いほど測定値を信用せず、予測値を保つ
                    let cfg = self.front.config();
                    let k = if cfg.pll_adapt { cfg.pll_factor(score) } else { 1.0 };
                    (exp_end + alpha * k * resid, per + beta * k * resid, true)
                }
            }
            None => {
                self.noise = 0.9 * self.noise + 0.1 * 0.6;
                self.conf_ema *= 0.8;
                (exp_end, per, false)
            }
        };
        push_cap(&mut self.sync_hist, found);
        // 途絶の判定は found を使わない。受信機のノイズでも、相関の最大値はしきい値を超えることがあるため。
        // 同期パルスのあるはずの区間が、実際に 1200Hz の単一トーンになっているかを調べる
        let purity = self.tr.tone_purity(e - (mode.sync_len() - 0.0005) * fs, e - 0.0005 * fs, 1200.0 + self.fo_est);
        self.purity.push_back(purity);
        while self.purity.len() > 4 {
            self.purity.pop_front();
        }
        let mean = self.purity.iter().sum::<f64>() / self.purity.len() as f64;
        self.lost = if purity >= SYNC_PURITY && mean >= SYNC_PURITY { 0 } else { self.lost + 1 };
        self.per_now = per;
        if !found {
            self.missed_total += 1;
        }
        let missed = if found { 0 } else { missed + 1 };

        // 信頼度PLLがオンなら、同期が見つからない行も、予測位置で受信を続ける(打ち切らない)
        let hold = self.front.config().pll_adapt;
        if found || missed <= 2 || hold {
            self.decode_line(mode, n, e, events);
        }

        let lost = self.rules.sync_loss_s.is_some_and(|s| self.lost > 0 && self.lost as f64 * per >= s as f64 * fs);
        if lost {
            self.abort(n + 1, AbortReason::SyncLost, events);
        } else if n + 1 >= mode.syncs() {
            self.flush_robot36(events);
            events.push(Event::ImageDone);
            self.back_to_idle();
        } else {
            self.state = State::Image { mode, n: n + 1, exp_end: e + per, per, missed };
        }
        true
    }

    /// リーダー音(1900Hz・300ms)の実測周波数から、周波数ずれ(受信機のチューニングずれ)を見積もる。
    /// t0 = VIS のスタートビットの始まり。その直前の 2つめのリーダーの中ほどの平均周波数 − 1900Hz。
    /// 同期パルス(1200Hz・数ms)より長く安定しているので、見積もりが偏りにくい
    /// (実際の音声で、同期パルスからは約90Hz偏って測れた)。±300Hz を超えるものは捨てる
    fn measure_freq_offset(&mut self, t0: f64) {
        let fs = self.fs;
        let f = self.tr.mean(t0 - 0.27 * fs, t0 - 0.03 * fs);
        let off = f - 1900.0;
        if off.is_finite() && off.abs() <= 300.0 {
            self.fo_est = off;
            self.fo_n = 1;
        }
    }

    /// 画素の周波数から引く補正量[Hz]
    fn fo_corr(&self) -> f64 {
        let c = self.front.config();
        // 8Hz 未満は、測定のゆらぎとみなして補正しない
        if c.fo && self.fo_est.abs() >= 8.0 {
            self.fo_est * c.fo_amt.clamp(0.0, 1.0) as f64
        } else {
            0.0
        }
    }

    /// start(サンプル位置)から dur[s] の区間を npx 画素に分けて 0..255 にする
    fn scan(&self, start: f64, dur: f64, npx: usize) -> Vec<u8> {
        let px = dur * self.fs / npx as f64;
        let hw = self.pixel_half_width();
        let corr = self.fo_corr();
        (0..npx)
            .map(|x| {
                let c = start + (x as f64 + 0.5) * px;
                let f = self.tr.mean(c - hw * px, c + hw * px) - corr;
                ((f - 1500.0) / 800.0 * 255.0).clamp(0.0, 255.0) as u8
            })
            .collect()
    }

    /// e = 同期パルス終端のサンプル位置
    fn decode_line(&mut self, mode: Mode, n: usize, e: f64, events: &mut Vec<Event>) {
        let fs = self.fs;
        let w = mode.width();
        match mode {
            Mode::MartinM1 | Mode::MartinM2 => {
                // 同期 → 区切り → G → 区切り → B → 区切り → R → 区切り
                let s = mode.scan();
                let g0 = e + MARTIN_SEP * fs;
                let chans = [
                    self.scan(g0, s, w),
                    self.scan(g0 + (s + MARTIN_SEP) * fs, s, w),
                    self.scan(g0 + 2.0 * (s + MARTIN_SEP) * fs, s, w),
                ];
                events.push(rgb_event(n, &chans[2], &chans[0], &chans[1]));
            }
            Mode::ScottieS1 | Mode::ScottieS2 | Mode::ScottieDx => {
                // 区切り → G → 区切り → B → 同期 → 区切り → R。同期は行の途中にある
                let s = mode.scan();
                let b0 = e - (SCOTTIE_SYNC + s) * fs;
                let g0 = b0 - (SCOTTIE_SEP + s) * fs;
                let r0 = e + SCOTTIE_SEP * fs;
                let g = self.scan(g0, s, w);
                let b = self.scan(b0, s, w);
                let r = self.scan(r0, s, w);
                events.push(rgb_event(n, &r, &g, &b));
            }
            Mode::Robot36 => {
                // 同期9 → 区切り3 → Y(88) → 区切り4.5(偶数行1500Hz/奇数行2300Hz) → 区切り1.5 → 色差(44)
                let yrow = self.scan(e + 0.003 * fs, 0.088, w);
                let sep = self.tr.mean(e + 0.092 * fs, e + 0.0945 * fs) - self.fo_corr();
                let odd = sep > 1900.0;
                let c = self.scan(e + 0.097 * fs, 0.044, w / 2);
                if !odd {
                    // 偶数行: R-Y。前の偶数行が残っていたら(奇数行を取り逃がした)先に出力
                    self.flush_robot36(events);
                    self.r36_cr = c;
                    self.r36_pending = Some((n, yrow));
                } else {
                    // 奇数行: B-Y。保留中の偶数行とあわせて2行を出力
                    self.r36_cb = c;
                    self.flush_robot36(events);
                    events.push(ycc_event(n, &yrow, &self.r36_cr, &self.r36_cb));
                }
            }
            Mode::Robot72 => {
                // 同期9 → 区切り3 → Y(138) → 4.5+1.5 → R-Y(69) → 4.5+1.5 → B-Y(69)
                let yrow = self.scan(e + 0.003 * fs, 0.138, w);
                let cr = self.scan(e + 0.147 * fs, 0.069, w / 2);
                let cb = self.scan(e + 0.222 * fs, 0.069, w / 2);
                events.push(ycc_event(n, &yrow, &cr, &cb));
            }
            Mode::Pd120 | Mode::Pd180 => {
                // 同期20 → 区切り2.08 → Y(偶数行) → R-Y → B-Y → Y(奇数行)。色差は2行で共有
                let s = mode.scan();
                let y0 = e + PD_PORCH * fs;
                let ye = self.scan(y0, s, w);
                let cr = self.scan(y0 + s * fs, s, w);
                let cb = self.scan(y0 + 2.0 * s * fs, s, w);
                let yo = self.scan(y0 + 3.0 * s * fs, s, w);
                events.push(ycc_event(2 * n, &ye, &cr, &cb));
                events.push(ycc_event(2 * n + 1, &yo, &cr, &cb));
            }
        }
    }

    /// Robot 36 の保留中の偶数行を、手元の色差で出力する
    fn flush_robot36(&mut self, events: &mut Vec<Event>) {
        if let Some((y, yrow)) = self.r36_pending.take() {
            events.push(ycc_event(y, &yrow, &self.r36_cr, &self.r36_cb));
        }
    }

    fn back_to_idle(&mut self) {
        self.state = State::Idle;
        self.scan_pos = self.tr.total;
        self.run_start = None;
        self.dip_start = None;
        self.prev_run = None;
    }

    /// 古いデータを捨てる(長時間の連続受信でメモリが増えないように)
    fn trim(&mut self) {
        if (self.tr.total - self.tr.base) as f64 <= 10.0 * self.fs {
            return;
        }
        let keep = match self.state {
            State::Idle => self.scan_pos as f64,
            State::Vis { t0 } => t0,
            State::Image { exp_end, .. } => exp_end,
        };
        self.tr.trim((keep - 2.0 * self.fs).max(0.0) as usize);
    }
}

/// 直近32件だけ残す
fn push_cap<T>(q: &mut VecDeque<T>, v: T) {
    q.push_back(v);
    while q.len() > 32 {
        q.pop_front();
    }
}

fn rgb_event(y: usize, r: &[u8], g: &[u8], b: &[u8]) -> Event {
    let mut rgb = Vec::with_capacity(r.len() * 3);
    for x in 0..r.len() {
        rgb.extend_from_slice(&[r[x], g[x], b[x]]);
    }
    Event::Line { y, rgb }
}

/// 輝度 + 色差(幅は Y の半分でもよい) → RGB。ITU-R BT.601(Y=16..235)の逆変換
fn ycc_event(y: usize, yrow: &[u8], cr: &[u8], cb: &[u8]) -> Event {
    let step = yrow.len() / cr.len();
    let mut rgb = Vec::with_capacity(yrow.len() * 3);
    for x in 0..yrow.len() {
        let y_ = yrow[x] as f32 - 16.0;
        let v = cr[x / step] as f32 - 128.0; // R-Y
        let u = cb[x / step] as f32 - 128.0; // B-Y
        let r = (298.082 * y_ + 408.583 * v) / 256.0;
        let g = (298.082 * y_ - 100.291 * u - 208.120 * v) / 256.0;
        let b = (298.082 * y_ + 516.412 * u) / 256.0;
        rgb.extend_from_slice(&[r.clamp(0.0, 255.0) as u8, g.clamp(0.0, 255.0) as u8, b.clamp(0.0, 255.0) as u8]);
    }
    Event::Line { y, rgb }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vis_codes_round_trip_and_are_unique() {
        for m in Mode::ALL {
            assert_eq!(Mode::from_vis(m.vis()), Some(m));
        }
        assert_eq!(Mode::from_vis(0), None);
    }

    #[test]
    fn line_times_match_published_values() {
        let ms = |m: Mode| m.line_len() * 1000.0;
        assert!((ms(Mode::MartinM1) - 446.446).abs() < 0.01);
        assert!((ms(Mode::MartinM2) - 226.798).abs() < 0.01);
        assert!((ms(Mode::ScottieS2) - 277.692).abs() < 0.01);
        assert!((ms(Mode::ScottieDx) - 1050.3).abs() < 0.01);
        assert!((ms(Mode::Pd120) - 508.48).abs() < 0.01);
        assert!((ms(Mode::Pd180) - 754.24).abs() < 0.01);
    }

    #[test]
    fn ycc_black_white_gray() {
        let px = |y: u8| match ycc_event(0, &[y], &[128], &[128]) {
            Event::Line { rgb, .. } => rgb,
            _ => unreachable!(),
        };
        assert_eq!(px(16), vec![0, 0, 0]); // Y=16 は黒
        let w = px(235);
        assert!(w.iter().all(|&v| v >= 254)); // Y=235 は白
        let g = px(126);
        assert!(g.iter().all(|&v| (126..=130).contains(&v))); // 中間
    }
}
