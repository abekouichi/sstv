//! 設定(メニュー/設定で指定する保存先など)。カレントフォルダの settings.json に保存する。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sstv_core::DspConfig;

/// 文字入力の履歴の件数(4か所それぞれ)
pub const HISTORY_LEN: usize = 10;

/// 受信の補助処理(ノイズ対策)のオン/オフと効かせ具合。sstv_core::DspConfig と同じ内容
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(default)]
pub struct DspSettings {
    pub dc: bool,
    pub dc_amt: f32,
    pub lms: bool,
    pub lms_amt: f32,
    pub vis_soft: bool,
    pub vis_amt: f32,
    pub pll_adapt: bool,
    pub pll_amt: f32,
    pub avg: bool,
    pub avg_amt: f32,
    pub fo: bool,
    pub fo_amt: f32,
}

impl Default for DspSettings {
    fn default() -> Self {
        DspConfig::default().into()
    }
}

impl From<DspConfig> for DspSettings {
    fn from(c: DspConfig) -> Self {
        Self { dc: c.dc, dc_amt: c.dc_amt, lms: c.lms, lms_amt: c.lms_amt, vis_soft: c.vis_soft, vis_amt: c.vis_amt, pll_adapt: c.pll_adapt, pll_amt: c.pll_amt, avg: c.avg, avg_amt: c.avg_amt, fo: c.fo, fo_amt: c.fo_amt }
    }
}

impl From<DspSettings> for DspConfig {
    fn from(s: DspSettings) -> Self {
        let c = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.5 };
        Self { dc: s.dc, dc_amt: c(s.dc_amt), lms: s.lms, lms_amt: c(s.lms_amt), vis_soft: s.vis_soft, vis_amt: c(s.vis_amt), pll_adapt: s.pll_adapt, pll_amt: c(s.pll_amt), avg: s.avg, avg_amt: c(s.avg_amt), fo: s.fo, fo_amt: c(s.fo_amt) }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// 受信した画像の自動保存先
    pub save_dir: String,
    /// 受信画像の保存形式: "jpg" または "png"
    pub image_format: String,
    /// 送信するテンプレート画像のフォルダ
    pub template_dir: String,
    /// 送信画像に植え込む文字の履歴(左上・右上・左下・右下の順、新しい順)
    pub text_history: Vec<Vec<String>>,
    /// 弱い(雑音の多い)信号で受信した画像に、ノイズ低減をかけてから保存する。きれいな画像には何もしない
    pub denoise: bool,
    /// 受信した音声を、画像と同じ名前のwavで保存するか
    pub save_audio: bool,
    /// 受信の中断: 途中のリーダー受信や、明らかに違うモードの受信
    pub abort_other: bool,
    /// 受信の中断: 同期信号の連続途絶と、その秒数
    pub abort_sync: bool,
    pub abort_sync_secs: u32,
    /// 受信の入力レベル(スライダーの位置 0..1。0.5 = 0 dB、±20 dB)
    pub rx_level: f32,
    /// 送信の出力レベル(0..1 = 0〜100%)
    pub tx_level: f32,
    /// モニターの音量(0..1)。送信の出力レベルとは別。未保存(None)のときは、出力レベルと同じ
    pub monitor_level: Option<f32>,
    /// 受信の入力元(0=WAV 1=ライン入力 2=PC再生音 3=URL)とモード(0=Auto)
    pub rx_source: i32,
    pub rx_mode: i32,
    /// ライン入力、PC再生音で選んだデバイスの名前。空 = 標準
    pub rx_device: String,
    pub rx_loop_device: String,
    /// 送信の入力(0=画像 1=WAV)、モード、出力先(0=LINEアウト 1=WAV)、出力デバイスの名前
    pub tx_source: i32,
    pub tx_mode: i32,
    pub tx_output: i32,
    pub tx_device: String,
    /// PTT(0=なし 1=USB制御)、機種名、COMポート名、ボーレート
    pub ptt_mode: i32,
    pub ptt_radio: String,
    pub ptt_port: String,
    pub ptt_baud: u32,
    /// 送信中に、パソコンの標準の出力デバイスでも音を出す(モニター)
    pub tx_monitor: bool,
    /// モニターを鳴らす出力デバイスの名前。空 = パソコンの標準の出力デバイス
    pub tx_monitor_dev: String,
    /// 画像に植え込む文字(左上・右上・左下・右下)のフォント名。空 = 既定
    pub text_fonts: Vec<String>,
    /// 同上の文字の大きさ(256ラインの画像での大きさ。モードの高さに合わせて換算する)
    pub text_sizes: Vec<f32>,
    /// 同上の文字の色(RGB)
    pub text_colors: Vec<[u8; 3]>,
    /// 同上の強調(太字)・斜体
    pub text_bold: Vec<bool>,
    pub text_italic: Vec<bool>,
    /// テンプレート一覧の表示順(ファイル名)。画像とテキスト。ドラッグで変える
    pub tpl_order_images: Vec<String>,
    pub tpl_order_texts: Vec<String>,
    /// ノイズ対策(DC除去・LMS・VISソフト判定・信頼度PLL)の設定。グラフ下部のパネルで変える
    pub dsp: DspSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            save_dir: "received".into(),
            image_format: "jpg".into(),
            template_dir: "templates".into(),
            text_history: vec![Vec::new(); 4],
            denoise: true,
            save_audio: true,
            abort_other: true,
            abort_sync: true,
            abort_sync_secs: 10,
            rx_level: 0.5,
            tx_level: 1.0,
            monitor_level: None,
            rx_source: 1,
            rx_mode: 0,
            rx_device: String::new(),
            rx_loop_device: String::new(),
            tx_source: 0,
            tx_mode: 0,
            tx_output: 0,
            tx_device: String::new(),
            ptt_mode: 0,
            ptt_radio: String::new(),
            ptt_port: String::new(),
            ptt_baud: 115_200,
            tx_monitor: false,
            tx_monitor_dev: String::new(),
            text_fonts: Vec::new(),
            text_sizes: Vec::new(),
            text_colors: Vec::new(),
            text_bold: Vec::new(),
            text_italic: Vec::new(),
            tpl_order_images: Vec::new(),
            tpl_order_texts: Vec::new(),
            dsp: DspSettings::default(),
        }
    }
}

impl Settings {
    /// デコーダに渡す中断の条件
    pub fn abort_rules(&self) -> sstv_core::AbortRules {
        sstv_core::AbortRules {
            other_signal: self.abort_other,
            sync_loss_s: self.abort_sync.then(|| self.abort_sync_secs.clamp(1, 120) as f32),
        }
    }

    /// 保存するファイルの拡張子(jpg / png)
    pub fn ext(&self) -> &'static str {
        if self.image_format.eq_ignore_ascii_case("png") {
            "png"
        } else {
            "jpg"
        }
    }

    pub fn path() -> PathBuf {
        PathBuf::from("settings.json")
    }

    pub fn load_from(path: &Path) -> Self {
        let mut s: Settings = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        s.text_history.resize(4, Vec::new());
        for h in s.text_history.iter_mut() {
            h.truncate(HISTORY_LEN);
        }
        s
    }

    pub fn load() -> Self {
        Self::load_from(&Self::path())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), String> {
        let json = serde_json::to_vec_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(path, json).map_err(|e| format!("設定を保存できません: {e}"))
    }

    pub fn save(&self) {
        let _ = self.save_to(&Self::path());
    }

    /// 文字の履歴に追加する(同じものは先頭へ移し、10件まで)
    pub fn push_history(&mut self, field: usize, text: &str) {
        let text = text.trim();
        if text.is_empty() || field >= 4 {
            return;
        }
        let h = &mut self.text_history[field];
        h.retain(|t| t != text);
        h.insert(0, text.to_string());
        h.truncate(HISTORY_LEN);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_dedupes_moves_to_front_and_caps() {
        let mut s = Settings::default();
        for i in 0..15 {
            s.push_history(0, &format!("T{i}"));
        }
        assert_eq!(s.text_history[0].len(), HISTORY_LEN);
        assert_eq!(s.text_history[0][0], "T14");
        s.push_history(0, "T10"); // 既存 → 先頭へ
        assert_eq!(s.text_history[0][0], "T10");
        assert_eq!(s.text_history[0].iter().filter(|t| *t == "T10").count(), 1);
        s.push_history(0, "   "); // 空は入れない
        assert_eq!(s.text_history[0].len(), HISTORY_LEN);
        assert!(s.text_history[1].is_empty()); // 他の欄とは別
    }

    #[test]
    fn save_and_load_round_trip_and_defaults() {
        let p = std::env::temp_dir().join(format!("sstv_settings_{}.json", std::process::id()));
        let mut s = Settings::default();
        s.save_dir = "D:\\SSTV".into();
        s.push_history(2, "Niigata");
        s.save_to(&p).unwrap();
        assert_eq!(Settings::load_from(&p), s);
        // 項目が足りないファイル・壊れたファイルでも、既定値で読める
        std::fs::write(&p, br#"{"save_dir":"X"}"#).unwrap();
        let t = Settings::load_from(&p);
        assert_eq!(t.save_dir, "X");
        assert_eq!(t.template_dir, "templates");
        assert_eq!(t.ext(), "jpg"); // 項目がなければ既定(jpg)
        assert_eq!(t.text_history.len(), 4);
        assert_eq!(t.dsp, DspSettings::default()); // 項目がなければ既定
        let mut p2 = Settings::default();
        p2.image_format = "PNG".into();
        assert_eq!(p2.ext(), "png");
        std::fs::write(&p, b"{broken").unwrap();
        assert_eq!(Settings::load_from(&p), Settings::default());
        let _ = std::fs::remove_file(&p);
    }
}
