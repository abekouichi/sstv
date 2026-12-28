fn main() {
    slint_build::compile("ui/main.slint").expect("slint compile");

    // Windows の exe(エクスプローラ・タスクバー)に付けるアイコン
    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon.png");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.compile().expect("icon resource");
    }
}
