//! 音声デバイスとCOMポートの一覧。起動後につないだUSB機器も拾えるよう、定期的に調べ直す

use std::sync::mpsc;
use std::time::Duration;

use crate::{ptt, sources};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lists {
    pub inputs: Vec<String>,
    pub outputs: Vec<String>,
    pub com_ports: Vec<String>,
}

pub fn scan() -> Lists {
    Lists {
        inputs: sources::list_input_devices(),
        outputs: sources::list_output_devices(),
        com_ports: ptt::list_ports(),
    }
}

/// 別スレッドで2秒ごとに調べ、変わったときだけ送る(画面を止めないため)
pub fn watch(initial: Lists) -> mpsc::Receiver<Lists> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut last = initial;
        loop {
            std::thread::sleep(Duration::from_secs(2));
            let now = scan();
            if now != last {
                if tx.send(now.clone()).is_err() {
                    break;
                }
                last = now;
            }
        }
    });
    rx
}

/// 一覧の中で選ぶ位置。候補を前から順に探し(保存した名前 → いま選んでいる名前 → 標準)、どれもなければ先頭
pub fn pick(list: &[String], candidates: &[&str]) -> usize {
    candidates
        .iter()
        .filter(|c| !c.is_empty())
        .find_map(|c| list.iter().position(|d| d == c))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_device_wins_and_returns_after_replug() {
        let without: Vec<String> = vec!["Mic".into(), "Line".into()];
        let with: Vec<String> = vec!["Mic".into(), "USB Audio CODEC".into(), "Line".into()];
        // 保存した機器がないあいだは、いまの選択 → 標準 → 先頭
        assert_eq!(pick(&without, &["USB Audio CODEC", "Line", "Mic"]), 1);
        assert_eq!(pick(&without, &["USB Audio CODEC", "", "Line"]), 1);
        assert_eq!(pick(&without, &["USB Audio CODEC"]), 0);
        // つなぐと、保存した機器に戻る
        assert_eq!(pick(&with, &["USB Audio CODEC", "Line"]), 1);
        assert_eq!(pick(&[], &["x"]), 0);
    }
}
