//! The Windows application manifest `build.rs` embeds (#2011): a lost declaration makes the exe
//! blurry on a scaled display or breaks UTF-8 and long paths, and no other test would notice.
//! Runs on every host; CI's Windows job additionally builds the exe with the manifest embedded.

const MANIFEST: &str = include_str!("../windows/simee.manifest");

#[test]
fn the_manifest_declares_what_the_app_needs() {
    for needle in [
        "PerMonitorV2",
        "Microsoft.Windows.Common-Controls",
        "version=\"6.0.0.0\"",
        "<activeCodePage xmlns=\"http://schemas.microsoft.com/SMI/2019/WindowsSettings\">UTF-8</activeCodePage>",
        "<longPathAware xmlns=\"http://schemas.microsoft.com/SMI/2016/WindowsSettings\">true</longPathAware>",
        "{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}",
    ] {
        assert!(MANIFEST.contains(needle), "manifest lost {needle}");
    }
}

#[test]
fn the_icon_is_a_real_ico() {
    let ico = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../assets/brand/windows/simee.ico")).unwrap();
    assert_eq!(&ico[..4], &[0, 0, 1, 0], "not an .ico header");
    assert!(u16::from_le_bytes([ico[4], ico[5]]) >= 8, "the sizes the issue lists");
}
