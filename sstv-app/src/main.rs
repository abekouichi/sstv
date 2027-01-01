#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod devices;
mod history;
mod mainpic;
mod order;
mod ptt;
mod savedlg;
mod session;
mod settings;
mod sources;
mod templates;
mod textov;
mod textset;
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
        (ui.get_tx_text_0(), ui.get_tx_font_0(), ui.get_tx_size_0(), ui.get_tx_color_0()),
        (ui.get_tx_text_1(), ui.get_tx_font_1(), ui.get_tx_size_1(), ui.get_tx_color_1()),
        (ui.get_tx_text_2(), ui.get_tx_font_2(), ui.get_tx_size_2(), ui.get_tx_color_2()),
        (ui.get_tx_text_3(), ui.get_tx_font_3(), ui.get_tx_size_3(), ui.get_tx_color_3()),
    ];
    let bi = [
        (ui.get_tx_bold_0(), ui.get_tx_italic_0()),
        (ui.get_tx_bold_1(), ui.get_tx_italic_1()),
        (ui.get_tx_bold_2(), ui.get_tx_italic_2()),
        (ui.get_tx_bold_3(), ui.get_tx_italic_3()),
    ];
    for (i, (t, f, s, c)) in v.into_iter().enumerate() {
        ed.items[i].bold = bi[i].0;
        ed.items[i].italic = bi[i].1;
        if let Some((_, rgb)) = txedit::COLORS.get(c.max(0) as usize) {
            ed.items[i].color = *rgb;
        }
        ed.items[i].text = t.to_string();
        if let Some(name) = ed.fonts.families().get(f.max(0) as usize) {
            ed.items[i].font = name.clone();
        }
        ed.items[i].size = s as f32;
    }
}

fn set_field(ui: &MainWindow, i: usize, text: &str, font: i32, size: i32, color: i32) {
    match i {
        0 => {
            ui.set_tx_text_0(text.into());
            ui.set_tx_font_0(font);
            ui.set_tx_size_0(size);
            ui.set_tx_color_0(color);
        }
        1 => {
            ui.set_tx_text_1(text.into());
            ui.set_tx_font_1(font);
            ui.set_tx_size_1(size);
            ui.set_tx_color_1(color);
        }
        2 => {
            ui.set_tx_text_2(text.into());
            ui.set_tx_font_2(font);
            ui.set_tx_size_2(size);
            ui.set_tx_color_2(color);
        }
        _ => {
            ui.set_tx_text_3(text.into());
            ui.set_tx_font_3(font);
            ui.set_tx_size_3(size);
            ui.set_tx_color_3(color);
        }
    }
}

/// エディタ → UIの入力欄(テンプレート適用やモード変更のあと)
fn write_fields(ui: &MainWindow, ed: &Editor) {
    for i in 0..4 {
        let it = &ed.items[i];
        let fi = ed.fonts.families().iter().position(|f| *f == it.font).unwrap_or(ed.fonts.default_index());
        set_field(ui, i, &it.text, fi as i32, it.size.round() as i32, txedit::color_index(it.color) as i32);
        match i {
            0 => {
                ui.set_tx_bold_0(it.bold);
                ui.set_tx_italic_0(it.italic);
            }
            1 => {
                ui.set_tx_bold_1(it.bold);
                ui.set_tx_italic_1(it.italic);
            }
            2 => {
                ui.set_tx_bold_2(it.bold);
                ui.set_tx_italic_2(it.italic);
            }
            _ => {
                ui.set_tx_bold_3(it.bold);
                ui.set_tx_italic_3(it.italic);
            }
        }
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
    if ui.get_tx_tpl_mode() == 1 {
        textset::refresh(ui, ed); // テキストの一覧は、いまの送信画像で見た目を描き直す
    }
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
    ui.set_abort_other(st.abort_other);
    ui.set_abort_sync(st.abort_sync);
    ui.set_abort_sync_secs(st.abort_sync_secs.clamp(1, 120) as i32);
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

fn string_model(v: &[String]) -> ModelRc<SharedString> {
    ModelRc::new(VecModel::from(v.iter().map(|s| SharedString::from(s.as_str())).collect::<Vec<_>>()))
}

/// COMポートの一覧を入れ替える。保存したポート → 選んでいたポート の順で、あれば選ぶ
fn set_com_ports(ui: &MainWindow, old: &[String], ports: &[String], saved: &str) {
    let cur = old.get(ui.get_tx_com_index().max(0) as usize).cloned().unwrap_or_default();
    ui.set_com_ports(string_model(ports));
    ui.set_tx_com_index(devices::pick(ports, &[saved, &cur]) as i32);
}

/// 音声デバイスの一覧を画面に入れる。保存した名前の機器があれば、それを選ぶ
/// (なければ、いま選んでいる機器 → 標準の機器)。保存した名前は書き換えないので、つなぎ直せば戻る
fn show_devices(ui: &MainWindow, old: &devices::Lists, new: &devices::Lists, st: &Settings, ctl: &Ctl) {
    let at = |list: &[String], i: i32| list.get(i.max(0) as usize).cloned().unwrap_or_default();
    let cur_in = at(&old.inputs, ui.get_device_index());
    let cur_loop = at(&old.outputs, ui.get_out_index());
    let cur_tx = at(&old.outputs, ui.get_tx_dev_index());
    let def_in = sources::default_input_device().unwrap_or_default();
    let def_out = sources::default_output_device().unwrap_or_default();

    ui.set_devices(string_model(&new.inputs));
    ui.set_out_devices(string_model(&new.outputs));
    // モニターの出力デバイスの選択肢(先頭 = パソコンの標準の出力デバイス)
    let mut mon = vec!["標準の出力デバイス".to_string()];
    mon.extend(new.outputs.iter().cloned());
    ui.set_tx_mon_devs(string_model(&mon));

    ui.set_device_index(devices::pick(&new.inputs, &[&st.rx_device, &cur_in, &def_in]) as i32);
    ui.set_out_index(devices::pick(&new.outputs, &[&st.rx_loop_device, &cur_loop, &def_out]) as i32);
    ui.set_tx_dev_index(devices::pick(&new.outputs, &[&st.tx_device, &cur_tx, &def_out]) as i32);
    let found = new.outputs.iter().position(|d| *d == st.tx_monitor_dev);
    ui.set_tx_mon_index(found.map_or(0, |i| i as i32 + 1));
    // 送信が使う名前は、画面の表示に合わせる
    *ctl.tx.monitor_dev.lock().unwrap() = found.map(|i| new.outputs[i].clone()).unwrap_or_default();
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
        baud: ptt::BAUDS[(ui.get_tx_baud_index().max(0) as usize).min(ptt::BAUDS.len() - 1)],
        proto: ptt::RADIOS[(ui.get_tx_radio_index().max(0) as usize).min(ptt::RADIOS.len() - 1)].proto,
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

    // 音声デバイスとCOMポートの一覧(起動後の抜き差しは、下の監視で反映する)
    let lists = Rc::new(RefCell::new(devices::scan()));
    // COMポート一覧(CI-V PTT用)
    let com_ports = Rc::new(RefCell::new(lists.borrow().com_ports.clone()));
    set_com_ports(&ui, &[], &com_ports.borrow(), "");
    let radios: Vec<SharedString> = ptt::RADIOS.iter().map(|r| SharedString::from(r.name)).collect();
    ui.set_ptt_radios(ModelRc::new(VecModel::from(radios)));
    ui.on_com_refresh({
        let weak = ui.as_weak();
        let com_ports = com_ports.clone();
        move || {
            let new = ptt::list_ports();
            let ui = weak.unwrap();
            let saved = ui.get_tx_com_wanted();
            set_com_ports(&ui, &com_ports.borrow(), &new, &saved);
            *com_ports.borrow_mut() = new;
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
        let mon_level = st.monitor_level.unwrap_or(st.tx_level);
        ui.set_tx_mon_level(mon_level);
        ctl.tx.set_monitor_gain(mon_level);
        // 前回の選択(入力元・モード・出力先・デバイス)
        let rx_mode = st.rx_mode.clamp(0, 9);
        ui.set_source_index(st.rx_source.clamp(0, 3));
        ui.set_mode_index(rx_mode);
        ctl.mode.store(rx_mode as usize, Ordering::Relaxed);
        ui.set_tx_in_index(st.tx_source.clamp(0, 1));
        ui.set_tx_mode_index(st.tx_mode.clamp(0, 8));
        ui.set_tx_out_index(st.tx_output.clamp(0, 1));
        show_devices(&ui, &devices::Lists::default(), &lists.borrow(), &st, &ctl);
        // PTT
        ui.set_tx_ptt_index(st.ptt_mode.clamp(0, 1));
        let radio = ptt::RADIOS.iter().position(|r| r.name == st.ptt_radio).unwrap_or(0);
        ui.set_tx_radio_index(radio as i32);
        ui.set_tx_baud_index(ptt::BAUDS.iter().position(|b| *b == st.ptt_baud).unwrap_or(0) as i32);
        ui.set_tx_com_wanted(st.ptt_port.clone().into());
        set_com_ports(&ui, &[], &com_ports.borrow(), &st.ptt_port);
        ctl.tx.set_gain(st.tx_level);
        ctl.tx.monitor.store(st.tx_monitor, Ordering::Relaxed);
        set_text_history(&ui, &st);
        history::load_dir_async(PathBuf::from(&st.save_dir), ui.as_weak());
        textset::set_order(st.tpl_order_texts.clone());
        templates::load_async(PathBuf::from(&st.template_dir), st.tpl_order_images.clone(), ui.as_weak());
        *ctl.settings.lock().unwrap() = st;
    }

    // 送信画像の編集(文字の植え込み、点線枠のドラッグ、テンプレート)
    let editor = Rc::new(RefCell::new(Editor::new(textov::Fonts::load())));
    {
        let mut ed = editor.borrow_mut();
        ed.set_mode(current_tx_mode(&ui)); // 文字の大きさの換算より前に、前回のモードにする
        let fam: Vec<SharedString> = ed.fonts.families().iter().map(|f| SharedString::from(f.as_str())).collect();
        ui.set_tx_fonts(ModelRc::new(VecModel::from(fam)));
        ui.set_tx_colors(ModelRc::new(VecModel::from(txedit::COLORS.iter().map(|(n, _)| SharedString::from(*n)).collect::<Vec<_>>())));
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
                if let Some(&c) = st.text_colors.get(i) {
                    ed.items[i].color = c;
                }
                ed.items[i].bold = st.text_bold.get(i).copied().unwrap_or(false);
                ed.items[i].italic = st.text_italic.get(i).copied().unwrap_or(false);
                if let Some(&s) = st.text_sizes.get(i) {
                    if s.is_finite() && s >= 1.0 {
                        ed.items[i].size = (s * k).round().clamp(6.0, 200.0);
                    }
                }
            }
        }
        write_fields(&ui, &ed);
        render_tx(&ui, &mut ed);
        let dir = PathBuf::from(ctl.settings.lock().unwrap().template_dir.clone());
        textset::reload(&dir, &ui, &mut ed);
    }

    // 起動後につないだ(外した)USB機器を、一覧に反映する
    let device_timer = slint::Timer::default();
    device_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(500), {
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        let lists = lists.clone();
        let com_ports = com_ports.clone();
        let rx = devices::watch(lists.borrow().clone());
        move || {
            let Some(new) = rx.try_iter().last() else { return };
            let Some(ui) = weak.upgrade() else { return };
            let st = ctl.settings.lock().unwrap().clone();
            show_devices(&ui, &lists.borrow(), &new, &st, &ctl);
            if new.com_ports != *com_ports.borrow() {
                set_com_ports(&ui, &com_ports.borrow(), &new.com_ports, &st.ptt_port);
                *com_ports.borrow_mut() = new.com_ports.clone();
            }
            *lists.borrow_mut() = new;
        }
    });

    // 入力元・モード・出力先・デバイスを選んだら、保存する(次の起動で反映)。
    // what: 0 = 入力元・モード・出力先、1 = ライン入力、2 = PC再生音、3 = 送信の出力、4 = モニター、
    // 5 = PTTの有無・ボーレート、6 = COMポート、7 = PTT機種(標準のボーレートも入れる)
    ui.on_prefs_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        let lists = lists.clone();
        let com_ports = com_ports.clone();
        move |what| {
            let ui = weak.unwrap();
            let l = lists.borrow();
            let at = |list: &[String], i: i32| list.get(i.max(0) as usize).cloned().unwrap_or_default();
            let mut st = ctl.settings.lock().unwrap();
            match what {
                1 => st.rx_device = at(&l.inputs, ui.get_device_index()),
                2 => st.rx_loop_device = at(&l.outputs, ui.get_out_index()),
                3 => st.tx_device = at(&l.outputs, ui.get_tx_dev_index()),
                4 => {
                    let i = ui.get_tx_mon_index();
                    st.tx_monitor_dev = if i >= 1 { at(&l.outputs, i - 1) } else { String::new() };
                    *ctl.tx.monitor_dev.lock().unwrap() = st.tx_monitor_dev.clone();
                }
                5..=7 => {
                    let radio = &ptt::RADIOS[(ui.get_tx_radio_index().max(0) as usize).min(ptt::RADIOS.len() - 1)];
                    if what == 7 {
                        if let Some(i) = ptt::BAUDS.iter().position(|b| *b == radio.baud) {
                            ui.set_tx_baud_index(i as i32);
                        }
                    }
                    st.ptt_mode = ui.get_tx_ptt_index();
                    st.ptt_radio = radio.name.to_string();
                    st.ptt_baud = ptt::BAUDS[(ui.get_tx_baud_index().max(0) as usize).min(ptt::BAUDS.len() - 1)];
                    if what == 6 {
                        st.ptt_port = at(&com_ports.borrow(), ui.get_tx_com_index());
                        ui.set_tx_com_wanted(st.ptt_port.clone().into());
                    }
                }
                _ => {
                    st.rx_source = ui.get_source_index();
                    st.rx_mode = ui.get_mode_index();
                    st.tx_source = ui.get_tx_in_index();
                    st.tx_mode = ui.get_tx_mode_index();
                    st.tx_output = ui.get_tx_out_index();
                }
            }
            st.save();
        }
    });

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
        let lists = lists.clone();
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
                1 => match lists.borrow().inputs.get(ui.get_device_index().max(0) as usize) {
                    Some(d) => Source::Line { device: d.clone() },
                    None => {
                        ui.set_status("入力デバイスがありません".into());
                        return;
                    }
                },
                2 => match lists.borrow().outputs.get(ui.get_out_index().max(0) as usize) {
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
            ui.set_tx_status("接続テスト中...".into());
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
            let colors: Vec<[u8; 3]> = ed.items.iter().map(|it| it.color).collect();
            let bolds: Vec<bool> = ed.items.iter().map(|it| it.bold).collect();
            let italics: Vec<bool> = ed.items.iter().map(|it| it.italic).collect();
            let mut st = ctl.settings.lock().unwrap();
            if st.text_fonts != fonts || st.text_sizes != sizes || st.text_colors != colors || st.text_bold != bolds || st.text_italic != italics {
                st.text_fonts = fonts;
                st.text_sizes = sizes;
                st.text_colors = colors;
                st.text_bold = bolds;
                st.text_italic = italics;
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
            ui.invoke_prefs_changed(0);
            ui.set_tx_in_path(p.to_string_lossy().to_string().into());
            reload_tx(&ui, &mut editor.borrow_mut());
        }
    });
    // テンプレートの「画像」「テキスト」の切り替え。押すたびに、フォルダを読み直す
    ui.on_tx_tpl_mode_set({
        let weak = ui.as_weak();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move |m| {
            let ui = weak.unwrap();
            ui.set_tx_tpl_mode(m);
            let dir = PathBuf::from(ctl.settings.lock().unwrap().template_dir.clone());
            if m == 0 {
                let ord = ctl.settings.lock().unwrap().tpl_order_images.clone();
                templates::load_async(dir, ord, weak.clone());
            } else {
                textset::reload(&dir, &ui, &mut editor.borrow_mut());
            }
        }
    });
    // 保存してある4つのテキストを選ぶ → 送信画像に表示され、内容も位置も、そのあと変えられる
    ui.on_tx_textset_pick({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move |i| {
            let ui = weak.unwrap();
            let Some(p) = textset::path_of(i.max(0) as usize) else { return };
            match textset::load(&p) {
                Ok(set) => {
                    {
                        let mut ed = editor.borrow_mut();
                        let h = ed.dims().1;
                        let fam: Vec<String> = ed.fonts.families().to_vec();
                        textset::apply(&set, &mut ed.items, h, &fam);
                        write_fields(&ui, &ed);
                    }
                    ui.invoke_tx_fields_changed(); // 画像を描き直し、フォント・大きさ・色を保存
                    ui.set_tx_status(format!("テキストを読み込みました: {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()).into());
                }
                Err(e) => ui.set_tx_status(format!("エラー: テキストを読めません: {e}").into()),
            }
        }
    });
    // 一覧のカードを、左クリックのままドラッグして、表示順を変える(画像・テキスト共通)。順番は保存される
    ui.on_tx_tpl_move({
        let weak = ui.as_weak();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move |from, to| {
            let ui = weak.unwrap();
            let (from, to) = (from.max(0) as usize, to.max(0) as usize);
            if from == to {
                return;
            }
            let dir = PathBuf::from(ctl.settings.lock().unwrap().template_dir.clone());
            if ui.get_tx_tpl_mode() == 0 {
                let mut names = templates::current_names();
                order::move_item(&mut names, from, to);
                let ord = {
                    let mut st = ctl.settings.lock().unwrap();
                    st.tpl_order_images = names;
                    st.save();
                    st.tpl_order_images.clone()
                };
                templates::load_async(dir, ord, weak.clone());
            } else {
                textset::move_to(from, to);
                let names = textset::current_names();
                {
                    let mut st = ctl.settings.lock().unwrap();
                    st.tpl_order_texts = names.clone();
                    st.save();
                }
                textset::set_order(names);
                textset::refresh(&ui, &mut editor.borrow_mut());
            }
        }
    });
    // 右クリック「削除」: 保存してある4つのテキスト(セット)のファイルを消す
    ui.on_tx_textset_delete({
        let weak = ui.as_weak();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move |i| {
            let ui = weak.unwrap();
            let Some(p) = textset::path_of(i.max(0) as usize) else { return };
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match std::fs::remove_file(&p) {
                Ok(()) => {
                    let dir = PathBuf::from(ctl.settings.lock().unwrap().template_dir.clone());
                    textset::reload(&dir, &ui, &mut editor.borrow_mut());
                    ui.set_tx_status(format!("テキストを削除しました: {name}").into());
                }
                Err(e) => ui.set_tx_status(format!("エラー: 削除できません: {e}").into()),
            }
        }
    });
    // いまの4つのテキストを、セットにして、テンプレートのフォルダへ保存する
    ui.on_tx_textset_save({
        let weak = ui.as_weak();
        let editor = editor.clone();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            let dir = PathBuf::from(ctl.settings.lock().unwrap().template_dir.clone());
            let set = {
                let mut ed = editor.borrow_mut();
                read_fields(&ui, &mut ed);
                textset::from_items(&ed.items, ed.dims().1)
            };
            let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S").to_string();
            match textset::save(&dir, &set, &stamp) {
                Ok(p) => {
                    // 新しく保存したセットは、一覧の先頭に置く
                    {
                        let mut st = ctl.settings.lock().unwrap();
                        let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                        st.tpl_order_texts.retain(|n| *n != name);
                        st.tpl_order_texts.insert(0, name);
                        st.save();
                        textset::set_order(st.tpl_order_texts.clone());
                    }
                    textset::reload(&dir, &ui, &mut editor.borrow_mut());
                    ui.set_tx_status(format!("4つのテキストを保存しました: {}", p.display()).into());
                }
                Err(e) => ui.set_tx_status(format!("エラー: {e}").into()),
            }
        }
    });
    ui.on_tx_template_reload({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let (dir, ord) = {
                let st = ctl.settings.lock().unwrap();
                (st.template_dir.clone(), st.tpl_order_images.clone())
            };
            templates::load_async(PathBuf::from(dir), ord, weak.clone());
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
        let editor = editor.clone();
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
            textset::reload(&dir, &ui, &mut editor.borrow_mut());
            templates::load_async(dir, st.tpl_order_images.clone(), weak.clone());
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
    // 送信の出力レベル・モニターのオン/オフと音量(送信中でも変えられる)
    ui.on_tx_live_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move |commit| {
            let ui = weak.unwrap();
            let (v, m, mv) = (ui.get_tx_level(), ui.get_tx_monitor(), ui.get_tx_mon_level());
            ctl.tx.set_gain(v);
            ctl.tx.set_monitor_gain(mv);
            ctl.tx.monitor.store(m, Ordering::Relaxed);
            let mut st = ctl.settings.lock().unwrap();
            st.tx_level = v;
            st.tx_monitor = m;
            st.monitor_level = Some(mv);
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
    // 受信を中断する条件
    ui.on_abort_changed({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            let mut st = ctl.settings.lock().unwrap();
            st.abort_other = ui.get_abort_other();
            st.abort_sync = ui.get_abort_sync();
            st.abort_sync_secs = ui.get_abort_sync_secs().clamp(1, 120) as u32;
            st.save();
        }
    });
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
    // 受信のメイン画面の右クリック「保存」: ファイル名入力窓を出す
    ui.on_picture_save({
        let weak = ui.as_weak();
        let ctl = ctl.clone();
        move || {
            let ui = weak.unwrap();
            let Some(p) = mainpic::get() else {
                ui.set_status("保存する画像がありません".into());
                return;
            };
            let settings = ctl.settings.lock().unwrap().clone();
            let thumb = view::thumb_buffer(&p.rgb, p.w, p.h, history::THUMB_W, history::THUMB_H, 24);
            savedlg::enqueue(&ui, savedlg::Pending {
                rgb: p.rgb,
                w: p.w,
                h: p.h,
                mode_name: p.mode_name,
                partial: false,
                manual: true,
                when: chrono::Local::now(),
                settings,
                thumb,
                wav: None,
            });
        }
    });
    // 受信のメイン画面の右クリック「ノイズ低減」
    ui.on_picture_denoise({
        let weak = ui.as_weak();
        move || {
            let ui = weak.unwrap();
            let msg = if mainpic::denoise(&ui) {
                "ノイズ低減をかけました(残すには、右クリックの「保存」)"
            } else {
                "ノイズ低減をかける画像がありません"
            };
            ui.set_status(msg.into());
        }
    });
    // 送信のメイン画面の右クリック「テキスト込みでPNGで保存」(点線の枠と番号は含まない)
    ui.on_tx_picture_save({
        let weak = ui.as_weak();
        let editor = editor.clone();
        move || {
            let (rgb, (w, h)) = {
                let mut ed = editor.borrow_mut();
                (ed.compose(), ed.dims())
            };
            let name = format!("TX_{}.png", chrono::Local::now().format("%Y%m%d_%H%M%S"));
            let Some(mut path) = rfd::FileDialog::new().add_filter("PNG", &["png"]).set_file_name(name).save_file() else {
                return;
            };
            if !path.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) {
                path.as_mut_os_string().push(".png");
            }
            let msg = match image::save_buffer_with_format(&path, &rgb, w as u32, h as u32, image::ExtendedColorType::Rgb8, image::ImageFormat::Png) {
                Ok(()) => format!("送信画像を保存しました: {}", path.display()),
                Err(e) => format!("送信画像を保存できません: {e}"),
            };
            weak.unwrap().set_tx_status(msg.into());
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
                    let scale = mainpic::fit_scale(w, h);
                    let mode_name = sstv_core::Mode::ALL.iter().map(|m| m.name()).find(|n| *n == e.mode).unwrap_or("");
                    mainpic::set(mainpic::MainPic { rgb: rgb.as_raw().clone(), w, h, mode_name });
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
        let lists = lists.clone();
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
                match lists.borrow().outputs.get(ui.get_tx_dev_index().max(0) as usize) {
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
