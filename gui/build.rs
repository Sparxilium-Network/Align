fn main() {
    // Fluent on every platform, so the window looks the same everywhere. Text comes from
    // locales/*.json through the T global (src/i18n.rs), not from Slint's @tr.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the Slint UI");
    println!("cargo:rerun-if-changed=assets/icons/align.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        winresource::WindowsResource::new()
            .set_icon("assets/icons/align.ico")
            .set("ProductName", "Align")
            .set("FileDescription", "Align desktop manager for Minecraft servers")
            .set("OriginalFilename", "align-gui.exe")
            .compile()
            .expect("embed the Windows icon and version resources");
    }
}
