//! Icom CI-V による PTT(送受信の切り替え)と接続テスト
//!
//! PTT: `FE FE <無線機> E0 1C 00 01 FD` で送信、`... 1C 00 00 FD` で受信。
//! 無線機は `FE FE E0 <無線機> FB FD`(OK)または `FA`(NG)を返す。
//! 「CI-V USB Echo Back」がONだと、自分の送ったフレームも返ってくるので読み飛ばす。

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use serialport::{ClearBuffer, SerialPort};

/// コントローラ(PC)側のCI-Vアドレス
pub const CONTROLLER: u8 = 0xE0;
/// (機種名, CI-Vアドレス)。UIの並び順と同じ
pub const RADIOS: [(&str, u8); 2] = [("IC-7300", 0x94), ("IC-705", 0xA4)];
/// UIの並び順と同じ
pub const BAUDS: [u32; 5] = [115_200, 57_600, 38_400, 19_200, 9_600];

/// 送信開始(PTT ON)から音声を出し始めるまでの待ち
pub const LEAD: Duration = Duration::from_millis(300);
/// 音声を出し終えてから PTT OFF までの待ち
pub const TAIL: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub struct PttCfg {
    pub port: String,
    pub baud: u32,
    pub addr: u8,
}

pub fn list_ports() -> Vec<String> {
    serialport::available_ports()
        .map(|v| v.into_iter().map(|p| p.port_name).collect())
        .unwrap_or_default()
}

pub fn build_frame(addr: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0xFE, 0xFE, addr, CONTROLLER];
    v.extend_from_slice(payload);
    v.push(0xFD);
    v
}

/// バッファから、完成したフレーム(FE FE ... FD)を取り出す。取り出した分はバッファから消す
pub fn take_frames(buf: &mut Vec<u8>) -> Vec<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let Some(start) = buf.windows(2).position(|w| w == [0xFE, 0xFE]) else {
            // 先頭のFEが末尾に1バイトだけ来ている場合に備えて残す
            let keep = buf.last() == Some(&0xFE);
            buf.clear();
            if keep {
                buf.push(0xFE);
            }
            return out;
        };
        buf.drain(..start);
        let Some(end) = buf.iter().position(|&b| b == 0xFD) else {
            return out; // まだ途中
        };
        out.push(buf.drain(..=end).collect());
    }
}

/// 周波数データ(BCD 5バイト、下の桁から)→ Hz
pub fn parse_freq(bcd: &[u8]) -> Option<u64> {
    if bcd.len() != 5 {
        return None;
    }
    let (mut f, mut mul) = (0u64, 1u64);
    for &b in bcd {
        let (lo, hi) = ((b & 0x0F) as u64, (b >> 4) as u64);
        if lo > 9 || hi > 9 {
            return None;
        }
        f += (hi * 10 + lo) * mul;
        mul *= 100;
    }
    Some(f)
}

pub struct Civ {
    port: Box<dyn SerialPort>,
    addr: u8,
}

impl Civ {
    pub fn open(path: &str, baud: u32, addr: u8) -> Result<Self, String> {
        let mut port = serialport::new(path, baud)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| format!("{path} を開けません: {e}"))?;
        // Windowsでは開いた瞬間にDTR/RTSがONになることがある。無線機のUSB SENDがDTR/RTSに
        // 割り当てられていると、それだけで送信になってしまうので、すぐにOFFへ戻す
        let _ = port.write_data_terminal_ready(false);
        let _ = port.write_request_to_send(false);
        Ok(Self { port, addr })
    }

    #[cfg(test)]
    fn from_port(port: Box<dyn SerialPort>, addr: u8) -> Self {
        Self { port, addr }
    }

    /// コマンドを送り、無線機からの返事の本体(FE FE E0 <無線機> と FD を除いた部分)を返す
    fn transact(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        let _ = self.port.clear(ClearBuffer::Input);
        self.port
            .write_all(&build_frame(self.addr, payload))
            .and_then(|_| self.port.flush())
            .map_err(|e| format!("COMポートへ書き込めません: {e}"))?;

        let deadline = Instant::now() + Duration::from_millis(800);
        let (mut buf, mut tmp) = (Vec::new(), [0u8; 64]);
        while Instant::now() < deadline {
            match self.port.read(&mut tmp) {
                Ok(n) if n > 0 => buf.extend_from_slice(&tmp[..n]),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => return Err(format!("COMポートから読めません: {e}")),
            }
            for f in take_frames(&mut buf) {
                // 無線機 → PC宛(FE FE E0 <無線機> ...)だけを見る。
                // エコーバック(FE FE <無線機> E0 ...)や他宛の通知は読み飛ばす
                if f.len() >= 6 && f[2] == CONTROLLER && f[3] == self.addr {
                    return Ok(f[4..f.len() - 1].to_vec());
                }
            }
        }
        Err("無線機から応答がありません(COMポート、ボーレート、CI-Vアドレスを確認)".into())
    }

    pub fn set_ptt(&mut self, on: bool) -> Result<(), String> {
        match self.transact(&[0x1C, 0x00, on as u8])?.as_slice() {
            [0xFB] => Ok(()),
            [0xFA] => Err("無線機がPTTコマンドを拒否しました(NG)".into()),
            other => Err(format!("想定外の応答: {other:02X?}")),
        }
    }

    pub fn read_freq(&mut self) -> Result<u64, String> {
        let body = self.transact(&[0x03])?;
        match body.as_slice() {
            [0xFA] => Err("無線機がコマンドを拒否しました(NG)".into()),
            [0x03, rest @ ..] => parse_freq(rest).ok_or_else(|| "周波数データが不正です".to_string()),
            other => Err(format!("想定外の応答: {other:02X?}")),
        }
    }
}

/// 送信中だけ PTT を保持する。Drop(正常終了・停止・エラー・パニックのどれでも)で必ず受信に戻す
pub struct PttOn {
    civ: Civ,
}

impl PttOn {
    pub fn new(mut civ: Civ) -> Result<Self, String> {
        civ.set_ptt(true)?;
        Ok(Self { civ })
    }
}

impl Drop for PttOn {
    fn drop(&mut self) {
        // 取りこぼしに備えて2回送る
        let _ = self.civ.set_ptt(false);
        let _ = self.civ.set_ptt(false);
    }
}

/// 接続テスト: 周波数を読むだけ(送信はしない)
pub fn test_connection(cfg: &PttCfg) -> Result<String, String> {
    let mut civ = Civ::open(&cfg.port, cfg.baud, cfg.addr)?;
    let hz = civ.read_freq()?;
    Ok(format!("CI-V 接続OK: {:.6} MHz", hz as f64 / 1e6))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_layout() {
        assert_eq!(build_frame(0x94, &[0x1C, 0x00, 0x01]), vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x01, 0xFD]);
        assert_eq!(build_frame(0xA4, &[0x1C, 0x00, 0x00]), vec![0xFE, 0xFE, 0xA4, 0xE0, 0x1C, 0x00, 0x00, 0xFD]);
    }

    #[test]
    fn frames_are_split_and_partial_kept() {
        let mut buf = vec![0x00, 0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0xFD, 0xFE, 0xFE, 0xE0, 0x94, 0xFB, 0xFD, 0xFE, 0xFE, 0xE0];
        let f = take_frames(&mut buf);
        assert_eq!(f.len(), 2);
        assert_eq!(f[1], vec![0xFE, 0xFE, 0xE0, 0x94, 0xFB, 0xFD]);
        assert_eq!(buf, vec![0xFE, 0xFE, 0xE0]); // 途中のものは残る
    }

    #[test]
    fn freq_bcd() {
        assert_eq!(parse_freq(&[0x00, 0x00, 0x23, 0x14, 0x00]), Some(14_230_000));
        assert_eq!(parse_freq(&[0x00, 0x00, 0x00, 0x07, 0x00]), Some(7_000_000));
        assert_eq!(parse_freq(&[0x0A, 0, 0, 0, 0]), None);
        assert_eq!(parse_freq(&[0, 0, 0]), None);
    }

    /// 擬似ポート(pty)の向こうに「無線機役」のスレッドを置いて、PTTの送受信を確かめる
    #[cfg(unix)]
    mod with_fake_radio {
        use super::*;
        use serialport::TTYPort;
        use std::sync::{Arc, Mutex};
        use std::thread;

        /// reply: 受け取ったコマンド本体 → 返す本体(None なら無応答)
        fn spawn_radio(
            mut port: TTYPort,
            addr: u8,
            echo: bool,
            reply: fn(&[u8]) -> Option<Vec<u8>>,
            seen: Arc<Mutex<Vec<Vec<u8>>>>,
        ) {
            port.set_timeout(Duration::from_millis(20)).unwrap();
            thread::spawn(move || {
                let end = Instant::now() + Duration::from_secs(5);
                let (mut buf, mut tmp) = (Vec::new(), [0u8; 64]);
                while Instant::now() < end {
                    if let Ok(n) = port.read(&mut tmp) {
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    for f in take_frames(&mut buf) {
                        if f[2] != addr || f[3] != CONTROLLER {
                            continue;
                        }
                        seen.lock().unwrap().push(f.clone());
                        let body = &f[4..f.len() - 1];
                        if echo {
                            port.write_all(&f).unwrap();
                        }
                        if let Some(r) = reply(body) {
                            let mut out = vec![0xFE, 0xFE, CONTROLLER, addr];
                            out.extend(r);
                            out.push(0xFD);
                            port.write_all(&out).unwrap();
                        }
                    }
                }
            });
        }

        fn ok_reply(body: &[u8]) -> Option<Vec<u8>> {
            match body {
                [0x1C, 0x00, _] => Some(vec![0xFB]),
                [0x03] => Some(vec![0x03, 0x00, 0x00, 0x23, 0x14, 0x00]),
                _ => Some(vec![0xFA]),
            }
        }
        fn ng_reply(_: &[u8]) -> Option<Vec<u8>> {
            Some(vec![0xFA])
        }
        fn silent(_: &[u8]) -> Option<Vec<u8>> {
            None
        }

        fn setup(addr: u8, echo: bool, reply: fn(&[u8]) -> Option<Vec<u8>>) -> (Civ, Arc<Mutex<Vec<Vec<u8>>>>) {
            let (master, slave) = TTYPort::pair().unwrap();
            let seen = Arc::new(Mutex::new(Vec::new()));
            spawn_radio(slave, addr, echo, reply, seen.clone());
            (Civ::from_port(Box::new(master), addr), seen)
        }

        #[test]
        fn ptt_on_off_ic7300() {
            let (mut civ, seen) = setup(0x94, false, ok_reply);
            civ.set_ptt(true).unwrap();
            civ.set_ptt(false).unwrap();
            let s = seen.lock().unwrap();
            assert_eq!(s[0], vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x01, 0xFD]);
            assert_eq!(s[1], vec![0xFE, 0xFE, 0x94, 0xE0, 0x1C, 0x00, 0x00, 0xFD]);
        }

        #[test]
        fn ptt_works_with_echo_back_ic705() {
            let (mut civ, seen) = setup(0xA4, true, ok_reply);
            civ.set_ptt(true).unwrap();
            assert_eq!(seen.lock().unwrap()[0][2], 0xA4);
        }

        #[test]
        fn ng_and_silence_are_errors() {
            let (mut civ, _) = setup(0x94, false, ng_reply);
            assert!(civ.set_ptt(true).unwrap_err().contains("拒否"));
            let (mut civ, _) = setup(0x94, false, silent);
            assert!(civ.set_ptt(true).unwrap_err().contains("応答がありません"));
        }

        #[test]
        fn read_frequency() {
            let (mut civ, _) = setup(0x94, true, ok_reply);
            assert_eq!(civ.read_freq().unwrap(), 14_230_000);
        }

        #[test]
        fn guard_returns_to_receive_on_drop() {
            let (civ, seen) = setup(0x94, false, ok_reply);
            {
                let _g = PttOn::new(civ).unwrap();
            } // ここで Drop → 受信に戻す
            std::thread::sleep(Duration::from_millis(300));
            let s = seen.lock().unwrap();
            assert_eq!(s[0][6], 0x01); // ON
            assert_eq!(s[1][6], 0x00); // OFF
            assert!(s.len() >= 2);
        }
    }
}
