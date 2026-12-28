//! 弱い信号・妨害波に強くするための補助処理の設定と、入力側のフィルタ(DC除去・LMSノッチ)。
//!
//! 各手法は「オン/オフ」と「効かせ具合(0.0〜1.0)」を持つ。効かせ具合の意味:
//!  - dc_amt  : 大きいほどDC除去のカットオフが高い(20〜300Hz)
//!  - lms_amt : 大きいほど妨害波を素早く学習する。学習は受信待機中だけ(画像の受信中は凍結)。
//!              妨害波は、リーダーが来る数秒前から出ている必要がある
//!  - vis_amt : 大きいほど自信のないビットを積極的に訂正する
//!  - pll_amt : 大きいほど「同期が弱いときは動かない」判定が厳しい(慎重)
//!  - avg_amt : 大きいほど、雑音が多いときに画素の積算窓を広げ、保存時の平滑化も強くする
//!  - fo_amt  : 周波数ずれ(リーダー音の実測 − 1900Hz)を、画素の周波数から引く割合
//!
//! pll_adapt がオンのときは、同期が見つからなくなっても、予測した位置で最後の行まで受信を続ける

/// 補助処理の設定。受信中でも変更できる
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DspConfig {
    pub dc: bool,
    pub dc_amt: f32,
    pub lms: bool,
    pub lms_amt: f32,
    pub vis_soft: bool,
    pub vis_amt: f32,
    pub pll_adapt: bool,
    pub pll_amt: f32,
    /// 画素ごとの積算(平均)の幅と、保存時の平滑化。雑音が多いときだけ効く
    pub avg: bool,
    pub avg_amt: f32,
    /// 周波数ずれの補正: リーダー音の実測周波数と 1900Hz の差(受信機のチューニングずれ)を、画素の周波数から引く。
    /// fo_amt = 補正の割合(0 = しない、1 = 検出したずれの全部)
    pub fo: bool,
    pub fo_amt: f32,
}

impl Default for DspConfig {
    fn default() -> Self {
        Self { dc: true, dc_amt: 0.3, lms: false, lms_amt: 0.3, vis_soft: true, vis_amt: 0.5, pll_adapt: true, pll_amt: 0.5, avg: true, avg_amt: 0.5, fo: true, fo_amt: 1.0 }
    }
}

impl DspConfig {
    /// すべてオフ(従来どおりの動作)
    pub fn off() -> Self {
        Self { dc: false, lms: false, vis_soft: false, pll_adapt: false, avg: false, fo: false, ..Self::default() }
    }

    /// DC除去のカットオフ[Hz]
    pub fn dc_cutoff_hz(&self) -> f32 {
        20.0 + 280.0 * self.dc_amt.clamp(0.0, 1.0)
    }

    /// LMS の適応速度 μ(正規化LMS)。0.0002 〜 0.01 を対数で
    pub fn lms_mu(&self) -> f32 {
        2e-4 * 50f32.powf(self.lms_amt.clamp(0.0, 1.0))
    }

    /// VISのビットを「訂正してよい」自信の上限(0..1 の差分比)。これより自信のないビットだけ反転を試す
    pub fn vis_threshold(&self) -> f64 {
        0.15 + 0.45 * self.vis_amt.clamp(0.0, 1.0) as f64
    }

    /// 画素の積算窓(半幅・画素幅に対する割合)の、雑音が多いときの上限
    pub fn avg_hw_noisy(&self, base: f64) -> f64 {
        if self.avg {
            base + (2.0 - base) * self.avg_amt.clamp(0.0, 1.0) as f64
        } else {
            base
        }
    }

    /// 同期の相関値(0..1) → PLL の追従率の倍率(0..1)。
    /// 高い=1(通常の追従)、中程度=途中(ゆっくり)、低い=0(予測値を維持)
    pub fn pll_factor(&self, score: f64) -> f64 {
        let s = self.pll_amt.clamp(0.0, 1.0) as f64;
        let lo = 0.50 + 0.30 * s;
        let hi = lo + 0.15;
        ((score - lo) / (hi - lo)).clamp(0.0, 1.0)
    }
}

/// DC除去: y[n] = x[n] - x[n-1] + a*y[n-1]
struct DcBlock {
    x1: f32,
    y1: f32,
}

impl DcBlock {
    fn process(&mut self, x: f32, a: f32) -> f32 {
        let y = x - self.x1 + a * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

const LMS_TAPS: usize = 32;
const LMS_DELAY_S: f32 = 0.003;

/// 適応ノッチ(適応ライン・エンハンサの引き算版)。
/// 少し前(3ms前)の入力から現在の入力を予測する。何秒も居座るビート音のような「予測できる成分」は
/// 予測できるので引き算で消え、SSTV の画像信号(3ms も経てば別の周波数)は予測できないので残る。
/// 係数の更新が遅い(μが小さい)ほど、短いトーン(リーダー・同期)を巻き込まない
struct LmsNotch {
    w: [f32; LMS_TAPS],
    buf: Vec<f32>,
    pos: usize,
    delay: usize,
    power: f32,
    /// true の間は係数を更新しない(リーダー・VIS・画像のトーンを学習して消してしまわないため)
    hold: bool,
    /// 学習中の係数を 0.25秒ごとに控える。リーダーが来て凍結するとき、リーダーを学習してしまった分を捨てて、控えに戻す
    snap_a: [f32; LMS_TAPS],
    snap_b: [f32; LMS_TAPS],
    snap_every: usize,
    since_snap: usize,
}

impl LmsNotch {
    fn new(fs: f32) -> Self {
        let delay = ((LMS_DELAY_S * fs).round() as usize).max(8);
        Self { w: [0.0; LMS_TAPS], buf: vec![0.0; delay + LMS_TAPS + 1], pos: 0, delay, power: 0.0, hold: false, snap_a: [0.0; LMS_TAPS], snap_b: [0.0; LMS_TAPS], snap_every: (0.25 * fs) as usize, since_snap: 0 }
    }

    fn at(&self, back: usize) -> f32 {
        // back = 0 が直前の入力
        let n = self.buf.len();
        self.buf[(self.pos + n - 1 - back) % n]
    }

    fn process(&mut self, x: f32, mu: f32) -> f32 {
        let mut y = 0.0f32;
        for k in 0..LMS_TAPS {
            y += self.w[k] * self.at(self.delay + k - 1);
        }
        let e = x - y;
        if !self.hold {
            self.since_snap += 1;
            if self.since_snap >= self.snap_every {
                self.since_snap = 0;
                self.snap_a = self.snap_b;
                self.snap_b = self.w;
            }
            let g = mu * e / (self.power + 1e-6);
            for k in 0..LMS_TAPS {
                let u = self.at(self.delay + k - 1);
                self.w[k] = self.w[k] * 0.99999 + g * u;
            }
        }
        // 入力を履歴へ入れて、タップ窓の電力を計算し直す
        let n = self.buf.len();
        self.buf[self.pos] = x;
        self.pos = (self.pos + 1) % n;
        self.power = (0..LMS_TAPS).map(|k| self.at(self.delay + k - 1).powi(2)).sum();
        e
    }

    fn reset(&mut self) {
        self.w = [0.0; LMS_TAPS];
        self.snap_a = [0.0; LMS_TAPS];
        self.snap_b = [0.0; LMS_TAPS];
        self.buf.iter_mut().for_each(|v| *v = 0.0);
        self.power = 0.0;
    }
}

/// 入力側の処理(復調の前): DC除去 → LMSノッチ
pub struct Front {
    fs: f32,
    cfg: DspConfig,
    dc: DcBlock,
    lms: LmsNotch,
}

impl Front {
    pub fn new(fs: f32, cfg: DspConfig) -> Self {
        Self { fs, cfg, dc: DcBlock { x1: 0.0, y1: 0.0 }, lms: LmsNotch::new(fs) }
    }

    /// LMSの係数更新を止める/再開する(リーダー〜VISの間は止める)
    pub fn set_lms_hold(&mut self, hold: bool) {
        if hold && !self.lms.hold {
            // 凍結に入る = リーダーが来た。リーダーを学習する前の係数(0.25〜0.5秒前の控え)に戻す
            self.lms.w = self.lms.snap_a;
        }
        self.lms.hold = hold;
    }

    pub fn config(&self) -> DspConfig {
        self.cfg
    }

    pub fn set_config(&mut self, cfg: DspConfig) {
        // オンにした瞬間は、古い状態を引きずらない
        if cfg.dc && !self.cfg.dc {
            self.dc = DcBlock { x1: 0.0, y1: 0.0 };
        }
        if cfg.lms && !self.cfg.lms {
            self.lms.reset();
        }
        self.cfg = cfg;
    }

    pub fn process(&mut self, x: f32) -> f32 {
        let mut v = x;
        if self.cfg.dc {
            let a = 1.0 - std::f32::consts::TAU * self.cfg.dc_cutoff_hz() / self.fs;
            v = self.dc.process(v, a.clamp(0.9, 0.99999));
        }
        if self.cfg.lms {
            v = self.lms.process(v, self.cfg.lms_mu());
        }
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::TAU;

    #[test]
    fn dc_is_removed_and_tone_kept() {
        let fs = 48000.0;
        let mut f = Front::new(fs, DspConfig { dc: true, ..DspConfig::off() });
        let out: Vec<f32> = (0..48000).map(|n| 0.5 + 0.3 * (TAU * 1900.0 * n as f32 / fs).sin()).map(|x| f.process(x)).collect();
        let tail = &out[24000..];
        let mean = tail.iter().sum::<f32>() / tail.len() as f32;
        let amp = tail.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(mean.abs() < 0.01, "{mean}");
        assert!((amp - 0.3).abs() < 0.03, "{amp}");
    }

    #[test]
    fn lms_cancels_steady_tone_but_not_changing_signal() {
        let fs = 48000.0;
        let cfg = DspConfig { lms: true, lms_amt: 0.8, ..DspConfig::off() };
        let mut f = Front::new(fs, cfg);
        let p = |v: &[f32]| v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32;
        // 3秒の定常ビート音(1000Hz)
        let beat: Vec<f32> = (0..144000).map(|n| 0.3 * (TAU * 1000.0 * n as f32 / fs).sin()).collect();
        let out: Vec<f32> = beat.iter().map(|&x| f.process(x)).collect();
        assert!(p(&out[120000..]) < p(&beat[120000..]) * 0.1, "定常音が10dB以上は減る");
        // 周波数が10msごとに変わる信号(画像信号の代わり)は、あまり減らない
        let mut f = Front::new(fs, cfg);
        let mut ph = 0.0f32;
        let sig: Vec<f32> = (0..144000)
            .map(|n| {
                let fr = 1500.0 + 100.0 * (((n / 480) * 7) % 8) as f32;
                ph += TAU * fr / fs;
                0.3 * ph.sin()
            })
            .collect();
        let out: Vec<f32> = sig.iter().map(|&x| f.process(x)).collect();
        assert!(p(&out[120000..]) > p(&sig[120000..]) * 0.5);
    }
}
