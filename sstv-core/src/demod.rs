//! FM 復調(直交検波)。入力音声 → 瞬時周波数[Hz]

use std::f32::consts::TAU as TAU32;
use std::f64::consts::TAU;

pub const CENTER_HZ: f32 = 1900.0;
const LPF_HZ: f32 = 1000.0;

struct Biquad {
    b0: f32,
    b1: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Biquad {
    fn lowpass(fs: f32, fc: f32, q: f32) -> Self {
        let w0 = TAU32 * fc / fs;
        let (s, c) = w0.sin_cos();
        let alpha = s / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self {
            b0: (1.0 - c) / 2.0 / a0,
            b1: (1.0 - c) / a0,
            b2: (1.0 - c) / 2.0 / a0,
            a1: -2.0 * c / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn process(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// 4次バターワースLPF(2段カスケード)
fn lpf4(fs: f32) -> [Biquad; 2] {
    [
        Biquad::lowpass(fs, LPF_HZ, 0.5412),
        Biquad::lowpass(fs, LPF_HZ, 1.3066),
    ]
}

pub struct FmDemod {
    fs: f32,
    phase: f64,
    step: f64,
    i_lp: [Biquad; 2],
    q_lp: [Biquad; 2],
    prev_i: f32,
    prev_q: f32,
}

impl FmDemod {
    pub fn new(fs: f32) -> Self {
        Self {
            fs,
            phase: 0.0,
            step: TAU * CENTER_HZ as f64 / fs as f64,
            i_lp: lpf4(fs),
            q_lp: lpf4(fs),
            prev_i: 0.0,
            prev_q: 0.0,
        }
    }

    /// 1サンプル入力 → (cross, dot, i, q)。(i, q) = 1900Hz を中心にした複素ベースバンド。
    /// cross/dot = 前サンプルとの複素積 z[n]·conj(z[n-1]) の虚部・実部。
    /// 位相の進み = atan2(cross, dot)。大きさ(信号の強さ)を含むので、区間で足し合わせてから
    /// atan2 すれば、弱い(雑音に埋もれた)サンプルは自然に軽く扱われる(振幅で重み付けした平均周波数)
    pub fn process_full(&mut self, x: f32) -> (f32, f32, f32, f32) {
        let (s, c) = self.phase.sin_cos();
        self.phase = (self.phase + self.step) % TAU;

        let mut i = x * c as f32;
        let mut q = -x * s as f32;
        for f in self.i_lp.iter_mut() {
            i = f.process(i);
        }
        for f in self.q_lp.iter_mut() {
            q = f.process(q);
        }

        let cross = q * self.prev_i - i * self.prev_q;
        let dot = i * self.prev_i + q * self.prev_q;
        self.prev_i = i;
        self.prev_q = q;
        (cross, dot, i, q)
    }

    /// 位相の進み(cross, dot の合計でもよい) → 周波数[Hz]
    pub fn to_hz(&self, cross: f64, dot: f64) -> f64 {
        to_hz(cross, dot, self.fs as f64)
    }

    /// 1サンプル入力 → 瞬時周波数[Hz]
    pub fn process(&mut self, x: f32) -> f32 {
        let (cross, dot, _, _) = self.process_full(x);
        to_hz(cross as f64, dot as f64, self.fs as f64) as f32
    }
}

/// (cross, dot) の合計 → 周波数[Hz]
pub fn to_hz(cross: f64, dot: f64, fs: f64) -> f64 {
    (CENTER_HZ as f64 + cross.atan2(dot) * fs / std::f64::consts::TAU).clamp(800.0, 2800.0)
}

pub fn demodulate(samples: &[f32], fs: f32) -> Vec<f32> {
    let mut d = FmDemod::new(fs);
    samples.iter().map(|&x| d.process(x)).collect()
}
