//! 受信を途中で中断する条件(AbortRules)の試験

use sstv_core::{encode, AbortReason, AbortRules, Event, Mode, StreamDecoder};

const FS: u32 = 48000;

fn gray(mode: Mode, v: u8) -> Vec<f32> {
    encode(mode, &vec![v; mode.width() * mode.height() * 3], FS).samples
}

fn run(x: &[f32], rules: AbortRules) -> Vec<Event> {
    let mut dec = StreamDecoder::new(FS as f32);
    dec.set_abort(rules);
    let mut ev = Vec::new();
    for c in x.chunks(4800) {
        dec.push(c, &mut ev);
    }
    // 末尾の行を出し切るための無音
    dec.push(&vec![0.0; FS as usize * 2], &mut ev);
    ev.retain(|e| matches!(e, Event::ImageStart { .. } | Event::ImageDone | Event::ImageAborted { .. }));
    ev
}

fn reason(ev: &[Event]) -> Option<AbortReason> {
    ev.iter().find_map(|e| match e {
        Event::ImageAborted { reason, .. } => Some(*reason),
        _ => None,
    })
}

const OFF: AbortRules = AbortRules { other_signal: false, sync_loss_s: None };

/// 画像の中の一様な灰色(1900Hz)を、新しいリーダーと取り違えない
#[test]
fn flat_gray_images_are_not_taken_for_a_new_header() {
    for m in Mode::ALL {
        for v in [126, 128] {
            let ev = run(&gray(m, v), AbortRules::default());
            assert!(matches!(ev.as_slice(), [Event::ImageStart { .. }, Event::ImageDone]), "{} {v} {ev:?}", m.name());
        }
    }
}

#[test]
fn new_header_aborts_and_the_new_image_is_received() {
    let first = gray(Mode::MartinM1, 60);
    let mut x = first[..first.len() / 3].to_vec();
    x.extend(gray(Mode::MartinM2, 200));
    let ev = run(&x, AbortRules::default());
    assert_eq!(reason(&ev), Some(AbortReason::NewHeader), "{ev:?}");
    assert!(matches!(ev.last(), Some(Event::ImageDone)), "{ev:?}");
    assert!(ev.iter().any(|e| matches!(e, Event::ImageStart { mode: Mode::MartinM2 })), "{ev:?}");
}

#[test]
fn another_mode_without_header_aborts() {
    let first = gray(Mode::MartinM1, 60);
    let other = gray(Mode::ScottieS2, 60);
    let mut x = first[..first.len() / 3].to_vec();
    x.extend_from_slice(&other[FS as usize * 2..FS as usize * 30]); // ヘッダを除く
    let ev = run(&x, AbortRules { other_signal: true, sync_loss_s: None });
    assert_eq!(reason(&ev), Some(AbortReason::OtherMode(Mode::ScottieS2)), "{ev:?}");
}

#[test]
fn sync_loss_follows_the_seconds_and_can_be_turned_off() {
    let first = gray(Mode::MartinM1, 60);
    let mut x = first[..first.len() / 3].to_vec();
    x.extend(vec![0.0; FS as usize * 8]);
    let rules = |s| AbortRules { other_signal: true, sync_loss_s: Some(s) };
    assert_eq!(reason(&run(&x, rules(5.0))), Some(AbortReason::SyncLost));
    x.extend(vec![0.0; FS as usize * 120]);
    assert_eq!(reason(&run(&x, OFF)), None);
    assert!(matches!(run(&x, OFF).last(), Some(Event::ImageDone)));
}

/// 信号が切れたあとの受信機のノイズを、同期と取り違えない
#[test]
fn receiver_noise_after_the_signal_counts_as_sync_loss() {
    for m in Mode::ALL {
        // 白色ノイズと、SSBの受信音のような帯域制限ノイズ
        for band in [false, true] {
            let s = gray(m, 60);
            let mut x = s[..FS as usize * 15].to_vec();
            let (mut r, mut a, mut b) = (1u32, 0.0f32, 0.0f32);
            for _ in 0..FS * 30 {
                r ^= r << 13;
                r ^= r >> 17;
                r ^= r << 5;
                let w = (r as f32 / u32::MAX as f32 - 0.5) * 2.0;
                a += 0.3 * (w - a);
                b += 0.04 * (a - b);
                x.push(if band { (a - b) * 0.9 } else { w * 0.3 });
            }
            let ev = run(&x, AbortRules { other_signal: true, sync_loss_s: Some(10.0) });
            assert_eq!(reason(&ev), Some(AbortReason::SyncLost), "{} band={band} {ev:?}", m.name());
        }
    }
}
