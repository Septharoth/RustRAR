fn main() {
    println!("cargo:rerun-if-changed=assets/logo.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/logo.ico").set("ProductName", "RustRAR").set("FileDescription", "RustRAR archive manager");
        res.compile().expect("the Windows SDK's resource compiler");
    }
}
