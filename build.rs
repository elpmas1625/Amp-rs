fn main() {
    println!("cargo:rerun-if-changed=resources/icon.ico");

    if std::env::var_os("CARGO_CFG_TARGET_OS").as_deref() == Some(std::ffi::OsStr::new("windows")) {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("resources/icon.ico");
        res.compile()
            .expect("failed to compile Windows icon resource");
    }
}
