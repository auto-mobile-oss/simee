//! Windows resources for `simee-desktop.exe` (#2011): the icon, a VERSIONINFO block and the
//! application manifest (per-monitor-v2 DPI, Common Controls 6, UTF-8 code page, long paths,
//! the Windows 10/11 `supportedOS` GUID).
//!
//! A build script runs on the host, so it asks the *target* (`CARGO_CFG_TARGET_OS`), never
//! `cfg!(windows)`: a Mac or Linux build is a no-op, and a cross build to Windows embeds.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=windows/simee.manifest");
    println!("cargo:rerun-if-changed=../assets/brand/windows/simee.ico");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.0.0".into());
    let mut res = winresource::WindowsResource::new();
    res.set_icon("../assets/brand/windows/simee.ico")
        .set_manifest_file("windows/simee.manifest")
        .set("ProductName", "simee")
        .set("FileDescription", "simee desktop: iOS simulator and Android emulator devices")
        .set("InternalName", "simee-desktop")
        .set("OriginalFilename", "simee-desktop.exe")
        .set("ProductVersion", &version)
        .set("FileVersion", &version)
        .set("LegalCopyright", "Copyright 2026 Jason Pearson. Apache License 2.0.");
    if let Err(e) = res.compile() {
        println!("cargo:warning=simee-desktop: couldn't embed Windows resources: {e}");
        std::process::exit(1);
    }
}
