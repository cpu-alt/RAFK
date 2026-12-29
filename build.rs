fn main() {
    println!("cargo:rerun-if-changed=assets");
    #[cfg(windows)] // the computer that builds…
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        // …and the one RAFK is built for
        winresource::WindowsResource::new()
            .set_icon("assets/rafk.ico")
            .set_icon_with_id("assets/rafk-paused.ico", "2")
            .set("ProductName", "RAFK")
            .set("FileDescription", "RAFK, Roblox anti-AFK")
            .set("LegalCopyright", "MIT, cpu-alt")
            .compile()
            .expect("Windows resources");
    }
}
