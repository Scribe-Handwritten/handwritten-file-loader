// Embeds the Scribe logo as the exe's icon (shown in Explorer, on shortcuts and in the taskbar).
fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/app.ico");
        res.set("ProductName", "Handwritten File Loader");
        res.set("FileDescription", "Handwritten File Loader");
        res.compile().expect("embedding the app icon failed");
    }
}
