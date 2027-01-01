//! USB(シリアル)による PTT(送受信の切り替え)と接続テスト
//!
//! - Icom / Xiegu CI-V: `FE FE <無線機> E0 1C 00 01 FD` で送信、`... 1C 00 00 FD` で受信。
//!   返事は `FB`(OK)か `FA`(NG)。「CI-V USB Echo Back」がONだと自分のフレームも返るので読み飛ばす。
//! - 八重洲 CAT: `TX1;` / `TX0;`、ケンウッド: `TX1;`(USB音声で送信) / `RX;`、エレクラフトほか: `TX;` / `RX;`
//! - 八重洲 FT-817/857/897: 5バイトのコマンド(末尾 08 で送信、88 で受信)
//! - RTS / DTR: 線の ON/OFF だけで送信するインターフェース

use std::io::{Read, Write};
use std::time::{Duration, Instant};

use serialport::{ClearBuffer, SerialPort, StopBits};

/// コントローラ(PC)側のCI-Vアドレス
pub const CONTROLLER: u8 = 0xE0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Proto {
    /// CI-V(無線機のアドレス)
    Civ(u8),
    /// `;` で終わる文字のコマンド。rts = RTSをONにする(フロー制御にRTSを使う機種)
    Cat { on: &'static str, off: &'static str, rts: bool },
    /// FT-817/857/897 の5バイトコマンド
    Yaesu5,
    Rts,
    Dtr,
}

const YAESU: Proto = Proto::Cat { on: "TX1;", off: "TX0;", rts: true };
const KENWOOD: Proto = Proto::Cat { on: "TX1;", off: "RX;", rts: true };
const SIMPLE: Proto = Proto::Cat { on: "TX;", off: "RX;", rts: false };

pub struct Radio {
    pub name: &'static str,
    pub proto: Proto,
    /// 機種を選んだときに入れる、標準的なボーレート
    pub baud: u32,
}

const fn radio(name: &'static str, proto: Proto, baud: u32) -> Radio {
    Radio { name, proto, baud }
}

/// UIの並び順と同じ。設定には名前で保存する
pub const RADIOS: &[Radio] = &[
    radio("Icom IC-7300", Proto::Civ(0x94), 115_200),
    radio("Icom IC-7300MK2", Proto::Civ(0xB6), 115_200),
    radio("Icom IC-705", Proto::Civ(0xA4), 115_200),
    radio("Icom IC-905", Proto::Civ(0xAC), 115_200),
    radio("Icom IC-9700", Proto::Civ(0xA2), 115_200),
    radio("Icom IC-7610", Proto::Civ(0x98), 115_200),
    radio("Icom IC-7760", Proto::Civ(0xB2), 115_200),
    radio("Icom IC-7851 / 7850", Proto::Civ(0x8E), 19_200),
    radio("Icom IC-7600", Proto::Civ(0x7A), 19_200),
    radio("Icom IC-7410", Proto::Civ(0x80), 19_200),
    radio("Icom IC-7200", Proto::Civ(0x76), 19_200),
    radio("Icom IC-7100", Proto::Civ(0x88), 19_200),
    radio("Icom IC-9100", Proto::Civ(0x7C), 19_200),
    radio("Yaesu FTX-1", YAESU, 38_400),
    radio("Yaesu FT-710", YAESU, 38_400),
    radio("Yaesu FTDX10", YAESU, 38_400),
    radio("Yaesu FTDX101D / MP", YAESU, 38_400),
    radio("Yaesu FT-991 / 991A", YAESU, 38_400),
    radio("Yaesu FT-891", YAESU, 38_400),
    radio("Yaesu FTDX3000 / 1200", YAESU, 38_400),
    radio("Yaesu FT-817 / 818", Proto::Yaesu5, 4_800),
    radio("Yaesu FT-857 / 897", Proto::Yaesu5, 4_800),
    radio("Kenwood TS-890S", KENWOOD, 115_200),
    radio("Kenwood TS-990S", KENWOOD, 115_200),
    radio("Kenwood TS-590S / SG", KENWOOD, 115_200),
    radio("Elecraft K4 / K3 / KX3 / KX2", SIMPLE, 38_400),
    radio("QRP Labs QMX / QMX+", SIMPLE, 38_400),
    radio("Xiegu X6100 / X6200", Proto::Civ(0xA4), 19_200),
    radio("Xiegu G90", Proto::Civ(0x70), 19_200),
    radio("汎用 (RTSでPTT)", Proto::Rts, 9_600),
    radio("汎用 (DTRでPTT)", Proto::Dtr, 9_600),
];

/// UIの並び順と同じ
pub const BAUDS: [u32; 6] = [115_200, 57_600, 38_400, 19_200, 9_600, 4_800];

/// 送信開始(PTT ON)から音声を出し始めるまでの待ち
pub const LEAD: Duration = Duration::from_millis(300);
/// 音声を出し終えてから PTT OFF までの待ち
pub const TAIL: Duration = Duration::from_millis(300);

#[derive(Clone)]
pub struct PttCfg {
    pub port: String,
    pub baud: u32,
    pub proto: Proto,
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
    fn new(port: Box<dyn SerialPort>, addr: u8) -> Self {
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

/// `FA...;` の返事から周波数[Hz]を取り出す(桁数は機種で違う)
pub fn parse_cat_freq(reply: &str) -> Option<u64> {
    let digits = reply.split(';').find_map(|p| p.strip_prefix("FA"))?;
    digits.parse().ok()
}

/// 開いたポートと、その無線機の話し方
pub enum Rig {
    Civ(Civ),
    Serial { port: Box<dyn SerialPort>, proto: Proto },
}

impl Rig {
    pub fn open(cfg: &PttCfg) -> Result<Self, String> {
        let stop = if cfg.proto == Proto::Yaesu5 { StopBits::Two } else { StopBits::One };
        let mut port = serialport::new(&cfg.port, cfg.baud)
            .stop_bits(stop)
            .timeout(Duration::from_millis(50))
            .open()
            .map_err(|e| format!("{} を開けません: {e}", cfg.port))?;
        // Windowsでは開いた瞬間にDTR/RTSがONになることがある。PTTがDTR/RTSに割り当てられていると、
        // それだけで送信になってしまうので、すぐにOFFへ戻す
        let _ = port.write_data_terminal_ready(false);
        let _ = port.write_request_to_send(matches!(cfg.proto, Proto::Cat { rts: true, .. }));
        Ok(Self::from_port(port, cfg.proto))
    }

    fn from_port(port: Box<dyn SerialPort>, proto: Proto) -> Self {
        match proto {
            Proto::Civ(addr) => Rig::Civ(Civ::new(port, addr)),
            _ => Rig::Serial { port, proto },
        }
    }

    /// 送って、done が真になる返事が来るまで待つ(来なければ、そこまでに届いた分)
    fn exchange(port: &mut Box<dyn SerialPort>, send: &[u8], wait: Duration, done: impl Fn(&[u8]) -> bool) -> Result<Vec<u8>, String> {
        let _ = port.clear(ClearBuffer::Input);
        port.write_all(send)
            .and_then(|_| port.flush())
            .map_err(|e| format!("COMポートへ書き込めません: {e}"))?;
        let deadline = Instant::now() + wait;
        let (mut buf, mut tmp) = (Vec::new(), [0u8; 64]);
        while Instant::now() < deadline && !done(&buf) {
            match port.read(&mut tmp) {
                Ok(n) => buf.extend_from_slice(&tmp[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::TimedOut => {}
                Err(e) => return Err(format!("COMポートから読めません: {e}")),
            }
        }
        Ok(buf)
    }

    pub fn set_ptt(&mut self, on: bool) -> Result<(), String> {
        match self {
            Rig::Civ(c) => c.set_ptt(on),
            Rig::Serial { port, proto } => match *proto {
                Proto::Cat { on: tx, off: rx, .. } => {
                    let cmd = if on { tx } else { rx };
                    // 成功すると返事はない。受け付けないときだけ "?;" が返る
                    let r = Self::exchange(port, cmd.as_bytes(), Duration::from_millis(100), |b| b.ends_with(b";"))?;
                    if r.starts_with(b"?") {
                        Err("無線機がPTTコマンドを拒否しました".into())
                    } else {
                        Ok(())
                    }
                }
                Proto::Yaesu5 => {
                    let cmd = [0, 0, 0, 0, if on { 0x08 } else { 0x88 }];
                    Self::exchange(port, &cmd, Duration::from_millis(100), |b| !b.is_empty()).map(|_| ())
                }
                Proto::Rts => port.write_request_to_send(on).map_err(|e| format!("RTSを切り替えられません: {e}")),
                Proto::Dtr => port.write_data_terminal_ready(on).map_err(|e| format!("DTRを切り替えられません: {e}")),
                Proto::Civ(_) => unreachable!("CI-Vは Rig::Civ"),
            },
        }
    }

    /// 周波数を読む。RTS/DTR は読めないので None
    pub fn read_freq(&mut self) -> Result<Option<u64>, String> {
        const NO_REPLY: &str = "無線機から応答がありません(COMポート、ボーレート、機種を確認)";
        match self {
            Rig::Civ(c) => c.read_freq().map(Some),
            Rig::Serial { port, proto } => match *proto {
                Proto::Cat { .. } => {
                    let r = Self::exchange(port, b"FA;", Duration::from_millis(800), |b| b.ends_with(b";"))?;
                    parse_cat_freq(&String::from_utf8_lossy(&r)).map(Some).ok_or_else(|| NO_REPLY.into())
                }
                Proto::Yaesu5 => {
                    let r = Self::exchange(port, &[0, 0, 0, 0, 0x03], Duration::from_millis(800), |b| b.len() >= 5)?;
                    // 先頭4バイトが 10Hz 単位の BCD(上の桁から)
                    let le: Vec<u8> = r.get(..4).ok_or(NO_REPLY)?.iter().rev().copied().chain([0]).collect();
                    parse_freq(&le).map(|f| Some(f * 10)).ok_or_else(|| "周波数データが不正です".into())
                }
                _ => Ok(None),
            },
        }
    }
}

/// 送信中だけ PTT を保持する。Drop(正常終了・停止・エラー・パニックのどれでも)で必ず受信に戻す
pub struct PttOn {
    rig: Rig,
}

impl PttOn {
    pub fn new(mut rig: Rig) -> Result<Self, String> {
        // 返事のない方式は、先に周波数を読んで、つながっていることを確かめる
        if matches!(rig, Rig::Serial { .. }) {
            rig.read_freq()?;
        }
        // 先に作ってから送信にする。返事が取れずに失敗しても、Drop で受信に戻る
        let mut ptt = Self { rig };
        ptt.rig.set_ptt(true)?;
        Ok(ptt)
    }
}

impl Drop for PttOn {
    fn drop(&mut self) {
        // 取りこぼしに備えて2回送る
        let _ = self.rig.set_ptt(false);
        let _ = self.rig.set_ptt(false);
    }
}

/// 接続テスト: 周波数を読むだけ(送信はしない)
pub fn test_connection(cfg: &PttCfg) -> Result<String, String> {
    Ok(match Rig::open(cfg)?.read_freq()? {
        Some(hz) => format!("接続OK: {:.6} MHz", hz as f64 / 1e6),
        None => format!("{} を開けました(RTS/DTRは応答がないので、送信して確認してください)", cfg.port),
    })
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
    fn radio_table() {
        let mut names: Vec<_> = RADIOS.iter().map(|r| r.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), RADIOS.len());
        assert!(RADIOS.iter().all(|r| BAUDS.contains(&r.baud)));
        assert_eq!(parse_cat_freq("FA014230000;"), Some(14_230_000));
        assert_eq!(parse_cat_freq("FA00007171000;"), Some(7_171_000));
        assert_eq!(parse_cat_freq("?;"), None);
    }

    /// 文字コマンドと5バイトコマンドの無線機役
    #[cfg(unix)]
    #[test]
    fn cat_and_yaesu5_key_and_release() {
        use serialport::TTYPort;
        for proto in [YAESU, KENWOOD, SIMPLE, Proto::Yaesu5] {
            let (master, mut far) = TTYPort::pair().unwrap();
            far.set_timeout(Duration::from_millis(20)).unwrap();
            let radio = std::thread::spawn(move || {
                let (mut got, mut tmp) = (Vec::new(), [0u8; 64]);
                let mut seen = 0;
                let end = Instant::now() + Duration::from_millis(1500);
                while Instant::now() < end {
                    let Ok(n) = far.read(&mut tmp) else { continue };
                    got.extend_from_slice(&tmp[..n]);
                    if got[seen..].ends_with(b"FA;") {
                        far.write_all(b"FA014230000;").unwrap();
                    } else if got[seen..].ends_with(&[0, 0, 0, 0, 3]) {
                        far.write_all(&[0x01, 0x42, 0x30, 0x00, 0x01]).unwrap();
                    }
                    seen = got.len();
                }
                got
            });
            let mut rig = Rig::from_port(Box::new(master), proto);
            assert_eq!(rig.read_freq().unwrap(), Some(14_230_000), "{proto:?}");
            drop(PttOn::new(rig).unwrap());
            let got = radio.join().unwrap();
            let has = |p: &[u8]| got.windows(p.len()).any(|w| w == p);
            match proto {
                Proto::Cat { on, off, .. } => assert!(has(on.as_bytes()) && got.ends_with(off.as_bytes()), "{proto:?}"),
                _ => assert!(has(&[0, 0, 0, 0, 0x08]) && got.ends_with(&[0, 0, 0, 0, 0x88])),
            }
        }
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
            (Civ::new(Box::new(master), addr), seen)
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
                let _g = PttOn::new(Rig::Civ(civ)).unwrap();
            } // ここで Drop → 受信に戻す
            std::thread::sleep(Duration::from_millis(300));
            let s = seen.lock().unwrap();
            assert_eq!(s[0][6], 0x01); // ON
            assert_eq!(s[1][6], 0x00); // OFF
            assert!(s.len() >= 2);
        }
    }
}
