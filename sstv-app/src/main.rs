#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod history;
mod ptt;
mod savedlg;
mod session;
mod settings;
mod sources;
mod templates;
mod textov;
mod tx;
mod txedit;
mod view;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use session::Ctl;
use slint::{Image, ModelRc, SharedString, VecModel};
use sources::Source;
use sstv_core::Mode;
use ptt::PttCfg;
use settings::{DspSettings, Settings};
use tx::{TxInput, TxJob, TxOutput};
use txedit::Editor;

slint::include_modules!();

fn current_tx_mode(ui: &MainWindow) -> Mode {
    Mode::ALL[ui.get_tx_mode_index().clamp(0, 8) as usize]
}

/// UIの4か所の入力欄 → エディタ
fn read_fields(ui: &MainWindow, ed: &mut Editor) {
    let v = [
        (ui.get_tx_text_0(), ui.get_tx_font_0(), ui.get_tx_size_0()),
        (ui.get_tx_text_1(), ui.get_tx_font_1(), ui.get_tx_size_1()),
        (ui.get_tx_text_2(), ui.get_tx_font_2(), ui.get_tx_size_2()),
        (ui.get_tx_text_3(), ui.get_tx_font_3(), ui.get_tx_size_3()),
    ];
    for (i, (t, f, s)) in v.into_iter().enumerate() {
        ed.items[i].text = t.to_string();
        if let Some(name) = ed.fonts.families().get(f.max(0) as usize) {
            ed.items[i].font = name.clone();
        }
        ed.items[i].size = s as f32;
    }
}

fn set_field(ui: &MainWindow, i: usize, text: &str, font: i32, size: i32) {
    match i {
        0 => {
            ui.set_tx_text_0(text.into());
            ui.set_tx_font_0(font);
            ui.set_tx_size_0(size);
        }
        1 => {
            ui.set_tx_text_1(text.into());
            ui.set_tx_font_1(font);
            ui.set_tx_size_1(size);
        }
        2 => {
            ui.set_tx_text_2(text.into());
            ui.set_tx_font_2(font);
            ui.set_tx_size_2(size);
        }
        _ => {
            ui.set_tx_text_3(text.into());
            ui.set_tx_font_3(font);
            ui.set_tx_size_3(size);
        }
    }
}

/// エディタ → UIの入力欄(テンプレート適用やモード変更のあと)
fn write_fields(ui: &MainWindow, ed: &Editor) {
    for i in 0..4 {
        let it = &ed.items[i];
        let fi = ed.fonts.families().iter().position(|f| *f == it.font).unwrap_or(ed.fonts.default_index());
        set_field(ui, i, &it.text, fi as i32, it.size.round() as i32);
    }
}

/// 送信画像(元画像 + 文字 + 点線の枠)を描き直す。送信中は進捗表示に任せる
fn render_tx(ui: &MainWindow, ed: &mut Editor) {
    if ui.get_tx_running() {
        return;
    }
    ui.set_tx_picture(Image::from_rgb8(ed.display(true, None)));
}

/// モードや入力画像が変わったときの読み直し
fn reload_tx(ui: &MainWindow, ed: &mut Editor) {
    ed.set_mode(current_tx_mode(ui));
    ed.base = None;
    if ui.get_tx_in_index() == 0 {
        let p = ui.get_tx_in_path().to_string();
        if !p.trim().is_empty() {
            match tx::load_fitted(Path::new(&p), ed.mode) {
                Ok(rgb) => ed.base = Some(rgb),
                Err(e) => ui.set_tx_status(format!("エラー: {e}").into()),
            }
        }
    }
    write_fields(ui, ed); // モードが変わると文字の大きさも変わる
    render_tx(ui, ed);
}

/// マウス位置(画面側で表示倍率と余白を戻した、表示バッファの画素座標) → 画像の座標
fn to_image_coords(ui: &MainWindow, ed: &Editor, x: f32, y: f32) -> (f32, f32) {
    let sz = ui.get_tx_picture().size();
    let k = if ed.dims().0 > 0 { sz.width as f32 / ed.dims().0 as f32 } else { 1.0 }; // バッファの倍率(2倍または等倍)
    (x / k, y / k)
}

/// 文字入力の履歴(各4か所、過去10回)をドロップダウンの一覧へ反映
fn set_text_history(ui: &MainWindow, st: &Settings) {
    let model = |i: usize| {
        let v: Vec<SharedString> = st.text_history.get(i).map(|h| h.iter().map(|t| SharedString::from(t.as_str())).collect()).unwrap_or_default();
        ModelRc::new(VecModel::from(v))
    };
    ui.set_tx_hist_0(model(0));
    ui.set_tx_hist_1(model(1));
    ui.set_tx_hist_2(model(2));
    ui.set_tx_hist_3(model(3));
}

fn show_settings(ui: &MainWindow, st: &Settings) {
    ui.set_save_dir(st.save_dir.clone().into());
    ui.set_template_dir(st.template_dir.clone().into());
    ui.set_save_format(st.ext().into());
    ui.set_denoise(st.denoise);
    ui.set_save_audio(st.save_audio);
}

/// ノイズ対策パネルのスイッチとスライダーに、保存してある設定を反映する(起動時)
fn show_dsp(ui: &MainWindow, d: &DspSettings) {
    ui.set_dsp_dc_on(d.dc);
    ui.set_dsp_dc_amt(d.dc_amt);
    ui.set_dsp_lms_on(d.lms);
    ui.set_dsp_lms_amt(d.lms_amt);
    ui.set_dsp_vis_on(d.vis_soft);
    ui.set_dsp_vis_amt(d.vis_amt);
    ui.set_dsp_pll_on(d.pll_adapt);
    ui.set_dsp_pll_amt(d.pll_amt);
    ui.set_dsp_avg_on(d.avg);
    ui.set_dsp_avg_amt(d.avg_amt);
    ui.set_dsp_fo_on(d.fo);
    ui.set_dsp_fo_amt(d.fo_amt);
}

fn read_dsp(ui: &MainWindow) -> DspSettings {
    DspSettings {
        dc: ui.get_dsp_dc_on(),
        dc_amt: ui.get_dsp_dc_amt(),
        lms: ui.get_dsp_lms_on(),
        lms_amt: ui.get_dsp_lms_amt(),
        vis_soft: ui.get_dsp_vis_on(),
        vis_amt: ui.get_dsp_vis_amt(),
        pll_adapt: ui.get_dsp_pll_on(),
        pll_amt: ui.get_dsp_pll_amt(),
        avg: ui.get_dsp_avg_on(),
        avg_amt: ui.get_dsp_avg_amt(),
        fo: ui.get_dsp_fo_on(),
        fo_amt: ui.get_dsp_fo_amt(),
    }
}

fn set_com_ports(ui: &MainWindow, ports: &[String]) {
    let names: Vec<SharedString> = ports.iter().map(|s| SharedString::from(s.as_str())).collect();
    ui.set_com_ports(ModelRc::new(VecModel::from(names)));
    ui.set_tx_com_index(0);
}

/// 送信のPTT設定(CI-V)。「なし」のときは None
fn ptt_cfg(ui: &MainWindow, ports: &[String]) -> Result<Option<PttCfg>, String> {
    if ui.get_tx_ptt_index() == 0 {
        return Ok(None);
    }
    let port = ports
        .get(ui.get_tx_com_index().max(0) as usize)
        .cloned()
        .ok_or("COMポートが選ばれていません(「更新」を押してください)")?;
    Ok(Some(PttCfg {
        port,
        baud: ptt::BAUDS[ui.get_tx_baud_index().clamp(0, 4) as usize],
        addr: ptt::RADIOS[ui.get_tx_radio_index().clamp(0, 1) as usize].1,
    }))
}

/// 使い方ガイド: 実行フォルダの guide/guide.html、なければ実行ファイルの隣の guide/guide.html
fn find_guide() -> Option<PathBuf> {
    let mut cands = vec![PathBuf::from("guide").join("guide.html")];
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            cands.push(dir.join("guide").join("guide.html"));
        }
    }
    cands.into_iter().find(|p| p.exists())
}

fn main() -> Result<(), slint::PlatformError> {
    // Linux(Wayland)では、ウィンドウのアイコンは「アプリID」と同名の .desktop ファイルから決まる(同梱の sstv.desktop)
    let _ = slint::set_xdg_app_id("sstv");
    let ui = MainWindow::new()?;

    // 入力デバイス一覧(ライン入力用)
    let devices = Rc::new(sources::list_input_devices());
    let names: Vec<SharedString> = devices.iter().map(|s| SharedString::from(s.as_str())).collect();
    ui.set_devices(ModelRc::new(VecModel::from(names)));
    if let Some(def) = sources::default_input_device() {
        if let Some(i) = devices.iter().position(|d| *d == def) {
            ui.set_device_index(i as i32);
        }
    }

    // 再生デバイス一覧(PC再生音の取り込み、送信のLINEアウトで共用)
    let out_devices = Rc::new(sources::list_output_devices());
    let out_names: Vec<SharedString> = out_devices.iter().map(|s| SharedString::from(s.as_str())).collect();
    ui.set_out_devices(ModelRc::new(VecModel::from(out_names)));
    if let Some(def) = sources::default_output_device() {
        if let Some(i) = out_devices.iter().position(|d| *d == def) {
            ui.set_out_index(i as i32);
            ui.set_tx_dev_index(i as i32);
        }
    }
    // COMポート一覧(CI-V PTT用)
    let com_ports = Rc::new(RefCell::new(ptt::list_ports()));
    set_com_ports(&ui, &com_ports.borrow());
    ui.on_com_refresh({
        let weak = ui.as_weak();
        let com_ports = com_ports.clone();
        move || {
            *com_ports.borrow_mut() = ptt::list_ports();
            set_com_ports(&weak.unwrap(), &com_ports.borrow());
        }
    });
    ui.set_picture(session::blank_image());
    ui.set_graph(session::blank_graph());
    ui.set_thumbs(ModelRc::new(VecModel::<HistItem>::default()));
    ui.set_templates(ModelRc::new(VecModel::<Image>::default()));
    ui.set_tx_picture(session::blank_image());

    // 設定(保存先など)と、受信履歴・テンプレート画像の読み込み
    let ctl = Arc::new(Ctl::default());
    {
        let st = Settings::load();
        show_settings(&ui, &st);
        show_dsp(&ui, &st.dsp);
        *ctl.dsp.lock().unwrap() = st.dsp.into();
        ui.set_rx_level(st.rx_level);
        ctl.rx_gain_db10.store(session::level_to_db10(st.rx_level), Ordering::Relaxed);
        ui.set_tx_level(st.tx_level);
        ui.set_tx_monitor(st.tx_monitor);
        ctl.tx.set_gain(st.tx_level);
        ctl.tx.monitor.store(st.tx_monitor, Ordering::Relaxed);
        set_text_history(&ui, &st);
        history::load_dir_async(PathBuf::from(&st.save_dir), ui.as_weak());
        templates::load_async(PathBuf::from(&st.template_dir), ui.as_weak());
        *ctl.settings.lock().unwrap() = st;
    }

    // 送信画像の編集(文字の植え込み、点線枠のドラッグ、テンプレート)
    let editor = Rc::new(RefCell::new(Editor::new(textov::Fonts::load())));
    {
        let mut ed = editor.borrow_mut();
        let fam: Vec<SharedString> = ed.fonts.families().iter().map(|f| SharedString::from(f.as_str())).collect();
        ui.set_tx_fonts(ModelRc::new(VecModel::from(fam)));
        // 前回のフォントと文字の大きさ(256ラインの画像での大きさ。いまのモードの高さに換算)
        {
            let st = ctl.settings.lock().unwrap();
            let k = ed.mode.height() as f32 / 256.0;
            for i in 0..4 {
                if let Some(name) = st.text_fonts.get(i) {
                    if ed.fonts.families().iter().any(|f| f == name) {
                        ed.items[i].font = name.clone();
                    }
                }
                if let Some(&s) = st.text_sizes.get(i) {
                    if s.is_finite() && s >= 1.0 {
                        ed.items[i].size = (s * k).round().clamp(6.0, 200.0);
                    }
                }
            }
        }
        write_fields(&ui, &ed);
        render_tx(&ui, &mut ed);
    }

    // 受信の設定(受信中でも変更できるよう、ワーカーと共有する)
    ui.on_mode_changed({
        let ctl = ctl.clone();
        move |i| ctl.mode.store(i.max(0) as usize, Ordering::Relaxed)
    });
    ui.on_sweep_changed({
        let ctl = ctl.clone();
        move |color| ctl.sweep.store(color as usize, Ordering::Relaxed)
    });

    // ノイズ対策(スイッチ・スライダー)。操作するたびに受信側へ反映し、離したとき/切り替えたときに保存する
    ui.on_dsp_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let d = read_dsp(&weak.unwrap());
            *ctl.dsp.lock().unwrap() = d.into();
            ctl.settings.lock().unwrap().dsp = d;
        }
    });
    ui.on_dsp_commit({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let d = read_dsp(&weak.unwrap());
            *ctl.dsp.lock().unwrap() = d.into();
            let mut st = ctl.settings.lock().unwrap();
            st.dsp = d;
            st.save();
        }
    });

    // ---------------- 受信 ----------------
    let current: Rc<RefCell<Option<Arc<AtomicBool>>>> = Rc::new(RefCell::new(None));

    ui.on_browse({
        let weak = ui.as_weak();
        move || {
            if let Some(path) = rfd::FileDialog::new().add_filter("WAV", &["wav"]).pick_file() {
                weak.unwrap().set_wav_path(path.to_string_lossy().to_string().into());
            }
        }
    });

    ui.on_start({
        let weak = ui.as_weak();
        let current = current.clone();
        let devices = devices.clone();
        let out_devices = out_devices.clone();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            if let Some(old) = current.borrow_mut().take() {
                old.store(true, Ordering::Relaxed);
            }
            let source = match ui.get_source_index() {
                0 => {
                    let path = ui.get_wav_path().to_string();
                    if path.trim().is_empty() {
                        ui.set_status("WAVファイルを指定してください".into());
                        return;
                    }
                    Source::Wav { path: path.into(), fast: ui.get_wav_fast() }
                }
                1 => match devices.get(ui.get_device_index().max(0) as usize) {
                    Some(d) => Source::Line { device: d.clone() },
                    None => {
                        ui.set_status("入力デバイスがありません".into());
                        return;
                    }
                },
                2 => match out_devices.get(ui.get_out_index().max(0) as usize) {
                    Some(d) => Source::Loopback { device: d.clone() },
                    None => {
                        ui.set_status("再生デバイスがありません".into());
                        return;
                    }
                },
                _ => Source::Stream { url: ui.get_stream_url().to_string() },
            };

            let stop = Arc::new(AtomicBool::new(false));
            *current.borrow_mut() = Some(stop.clone());
            ui.set_running(true);
            ui.set_status("開始中...".into());
            ui.set_level(0.0);
            let weak2 = weak.clone();
            let ctl2 = ctl.clone();
            std::thread::spawn(move || sources::run(source, stop, weak2, ctl2));
        }
    });

    ui.on_stop({
        let weak = ui.as_weak();
        let current = current.clone();
        move || {
            if let Some(old) = current.borrow_mut().take() {
                old.store(true, Ordering::Relaxed);
            }
            let ui = weak.unwrap();
            ui.set_running(false);
            ui.set_level(0.0);
            ui.set_status("停止しました".into());
        }
    });

    // ---------------- 送信 ----------------
    let tx_current: Rc<RefCell<Option<Arc<AtomicBool>>>> = Rc::new(RefCell::new(None));
    let tx_handle: Rc<RefCell<Option<std::thread::JoinHandle<()>>>> = Rc::new(RefCell::new(None));

    // 送信中にウインドウを閉じても、必ず PTT を OFF にしてから終了する
    ui.window().on_close_requested({
        let tx_current = tx_current.clone();
        let tx_handle = tx_handle.clone();
        move || {
            if let Some(stop) = tx_current.borrow().as_ref() {
                stop.store(true, Ordering::Relaxed);
            }
            if let Some(h) = tx_handle.borrow_mut().take() {
                let _ = h.join();
            }
            slint::CloseRequestResponse::HideWindow
        }
    });

    // CI-V 接続テスト(周波数を読むだけ。送信はしない)
    ui.on_tx_ptt_test({
        let weak = ui.as_weak();
        let com_ports = com_ports.clone();
        move || {
            let ui = weak.unwrap();
            if ui.get_tx_running() {
                return;
            }
            let cfg = match ptt_cfg(&ui, &com_ports.borrow()) {
                Ok(Some(c)) => c,
                Ok(None) => return,
                Err(e) => {
                    ui.set_tx_status(format!("エラー: {e}").into());
                    return;
                }
            };
            ui.set_tx_status("CI-V 接続テスト中...".into());
            let weak2 = weak.clone();
            std::thread::spawn(move || {
                let msg = match ptt::test_connection(&cfg) {
                    Ok(m) => m,
                    Err(e) => format!("エラー: {e}"),
                };
                let _ = weak2.upgrade_in_event_loop(move |ui| ui.set_tx_status(msg.into()));
            });
        }
    });

    ui.on_tx_browse_in({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move || {
            let ui = weak.unwrap();
            let dlg = if ui.get_tx_in_index() == 0 {
                rfd::FileDialog::new().add_filter("画像", &["png", "jpg", "jpeg", "bmp", "gif"])
            } else {
                rfd::FileDialog::new().add_filter("WAV", &["wav"])
            };
            if let Some(path) = dlg.pick_file() {
                ui.set_tx_in_path(path.to_string_lossy().to_string().into());
                reload_tx(&ui, &mut editor.borrow_mut());
            }
        }
    });

    ui.on_tx_browse_out({
        let weak = ui.as_weak();
        move || {
            if let Some(path) = rfd::FileDialog::new().add_filter("WAV", &["wav"]).set_file_name("sstv_tx.wav").save_file() {
                weak.unwrap().set_tx_out_path(path.to_string_lossy().to_string().into());
            }
        }
    });

    // モードや入力の種類が変わった
    ui.on_tx_preview_changed({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move || reload_tx(&weak.unwrap(), &mut editor.borrow_mut())
    });

    // 文字・フォント・大きさの入力欄が編集された
    ui.on_tx_fields_changed({
        let weak = ui.as_weak();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            let mut ed = editor.borrow_mut();
            read_fields(&ui, &mut ed);
            render_tx(&ui, &mut ed);
            // フォントと大きさが変わったら保存する(文字そのものは、送信したときに履歴へ入る)
            let k = 256.0 / ed.mode.height() as f32;
            let fonts: Vec<String> = ed.items.iter().map(|it| it.font.clone()).collect();
            let sizes: Vec<f32> = ed.items.iter().map(|it| (it.size * k).round()).collect();
            let mut st = ctl.settings.lock().unwrap();
            if st.text_fonts != fonts || st.text_sizes != sizes {
                st.text_fonts = fonts;
                st.text_sizes = sizes;
                st.save();
            }
        }
    });

    // 点線の枠をドラッグして文字の位置を決める
    ui.on_tx_mouse_down({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move |x, y| {
            let ui = weak.unwrap();
            let mut ed = editor.borrow_mut();
            let (ix, iy) = to_image_coords(&ui, &ed, x, y);
            if ed.mouse_down(ix, iy) {
                render_tx(&ui, &mut ed);
            }
        }
    });
    ui.on_tx_mouse_move({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move |x, y| {
            let ui = weak.unwrap();
            let mut ed = editor.borrow_mut();
            let (ix, iy) = to_image_coords(&ui, &ed, x, y);
            if ed.mouse_move(ix, iy) {
                render_tx(&ui, &mut ed);
            }
        }
    });
    ui.on_tx_mouse_up({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move || {
            let ui = weak.unwrap();
            let mut ed = editor.borrow_mut();
            if ed.mouse_up() {
                render_tx(&ui, &mut ed);
            }
        }
    });

    // 送信するテンプレート画像(フォルダの画像一覧)
    ui.on_tx_template_pick({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move |i| {
            let ui = weak.unwrap();
            let Some(p) = templates::path_of(i.max(0) as usize) else {
                return;
            };
            ui.set_tx_in_index(0);
            ui.set_tx_in_path(p.to_string_lossy().to_string().into());
            reload_tx(&ui, &mut editor.borrow_mut());
        }
    });
    ui.on_tx_template_reload({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let dir = ctl.settings.lock().unwrap().template_dir.clone();
            templates::load_async(PathBuf::from(dir), weak.clone());
        }
    });

    // 設定メニュー: 保存先フォルダ、テンプレートのフォルダ
    ui.on_set_save_dir({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let Some(dir) = rfd::FileDialog::new().set_title("受信画像の保存フォルダ").pick_folder() else {
                return;
            };
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.save_dir = dir.to_string_lossy().to_string();
            st.save();
            show_settings(&ui, &st);
            history::load_dir_async(dir, weak.clone()); // 履歴も、その保存先の内容に切り替える
        }
    });
    ui.on_set_template_dir({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let Some(dir) = rfd::FileDialog::new().set_title("テンプレート画像のフォルダ").pick_folder() else {
                return;
            };
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.template_dir = dir.to_string_lossy().to_string();
            st.save();
            show_settings(&ui, &st);
            templates::load_async(dir, weak.clone());
        }
    });
    // 受信完了後のファイル名入力窓(空の名前 = 自動の名前で保存)
    ui.on_save_commit({
        let weak = ui.as_weak();
        move |typed| {
            if let Some(ui) = weak.upgrade() {
                savedlg::commit(&ui, typed.as_str());
            }
        }
    });

    // 受信の入力レベル(スライダー)。動かすたびに反映し、離したときに保存する
    ui.on_rx_level_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move |commit| {
            let ui = weak.unwrap();
            let v = ui.get_rx_level();
            ctl.rx_gain_db10.store(session::level_to_db10(v), Ordering::Relaxed);
            let mut st = ctl.settings.lock().unwrap();
            st.rx_level = v;
            if commit {
                st.save();
            }
        }
    });
    // 送信の出力レベル・モニター(送信中でも変えられる)
    ui.on_tx_live_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move |commit| {
            let ui = weak.unwrap();
            let (v, m) = (ui.get_tx_level(), ui.get_tx_monitor());
            ctl.tx.set_gain(v);
            ctl.tx.monitor.store(m, Ordering::Relaxed);
            let mut st = ctl.settings.lock().unwrap();
            st.tx_level = v;
            st.tx_monitor = m;
            if commit {
                st.save();
            }
        }
    });

    // 「保存しない」: 受信した1枚を保存せずに捨てる
    ui.on_save_discard({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                savedlg::discard(&ui);
            }
        }
    });
    // 受信した音声(wav)を保存する/しない
    ui.on_set_save_audio({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move |on| {
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.save_audio = on;
            st.save();
            show_settings(&ui, &st);
            ui.set_status(format!("受信した音声(wav)の保存: {}", if on { "する" } else { "しない" }).into());
        }
    });
    // 受信履歴の右クリック「メイン画面に映す」: 保存してある画像を、メインの画像表示に出す
    ui.on_hist_show({
        let weak = ui.as_weak();
        move |i| {
            let ui = weak.unwrap();
            let Some(e) = history::get(i.max(0) as usize) else { return };
            match image::open(&e.path) {
                Ok(img) => {
                    let rgb = img.to_rgb8();
                    let (w, h) = (rgb.width() as usize, rgb.height() as usize);
                    let scale = (650 / w.max(1)).min(520 / h.max(1)).max(1);
                    let buf = view::display_buffer(rgb.as_raw(), w, h, scale, None);
                    ui.set_picture(slint::Image::from_rgb8(buf));
                    let name = e.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                    ui.set_status(format!("履歴の画像をメイン画面に映しました: {name}(受信が進むと、受信中の画像に切り替わります)").into());
                }
                Err(err) => ui.set_status(format!("エラー: 画像を開けません: {err}").into()),
            }
        }
    });

    // 保存形式(jpg / png)
    ui.on_set_save_format({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move |fmt| {
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.image_format = fmt.to_string();
            st.save();
            show_settings(&ui, &st);
            ui.set_status(format!("受信画像の保存形式: {}", st.ext().to_uppercase()).into());
        }
    });

    // ノイズ低減(弱い信号の画像に自動でかける)のオン/オフ
    ui.on_toggle_denoise({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.denoise = !st.denoise;
            st.save();
            show_settings(&ui, &st);
            ui.set_status(format!("ノイズ低減: {}", if st.denoise { "オン(弱い信号の画像に自動でかけます)" } else { "オフ" }).into());
        }
    });

    // 使い方ガイド(guide/guide.html)をブラウザで開く
    ui.on_open_guide({
        let weak = ui.as_weak();
        move || {
            let ui = weak.unwrap();
            match find_guide() {
                Some(p) => {
                    if let Err(e) = open::that(&p) {
                        ui.set_status(format!("エラー: ガイドを開けません: {e}").into());
                    }
                }
                None => ui.set_status("使い方ガイドが見つかりません(アプリの隣の guide フォルダに guide.html を置いてください)".into()),
            }
        }
    });

    // 受信履歴の右クリック: ファイル名の変更、削除
    ui.on_hist_rename({
        let weak = ui.as_weak();
        move |i| {
            let ui = weak.unwrap();
            if let Some(e) = history::get(i.max(0) as usize) {
                let stem = e.path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                ui.set_rename_text(stem.into());
                ui.set_rename_index(i);
                ui.set_rename_open(true);
            }
        }
    });
    ui.on_hist_rename_commit({
        let weak = ui.as_weak();
        move || {
            let ui = weak.unwrap();
            let idx = ui.get_rename_index().max(0) as usize;
            match history::rename(&ui, idx, ui.get_rename_text().as_str()) {
                Ok(()) => {
                    ui.set_rename_open(false);
                    ui.set_status("ファイル名を変更しました".into());
                }
                Err(e) => ui.set_status(format!("エラー: {e}").into()), // 入力欄は開いたままにして、直せるようにする
            }
        }
    });
    ui.on_hist_delete({
        let weak = ui.as_weak();
        move |i, with_file| {
            let ui = weak.unwrap();
            match history::remove(&ui, i.max(0) as usize, with_file) {
                Ok(()) => ui.set_status(if with_file { "画像を削除しました" } else { "履歴から外しました" }.into()),
                Err(e) => ui.set_status(format!("エラー: {e}").into()),
            }
        }
    });

    ui.on_tx_start({
        let weak = ui.as_weak();
        let tx_current = tx_current.clone();
        let tx_handle = tx_handle.clone();
        let out_devices = out_devices.clone();
        let com_ports = com_ports.clone();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            if let Some(old) = tx_current.borrow_mut().take() {
                old.store(true, Ordering::Relaxed);
            }
            let in_path = ui.get_tx_in_path().to_string();
            if in_path.trim().is_empty() {
                ui.set_tx_status("入力ファイルを指定してください".into());
                return;
            }
            let input = if ui.get_tx_in_index() == 0 {
                // 元画像 + 4か所の文字(点線の枠は入らない)
                let mut ed = editor.borrow_mut();
                read_fields(&ui, &mut ed);
                ed.set_mode(current_tx_mode(&ui));
                if ed.base.is_none() {
                    match tx::load_fitted(Path::new(&in_path), ed.mode) {
                        Ok(rgb) => ed.base = Some(rgb),
                        Err(e) => {
                            ui.set_tx_status(format!("エラー: {e}").into());
                            return;
                        }
                    }
                }
                // 使った文字を、それぞれの欄の履歴へ(過去10回)
                {
                    let mut st = ctl.settings.lock().unwrap();
                    for i in 0..4 {
                        let t = ed.items[i].text.clone();
                        st.push_history(i, &t);
                    }
                    st.save();
                    set_text_history(&ui, &st);
                }
                TxInput::Image(ed.compose())
            } else {
                TxInput::Wav(PathBuf::from(&in_path))
            };
            let output = if ui.get_tx_out_index() == 0 {
                match out_devices.get(ui.get_tx_dev_index().max(0) as usize) {
                    Some(d) => TxOutput::Line(d.clone()),
                    None => {
                        ui.set_tx_status("出力デバイスがありません".into());
                        return;
                    }
                }
            } else {
                let p = ui.get_tx_out_path().to_string();
                TxOutput::Wav(PathBuf::from(if p.trim().is_empty() { "sstv_tx.wav".to_string() } else { p }))
            };
            // PTT(CI-V)はLINEアウトのときだけ使う
            let ptt = if ui.get_tx_out_index() == 0 {
                match ptt_cfg(&ui, &com_ports.borrow()) {
                    Ok(c) => c,
                    Err(e) => {
                        ui.set_tx_status(format!("エラー: {e}").into());
                        return;
                    }
                }
            } else {
                None
            };
            let job = TxJob { input, mode: Mode::ALL[ui.get_tx_mode_index().clamp(0, 8) as usize], output, ptt, live: ctl.tx.clone() };

            let stop = Arc::new(AtomicBool::new(false));
            *tx_current.borrow_mut() = Some(stop.clone());
            ui.set_tx_running(true);
            ui.set_tx_progress(0.0);
            ui.set_tx_status("開始中...".into());
            let weak2 = weak.clone();
            *tx_handle.borrow_mut() = Some(std::thread::spawn(move || tx::run(job, stop, weak2)));
        }
    });

    ui.on_tx_stop({
        let weak = ui.as_weak();
        let tx_current = tx_current.clone();
        let editor = editor.clone();
        move || {
            if let Some(old) = tx_current.borrow_mut().take() {
                old.store(true, Ordering::Relaxed);
            }
            let ui = weak.unwrap();
            ui.set_tx_running(false);
            ui.set_tx_status("停止しました".into());
            // 白線を消して、元の画像(点線の枠つき)に戻す
            render_tx(&ui, &mut editor.borrow_mut());
        }
    });

    ui.run()
}
