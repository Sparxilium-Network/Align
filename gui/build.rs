/// One version for the agent and the GUI; in the agent because its Docker build sees only that folder.
const VERSION: &str = "../agent/src/version.txt";

fn main() {
    // Fluent on every platform, so the window looks the same everywhere. Text comes from
    // locales/*.json through the T global (src/text/i18n.rs), not from Slint's @tr.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("compile the Slint UI");
    println!("cargo:rerun-if-changed=assets/icons/align.ico");
    println!("cargo:rerun-if-changed={VERSION}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let version = std::fs::read_to_string(VERSION).expect("read the version");
        let version = version.trim();
        let number = version.split('.').fold(0, |n, x| n << 16 | x.parse::<u64>().expect("a version of four numbers"));
        winresource::WindowsResource::new()
            .set("FileVersion", version)
            .set("ProductVersion", version)
            .set_version_info(winresource::VersionInfo::FILEVERSION, number)
            .set_version_info(winresource::VersionInfo::PRODUCTVERSION, number)
            .set_icon("assets/icons/align.ico")
            .set("ProductName", "Align")
            .set("FileDescription", "Align desktop manager for Minecraft servers")
            .set("OriginalFilename", "align-gui.exe")
            .compile()
            .expect("embed the Windows icon and version resources");
    }
}
