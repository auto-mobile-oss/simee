use super::*;
use crate::testing::{have_tools, stored_zip};

const SYS_IMG: &str = include_str!("../testdata/sys-img2-3.xml");
const REPO: &str = include_str!("../testdata/repository2-3.xml");
const SYS_IMG_BASE: &str = "https://dl.google.com/android/repository/sys-img/google_apis/";
const HOST: Host = Host::MACOS_ARM64;

fn sys_img() -> Manifest {
    Manifest::parse(SYS_IMG, SYS_IMG_BASE).expect("parse sys-img fixture")
}

fn repo() -> Manifest {
    Manifest::parse(REPO, REPO_URL).expect("parse repository fixture")
}

fn scratch(name: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("emu-sdk-{name}"))
}

#[test]
fn resolves_newest_stable_system_image() {
    let d = sys_img().resolve(&system_image_path("36", "google_apis", "arm64-v8a"), HOST).expect("resolve");
    // The beta r8 is newer but not stable.
    assert_eq!(d.revision, Revision { major: 7, ..Revision::default() });
    assert_eq!(d.url, format!("{SYS_IMG_BASE}arm64-v8a-36_r07.zip"));
    assert_eq!(d.size, 1_872_691_175);
    assert_eq!(d.sha1, "5a99183b6d924da606260e45fd41a3eb8eca6eb7");
    assert_eq!(d.api_level.as_deref(), Some("36"));
    assert_eq!(d.install_dir(), PathBuf::from("system-images/android-36/google_apis/arm64-v8a"));
    assert_eq!(d.file_name(), "arm64-v8a-36_r07.zip");

    // Duplicate stable entries: the higher revision wins regardless of order.
    let old = sys_img().resolve("system-images;android-24;google_apis;arm64-v8a", HOST).expect("resolve 24");
    assert_eq!(old.revision.major, 29);
}

#[test]
fn resolution_errors() {
    let m = sys_img();
    // Only a canary build exists.
    let e = m.resolve(&system_image_path("CANARY", "google_apis", "arm64-v8a"), HOST).expect_err("canary only");
    assert!(matches!(e, Error::NoArchive(..)), "{e}");
    assert!(e.to_string().contains("no stable archive") && e.to_string().contains("macosx/aarch64"), "{e}");
    let e = m.resolve(&system_image_path("99", "google_apis", "arm64-v8a"), HOST).expect_err("unknown");
    assert!(matches!(e, Error::UnknownPackage(..)), "{e}");
    // An x86-only archive is not for this host.
    assert!(matches!(repo().resolve("x86-only", HOST), Err(Error::NoArchive(..))));
}

#[test]
fn resolves_platform_tools_for_host() {
    let d = repo().resolve("platform-tools", HOST).expect("resolve");
    // The dev-channel 38.0.0-rc1 is skipped; the darwin archive is picked over linux/windows.
    assert_eq!(d.revision.to_string(), "37.0.3");
    assert_eq!(d.url, "https://dl.google.com/android/repository/platform-tools_r37.0.3-darwin.zip");
    assert_eq!(d.size, 16_597_626);
    assert_eq!(d.sha1, "d48920e2650321710b4d15d3acd9e277d59cd55b", "checksums are normalized to lowercase");
    assert_eq!(d.install_dir(), PathBuf::from("platform-tools"));

    // host-arch matters when present (and absolute archive URLs are kept as-is).
    let ndk = repo().resolve("ndk;23.0.7421159", HOST).expect("ndk");
    assert_eq!(ndk.url, "https://example.invalid/android-ndk-r23-darwin-aarch64.zip");
    let intel = Host { os: "macosx", arch: "x64" };
    assert!(repo().resolve("ndk;23.0.7421159", intel).expect("ndk x64").url.ends_with("darwin-x86_64.zip"));
    assert!(repo().resolve("platform-tools", Host { os: "linux", arch: "x64" }).expect("linux").url.ends_with("-linux.zip"));
}

#[test]
fn unnamed_arch_linux_and_windows_archives_are_x64_only() {
    // platform-tools' linux and windows archives carry no host-arch: x86_64 binaries.
    let m = repo();
    let arm = Host { os: "linux", arch: "aarch64" };
    assert!(matches!(m.resolve("platform-tools", arm), Err(Error::NoArchive(..))), "no x86_64 adb for arm64 Linux");
    assert!(m.resolve("platform-tools", Host { os: "linux", arch: "x64" }).is_ok());
    assert!(m.resolve("platform-tools", Host { os: "windows", arch: "x64" }).expect("windows").url.ends_with("-win.zip"));
    // Darwin's is universal.
    assert!(m.resolve("platform-tools", Host { os: "macosx", arch: "x64" }).is_ok());
    assert!(m.resolve("platform-tools", HOST).is_ok());
    assert_eq!(Host::unnamed_arch("linux"), Some("x64"));
    assert_eq!(Host::unnamed_arch("macosx"), None);
}

#[test]
fn lists_system_images_for_host() {
    let m = sys_img();
    let all: Vec<String> = m.system_images(HOST, None, "arm64-v8a").into_iter().map(|d| format!("{} r{}", d.path, d.revision)).collect();
    assert_eq!(
        all,
        [
            "system-images;android-24;google_apis;arm64-v8a r29",
            "system-images;android-36;google_apis;arm64-v8a r7",
            "system-images;android-36;google_apis_ps16k;arm64-v8a r7",
        ]
    );
    let tagged = m.system_images(HOST, Some("google_apis"), "arm64-v8a");
    assert_eq!(tagged.len(), 2);
    let x86 = m.system_images(HOST, None, "x86_64");
    assert_eq!(x86.len(), 1);
    assert_eq!(x86[0].file_name(), "x86_64-36_r07.zip");

    // Platforms order numerically, extension and minor releases after their base.
    let mut platforms = ["android-CANARY", "android-37.0", "android-36.1", "android-36-ext19", "android-9", "android-36"];
    let key = |p: &&str| (SysImagePath { platform: p, tag: "t", abi: "a" }).api_key();
    platforms.sort_by_key(key);
    assert_eq!(platforms, ["android-9", "android-36", "android-36-ext19", "android-36.1", "android-37.0", "android-CANARY"]);
}

#[test]
fn lists_android_xr_images_by_path_or_package_tag() {
    let m =
        Manifest::parse(include_str!("../testdata/sys-img-google_xr.xml"), "https://dl.google.com/android/repository/sys-img/google_xr/")
            .expect("parse XR fixture");
    let paths =
        |tag| m.system_images(HOST, tag, "arm64-v8a").into_iter().map(|d| format!("{} r{}", d.path, d.revision)).collect::<Vec<_>>();
    // The dev-channel r8 of google-xr isn't stable.
    let all = [
        "system-images;android-34;android-xr-v3-playstore;arm64-v8a r3",
        "system-images;android-34;google-xr;arm64-v8a r7",
        "system-images;android-36;ai-glasses;arm64-v8a r6",
    ];
    assert_eq!(paths(None), all);
    // No path says `android-xr`: the headsets carry it as a package tag.
    assert_eq!(paths(Some("android-xr")), all[..2]);
    assert_eq!(paths(Some("google-xr")), all[1..2]);
    assert_eq!(paths(Some("ai-glasses")), all[2..]);
    let d = m.resolve("system-images;android-34;google-xr;arm64-v8a", HOST).expect("google-xr");
    assert_eq!(
        (d.tags.as_slice(), d.file_name()),
        (["android-xr".to_owned(), "google_apis_playstore".to_owned()].as_slice(), "xr-arm64-v8a-playstore-34_r07.zip")
    );
}

#[test]
fn revisions_order_and_print() {
    let r = |major, minor, micro, preview| Revision { major, minor, micro, preview };
    assert!(r(38, 0, 0, Some(1)) < r(38, 0, 0, None));
    assert!(r(37, 0, 3, None) < r(38, 0, 0, Some(1)));
    assert_eq!(r(7, 0, 0, None).to_string(), "7");
    assert_eq!(r(38, 0, 0, Some(2)).to_string(), "38.0.0-rc2");
}

#[test]
fn site_list_and_urls() {
    let xml = r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <site xsi:type="sdk:sysImgSiteType"><displayName>Android System Images</displayName><url>sys-img/android/sys-img2-3.xml</url></site>
  <site xsi:type="sdk:addonSiteType"><displayName>Some add-on</displayName><url>addon2-3.xml</url></site>
  <site xsi:type="sdk:sysImgSiteType"><displayName>Google APIs</displayName><url>sys-img/google_apis/sys-img2-3.xml</url></site>
</common:site-list>"#;
    assert_eq!(
        parse_site_list(xml, REPO_URL).expect("sites"),
        [format!("{REPO_URL}sys-img/android/sys-img2-3.xml"), format!("{REPO_URL}sys-img/google_apis/sys-img2-3.xml")]
    );
    assert_eq!(sys_img_url("default"), format!("{REPO_URL}sys-img/android/sys-img2-3.xml"));
    assert_eq!(sys_img_url("google_apis_ps16k"), format!("{REPO_URL}sys-img/google_apis/sys-img2-3.xml"));
    assert_eq!(sys_img_url("android-automotive-ps16k"), format!("{REPO_URL}sys-img/android-automotive/sys-img2-3.xml"));
    assert_eq!(sys_img_url("android-tv"), format!("{REPO_URL}sys-img/android-tv/sys-img2-3.xml"));
    for xr in ["google-xr", "android-xr", "android-xr-v3-playstore", "android-xr-preview-playstore", "ai-glasses"] {
        assert_eq!(sys_img_url(xr), format!("{REPO_URL}sys-img/google_xr/sys-img2-3.xml"), "{xr}");
    }
    assert_eq!(system_image_path("android-36.1", "google_apis", "arm64-v8a"), "system-images;android-36.1;google_apis;arm64-v8a");
    assert!(Manifest::parse("<not xml", REPO_URL).is_err());
}

#[test]
fn sha1_known_values() {
    assert_eq!(sha1_hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(sha1_hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    let dir = scratch("sha1");
    let f = dir.join("big");
    // Spans several read buffers.
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&f, &data).expect("write");
    assert_eq!(sha1_file(&f).expect("sha1"), sha1_hex(&data));
    let _ = std::fs::remove_dir_all(dir);
}

/// The whole install path, offline: curl fetches a `file://` URL, the archive is verified,
/// unpacked and moved into place.
#[test]
fn installs_from_a_local_archive() {
    if !have_tools("installs_from_a_local_archive", &["curl"]) {
        return;
    }
    let work = scratch("install");
    let zip = work.join("platform-tools_r37.0.3-darwin.zip");
    let archive = stored_zip(&[
        ("platform-tools/source.properties", b"Pkg.Revision=37.0.3\n"),
        ("platform-tools/adb", b"#!/bin/sh\necho fake adb\n"),
    ]);
    std::fs::write(&zip, &archive).expect("write zip");
    let bytes = std::fs::read(&zip).expect("read zip");

    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let good = Download {
        path: "platform-tools".into(),
        revision: Revision { major: 37, minor: 0, micro: 3, preview: None },
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", zip.display()),
        size: bytes.len() as u64,
        sha1: sha1_hex(&bytes),
    };

    // A bad checksum is refused and the partial download is discarded.
    let bad = Download { sha1: "0".repeat(40), ..good.clone() };
    let e = sdk.install(&bad).expect_err("sha1 mismatch");
    assert!(matches!(e, Error::Verify { what: "sha1", .. }), "{e}");
    assert!(!sdk.downloads().join("platform-tools_r37.0.3-darwin.zip.part").exists());
    assert!(!sdk.is_installed(Path::new("platform-tools")));

    let dest = sdk.install(&good).expect("install");
    assert_eq!(dest, sdk.root().join("platform-tools"));
    assert!(sdk.is_installed(Path::new("platform-tools")));
    assert!(dest.join("adb").is_file());
    let local = crate::local::package(&dest).expect("installed");
    assert_eq!(local.channel.as_deref(), Some("stable"), "the install records the channel it came from");
    assert!(!sdk.downloads().join("platform-tools_r37.0.3-darwin.zip.part").exists(), "archive removed after install");
    let leftovers: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("ls").flatten().collect();
    assert!(leftovers.is_empty(), "no temp dirs left: {leftovers:?}");

    // Manifests are fetched once, then served from the cache.
    let mf = work.join("repository2-3.xml");
    std::fs::write(&mf, REPO).expect("write manifest");
    // `file:///C:/dir/x.xml` on Windows: a URL has slashes, and an absolute path starts with one.
    let slashed = |p: &Path| p.display().to_string().replace('\\', "/");
    let url = format!("file://{}{}", if cfg!(windows) { "/" } else { "" }, slashed(&mf));
    let m = sdk.manifest(&url).expect("manifest");
    assert_eq!(m.base_url, format!("file://{}{}/", if cfg!(windows) { "/" } else { "" }, slashed(&work)));
    std::fs::remove_file(&mf).expect("rm");
    assert_eq!(sdk.manifest(&url).expect("cached").packages.len(), m.packages.len());
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn resolves_emulator_for_host() {
    let d = repo().resolve(renderer::PACKAGE, HOST).expect("resolve emulator");
    // The dev-channel 37.4.1 is skipped; of the stable ones the newest wins, darwin/aarch64 archive.
    assert_eq!(d.revision.to_string(), "37.3.10");
    assert_eq!(d.url, "https://dl.google.com/android/repository/emulator-darwin_aarch64-16970787.zip");
    assert_eq!(d.size, 420_629_851);
    assert_eq!(d.sha1, "3ec739595d44092e835f006d806dd380bc8d6dd7");
    assert_eq!(renderer::dir(Path::new("/sdk"), d.revision), PathBuf::from("/sdk/simee/renderer/37.3.10"));
    let intel = Host { os: "macosx", arch: "x64" };
    assert!(repo().resolve(renderer::PACKAGE, intel).expect("x64").url.ends_with("darwin_x64-16970787.zip"));
    // Linux x64 gets its own archive (the .so renderer); there is none for arm64 Linux.
    let linux = Host { os: "linux", arch: "x64" };
    assert!(repo().resolve(renderer::PACKAGE, linux).expect("linux").url.ends_with("emulator-linux_x64-16970787.zip"));
    assert!(repo().resolve(renderer::PACKAGE, Host { os: "linux", arch: "aarch64" }).is_err());
}

#[test]
fn the_renderer_comes_from_the_package_this_host_can_load() {
    if cfg!(target_os = "macos") {
        assert_eq!((renderer::host(), renderer::BACKEND), (Host::MACOS_ARM64, "libgfxstream_backend.dylib"));
    } else if cfg!(target_os = "linux") {
        // Before: every host fetched Apple silicon's archive, whose .dylib Linux can't load.
        assert_eq!((renderer::host(), renderer::BACKEND), (Host::current(), "libgfxstream_backend.so"));
        assert_eq!(renderer::host().os, "linux");
    }
}

#[test]
fn revisions_parse() {
    for s in ["37.3.10", "7", "38.0.0-rc2", "36.1.0"] {
        let r: Revision = s.parse().expect(s);
        assert_eq!(r.to_string().parse::<Revision>().expect("round trip"), r, "{s}");
    }
    assert_eq!("37.3".parse::<Revision>().expect("two parts"), Revision { major: 37, minor: 3, micro: 0, preview: None });
    assert_eq!("38.0.0-rc2".parse::<Revision>().expect("rc").preview, Some(2));
    for bad in ["", "current", "37.x", "1.2.3.4", "37-rc", ".1"] {
        assert!(bad.parse::<Revision>().is_err(), "{bad}");
    }
    // Numeric, not lexicographic.
    assert!("37.3.9".parse::<Revision>().expect("a") < "37.3.10".parse::<Revision>().expect("b"));
}

#[test]
fn renderer_member_patterns() {
    for name in ["emulator/lib64/libgfxstream_backend.so", "emulator/lib64/vulkan/libvulkan.so", "emulator/LICENSE", "emulator/NOTICE.txt"]
    {
        assert!(renderer::wanted(name), "{name}");
    }
    for name in ["emulator/lib64/qt/lib/QtCore.dylib", "emulator/emulator", "emulator/lib/advancedFeatures.ini", "emulator/LICENSE.old"] {
        assert!(!renderer::wanted(name), "{name}");
    }
    let m = renderer::Marker { revision: "37.3.10".parse().expect("rev"), sha1: "ab".repeat(20), url: "https://x/e.zip".into() };
    assert_eq!(m.to_string().parse::<renderer::Marker>().expect("marker round trip"), m);
    assert!("Pkg.Revision=37\n".parse::<renderer::Marker>().is_err());
}

/// A fake renderer install: `<sdk>/simee/renderer/<name>` with a marker for `rev` (if any).
fn fake_renderer(sdk: &Path, name: &str, rev: Option<&str>, backend: bool) -> PathBuf {
    let dir = renderer::root(sdk).join(name);
    std::fs::create_dir_all(dir.join("lib64")).expect("mkdir");
    if backend {
        std::fs::write(dir.join("lib64").join(renderer::BACKEND), b"").expect("write");
    }
    if let Some(rev) = rev {
        let m = renderer::Marker { revision: rev.parse().expect("rev"), sha1: "0".repeat(40), url: "file:///e.zip".into() };
        std::fs::write(dir.join(renderer::MARKER), m.to_string()).expect("marker");
    }
    dir
}

#[test]
fn renderer_lookup_preference() {
    let sdk = scratch("lookup");
    assert_eq!(renderer::find_lib64(&sdk), None);
    fake_renderer(&sdk, "37.3.9", Some("37.3.9"), true);
    let newest = fake_renderer(&sdk, "37.3.10", Some("37.3.10"), true);
    // Not complete installs: no marker, a marker for another revision, no backend, a stray name.
    fake_renderer(&sdk, "37.4.0", None, true);
    fake_renderer(&sdk, "37.5.0", Some("37.3.9"), true);
    fake_renderer(&sdk, "38.0.0", Some("38.0.0"), false);
    fake_renderer(&sdk, "junk", Some("39"), true);
    symlink_dir(Path::new("37.3.9"), &renderer::root(&sdk).join(renderer::CURRENT)).expect("symlink");
    let revs: Vec<String> = renderer::installed(&sdk).iter().map(|i| i.marker.revision.to_string()).collect();
    assert_eq!(revs, ["37.3.10", "37.3.9"]);
    // `current` wins over a newer revision kept for rollback: it is what the rpath follows.
    assert_eq!(renderer::find_lib64(&sdk), Some(renderer::dir(&sdk, "37.3.9".parse().expect("rev")).join("lib64")));
    // A `current` that names no complete install falls back to the newest.
    // A directory symlink is a directory to Windows, which won't remove it as a file.
    let current = renderer::root(&sdk).join(renderer::CURRENT);
    if cfg!(windows) { std::fs::remove_dir(&current) } else { std::fs::remove_file(&current) }.expect("rm current");
    symlink_dir(Path::new("38.0.0"), &renderer::root(&sdk).join(renderer::CURRENT)).expect("symlink");
    assert_eq!(renderer::find_lib64(&sdk), Some(newest.join("lib64")));

    // An emulator package without the renderer doesn't count...
    let emu_lib64 = sdk.join("emulator/lib64");
    std::fs::create_dir_all(&emu_lib64).expect("mkdir");
    assert_eq!(renderer::find_lib64(&sdk), Some(newest.join("lib64")));
    // ...one with it wins over simee's own copies.
    std::fs::write(emu_lib64.join(renderer::BACKEND), b"").expect("write");
    assert_eq!(renderer::sdk_emulator_lib64(&sdk), Some(emu_lib64.clone()));
    assert_eq!(renderer::find_lib64(&sdk), Some(emu_lib64));
    let _ = std::fs::remove_dir_all(sdk);
}

fn elf(machine: u16) -> Vec<u8> {
    let mut b = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
    b.resize(18, 0);
    b.extend(machine.to_le_bytes());
    b
}

fn sdk_lib64(sdk: &Path, header: &[u8], rev: &str) {
    let d = sdk.join("emulator");
    std::fs::create_dir_all(d.join("lib64")).expect("mkdir");
    std::fs::write(d.join("lib64").join(renderer::BACKEND), header).expect("write");
    std::fs::write(d.join("source.properties"), format!("Pkg.Revision={rev}\n")).expect("props");
}

#[test]
fn file_arch_reads_elf_and_macho_headers() {
    let d = scratch("arch");
    let w = |n: &str, b: &[u8]| {
        std::fs::write(d.join(n), b).expect("write");
        renderer::file_arch(&d.join(n))
    };
    assert_eq!(w("x", &elf(0x3e)), Some(renderer::Arch::X86_64));
    assert_eq!(w("a", &elf(0xb7)), Some(renderer::Arch::Aarch64));
    let mut m = vec![0xcf, 0xfa, 0xed, 0xfe];
    m.extend(0x0100_000cu32.to_le_bytes());
    m.resize(20, 0);
    assert_eq!(w("m", &m), Some(renderer::Arch::Aarch64));
    // A PE: DOS header, e_lfanew at 0x3c, then `PE\0\0` and the COFF machine field.
    let pe = |machine: u16| {
        let mut b = vec![0u8; 0x40];
        b[..2].copy_from_slice(b"MZ");
        b[0x3c] = 0x40;
        b.extend(b"PE\0\0");
        b.extend(machine.to_le_bytes());
        b
    };
    assert_eq!(w("pe-x", &pe(0x8664)), Some(renderer::Arch::X86_64));
    assert_eq!(w("pe-a", &pe(0xaa64)), Some(renderer::Arch::Aarch64));
    assert_eq!(w("pe-other", &pe(0x14c)), None);
    assert_eq!(w("empty", b""), None);
    let _ = std::fs::remove_dir_all(d);
}

#[test]
fn renderer_choice_skips_a_foreign_arch_prefers_newer_and_honors_the_override() {
    let host = renderer::host_arch().expect("a supported test host");
    let (same, other) = match host {
        renderer::Arch::X86_64 => (0x3e, 0xb7),
        renderer::Arch::Aarch64 => (0xb7, 0x3e),
    };
    let sdk = scratch("choice");
    let own = fake_renderer(&sdk, "37.3.9", Some("37.3.9"), true).join("lib64");
    symlink_dir(Path::new("37.3.9"), &renderer::root(&sdk).join(renderer::CURRENT)).expect("symlink");
    // A lib64 built for another architecture is skipped, with the reason.
    sdk_lib64(&sdk, &elf(other), "99.0.0");
    let c = renderer::choose(&sdk, None).expect("valid").expect("choice");
    assert_eq!((c.lib64.clone(), c.source), (own.clone(), renderer::Source::Simee));
    assert!(c.skipped[0].contains("emulator/lib64 is built for"), "{:?}", c.skipped);
    assert!(c.reason.contains("r37.3.9"), "{}", c.reason);
    // An older SDK package loses to simee's copy; a newer one wins.
    sdk_lib64(&sdk, &elf(same), "36.1.0");
    let c = renderer::choose(&sdk, None).expect("valid").expect("choice");
    assert_eq!((c.lib64, c.source), (own, renderer::Source::Simee));
    assert!(c.reason.contains("newer than the SDK's r36.1.0"), "{}", c.reason);
    sdk_lib64(&sdk, &elf(same), "38.0.0");
    let c = renderer::choose(&sdk, None).expect("valid").expect("choice");
    assert_eq!((c.lib64, c.source), (sdk.join("emulator/lib64"), renderer::Source::SdkPackage));
    // The override wins over both; one without the backend is reported and passed over.
    let custom = scratch("choice-custom");
    std::fs::write(custom.join(renderer::BACKEND), b"").expect("write");
    let c = renderer::choose(&sdk, Some(&custom)).expect("valid").expect("choice");
    assert_eq!((c.lib64, c.source), (custom.to_path_buf(), renderer::Source::Override));
    // An invalid override is an error, never a fallback: no directory, no backend, wrong arch.
    let err = renderer::choose(&sdk, Some(&sdk.join("nowhere"))).expect_err("missing dir");
    assert!(err.contains("not a directory"), "{err}");
    let empty = scratch("choice-empty");
    let err = renderer::choose(&sdk, Some(&empty)).expect_err("no backend");
    assert!(err.contains("has no"), "{err}");
    let foreign = scratch("choice-foreign");
    std::fs::write(foreign.join(renderer::BACKEND), elf(other)).expect("write");
    let err = renderer::choose(&sdk, Some(&foreign)).expect_err("wrong arch");
    assert!(err.contains("is built for"), "{err}");
    // Named, the error and the plan line say which of the flag and the variable it was; the
    // lenient choice (inventories, warm-ups) falls back to what loads without the override.
    let err = renderer::choose_named(&sdk, Some((empty.to_path_buf(), "SIMEE_RENDERER"))).expect_err("no backend");
    assert!(err.ends_with("(named by SIMEE_RENDERER)"), "{err}");
    let c = renderer::choose_named(&sdk, Some((custom.to_path_buf(), "-renderer"))).expect("valid").expect("choice");
    assert_eq!(c.reason, "named by -renderer");
    let c = renderer::choose_lenient_named(&sdk, Some((empty.to_path_buf(), "SIMEE_RENDERER"))).expect("falls back");
    assert_eq!((c.lib64, c.source), (sdk.join("emulator/lib64"), renderer::Source::SdkPackage));
    let _ = std::fs::remove_dir_all(empty);
    let _ = std::fs::remove_dir_all(foreign);
    let _ = std::fs::remove_dir_all(sdk);
    let _ = std::fs::remove_dir_all(custom);
}

/// Zips `<work>/<src>/emulator` as `zip -y` would (symlinks stored as links, mode 0120777) and
/// returns its `Download` for revision `rev`.
fn zip_emulator(work: &Path, src: &str, rev: &str) -> Download {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<(String, Vec<u8>, u32)>) {
        for e in std::fs::read_dir(dir).expect("ls").flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).expect("prefix").to_string_lossy().replace('\\', "/");
            let t = e.file_type().expect("type");
            if t.is_symlink() {
                out.push((rel, std::fs::read_link(&p).expect("readlink").to_string_lossy().into_owned().into_bytes(), 0o120_777));
            } else if t.is_dir() {
                walk(base, &p, out);
            } else {
                out.push((rel, std::fs::read(&p).expect("read"), 0o100_644));
            }
        }
    }
    let zip = work.join(format!("emulator-darwin_aarch64-{src}.zip"));
    let mut entries = Vec::new();
    walk(&work.join(src), &work.join(src).join("emulator"), &mut entries);
    let entries: Vec<(&str, &[u8], u32)> = entries.iter().map(|(n, d, m)| (n.as_str(), d.as_slice(), *m)).collect();
    let bytes = crate::testing::stored_zip_modes(&entries);
    std::fs::write(&zip, &bytes).expect("write zip");
    Download {
        path: renderer::PACKAGE.into(),
        revision: rev.parse().expect("rev"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", zip.display()),
        size: bytes.len() as u64,
        sha1: sha1_hex(&bytes),
    }
}

/// A tree shaped like the emulator package under `<work>/<src>/emulator`.
fn fake_emulator_tree(work: &Path, src: &str, backend: bool) {
    let e = work.join(src).join("emulator");
    for d in ["lib64/qt/lib", "lib64/vulkan/layers", "lib64/gles_angle", "lib", "bin64"] {
        std::fs::create_dir_all(e.join(d)).expect("mkdir");
    }
    for (f, body) in [
        ("emulator", "#!/bin/sh\n"),
        ("source.properties", "Pkg.Path=emulator\n"),
        ("LICENSE", "license\n"),
        ("NOTICE.txt", "notice\n"),
        ("lib/advancedFeatures.ini", "x\n"),
        ("bin64/qemu-img", "x\n"),
        ("lib64/libemugl_common.dylib", "x"),
        ("lib64/libprotobuf.28.4.0.dylib", "protobuf"),
        ("lib64/qt/lib/QtCore.dylib", "qt"),
        ("lib64/vulkan/libvulkan.dylib", "x"),
        ("lib64/vulkan/MoltenVK_icd.json", "{}"),
        ("lib64/vulkan/layers/VkLayer_khronos_validation.json", "{}"),
        ("lib64/gles_angle/libEGL.dylib", "x"),
    ] {
        std::fs::write(e.join(f), body).expect("write");
    }
    if backend {
        std::fs::write(e.join("lib64").join(renderer::BACKEND), src).expect("write");
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink("libprotobuf.28.4.0.dylib", e.join("lib64/libprotobuf.dylib")).expect("symlink");
    #[cfg(windows)]
    std::os::windows::fs::symlink_file("libprotobuf.28.4.0.dylib", e.join("lib64/libprotobuf.dylib")).expect("symlink");
}

/// Files under `dir`, relative with `/`, sorted; symlinks as `name -> target`.
fn tree(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        for e in std::fs::read_dir(dir).expect("ls").flatten() {
            let p = e.path();
            let rel = p.strip_prefix(base).expect("prefix").to_string_lossy().replace('\\', "/");
            let t = e.file_type().expect("type");
            if t.is_symlink() {
                out.push(format!("{rel} -> {}", std::fs::read_link(&p).expect("readlink").display()));
            } else if t.is_dir() {
                walk(base, &p, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// The renderer install path, offline: only lib64 (minus Qt) and the license files are
/// unpacked, symlinks survive, a marker and `current` are written, the archive is deleted, and a
/// newer revision replaces the older one. On Windows a link member is unpacked as a copy of its
/// target.
#[test]
fn installs_renderer_from_a_local_archive() {
    if !have_tools("installs_renderer_from_a_local_archive", &["curl"]) {
        return;
    }
    let work = scratch("renderer");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let current = renderer::root(sdk.root()).join(renderer::CURRENT);

    fake_emulator_tree(&work, "r1", true);
    let d = zip_emulator(&work, "r1", "37.3.10");
    let inst = sdk.install_renderer(&d).expect("install renderer");
    assert_eq!(inst.dir, sdk.root().join("simee/renderer/37.3.10"));
    assert_eq!((inst.marker.revision, inst.marker.sha1.as_str(), inst.marker.url.as_str()), (d.revision, d.sha1.as_str(), d.url.as_str()));
    // The backend is this host's (`.dylib` on macOS, `.so` elsewhere); the other files are the
    // fixture's own.
    let backend = format!("lib64/{}", renderer::BACKEND);
    let mut want = vec![
        "LICENSE",
        "NOTICE.txt",
        "lib64/gles_angle/libEGL.dylib",
        "lib64/libemugl_common.dylib",
        backend.as_str(),
        "lib64/libprotobuf.28.4.0.dylib",
        if cfg!(windows) { "lib64/libprotobuf.dylib" } else { "lib64/libprotobuf.dylib -> libprotobuf.28.4.0.dylib" },
        "lib64/vulkan/MoltenVK_icd.json",
        "lib64/vulkan/layers/VkLayer_khronos_validation.json",
        "lib64/vulkan/libvulkan.dylib",
        "renderer.properties",
    ];
    want.sort_unstable();
    assert_eq!(tree(&inst.dir), want);
    // Nothing that would make sdkmanager think an `emulator` package lives here.
    assert!(!inst.dir.join("source.properties").exists() && !sdk.root().join("emulator").exists());
    assert_eq!(std::fs::read_link(&current).expect("current"), PathBuf::from("37.3.10"));
    assert_eq!(renderer::find_lib64(sdk.root()), Some(inst.lib64()));
    assert!(renderer::disk_usage(&inst.dir) > 0);
    let leftovers: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("ls").flatten().collect();
    assert!(leftovers.is_empty(), "archive and temp dirs removed: {leftovers:?}");

    // A newer revision takes over `current`; the old one stays as the rollback copy (a running
    // emu may still load libraries from it).
    fake_emulator_tree(&work, "r2", true);
    let inst2 = sdk.install_renderer(&zip_emulator(&work, "r2", "37.3.11")).expect("install newer");
    assert_eq!(renderer::installed(sdk.root()), [inst2.clone(), inst.clone()]);
    assert!(inst.dir.join("lib64").join(renderer::BACKEND).is_file(), "the older revision is kept");
    assert_eq!(std::fs::read_link(&current).expect("current"), PathBuf::from("37.3.11"));
    assert_eq!(renderer::current_revision(sdk.root()), Some(inst2.marker.revision));
    assert_eq!(std::fs::read_to_string(current.join("lib64").join(renderer::BACKEND)).expect("backend via current"), "r2");
    let prev = renderer::previous(sdk.root()).expect("previous recorded");
    assert_eq!(prev.revision, "37.3.10");
    let now = SystemTime::now();
    assert!(renderer::expired(sdk.root(), now).is_empty(), "the rollback copy is within retention");
    let history = sdk.history_entries();
    assert_eq!(history.len(), 2, "{history:?}");
    assert_eq!(
        (history[1].package.as_str(), history[1].from.as_deref(), history[1].to.as_deref()),
        (renderer::HISTORY_PACKAGE, Some("37.3.10"), Some("37.3.11"))
    );

    // An emulator archive without the renderer is refused and nothing changes.
    fake_emulator_tree(&work, "r3", false);
    assert!(matches!(sdk.install_renderer(&zip_emulator(&work, "r3", "40")), Err(Error::NoRenderer(..))));
    assert_eq!(renderer::installed(sdk.root()), [inst2.clone(), inst.clone()]);
    assert!(!renderer::dir(sdk.root(), "40".parse().expect("rev")).exists());
    assert_eq!(std::fs::read_dir(sdk.downloads()).expect("ls").count(), 0, "useless archive deleted");

    // A third revision: r2 becomes the rollback copy, and r1 is past keeping but the install
    // doesn't delete it; pruning does.
    fake_emulator_tree(&work, "r4", true);
    let inst4 = sdk.install_renderer(&zip_emulator(&work, "r4", "37.3.12")).expect("install third");
    assert_eq!(renderer::installed(sdk.root()).len(), 3, "an install deletes no revision");
    assert_eq!(renderer::previous(sdk.root()).expect("previous").revision, "37.3.11");
    assert_eq!(renderer::expired(sdk.root(), now), std::slice::from_ref(&inst));
    assert_eq!(sdk.prune(now), std::slice::from_ref(&inst.dir));
    assert_eq!(renderer::installed(sdk.root()), [inst4.clone(), inst2.clone()]);
    // Past retention the rollback copy goes too; `current` never does.
    let later = now + stage::RETENTION + Duration::from_secs(60);
    assert_eq!(sdk.prune(later), std::slice::from_ref(&inst2.dir));
    assert_eq!(renderer::installed(sdk.root()), [inst4]);
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn bare_api_levels_fall_back_to_the_newest_extension_level() {
    let m = Manifest::parse(
        include_str!("../testdata/sys-img-android-automotive.xml"),
        "https://dl.google.com/android/repository/sys-img/android-automotive/",
    )
    .expect("parse Automotive fixture");
    let path = |api: &str| m.resolve_system_image(api, "android-automotive", "arm64-v8a", HOST).map(|d| d.path);
    // Automotive has no plain API 34 or 35 image, only extension levels.
    assert_eq!(path("34").expect("34"), "system-images;android-34-ext9;android-automotive;arm64-v8a");
    assert_eq!(path("android-35").expect("35"), "system-images;android-35-ext15;android-automotive;arm64-v8a");
    assert_eq!(path("33").expect("33"), "system-images;android-33;android-automotive;arm64-v8a", "exact match first");
    assert_eq!(path("34-ext9").expect("explicit"), "system-images;android-34-ext9;android-automotive;arm64-v8a");
    assert!(matches!(path("34-ext8"), Err(Error::UnknownPackage(..))), "an explicit extension level is never swapped");
    assert!(matches!(path("3"), Err(Error::UnknownPackage(..))), "34-ext9 isn't an extension of 3");
    assert!(matches!(path("36"), Err(Error::UnknownPackage(..))), "36.1 is a dev-channel preview, not 36");
    let tv = m.resolve_system_image("34", "android-tv", "arm64-v8a", HOST);
    assert!(matches!(tv, Err(Error::UnknownPackage(..))), "only the asked tag");
}

#[test]
fn the_current_host_matches_the_build_target() {
    let host = Host::current();
    #[cfg(target_os = "linux")]
    assert_eq!(host.os, "linux");
    #[cfg(target_os = "macos")]
    assert_eq!(host.os, "macosx");
    #[cfg(target_os = "windows")]
    assert_eq!(host.os, "windows");
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    assert_eq!(host, Host::MACOS_ARM64);
    assert!(repo().resolve("platform-tools", Host { os: "linux", arch: "x64" }).is_ok());
}

#[test]
fn a_missing_host_tool_says_what_to_install() {
    let dir = scratch("missing-tool");
    let mut sdk = Sdk::new(&dir).expect("sdk");
    sdk.quiet = true;
    sdk.curl = "/nonexistent/curl".into();
    let err = sdk.manifest("https://example.invalid/repository2-3.xml").expect_err("no curl").to_string();
    assert!(err.contains("`/nonexistent/curl` not found: install curl"), "{err}");
}

/// Bytes the filesystem allocated to a file (`st_blocks`); `None` where std can't tell.
fn allocated(meta: &std::fs::Metadata) -> Option<u64> {
    #[cfg(unix)]
    return Some(std::os::unix::fs::MetadataExt::blocks(meta) * 512);
    #[cfg(not(unix))]
    return {
        let _ = meta;
        None
    };
}

#[test]
fn write_sparse_skips_zero_blocks_and_keeps_contents() {
    let dir = scratch("sparse");
    let path = dir.join("a.img");
    // 3 MiB: crosses the copy buffer, with data at a buffer edge and a short non-zero tail.
    let mut data = vec![0u8; 3 * (1 << 20) + 100];
    data[5 * 4096 + 7] = 1;
    data[(1 << 20) - 1] = 2; // the last byte of the first buffer
    data[1 << 20] = 3; // the first of the second
    data[3 << 20..].fill(0xff);
    let file = std::fs::File::create(&path).expect("create");
    let (len, written) = write_sparse(&data[..], &file).expect("write");
    drop(file);
    let back = std::fs::read(&path).expect("read");
    let allocated = allocated(&std::fs::metadata(&path).expect("meta"));
    assert_eq!(back, data, "contents unchanged");
    assert_eq!((len, written), (data.len() as u64, 3 * 4096 + 100), "only the four non-zero blocks");
    if let Some(bytes) = allocated {
        assert!(bytes < 64 * 1024, "{bytes} bytes allocated for 3 MiB");
    }

    let empty = dir.join("empty.img");
    let (len, written) = write_sparse(&[][..], &std::fs::File::create(&empty).expect("create")).expect("empty");
    assert_eq!((len, written), (0, 0));
}

/// A source that fails part way, or a file that can't be written, ends the copy with its error.
#[test]
fn write_sparse_ends_on_either_sides_error() {
    struct Fails(usize);
    impl std::io::Read for Fails {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0 == 0 {
                return Err(std::io::Error::other("source gone"));
            }
            let n = buf.len().min(self.0);
            buf[..n].fill(1);
            self.0 -= n;
            Ok(n)
        }
    }
    let dir = scratch("sparse-errors");
    let path = dir.join("a.img");
    let file = std::fs::File::create(&path).expect("create");
    let e = write_sparse(Fails(9 << 20), &file).expect_err("the source fails");
    assert_eq!(e.to_string(), "source gone");
    // Opened for reading: the first write fails, with far more to read than the buffers hold.
    let read_only = std::fs::File::open(&path).expect("open");
    let e = write_sparse(std::io::Read::take(std::io::repeat(1), 64 << 20), &read_only).expect_err("the file fails");
    assert_ne!(e.to_string(), "source gone");
}

/// The three costs of installing `SIMEE_BENCH_ZIP` (its largest member), one at a time and together.
#[test]
#[ignore = "benchmark"]
fn install_costs() {
    let zip = PathBuf::from(std::env::var_os("SIMEE_BENCH_ZIP").expect("SIMEE_BENCH_ZIP=an archive"));
    let dir = scratch("install-costs");
    let mut a = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(&zip).expect("open"))).expect("zip");
    let big = (0..a.len()).max_by_key(|&i| a.by_index(i).expect("member").size()).expect("a member");
    for round in 0..4 {
        let t = std::time::Instant::now();
        let sha = sha1_file(&zip).expect("sha1");
        let hashed = t.elapsed();
        let t = std::time::Instant::now();
        let len = std::io::copy(&mut a.by_index(big).expect("member"), &mut std::io::sink()).expect("inflate");
        let inflated = t.elapsed();
        let out = dir.join("out.img");
        let file = std::fs::File::create(&out).expect("create");
        let t = std::time::Instant::now();
        let wrote = write_sparse(a.by_index(big).expect("member"), &file).expect("write");
        println!(
            "round {round}: sha1 {hashed:.2?} ({}), inflate {len} bytes {inflated:.2?}, write_sparse {:.2?} {wrote:?}",
            &sha[..8],
            t.elapsed()
        );
        std::fs::remove_file(&out).expect("rm");
    }
}

/// A system image installs with its disk images sparse and everything else unpacked as is.
#[test]
fn installs_system_images_with_sparse_disks() {
    let work = scratch("sparse-install");
    let mut system = vec![0u8; 2 << 20];
    system[4096..8192].fill(7);
    let zip = stored_zip(&[
        ("arm64-v8a/source.properties", b"Pkg.Revision=3\n"),
        ("arm64-v8a/data/misc/x.xml", b"<x/>"),
        ("arm64-v8a/system.img", &system),
        ("arm64-v8a/vendor.img", b"tiny"),
    ]);
    let path = work.join("img.zip");
    std::fs::write(&path, &zip).expect("zip");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let d = Download {
        path: "system-images;android-34;android-tv;arm64-v8a".into(),
        revision: Revision { major: 3, minor: 0, micro: 0, preview: None },
        api_level: Some("34".into()),
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", path.display()),
        size: zip.len() as u64,
        sha1: sha1_hex(&zip),
    };
    let dest = sdk.install(&d).expect("install");
    assert_eq!(dest, sdk.root().join("system-images/android-34/android-tv/arm64-v8a"));
    assert_eq!(std::fs::read(dest.join("system.img")).expect("system"), system);
    assert_eq!(std::fs::read(dest.join("vendor.img")).expect("vendor"), b"tiny");
    assert_eq!(std::fs::read(dest.join("data/misc/x.xml")).expect("data"), b"<x/>");
    let allocated = allocated(&std::fs::metadata(dest.join("system.img")).expect("meta"));
    let leftovers: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("ls").flatten().collect();
    let _ = std::fs::remove_dir_all(&work);
    if let Some(bytes) = allocated {
        assert!(bytes < 1 << 20, "a 2 MiB image with one data block takes {bytes} bytes");
    }
    assert!(leftovers.is_empty(), "no archive or temp dirs left: {leftovers:?}");
}

#[test]
fn tag_variants_are_found_on_whichever_site_lists_them() {
    // `android-wear-signed` images live on the `android-wear` site; there's no site of their own.
    let dir = scratch("sites");
    let mut sdk = Sdk::new(&dir).expect("sdk");
    sdk.quiet = true;
    sdk.curl = "/nonexistent/curl".into(); // offline: only cached manifests load
    let cache = |url: &str, text: &str| {
        let name: String = url.chars().map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' }).collect();
        std::fs::create_dir_all(sdk.downloads()).expect("downloads");
        std::fs::write(sdk.downloads().join(name), text).expect("cache");
    };
    let wear_site = format!("{REPO_URL}sys-img/android-wear/sys-img2-3.xml");
    cache(
        &sites_url(),
        r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <site xsi:type="sdk:sysImgSiteType"><displayName>Android TV</displayName><url>sys-img/android-tv/sys-img2-3.xml</url></site>
  <site xsi:type="sdk:sysImgSiteType"><displayName>Wear OS</displayName><url>sys-img/android-wear/sys-img2-3.xml</url></site>
</common:site-list>"#,
    );
    cache(&wear_site, &include_str!("../testdata/sys-img-android-automotive.xml").replace("android-automotive", "android-wear-signed"));
    let found = sdk.find_system_image("34", "android-wear-signed", "arm64-v8a", HOST).map(|d| d.path);
    let listed = sdk.system_image_manifests(Some("android-wear-signed")).map(|m| m.len());
    let missing = sdk.find_system_image("34", "android-tv", "arm64-v8a", HOST).map(|d| d.path);
    assert_eq!(found.expect("found"), "system-images;android-34-ext9;android-wear-signed;arm64-v8a");
    assert_eq!(listed.expect("listed"), 1, "the TV site isn't cached, so it's skipped");
    assert!(missing.is_err());
}

/// A tag without a site of its own: the site that lists its image says which license it is under and why it can't be had.
#[test]
fn an_image_on_another_tags_site_has_that_sites_license_and_error() {
    let dir = scratch("elsewhere");
    let mut sdk = Sdk::new(&dir).expect("sdk");
    sdk.quiet = true;
    sdk.curl = "/nonexistent/curl".into(); // offline: only cached manifests load
    std::fs::create_dir_all(sdk.downloads()).expect("downloads");
    let cache = |url: &str, text: &str| std::fs::write(sdk.cache_path(url), text).expect("cache");
    cache(
        &sites_url(),
        r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <site xsi:type="sdk:sysImgSiteType"><displayName>Cars</displayName><url>sys-img/android-automotive/sys-img2-3.xml</url></site>
</common:site-list>"#,
    );
    cache(
        &sys_img_url("android-automotive"),
        r#"<sys-img:sdk-sys-img xmlns:sys-img="http://schemas.android.com/sdk/android/repo/sys-img2/03" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<license id="android-sdk-preview-license" type="text">Preview License Agreement</license>
<channel id="channel-0">stable</channel><channel id="channel-2">dev</channel>
<remotePackage path="system-images;android-36.1;android-automotive-playstore;x86_64"><uses-license ref="android-sdk-preview-license"/><revision><major>1</major></revision><display-name>x</display-name><channelRef ref="channel-2"/><archives><archive><complete><size>1</size><checksum type="sha1">5555555555555555555555555555555555555555</checksum><url>1.zip</url></complete></archive></archives></remotePackage>
</sys-img:sdk-sys-img>"#,
    );
    let find = |channels: &[&str]| sdk.find_system_image_in("36.1", "android-automotive-playstore", "x86_64", HOST, channels);
    let stable = find(&["stable"]);
    let terms = find(&["stable", "dev"]).map(|d| sdk.terms_of(&d).id);
    let _ = std::fs::remove_dir_all(&dir);
    let why = stable.expect_err("only on dev").to_string();
    assert!(why.contains("no stable archive"), "{why}");
    assert_eq!(terms.expect("found on dev"), "android-sdk-preview-license");
}

/// #4335: an API level no image of a tag has is refused from the tag's own site.
#[test]
fn a_tag_with_its_own_site_is_looked_up_there_only() {
    let dir = scratch("own-site");
    let mut sdk = Sdk::new(&dir).expect("sdk");
    sdk.quiet = true;
    sdk.curl = "/nonexistent/curl".into(); // only cached manifests load: the site list isn't one
    let site = sys_img_url("android-automotive");
    std::fs::create_dir_all(sdk.downloads()).expect("downloads");
    std::fs::write(sdk.cache_path(&site), include_str!("../testdata/sys-img-android-automotive.xml")).expect("cache");
    let missing = sdk.find_system_image("99", "android-automotive", "arm64-v8a", HOST).map(|d| d.path);
    assert!(matches!(missing, Err(Error::UnknownPackage(..))), "{missing:?}");
    // A tag that site doesn't list may be on another, so the list is asked for.
    std::fs::write(sdk.cache_path(&sys_img_url("other")), include_str!("../testdata/sys-img-android-automotive.xml")).expect("cache");
    let elsewhere = sdk.find_system_image("34", "other", "arm64-v8a", HOST).map(|d| d.path);
    assert!(!matches!(elsewhere, Ok(_) | Err(Error::UnknownPackage(..))), "{elsewhere:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

mod dhu_tests {
    use super::*;
    use crate::dhu::{self, Channel};

    const AUTO: &str = include_str!("../testdata/extras-google-auto.xml");
    const MAC_ARM: Host = Host::MACOS_ARM64;
    const MAC_X64: Host = Host { os: "macosx", arch: "x64" };
    const LINUX: Host = Host { os: "linux", arch: "x64" };
    const WINDOWS: Host = Host { os: "windows", arch: "x64" };
    const LINUX_ARM: Host = Host { os: "linux", arch: "aarch64" };

    fn auto() -> Manifest {
        Manifest::parse(AUTO, REPO_URL).expect("parse fixture")
    }

    #[test]
    fn picks_the_archive_for_each_host() {
        for (host, file) in [
            (MAC_ARM, "desktop-head-unit-mac-arm_r2.0.zip"),
            (MAC_X64, "desktop-head-unit-mac_r2.0.zip"),
            (LINUX, "desktop-head-unit-linux_r2.0.zip"),
            (WINDOWS, "desktop-head-unit-win_r2.0.zip"),
        ] {
            let plan = dhu::resolve(&auto(), host, Channel::Stable).expect("resolve");
            assert_eq!(plan.download.url, format!("{REPO_URL}{file}"), "{host}");
            assert_eq!(plan.download.install_dir(), PathBuf::from("extras/google/auto"));
        }
        let plan = dhu::resolve(&auto(), LINUX, Channel::Stable).expect("resolve");
        assert_eq!((plan.download.size, plan.download.sha1.len()), (1_000_002, 40));
        assert_eq!(plan.license.expect("license").id, "android-sdk-license");
    }

    #[test]
    fn stable_is_the_default_and_beta_is_opt_in() {
        assert_eq!(Channel::default(), Channel::Stable);
        let stable = dhu::resolve(&auto(), LINUX, Channel::Stable).expect("stable");
        assert_eq!(stable.download.revision.to_string(), "2");
        let beta = dhu::resolve(&auto(), LINUX, Channel::Beta).expect("beta");
        assert_eq!(beta.download.revision.to_string(), "2.1.0");
        assert!(beta.download.url.ends_with("desktop-head-unit-linux_r2.1.zip"));

        // With only a beta in the manifest, stable finds nothing and says so.
        let only_beta = AUTO.replacen("channel-0\"/>", "channel-1\"/>", 1);
        let m = Manifest::parse(&only_beta, REPO_URL).expect("parse");
        assert!(dhu::resolve(&m, LINUX, Channel::Stable).is_err());
        assert_eq!(dhu::resolve(&m, LINUX, Channel::Beta).expect("beta").download.revision.minor, 1);
    }

    #[test]
    fn a_host_without_an_archive_names_the_hosts_that_have_one() {
        let e = dhu::resolve(&auto(), LINUX_ARM, Channel::Stable).expect_err("no linux arm64 archive").to_string();
        assert!(e.contains("linux/aarch64"), "{e}");
        for have in ["macosx/aarch64", "macosx/x64", "linux/x64", "windows/x64"] {
            assert!(e.contains(have), "{e}");
        }
        let e = dhu::resolve(&Manifest::parse(REPO, REPO_URL).expect("repo"), LINUX, Channel::Stable).expect_err("not listed");
        assert!(matches!(e, Error::UnknownPackage(..)), "{e}");
    }

    /// A DHU download of `zip` bytes served from a file; `rev` names its file.
    /// What an install through [`served`] runs: curl fetches the `file://` URL.
    const INSTALL_TOOLS: &[&str] = &["curl"];

    fn served(work: &Path, zip: &[u8]) -> Download {
        let file = work.join("desktop-head-unit-linux_r2.0.zip");
        std::fs::write(&file, zip).expect("write zip");
        Download {
            path: dhu::PACKAGE.into(),
            revision: Revision { major: 2, ..Revision::default() },
            api_level: None,
            tags: Vec::new(),
            channel: "stable".into(),
            url: format!("file://{}", file.display()),
            size: zip.len() as u64,
            sha1: sha1_hex(zip),
        }
    }

    fn plan(download: Download) -> dhu::Plan {
        let license = Some(License { id: "android-sdk-license".into(), text: String::new() });
        dhu::Plan { download, channel: Channel::Stable, license }
    }

    fn sdk_in(work: &Path) -> Sdk {
        let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
        sdk.quiet = true;
        sdk
    }

    fn dhu_zip() -> Vec<u8> {
        // Stored entries carry mode 0644: the install must add the executable bit.
        stored_zip(&[
            ("auto/package.xml", b"<package/>"),
            ("auto/desktop-head-unit", b"#!/bin/sh\necho fake dhu\n"),
            ("auto/config/default.ini", b"[dhu]\n"),
        ])
    }

    #[test]
    fn installs_atomically_with_an_executable_program_and_is_idempotent() {
        if !have_tools("installs_atomically_with_an_executable_program_and_is_idempotent", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-install");
        let bytes = dhu_zip();
        let p = plan(served(&work, &bytes));
        let sdk = sdk_in(&work);
        let mut seen = Vec::new();

        let dest = sdk.install_dhu(&p, &["android-sdk-license"]).expect("install");
        assert_eq!(dest, dhu::dir(sdk.root()));
        let exe = dhu::executable(sdk.root()).expect("installed program");
        assert!(exe.is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&exe).expect("meta").permissions().mode() & 0o111, 0o111);
        }
        assert!(sdk.is_installed(Path::new("extras/google/auto")));
        assert!(dest.join("config/default.ini").is_file());
        for e in std::fs::read_dir(sdk.downloads()).expect("ls").flatten() {
            seen.push(e.file_name());
        }
        assert!(seen.is_empty(), "archive and temp dirs removed: {seen:?}");

        // Installing again replaces the directory whole and leaves no set-aside copy.
        std::fs::write(dest.join("stale"), b"x").expect("stale");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("reinstall");
        assert!(!dest.join("stale").exists());
        let siblings: Vec<_> = std::fs::read_dir(dest.parent().expect("parent")).expect("ls").flatten().collect();
        assert_eq!(siblings.len(), 1, "{siblings:?}");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn an_archive_with_its_files_at_the_top_installs_too() {
        if !have_tools("an_archive_with_its_files_at_the_top_installs_too", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-flat");
        let zip = stored_zip(&[("package.xml", b"<package/>"), ("desktop-head-unit", b"#!/bin/sh\n")]);
        let sdk = sdk_in(&work);
        sdk.install_dhu(&plan(served(&work, &zip)), &["android-sdk-license"]).expect("install");
        assert!(dhu::executable(sdk.root()).is_some());
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn nothing_installs_without_the_license() {
        let work = scratch("dhu-license");
        let p = plan(served(&work, &dhu_zip()));
        let sdk = sdk_in(&work);
        for accepted in [&[][..], &["some-other-license"][..]] {
            let e = sdk.install_dhu(&p, accepted).expect_err("license refused");
            assert!(matches!(e, Error::License(ref id) if id == "android-sdk-license"), "{e}");
        }
        assert!(!sdk.root().join("extras").exists() && !sdk.downloads().exists(), "refused before any download");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_package_the_manifest_lists_no_license_for_still_needs_the_sdk_license_accepted() {
        if !have_tools("a_package_the_manifest_lists_no_license_for_still_needs_the_sdk_license_accepted", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-nolicense");
        let mut p = plan(served(&work, &dhu_zip()));
        p.license = None;
        let sdk = sdk_in(&work);
        let e = sdk.install_dhu(&p, &[]).expect_err("refused");
        assert!(matches!(e, Error::License(ref id) if id == dhu::SDK_LICENSE), "{e}");
        assert!(!sdk.downloads().exists(), "refused before any download");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("accepted");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_checksum_mismatch_installs_nothing_and_keeps_the_old_install() {
        if !have_tools("a_checksum_mismatch_installs_nothing_and_keeps_the_old_install", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-sha1");
        let bytes = dhu_zip();
        let good = plan(served(&work, &bytes));
        let sdk = sdk_in(&work);
        sdk.install_dhu(&good, &["android-sdk-license"]).expect("install");

        let mut bad = good.clone();
        bad.download.sha1 = "0".repeat(40);
        let e = sdk.install_dhu(&bad, &["android-sdk-license"]).expect_err("sha1");
        assert!(matches!(e, Error::Verify { what: "sha1", .. }), "{e}");
        let mut short = good.clone();
        short.download.size += 1;
        let e = sdk.install_dhu(&short, &["android-sdk-license"]).expect_err("size");
        assert!(matches!(e, Error::Verify { what: "size", .. }), "{e}");
        assert!(dhu::executable(sdk.root()).is_some(), "the existing install is untouched");
        assert!(std::fs::read_dir(sdk.downloads()).expect("ls").next().is_none(), "bad archives are discarded");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_failed_prepare_leaves_the_existing_install_alone() {
        if !have_tools("a_failed_prepare_leaves_the_existing_install_alone", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-prepare");
        let sdk = sdk_in(&work);
        let old = dhu::dir(sdk.root());
        std::fs::create_dir_all(&old).expect("mkdir");
        std::fs::write(old.join("package.xml"), b"old").expect("write");
        // An archive without the program: making it executable fails before the move.
        let zip = stored_zip(&[("auto/package.xml", b"<package/>")]);
        let e = sdk.install_dhu(&plan(served(&work, &zip)), &["android-sdk-license"]).expect_err("no program");
        assert!(matches!(e, Error::Io(..)), "{e}");
        assert_eq!(std::fs::read(old.join("package.xml")).expect("read"), b"old");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_partial_download_resumes_and_an_oversized_one_restarts() {
        if !have_tools("a_partial_download_resumes_and_an_oversized_one_restarts", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-resume");
        let bytes = dhu_zip();
        let p = plan(served(&work, &bytes));
        let sdk = sdk_in(&work);
        let part = sdk.downloads().join(format!("{}.part", p.download.file_name()));
        std::fs::create_dir_all(sdk.downloads()).expect("mkdir");

        std::fs::write(&part, &bytes[..bytes.len() / 2]).expect("partial");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("resumed");
        assert!(dhu::executable(sdk.root()).is_some());

        let _ = std::fs::remove_dir_all(dhu::dir(sdk.root()));
        let mut junk = bytes.clone();
        junk.extend_from_slice(b"trailing junk from another file");
        std::fs::write(&part, &junk).expect("oversized");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("restarted");
        assert!(dhu::executable(sdk.root()).is_some());

        // A same-size partial with the wrong bytes fails verification and is discarded.
        let _ = std::fs::remove_dir_all(dhu::dir(sdk.root()));
        std::fs::write(&part, vec![7u8; bytes.len()]).expect("corrupt");
        let e = sdk.install_dhu(&p, &["android-sdk-license"]).expect_err("corrupt");
        assert!(matches!(e, Error::Verify { what: "sha1", .. }), "{e}");
        assert!(!part.exists());
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("clean retry");
        let _ = std::fs::remove_dir_all(work);
    }

    fn beta_plan(mut p: dhu::Plan, minor: u32) -> dhu::Plan {
        p.channel = Channel::Beta;
        p.download.revision = Revision { major: 2, minor, ..Revision::default() };
        p
    }

    #[test]
    fn an_install_without_package_xml_is_still_detected_and_current() {
        if !have_tools("an_install_without_package_xml_is_still_detected_and_current", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-detect");
        // No package.xml or source.properties: only the program and simee's own record say what is there.
        let zip = stored_zip(&[(
            "desktop-head-unit",
            b"#!/bin/sh
",
        )]);
        let p = plan(served(&work, &zip));
        let sdk = sdk_in(&work);
        assert!(!p.is_installed(sdk.root()), "nothing installed yet");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("install");
        assert!(p.is_installed(sdk.root()));
        let i = dhu::installed(sdk.root()).expect("installed");
        assert_eq!((i.revision, i.channel), (Some(p.download.revision), Some(Channel::Stable)));
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_newer_revision_or_the_beta_channel_installs_over_what_is_there() {
        if !have_tools("a_newer_revision_or_the_beta_channel_installs_over_what_is_there", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-upgrade");
        let sdk = sdk_in(&work);
        let p = plan(served(&work, &dhu_zip()));
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("install r2.0");
        let beta = beta_plan(plan(served(&work, &dhu_zip())), 1);
        assert!(!beta.is_installed(sdk.root()), "r2.1 beta is not r2.0 stable");
        sdk.install_dhu(&beta, &["android-sdk-license"]).expect("upgrade");
        assert!(beta.is_installed(sdk.root()), "installed");
        assert!(p.is_installed(sdk.root()), "r2.1 is newer than stable r2: nothing to install");
        // The same revision under the other channel is a different request too.
        let mut same = beta_plan(plan(served(&work, &dhu_zip())), 1);
        same.channel = Channel::Stable;
        assert!(!same.is_installed(sdk.root()));
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn an_sdk_manager_install_is_read_from_its_records() {
        let work = scratch("dhu-studio");
        let sdk = sdk_in(&work);
        let dir = dhu::dir(sdk.root());
        std::fs::create_dir_all(&dir).expect("dir");
        std::fs::write(dir.join("desktop-head-unit"), b"x").expect("exe");
        let p = plan(served(&work, &dhu_zip()));
        assert!(!p.is_installed(sdk.root()), "no readable revision: install");
        std::fs::write(dir.join("source.properties"), "Pkg.Revision=2.0.0\n").expect("props");
        assert!(p.is_installed(sdk.root()));
        assert!(!beta_plan(p.clone(), 1).is_installed(sdk.root()));
        std::fs::remove_file(dir.join("source.properties")).expect("rm");
        std::fs::write(dir.join("package.xml"), "<p><revision><major>2</major><minor>1</minor></revision></p>").expect("xml");
        assert!(beta_plan(p, 1).is_installed(sdk.root()), "package.xml revision, any channel");
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn a_member_that_leaves_the_install_directory_is_refused() {
        if !have_tools("a_member_that_leaves_the_install_directory_is_refused", INSTALL_TOOLS) {
            return;
        }
        for name in ["../evil", "auto/../../evil", "/etc/evil", "\\evil", "C:evil"] {
            assert!(crate::unsafe_member(name), "{name}");
        }
        for name in ["auto/desktop-head-unit", "auto/config/a..b.ini", "auto/"] {
            assert!(!crate::unsafe_member(name), "{name}");
        }
        let work = scratch("dhu-slip");
        let zip = stored_zip(&[("../evil", b"x"), ("auto/desktop-head-unit", b"#!/bin/sh\n")]);
        let sdk = sdk_in(&work);
        let e = sdk.install_dhu(&plan(served(&work, &zip)), &["android-sdk-license"]).expect_err("refused");
        assert!(e.to_string().contains("../evil"), "{e}");
        assert!(dhu::executable(sdk.root()).is_none());
        let _ = std::fs::remove_dir_all(work);
    }

    #[cfg(unix)]
    #[test]
    fn a_program_that_is_a_symlink_is_refused() {
        if !have_tools("a_program_that_is_a_symlink_is_refused", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-symlink");
        // The program is a symlink (mode 0120777) to a file in the archive: a relative target,
        // which the unpack creates on unix, so the refusal is ours and not the extractor's.
        let zip =
            crate::testing::stored_zip_modes(&[("auto/real", b"#!/bin/sh\n", 0o100600), ("auto/desktop-head-unit", b"real", 0o120777)]);
        let sdk = sdk_in(&work);
        let e = sdk.install_dhu(&plan(served(&work, &zip)), &["android-sdk-license"]).expect_err("symlink refused");
        assert!(e.to_string().contains("not a regular file"), "{e}");
        assert!(dhu::executable(sdk.root()).is_none());
        let _ = std::fs::remove_dir_all(work);
    }

    #[test]
    fn replacing_an_install_leaves_no_set_aside_copy_in_the_package_tree() {
        if !have_tools("replacing_an_install_leaves_no_set_aside_copy_in_the_package_tree", INSTALL_TOOLS) {
            return;
        }
        let work = scratch("dhu-aside");
        let sdk = sdk_in(&work);
        let p = plan(served(&work, &dhu_zip()));
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("install");
        sdk.install_dhu(&p, &["android-sdk-license"]).expect("reinstall");
        let names: Vec<_> =
            std::fs::read_dir(dhu::dir(sdk.root()).parent().expect("parent")).expect("ls").flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 1, "{names:?}");
        let _ = std::fs::remove_dir_all(work);
    }
}

/// A `platform-tools` archive at `revision` (written under `work`) and its download.
fn platform_tools(work: &Path, revision: &str) -> Download {
    let zip = work.join(format!("platform-tools_r{revision}.zip"));
    let props = format!("Pkg.Revision={revision}\n");
    let adb = format!("adb {revision}\n");
    let archive = stored_zip(&[("platform-tools/source.properties", props.as_bytes()), ("platform-tools/adb", adb.as_bytes())]);
    std::fs::write(&zip, &archive).expect("write zip");
    Download {
        path: "platform-tools".into(),
        revision: revision.parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", zip.display()),
        size: archive.len() as u64,
        sha1: sha1_hex(&archive),
    }
}

fn adb_of(sdk: &Sdk) -> String {
    std::fs::read_to_string(sdk.root().join("platform-tools/adb")).expect("adb")
}

/// Stage leaves the install alone; apply switches it and keeps the replaced copy; the next apply
/// replaces that copy; rollback swaps back (and can itself be rolled back); every switch is in the
/// history.
#[test]
fn stage_apply_and_rollback_keep_one_previous_copy() {
    if !have_tools("stage_apply_and_rollback_keep_one_previous_copy", &["curl"]) {
        return;
    }
    let work = scratch("stage");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    sdk.history = work.join("state/tooling/history.jsonl");

    sdk.install(&platform_tools(&work, "36.0.0")).expect("install");
    assert_eq!(adb_of(&sdk), "adb 36.0.0\n");
    assert!(sdk.previous("platform-tools").is_none(), "a first install replaces nothing");

    // Stage: unpacked beside the SDK, the install untouched, the archive gone.
    let d = platform_tools(&work, "37.0.3");
    let staged = sdk.stage(&d).expect("stage");
    assert_eq!(staged.dir, sdk.root().join(".downloads/staged/platform-tools/37.0.3"));
    assert_eq!((staged.meta.package.as_str(), staged.meta.revision.as_str()), ("platform-tools", "37.0.3"));
    assert_eq!((staged.meta.sha1.as_str(), staged.meta.url.as_str()), (d.sha1.as_str(), d.url.as_str()));
    assert!(staged.meta.bytes > 0 && staged.meta.staged_at > 0);
    assert_eq!(std::fs::read_to_string(staged.package_dir().join("adb")).expect("staged adb"), "adb 37.0.3\n");
    assert_eq!(adb_of(&sdk), "adb 36.0.0\n", "staging changes nothing installed");
    assert!(!sdk.downloads().join(format!("{}.part", d.file_name())).exists(), "archive removed after staging");
    assert_eq!(sdk.staged(), std::slice::from_ref(&staged));
    // A complete stage of the same archive is reused: no download (the archive is gone).
    std::fs::remove_file(work.join("platform-tools_r37.0.3.zip")).expect("rm zip");
    assert_eq!(sdk.stage(&d).expect("stage again"), staged);

    // Apply: switched, the replaced copy kept with its record, the stage gone.
    let applied = sdk.apply(&staged, "test").expect("apply");
    assert_eq!(applied.dest, sdk.root().join("platform-tools"));
    // `36.0.0` in source.properties reads as `36`, the way the manifest writes it.
    assert_eq!((applied.from.as_deref(), applied.to.as_deref()), (Some("36"), Some("37.0.3")));
    assert_eq!(adb_of(&sdk), "adb 37.0.3\n");
    let prev = sdk.previous("platform-tools").expect("previous kept");
    assert_eq!(Some(prev.dir.clone()), applied.previous);
    assert_eq!(prev.dir.parent(), Some(sdk.root().join("simee/previous/platform-tools").as_path()));
    assert!(prev.dir.file_name().expect("name").to_string_lossy().starts_with("36-"), "{}", prev.dir.display());
    assert_eq!((prev.meta.revision.as_deref(), prev.meta.replaced_by.as_deref()), (Some("36"), Some("37.0.3")));
    assert_eq!(std::fs::read_to_string(prev.package_dir().join("adb")).expect("previous adb"), "adb 36.0.0\n");
    assert!(sdk.staged().is_empty());
    let leftovers: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("ls").flatten().collect();
    assert!(leftovers.is_empty(), "no stage, archive or scratch left: {leftovers:?}");
    // Applying a stage that's gone says so.
    assert!(matches!(sdk.apply(&staged, "test"), Err(Error::NotStaged(_))));

    // The next apply replaces the rollback copy: one per package.
    let applied = sdk.apply(&sdk.stage(&platform_tools(&work, "37.1.0")).expect("stage"), "test").expect("apply");
    assert_eq!(applied.from.as_deref(), Some("37.0.3"));
    assert_eq!(sdk.previous_all().iter().map(|p| p.meta.revision.clone()).collect::<Vec<_>>(), [Some("37.0.3".to_string())]);
    assert!(!prev.dir.exists(), "the older rollback copy is deleted");

    // Rollback swaps back, and the rolled-back install becomes the rollback copy.
    let back = sdk.rollback("platform-tools", "test").expect("rollback");
    assert_eq!((back.from.as_deref(), back.to.as_deref()), (Some("37.1.0"), Some("37.0.3")));
    assert_eq!(adb_of(&sdk), "adb 37.0.3\n");
    assert_eq!(sdk.previous("platform-tools").expect("previous").meta.revision.as_deref(), Some("37.1.0"));
    assert_eq!(sdk.previous_all().len(), 1);
    let forward = sdk.rollback("platform-tools", "test").expect("roll forward");
    assert_eq!(forward.to.as_deref(), Some("37.1.0"));
    assert_eq!(adb_of(&sdk), "adb 37.1.0\n");

    let history: Vec<_> = sdk.history_entries().into_iter().map(|h| (h.action, h.from, h.to, h.who)).collect();
    let row = |a, f: Option<&str>, t: &str, w: &str| (a, f.map(str::to_owned), Some(t.to_owned()), w.to_owned());
    assert_eq!(
        history,
        [
            row(stage::Action::Apply, None, "36", "install"),
            row(stage::Action::Apply, Some("36"), "37.0.3", "test"),
            row(stage::Action::Apply, Some("37.0.3"), "37.1.0", "test"),
            row(stage::Action::Rollback, Some("37.1.0"), "37.0.3", "test"),
            row(stage::Action::Rollback, Some("37.0.3"), "37.1.0", "test"),
        ]
    );

    // Past retention, pruning removes the rollback copy and the directories it leaves empty.
    assert!(sdk.prune(SystemTime::now()).is_empty(), "within retention");
    let later = SystemTime::now() + stage::RETENTION;
    assert_eq!(sdk.prune(later).len(), 1);
    assert!(sdk.previous("platform-tools").is_none());
    assert!(!sdk.previous_root().exists(), "empty directories removed");
    assert!(matches!(sdk.rollback("platform-tools", "test"), Err(Error::NoPrevious(p)) if p == "platform-tools"));
    let _ = std::fs::remove_dir_all(work);
}

/// An interrupted install (no source.properties) isn't worth keeping: apply discards it. An
/// interrupted stage (no staged.json) is redone, not applied.
#[cfg(unix)]
#[test]
fn apply_discards_an_incomplete_install_and_redoes_an_interrupted_stage() {
    if !have_tools("apply_discards_an_incomplete_install_and_redoes_an_interrupted_stage", &["curl"]) {
        return;
    }
    let work = scratch("stage-incomplete");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    std::fs::create_dir_all(sdk.root().join("platform-tools")).expect("mkdir");
    std::fs::write(sdk.root().join("platform-tools/adb"), "half").expect("half");
    let d = platform_tools(&work, "37.0.3");
    let half = sdk.staged_dir(&d.path, "37.0.3");
    std::fs::create_dir_all(half.join(stage::PACKAGE_DIR)).expect("half stage");
    assert!(sdk.staged().is_empty(), "a stage without metadata isn't listed");
    let staged = sdk.stage(&d).expect("stage");
    assert!(staged.package_dir().join("source.properties").is_file());
    let applied = sdk.apply(&staged, "test").expect("apply");
    assert_eq!((applied.from, applied.previous), (None, None));
    assert_eq!(adb_of(&sdk), "adb 37.0.3\n");
    assert!(sdk.previous_all().is_empty());
    let _ = std::fs::remove_dir_all(work);
}

#[test]
fn retention_is_seven_days_from_the_replacement() {
    let at = 1_800_000_000;
    let t = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
    assert!(!stage::past_retention(at, t(at)));
    assert!(!stage::past_retention(at, t(at + 7 * 24 * 3600 - 1)));
    assert!(stage::past_retention(at, t(at + 7 * 24 * 3600)));
    assert!(!stage::past_retention(at, t(at - 10)), "a clock that went back keeps it");
}

#[test]
fn history_lines_are_stable_json() {
    let e = stage::HistoryEntry {
        action: stage::Action::Rollback,
        package: "platform-tools".into(),
        from: Some("37.1.0".into()),
        to: None,
        at: 1_800_000_000,
        who: "cli".into(),
    };
    assert_eq!(
        serde_json::to_string(&e).expect("json"),
        r#"{"action":"rollback","package":"platform-tools","from":"37.1.0","to":null,"at":1800000000,"who":"cli"}"#
    );
    let dir = scratch("history");
    let mut sdk = Sdk::new(dir.join("sdk")).expect("sdk");
    sdk.history = dir.join("h/history.jsonl");
    sdk.record(&e);
    std::fs::write(&sdk.history, format!("{}not json\n", std::fs::read_to_string(&sdk.history).expect("read"))).expect("append junk");
    sdk.record(&e);
    assert_eq!(sdk.history_entries(), [e.clone(), e], "unparsable lines are skipped");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn installed_revision_reads_source_properties() {
    let dir = scratch("revision");
    assert_eq!(stage::installed_revision(&dir), None);
    std::fs::write(dir.join("source.properties"), "Pkg.Desc=x\nPkg.Revision = 37.0.3\n").expect("write");
    assert_eq!(stage::installed_revision(&dir).as_deref(), Some("37.0.3"));
    let _ = std::fs::remove_dir_all(dir);
}

/// A `platform-tools` archive whose package has only a `package.xml` (no `source.properties`, so
/// no known revision), with `adb` holding `adb`.
#[cfg(unix)]
fn platform_tools_xml_only(work: &Path, name: &str, adb: &str) -> Download {
    let zip = work.join(format!("platform-tools-{name}.zip"));
    let archive = stored_zip(&[("platform-tools/package.xml", b"<x/>".as_slice()), ("platform-tools/adb", adb.as_bytes())]);
    std::fs::write(&zip, &archive).expect("write zip");
    Download {
        path: "platform-tools".into(),
        revision: "37".parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", zip.display()),
        size: archive.len() as u64,
        sha1: sha1_hex(&archive),
    }
}

/// Rolling back between two installs with the same revision (here both unknown: `package.xml`
/// only) keeps the install it replaces, and that copy rolls forward again. Re-applying a revision
/// over itself keeps the replaced copy too.
#[cfg(unix)]
#[test]
fn rollback_to_the_same_revision_keeps_the_copy_it_replaced() {
    if !have_tools("rollback_to_the_same_revision_keeps_the_copy_it_replaced", &["curl"]) {
        return;
    }
    let work = scratch("stage-same-rev");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    sdk.history = work.join("history.jsonl");
    let installed = sdk.root().join("platform-tools");
    std::fs::create_dir_all(&installed).expect("mkdir");
    std::fs::write(installed.join("package.xml"), "<x/>").expect("package.xml");
    std::fs::write(installed.join("adb"), "old").expect("adb");

    let applied = sdk.apply(&sdk.stage(&platform_tools_xml_only(&work, "new", "new")).expect("stage"), "test").expect("apply");
    assert_eq!(applied.from, None, "no source.properties: unknown");
    assert_eq!(adb_of(&sdk), "new");

    let back = sdk.rollback("platform-tools", "test").expect("rollback");
    assert_eq!(adb_of(&sdk), "old");
    let kept = back.previous.expect("the rolled-back install is kept");
    assert_eq!(std::fs::read_to_string(kept.join("package/adb")).expect("kept adb"), "new", "the copy it kept survives");
    assert_eq!(sdk.previous("platform-tools").map(|p| p.dir), Some(kept));
    assert_eq!(sdk.previous_all().len(), 1);
    sdk.rollback("platform-tools", "test").expect("roll forward");
    assert_eq!(adb_of(&sdk), "new");

    // The same revision applied over itself (a re-published archive): the replaced copy stays,
    // and rolling back to it works.
    std::fs::write(installed.join("source.properties"), "Pkg.Revision=37.0.3\n").expect("props");
    let d = platform_tools(&work, "37.0.3");
    sdk.apply(&sdk.stage(&d).expect("stage"), "test").expect("apply");
    let d2 = platform_tools(&work, "37.0.3");
    let again = sdk.apply(&sdk.stage(&d2).expect("restage"), "test").expect("re-apply");
    assert_eq!((again.from.as_deref(), again.to.as_deref()), (Some("37.0.3"), Some("37.0.3")));
    let prev = again.previous.expect("kept");
    assert!(prev.join("package/adb").is_file());
    let back = sdk.rollback("platform-tools", "test").expect("rollback same revision");
    assert!(back.previous.expect("kept").join("package/adb").is_file(), "the copy it replaced is kept");
    assert!(!prev.exists(), "the restored entry's directory is gone");
    assert_eq!(sdk.previous_all().len(), 1);
    let _ = std::fs::remove_dir_all(work);
}

/// Installs of the same package from several threads at once (each its own stage and apply)
/// leave one complete install, complete rollback copies and nothing half built: the package lock
/// serializes them.
#[cfg(unix)]
#[test]
fn concurrent_installs_of_one_package_leave_it_complete() {
    if !have_tools("concurrent_installs_of_one_package_leave_it_complete", &["curl"]) {
        return;
    }
    let work = scratch("stage-concurrent");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    sdk.history = work.join("history.jsonl");
    sdk.install(&platform_tools(&work, "36.0.0")).expect("install");
    let d = platform_tools(&work, "37.0.3");
    let results: Vec<Result<PathBuf>> = std::thread::scope(|s| {
        let threads: Vec<_> = (0..4).map(|_| s.spawn(|| sdk.install(&d))).collect();
        threads.into_iter().map(|t| t.join().expect("thread")).collect()
    });
    for r in &results {
        assert!(r.is_ok(), "{r:?}");
    }
    // And the two-call form: a stage another thread applied first is reported as gone, never
    // applied half removed.
    std::thread::scope(|s| {
        let threads: Vec<_> = (0..4)
            .map(|_| {
                s.spawn(|| {
                    let staged = sdk.stage(&d)?;
                    sdk.apply(&staged, "test")
                })
            })
            .collect();
        for t in threads {
            match t.join().expect("thread") {
                Ok(_) | Err(Error::NotStaged(_)) => {}
                Err(e) => panic!("{e}"),
            }
        }
    });
    assert_eq!(adb_of(&sdk), "adb 37.0.3\n");
    assert_eq!(stage::installed_revision(&sdk.root().join("platform-tools")).as_deref(), Some("37.0.3"));
    let prev = sdk.previous_all();
    assert_eq!(prev.len(), 1, "one rollback copy: {prev:?}");
    assert!(prev[0].package_dir().join("adb").is_file() && prev[0].package_dir().join("source.properties").is_file());
    let left: Vec<_> = std::fs::read_dir(sdk.downloads()).expect("ls").flatten().map(|e| e.file_name()).collect();
    assert!(left.is_empty(), "no stage, scratch or archive left: {left:?}");
    let _ = std::fs::remove_dir_all(work);
}

/// What a run that stopped part way leaves (scratch, a half-built stage, a rollback entry whose
/// move never happened, a directory with no record) is removed by the next run's prune; a
/// complete rollback copy and a scratch directory kept after a failed undo stay.
#[test]
fn prune_removes_what_interrupted_runs_left() {
    let work = scratch("stage-leftovers");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let now = SystemTime::now();
    let entry = |name: &str, package: bool| {
        let dir = sdk.previous_root().join("platform-tools").join(name);
        let meta = stage::PreviousMeta {
            package: "platform-tools".into(),
            revision: Some("36".into()),
            replaced_at: stage::unix_secs(now),
            replaced_by: Some("37".into()),
        };
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join(stage::PREVIOUS_META), serde_json::to_vec(&meta).expect("json")).expect("meta");
        if package {
            std::fs::create_dir_all(dir.join(stage::PACKAGE_DIR)).expect("package");
            std::fs::write(dir.join("package/adb"), "adb").expect("adb");
        }
        dir
    };
    let good = entry("36-1-1-0", true);
    let stranded = entry("36-2-2-0", false);
    let junk = sdk.previous_root().join("platform-tools/36.0.0-8-8-0");
    std::fs::create_dir_all(junk.join("package")).expect("junk");
    let scratch_dir = sdk.downloads().join("scratch/platform-tools/apply-3-3-0/previous-0/package");
    std::fs::create_dir_all(&scratch_dir).expect("scratch");
    let other = sdk.downloads().join("scratch/emulator/apply-4-4-0/incomplete");
    std::fs::create_dir_all(&other).expect("scratch of another package");
    let kept = sdk.downloads().join("scratch/platform-tools/apply-5-5-0");
    std::fs::create_dir_all(&kept).expect("kept");
    std::fs::write(kept.join(stage::KEPT), "").expect("marker");
    let building = sdk.staged_root().join("platform-tools/.tmp-6-6-0/package");
    std::fs::create_dir_all(&building).expect("building");

    let removed = sdk.prune(now);
    let gone = |p: &Path| !p.exists();
    assert!(good.join("package/adb").is_file(), "a complete rollback copy stays");
    assert!(kept.join(stage::KEPT).is_file(), "a kept scratch directory stays");
    assert!(gone(&stranded) && gone(&junk), "{removed:?}");
    assert!(gone(&sdk.downloads().join("scratch/platform-tools/apply-3-3-0")), "{removed:?}");
    assert!(gone(&sdk.downloads().join("scratch/emulator")), "{removed:?}");
    assert!(gone(&sdk.staged_root().join("platform-tools/.tmp-6-6-0")), "{removed:?}");
    assert_eq!(sdk.previous("platform-tools").map(|p| p.dir), Some(good));
    // Held by another run: its leftovers aren't touched.
    let held = sdk.downloads().join("scratch/platform-tools/apply-7-7-0");
    std::fs::create_dir_all(&held).expect("held");
    let lock = sdk.lock_package("platform-tools").expect("lock");
    sdk.prune(now);
    assert!(held.is_dir(), "a locked package's scratch is in use");
    drop(lock);
    sdk.prune(now);
    assert!(!held.exists());
    let _ = std::fs::remove_dir_all(work);
}

/// A renderer install whose rollback record can't be written still succeeds: the switch has
/// happened, and the history says so.
#[test]
fn renderer_install_survives_a_failed_previous_record() {
    if !have_tools("renderer_install_survives_a_failed_previous_record", &["curl"]) {
        return;
    }
    let work = scratch("renderer-previous-fails");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    fake_emulator_tree(&work, "r1", true);
    sdk.install_renderer(&zip_emulator(&work, "r1", "37.3.10")).expect("install");
    // A non-empty directory where the record goes: renaming the record onto it fails.
    let record = renderer::root(sdk.root()).join(renderer::PREVIOUS);
    std::fs::create_dir_all(record.join("x")).expect("block the record");
    fake_emulator_tree(&work, "r2", true);
    let inst = sdk.install_renderer(&zip_emulator(&work, "r2", "37.3.11")).expect("installed although the record failed");
    assert_eq!(renderer::current_revision(sdk.root()), Some(inst.marker.revision));
    assert_eq!(renderer::previous(sdk.root()), None);
    assert_eq!(sdk.history_entries().last().and_then(|h| h.to.clone()).as_deref(), Some("37.3.11"));
    let _ = std::fs::remove_dir_all(work);
}

/// A plan for a local AAR whose size and SHA-256 are its own, as `file://`.
fn tracing_plan(work: &Path, entries: &[(&str, &[u8])]) -> tracing::Plan {
    let aar = work.join("tracing-perfetto-binary-1.0.1.aar");
    std::fs::write(&aar, testing::stored_zip(entries)).expect("write");
    let sha256: &'static str = Box::leak(tracing::sha256_file(&aar).expect("hash").into_boxed_str());
    let size = std::fs::metadata(&aar).expect("stat").len();
    tracing::Plan { pin: tracing::Pinned { version: "1.0.1", size, sha256 }, url: format!("file://{}", aar.display()) }
}

#[test]
fn tracing_library_versions_are_pinned_and_resolve_to_googles_maven() {
    let plan = tracing::resolve("1.0.1", tracing::MAVEN_URL).expect("pinned");
    assert_eq!(
        plan.url,
        "https://dl.google.com/android/maven2/androidx/tracing/tracing-perfetto-binary/1.0.1/tracing-perfetto-binary-1.0.1.aar"
    );
    assert_eq!(plan.pin.sha256.len(), 64);
    assert!(plan.pin.sha256.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    // Every pin is a distinct archive.
    let hashes: std::collections::HashSet<_> = tracing::PINNED.iter().map(|p| p.sha256).collect();
    assert_eq!(hashes.len(), tracing::PINNED.len());
    // An unpinned version, or one that would climb out of the directory, is refused naming the pinned ones.
    for v in ["9.9.9", "../../x", ""] {
        let e = tracing::resolve(v, "https://m/").expect_err("unpinned").to_string();
        assert!(e.contains("isn't one simee fetches") && e.contains("1.0.0, 1.0.1"), "{e}");
    }
    let sdk = Path::new("/sdk");
    assert_eq!(tracing::dir(sdk, "1.0.1"), Path::new("/sdk/simee/tracing-perfetto/1.0.1"));
}

#[test]
fn sha256_of_a_file_is_streamed_and_lowercase() {
    let work = scratch("sha256");
    let f = work.join("abc");
    std::fs::write(&f, b"abc").expect("write");
    assert_eq!(tracing::sha256_file(&f).expect("hash"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
}

/// An archive that isn't the pinned one is deleted and never unpacked.
#[test]
fn a_tracing_archive_that_differs_from_its_pin_is_refused_and_deleted() {
    if !have_tools("a_tracing_archive_that_differs_from_its_pin_is_refused_and_deleted", &["curl"]) {
        return;
    }
    let work = scratch("tracing-bad");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let mut plan = tracing_plan(&work, &[("jni/arm64-v8a/libtracing_perfetto.so", b"\x7fELF")]);
    plan.pin.sha256 = &"0".repeat(64).leak()[..];
    let e = sdk.install_tracing_perfetto(&plan).expect_err("refused");
    assert!(matches!(e, Error::Verify { what: "sha256", .. }), "{e}");
    assert!(!sdk.downloads().join("tracing-perfetto-binary-1.0.1.aar.part").exists());
    assert!(!tracing::dir(sdk.root(), "1.0.1").exists());
    // A wrong size is caught before the hash is read.
    let mut plan = tracing_plan(&work, &[("jni/arm64-v8a/libtracing_perfetto.so", b"\x7fELF")]);
    plan.pin.size += 1;
    let e = sdk.install_tracing_perfetto(&plan).expect_err("refused");
    assert!(matches!(e, Error::Verify { what: "size", .. }), "{e}");
}

/// A verified archive unpacks to one library per ABI and a marker; installing again replaces it;
/// an archive without a required ABI installs nothing.
#[test]
fn installs_the_tracing_library_per_abi_from_a_local_archive() {
    if !have_tools("installs_the_tracing_library_per_abi_from_a_local_archive", &["curl"]) {
        return;
    }
    let work = scratch("tracing-ok");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let plan = tracing_plan(
        &work,
        &[
            ("AndroidManifest.xml", b"<manifest/>"),
            ("jni/arm64-v8a/libtracing_perfetto.so", b"arm64"),
            ("jni/x86_64/libtracing_perfetto.so", b"x86_64"),
            ("jni/x86/libtracing_perfetto.so", b"x86"),
        ],
    );
    let dest = sdk.install_tracing_perfetto(&plan).expect("install");
    assert_eq!(dest, sdk.root().join("simee/tracing-perfetto/1.0.1"));
    assert_eq!(
        tree(&dest),
        [".simee-tracing", "arm64-v8a/libtracing_perfetto.so", "x86/libtracing_perfetto.so", "x86_64/libtracing_perfetto.so"]
    );
    assert_eq!(std::fs::read(tracing::library(sdk.root(), "1.0.1", "arm64-v8a").expect("arm64")).expect("read"), b"arm64");
    assert!(tracing::installed(sdk.root(), "1.0.1") && !tracing::installed(sdk.root(), "1.0.0"));
    let marker = std::fs::read_to_string(dest.join(".simee-tracing")).expect("marker");
    assert!(marker.contains(&format!("sha256={}", plan.pin.sha256)), "{marker}");
    assert!(!sdk.downloads().join("tracing-perfetto-binary-1.0.1.aar.part").exists());

    // Installing again replaces the directory whole.
    sdk.install_tracing_perfetto(&plan).expect("again");
    assert!(tracing::installed(sdk.root(), "1.0.1"));

    // An archive that lacks an ABI the emulators use is not the pinned one.
    let work2 = scratch("tracing-short");
    let short = tracing_plan(&work2, &[("jni/arm64-v8a/libtracing_perfetto.so", b"arm64")]);
    let e = sdk.install_tracing_perfetto(&short).expect_err("short").to_string();
    assert!(e.contains("jni/x86_64/libtracing_perfetto.so"), "{e}");
}

/// A caller that gave up stops a download in flight (the tool is killed, the partial file stays to
/// resume) and one that hasn't started; steps reach the progress hook even when the SDK is quiet.
#[cfg(unix)]
#[test]
fn a_canceled_stage_stops_the_download_and_leaves_the_install_alone() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    if !have_tools("a_canceled_stage_stops_the_download_and_leaves_the_install_alone", &["curl", "sh"]) {
        return;
    }
    let work = scratch("cancel");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    sdk.history = work.join("state/tooling/history.jsonl");
    sdk.install(&platform_tools(&work, "36.0.0")).expect("install");

    let said = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let stop = Arc::new(AtomicBool::new(false));
    let (s, st) = (Arc::clone(&said), Arc::clone(&stop));
    sdk.hooks = Hooks {
        canceled: Some(Arc::new(move || st.load(Ordering::SeqCst))),
        progress: Some(Arc::new(move |m| s.lock().expect("lock").push(m.to_owned()))),
    };
    // A "curl" that outlives the test unless it is killed.
    let slow = work.join("slow-curl");
    sim_core::script::write_script(&slow, "exec sleep 30\n");
    sdk.curl = slow;
    let d = platform_tools(&work, "37.0.3");
    let flag = Arc::clone(&stop);
    let canceler = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        flag.store(true, Ordering::SeqCst);
    });
    let started = std::time::Instant::now();
    assert!(matches!(sdk.stage(&d), Err(Error::Canceled)));
    assert!(started.elapsed() < Duration::from_secs(10), "the download was killed, not waited for");
    canceler.join().expect("canceler");
    assert!(said.lock().expect("lock").iter().any(|m| m.starts_with("downloading ")), "{:?}", said.lock().expect("lock"));
    assert!(sdk.staged().is_empty());
    assert_eq!(adb_of(&sdk), "adb 36.0.0\n");
    // Already canceled: nothing starts.
    assert!(matches!(sdk.stage(&d), Err(Error::Canceled)));
    let _ = std::fs::remove_dir_all(work);
}

/// Rolling the renderer back points `current` at the revision it replaced, which becomes the
/// rollback copy in turn; with no rollback copy installed it says so.
#[test]
fn renderer_rollback_swaps_current_and_its_rollback_copy() {
    if !have_tools("renderer_rollback_swaps_current_and_its_rollback_copy", &["curl"]) {
        return;
    }
    let work = scratch("renderer-rollback");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    sdk.history = work.join("state/tooling/history.jsonl");
    assert!(matches!(sdk.rollback_renderer("test"), Err(Error::NoPrevious(_))));
    fake_emulator_tree(&work, "r1", true);
    sdk.install_renderer(&zip_emulator(&work, "r1", "37.3.10")).expect("install");
    assert!(matches!(sdk.rollback_renderer("test"), Err(Error::NoPrevious(_))), "nothing was replaced yet");
    fake_emulator_tree(&work, "r2", true);
    sdk.install_renderer(&zip_emulator(&work, "r2", "37.3.11")).expect("install");

    let (from, to) = sdk.rollback_renderer("test").expect("rollback");
    assert_eq!((from.map(|r| r.to_string()), to.to_string()), (Some("37.3.11".into()), "37.3.10".into()));
    assert_eq!(renderer::current_revision(sdk.root()).map(|r| r.to_string()).as_deref(), Some("37.3.10"));
    assert_eq!(renderer::previous(sdk.root()).map(|p| p.revision).as_deref(), Some("37.3.11"));
    // And forward again.
    let (_, to) = sdk.rollback_renderer("test").expect("forward");
    assert_eq!(to.to_string(), "37.3.11");
    let last = sdk.history_entries().pop().expect("history");
    assert_eq!((last.action, last.who.as_str()), (stage::Action::Rollback, "test"));
    let _ = std::fs::remove_dir_all(work);
}

#[cfg(unix)]
fn adb_pin_for(d: &Download, archive: &[u8]) -> adb::Pin {
    adb::Pin {
        version: d.revision,
        android_tools: d.revision.to_string(),
        release: "adb-1".into(),
        asset: d.file_name().into(),
        size: archive.len() as u64,
        sha256: <sha2::Sha256 as sha2::Digest>::digest(archive).iter().map(|b| format!("{b:02x}")).collect(),
        sha1: sha1_hex(archive),
    }
}

#[test]
fn arm64_linux_gets_the_pinned_adb_only_where_google_has_none() {
    let arm = Host { os: "linux", arch: "aarch64" };
    let pin = adb::Pin {
        version: "37.0.3".parse().expect("rev"),
        android_tools: "37.0.3".into(),
        release: "adb-37.0.3".into(),
        asset: "pt.zip".into(),
        size: 9,
        sha256: "a".repeat(64),
        sha1: "b".repeat(40),
    };
    let d = adb::resolve(&repo(), arm, Some(&pin), "https://r/").expect("pinned build");
    assert_eq!((d.url.as_str(), d.size, d.sha1.as_str()), ("https://r/adb-37.0.3/pt.zip", 9, "b".repeat(40).as_str()));
    // Where Google ships one, it wins, even with a pin.
    let g = adb::resolve(&repo(), Host { os: "linux", arch: "x64" }, Some(&pin), "https://r/").expect("google");
    assert!(g.url.ends_with("-linux.zip"), "{}", g.url);
    // No published build yet: the manifest's own answer.
    assert!(matches!(adb::resolve(&repo(), arm, None, "https://r/"), Err(Error::NoArchive(..))));
    // Other hosts never get it.
    assert!(adb::resolve(&repo(), Host { os: "freebsd", arch: "x64" }, Some(&pin), "https://r/").is_err());
}

#[cfg(unix)]
#[test]
fn install_adb_checks_the_sha256_pin_and_installs_as_platform_tools() {
    if !have_tools("install_adb_checks_the_sha256_pin", &["curl"]) {
        return;
    }
    let work = scratch("adb-pin");
    let d = platform_tools(&work, "37.0.3");
    let archive = std::fs::read(work.join("platform-tools_r37.0.3.zip")).expect("zip");
    let pin = adb_pin_for(&d, &archive);
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");

    // A same-size archive that isn't the pinned one is deleted and nothing is installed.
    let wrong = adb::Pin { sha256: "0".repeat(64), ..pin.clone() };
    let e = sdk.install_adb(&d, &wrong).expect_err("sha256 mismatch").to_string();
    assert!(e.contains("sha256"), "{e}");
    assert!(!sdk.is_installed(Path::new("platform-tools")));
    assert!(!sdk.downloads().join("platform-tools_r37.0.3.zip.part").exists(), "bad archive deleted");

    let wrong_size = adb::Pin { size: pin.size + 1, ..pin.clone() };
    assert!(sdk.install_adb(&d, &wrong_size).expect_err("size").to_string().contains("size"));

    sdk.install_adb(&d, &pin).expect("install");
    assert!(sdk.is_installed(Path::new("platform-tools")));
    assert!(adb::executable(sdk.root()).is_some());
    let _ = std::fs::remove_dir_all(&work);
}

/// `install_adb` waits for the package lock before it fetches: a run holding the lock owns the
/// shared `.part`, so a second one must not touch it until the first is done.
#[cfg(unix)]
#[test]
fn install_adb_takes_the_package_lock_before_fetching() {
    if !have_tools("install_adb_takes_the_package_lock_before_fetching", &["curl"]) {
        return;
    }
    let work = scratch("adb-lock-order");
    let d = platform_tools(&work, "37.0.3");
    let archive = std::fs::read(work.join("platform-tools_r37.0.3.zip")).expect("zip");
    let pin = adb_pin_for(&d, &archive);
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");
    let part = sdk.downloads().join("platform-tools_r37.0.3.zip.part");
    let lock = sdk.lock_package("platform-tools").expect("lock");
    std::thread::scope(|s| {
        let run = s.spawn(|| sdk.install_adb(&d, &pin));
        std::thread::sleep(std::time::Duration::from_millis(500));
        assert!(!part.exists(), "fetched while another run held the lock");
        assert!(!run.is_finished(), "ran past a held lock");
        drop(lock);
        run.join().expect("thread").expect("install");
    });
    assert!(sdk.is_installed(Path::new("platform-tools")));
    let _ = std::fs::remove_dir_all(&work);
}

/// A second install of a package that the lock's holder just installed returns `have` without
/// fetching or staging anything.
#[cfg(unix)]
#[test]
fn install_new_rechecks_right_after_the_lock() {
    if !have_tools("install_new_rechecks_right_after_the_lock", &["curl"]) {
        return;
    }
    let work = scratch("new-recheck");
    let d = platform_tools(&work, "37.0.3");
    let archive = std::fs::read(work.join("platform-tools_r37.0.3.zip")).expect("zip");
    let pin = adb_pin_for(&d, &archive);
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");
    let lock = sdk.lock_package("platform-tools").expect("lock");
    std::thread::scope(|s| {
        let a = s.spawn(|| sdk.install_new(&d));
        let b = s.spawn(|| sdk.install_adb_new(&d, &pin));
        std::thread::sleep(std::time::Duration::from_millis(300));
        // The holder installs while both wait.
        std::fs::create_dir_all(sdk.root().join("platform-tools")).expect("dir");
        std::fs::write(sdk.root().join("platform-tools/source.properties"), "Pkg.Revision=37.0.3\n").expect("props");
        drop(lock);
        assert!(a.join().expect("thread").expect("new").is_none());
        assert!(b.join().expect("thread").expect("adb new").is_none());
    });
    assert!(!sdk.downloads().join("platform-tools_r37.0.3.zip.part").exists(), "nothing fetched");
    assert!(!sdk.staged_root().exists() || std::fs::read_dir(sdk.staged_root()).expect("ls").next().is_none(), "nothing staged");
    let _ = std::fs::remove_dir_all(&work);
}

/// Two concurrent installs of a missing package share one download: the second waits on the lock,
/// finds the package installed and fetches nothing.
#[cfg(unix)]
#[test]
fn concurrent_installs_of_a_missing_package_download_once() {
    if !have_tools("concurrent_installs_of_a_missing_package_download_once", &["curl"]) {
        return;
    }
    let work = scratch("new-once");
    let d = platform_tools(&work, "37.0.3");
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");
    let fetches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = fetches.clone();
    let counting = Sdk {
        hooks: Hooks {
            canceled: None,
            progress: Some(std::sync::Arc::new(move |m: &str| {
                if m.starts_with("downloading") {
                    seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                }
            })),
        },
        ..sdk.clone()
    };
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| counting.install_new(&d));
        let b = s.spawn(|| counting.install_new(&d));
        (a.join().expect("thread").expect("a"), b.join().expect("thread").expect("b"))
    });
    assert_eq!(a.is_some() as u8 + b.is_some() as u8, 1, "exactly one run installs");
    assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 1, "one download");
    assert!(sdk.is_installed(Path::new("platform-tools")));
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn install_renderer_new_skips_when_present_under_the_lock() {
    let work = scratch("renderer-recheck");
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");
    let d = Download {
        path: "emulator".into(),
        revision: "1".parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: "file:///nowhere.zip".into(),
        size: 1,
        sha1: "0".repeat(40),
    };
    let got = sdk.install_renderer_new(&d, || true).expect("skips");
    assert!(got.is_none());
    assert!(!sdk.downloads().exists(), "nothing fetched");
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn a_cached_manifest_read_creates_no_download_directory() {
    let work = scratch("offline-manifest");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.offline = true;
    assert!(sdk.manifest("https://example.invalid/repo.xml").is_err());
    assert!(!sdk.downloads().exists());
    let _ = std::fs::remove_dir_all(&work);
}

#[test]
fn each_curl_exit_code_gets_its_hint() {
    let sdk = std::path::Path::new("/nonexistent/sdk");
    for (code, needle) in [
        (6, "HTTPS_PROXY"),
        (7, "HTTPS_PROXY"),
        (22, "-refresh"),
        (22, "SDK_TEST_BASE_URL"),
        (23, "disk is full"),
        (60, "CURL_CA_BUNDLE"),
        (35, "CURL_CA_BUNDLE"),
        (33, "start it over"),
        (56, "rerun to resume"),
    ] {
        let msg = curl_failure("downloading", "https://x/a.zip", Some(code), "", sdk, Some(1));
        assert!(msg.contains(needle), "exit {code}: {msg}");
        assert!(msg.contains(&format!("curl exit {code}")) && msg.contains("https://x/a.zip"), "{msg}");
    }
    assert!(curl_hint(2).is_none());
}

#[test]
fn a_failure_keeps_curls_last_stderr_line() {
    let sdk = std::path::Path::new("/nonexistent/sdk");
    let msg = curl_failure("fetching", "https://x/m.xml", Some(60), "curl: (60) SSL certificate problem", sdk, None);
    assert!(msg.contains(": curl: (60) SSL certificate problem; "), "{msg}");
    // Unknown codes keep the old advice for a resumable download only.
    assert!(curl_failure("downloading", "u", Some(2), "", sdk, Some(1)).ends_with("rerun to resume"));
    assert!(!curl_failure("fetching", "u", Some(2), "", sdk, None).contains("resume"));
}

#[test]
fn too_little_room_is_refused_with_the_shortfall() {
    let d = Download {
        path: "system-images;android-36;google_apis;arm64-v8a".into(),
        revision: Revision { major: 1, minor: 0, micro: 0, preview: None },
        api_level: None,
        tags: vec![],
        channel: "stable".into(),
        url: "https://x/img.zip".into(),
        size: 1_000_000_000,
        sha1: String::new(),
    };
    let need = sim_apple_tooling::tooling_apply::space_needed(d.size);
    let sdk = std::path::Path::new("/sdk");
    let err = check_free_space(Some(need - 1), &d, 0, sdk).expect_err("refused").to_string();
    assert!(err.contains("1 B short") || err.contains("short"), "{err}");
    assert!(err.contains("/sdk") && err.contains("system-images;android-36"), "{err}");
    check_free_space(Some(need), &d, 0, sdk).expect("exactly enough");
    check_free_space(Some(need - 500), &d, 500, sdk).expect("a partial download counts");
    check_free_space(None, &d, 0, sdk).expect("unknown free space passes");
}

#[cfg(unix)]
#[test]
fn a_provision_with_no_room_downloads_nothing() {
    let work = scratch("noroom");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    // A curl that records being run: it must not be.
    let ran = work.join("curl-ran");
    let curl = work.join("curl");
    sim_core::script::write_script(&curl, &format!("touch {}\n", ran.display()));
    sdk.curl = curl;
    let d = Download {
        path: "system-images;android-36;google_apis;arm64-v8a".into(),
        revision: Revision { major: 1, minor: 0, micro: 0, preview: None },
        api_level: None,
        tags: vec![],
        channel: "stable".into(),
        url: "https://x/img.zip".into(),
        size: u64::MAX / 8,
        sha1: String::new(),
    };
    let err = sdk.install(&d).expect_err("no room").to_string();
    assert!(err.contains("not enough disk space"), "{err}");
    assert!(!ran.exists(), "curl ran");
}

#[test]
fn tee_progress_keeps_carriage_returns_and_the_last_line() {
    let input = b"  1  10%\r  2  50%\r  3 100%\rcurl: (22) The requested URL returned error: 404\n\n";
    let mut out = Vec::new();
    let last = super::tee_progress(&input[..], &mut out);
    assert_eq!(out, input, "each fragment leaves with its own separator");
    assert_eq!(last, "curl: (22) The requested URL returned error: 404");
}

#[test]
fn rollback_renderer_waits_for_the_renderer_lock() {
    let work = scratch("renderer-rollback-lock");
    let sdk = Sdk::new(work.join("sdk")).expect("sdk");
    let lock = sdk.lock_package(renderer::HISTORY_PACKAGE).expect("lock");
    std::thread::scope(|s| {
        let t = s.spawn(|| sdk.rollback_renderer("test"));
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!t.is_finished(), "a rollback took no lock");
        drop(lock);
        assert!(matches!(t.join().expect("thread"), Err(Error::NoPrevious(_))));
    });
    let _ = std::fs::remove_dir_all(&work);
}

/// The curl of macOS 27.3.1 with `--retry`: it exits 0 whatever became of the download (#5645).
#[cfg(unix)]
#[test]
fn a_download_that_curl_only_calls_done_doesnt_count() {
    const URL: &str = "https://x/repository2-3.xml";
    const OLD: &str = "<sdk-repository><old/></sdk-repository>";
    const NEW: &str = "<sdk-repository><new/></sdk-repository>";
    let work = scratch("curl-exit");
    let mut sdk = Sdk::new(work.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let (curl, args) = (work.join("curl"), work.join("args"));
    // Saves `body` where `-o` says, or nothing, and exits 0.
    let answers = |body: Option<&str>| {
        let save = body.map_or("true".to_owned(), |b| format!("printf '%s' '{b}' > \"$out\""));
        let find = "out=\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && out=$2; shift; done";
        sim_core::script::write_script(&curl, &format!("echo \"$@\" >> '{}'\n{find}\n{save}\nexit 0\n", args.display()));
    };
    sdk.curl = curl.clone();
    let cache = sdk.cache_path(URL);
    let part = cache.with_extension("part");
    std::fs::create_dir_all(sdk.downloads()).expect("dir");

    // A 404 or a refused connection saves nothing, a dropped one a part.
    for body in [None, Some(""), Some(&NEW[..20])] {
        answers(body);
        // Nor does what an earlier run left count.
        std::fs::write(&part, NEW).expect("part");
        let err = sdk.fetch_cached(URL).expect_err("not a manifest").to_string();
        assert!(err.contains(URL) && err.contains("curl reported success"), "{body:?}: {err}");
        assert!(!cache.exists() && !part.exists(), "{body:?} was kept");
    }
    // With a copy from before, that one is used and kept.
    std::fs::write(&cache, OLD).expect("cache");
    sdk.refresh = true;
    assert_eq!(sdk.fetch_cached(URL).expect("the cached copy"), OLD);
    assert_eq!(std::fs::read_to_string(&cache).expect("cache"), OLD);
    // A cut-short copy that an older simee cached is fetched again, however new it is.
    sdk.refresh = false;
    std::fs::write(&cache, &OLD[..20]).expect("cache");
    answers(Some(NEW));
    assert_eq!(sdk.fetch_cached(URL).expect("fetched"), NEW);
    assert_eq!(std::fs::read_to_string(&cache).expect("cache"), NEW);

    // An archive counts by its size, then its digest.
    let zip = "0123456789";
    let d = Download {
        path: "platform-tools".into(),
        revision: Revision { major: 1, minor: 0, micro: 0, preview: None },
        api_level: None,
        tags: vec![],
        channel: "stable".into(),
        url: "https://x/pt.zip".into(),
        size: zip.len() as u64,
        sha1: "87acec17cd9dcd20a716cc2cf67417b71c8a7016".into(),
    };
    let part = sdk.downloads().join("pt.zip.part");
    for (body, wrong) in [(&zip[..4], "size"), ("012345678x", "sha1")] {
        answers(Some(body));
        match sdk.fetch_verified(&d) {
            Err(Error::Verify { what, .. }) => assert_eq!(what, wrong),
            other => panic!("{body:?}: {other:?}"),
        }
        assert!(!part.exists(), "{body:?} was kept");
    }
    answers(None);
    sdk.fetch_verified(&d).expect_err("nothing was saved");
    answers(Some(zip));
    assert_eq!(sdk.fetch_verified(&d).expect("whole"), part);

    // curl's own retries are what broke its exit code.
    let args = std::fs::read_to_string(&args).expect("args");
    assert!(!args.contains("--retry"), "{args}");
}

/// A pinned file (a speech model's weights, #2952) lands at its destination only when its size
/// and SHA-256 match; a mismatch leaves nothing behind, and a file already there is kept.
#[cfg(unix)]
#[test]
fn a_pinned_file_is_fetched_verified_and_kept() {
    if !have_tools("a_pinned_file_is_fetched_verified_and_kept", &["curl"]) {
        return;
    }
    let work = scratch("pinned");
    let mut sdk = Sdk::new(work.join("cache")).expect("sdk");
    sdk.quiet = true;
    let src = work.join("model.bin");
    std::fs::write(&src, b"weights").expect("write");
    let url = format!("file://{}", src.display());
    let sha = tracing::sha256_file(&src).expect("hash");
    let dest = work.join("models/tiny/model.bin");

    let e = sdk.fetch_pinned(&url, 7, &"0".repeat(64), &dest).expect_err("refused");
    assert!(matches!(e, Error::Verify { what: "sha256", .. }), "{e}");
    let e = sdk.fetch_pinned(&url, 8, &sha, &dest).expect_err("refused");
    assert!(matches!(e, Error::Verify { what: "size", .. }), "{e}");
    assert!(!dest.exists());
    assert_eq!(std::fs::read_dir(sdk.downloads()).expect("downloads").count(), 0, "no partial file is left");

    assert_eq!(sdk.fetch_pinned(&url, 7, &sha, &dest).expect("fetched"), dest);
    assert_eq!(std::fs::read(&dest).expect("read"), b"weights");
    // Already there and the right size: not fetched again (the source is gone).
    std::fs::remove_file(&src).expect("rm");
    assert_eq!(sdk.fetch_pinned(&url, 7, &sha, &dest).expect("kept"), dest);
}

/// An SDK at `root` sharing `cache`, counting the downloads it starts.
#[cfg(unix)]
fn caching_sdk(root: PathBuf, cache: &Path) -> (Sdk, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    let fetches = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = fetches.clone();
    let mut sdk = Sdk::new(root).expect("sdk");
    sdk.cache = Some(cache.to_path_buf());
    sdk.hooks.progress = Some(std::sync::Arc::new(move |m: &str| {
        if m.starts_with("downloading") {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }));
    (sdk, fetches)
}

/// A second host sharing the cache installs with the source gone: nothing is downloaded.
#[cfg(unix)]
#[test]
fn a_cache_hit_installs_without_a_download() {
    if !have_tools("a_cache_hit_installs_without_a_download", &["curl"]) {
        return;
    }
    let work = scratch("cache-hit");
    let d = platform_tools(&work, "37.0.3");
    let cache = work.join("cache");
    let (first, first_fetches) = caching_sdk(work.join("host-a"), &cache);
    first.install(&d).expect("first install");
    assert_eq!(first_fetches.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(cache::entry(&cache, &d.sha1).is_file(), "the download was written back");
    std::fs::remove_file(work.join("platform-tools_r37.0.3.zip")).expect("rm source");
    let (second, second_fetches) = caching_sdk(work.join("host-b"), &cache);
    second.install(&d).expect("second install");
    assert_eq!(second_fetches.load(std::sync::atomic::Ordering::SeqCst), 0, "served from the cache");
    assert_eq!(adb_of(&second), "adb 37.0.3\n");
}

/// A cached archive with the right name and the wrong bytes is removed, the archive is fetched
/// and the cache holds the good copy afterwards.
#[cfg(unix)]
#[test]
fn a_cache_hit_with_a_bad_sha1_is_evicted_then_downloaded() {
    if !have_tools("a_cache_hit_with_a_bad_sha1_is_evicted_then_downloaded", &["curl"]) {
        return;
    }
    let work = scratch("cache-bad");
    let d = platform_tools(&work, "37.0.3");
    let cache = work.join("cache");
    std::fs::create_dir_all(&cache).expect("cache");
    let bad = vec![0u8; d.size as usize];
    std::fs::write(cache::entry(&cache, &d.sha1), &bad).expect("plant");
    let (sdk, fetches) = caching_sdk(work.join("host"), &cache);
    sdk.install(&d).expect("install");
    assert_eq!(fetches.load(std::sync::atomic::Ordering::SeqCst), 1, "downloaded after the eviction");
    assert_eq!(sha1_file(&cache::entry(&cache, &d.sha1)).expect("sha1"), d.sha1, "the good copy replaced it");
    assert_eq!(adb_of(&sdk), "adb 37.0.3\n");
}

/// Two hosts installing one package into one cache at once both succeed and leave one complete
/// entry and no temporary file.
#[cfg(unix)]
#[test]
fn concurrent_installs_on_two_hosts_share_one_cache_entry() {
    if !have_tools("concurrent_installs_on_two_hosts_share_one_cache_entry", &["curl"]) {
        return;
    }
    let work = scratch("cache-race");
    let d = platform_tools(&work, "37.0.3");
    let cache = work.join("cache");
    let hosts = [caching_sdk(work.join("host-a"), &cache).0, caching_sdk(work.join("host-b"), &cache).0];
    std::thread::scope(|s| {
        for sdk in &hosts {
            s.spawn(|| sdk.install(&d).expect("install"));
        }
    });
    let names: Vec<_> = std::fs::read_dir(&cache).expect("cache").flatten().map(|e| e.file_name()).collect();
    assert_eq!(names, [std::ffi::OsString::from(&d.sha1)]);
    assert_eq!(sha1_file(&cache::entry(&cache, &d.sha1)).expect("sha1"), d.sha1);
    for sdk in &hosts {
        assert_eq!(adb_of(sdk), "adb 37.0.3\n");
    }
}

/// `SIMEE_TEST_FULL_DISK`: a directory on a small file system of its own, which this fills after the
/// check for space has passed (#5615).
#[test]
#[ignore = "fills the file system it is given: scripts/check-volumes.sh"]
fn a_disk_that_fills_during_a_download_says_so_and_the_next_run_resumes() {
    let full = PathBuf::from(std::env::var_os("SIMEE_TEST_FULL_DISK").expect("SIMEE_TEST_FULL_DISK"));
    let work = scratch("full-disk");
    let archive = work.join("image.zip");
    let bytes: Vec<u8> = (0..8u32 << 20).map(|i| (i ^ (i >> 9)) as u8).collect();
    std::fs::write(&archive, &bytes).expect("archive");
    let mut sdk = Sdk::new(full.join("sdk")).expect("sdk");
    sdk.quiet = true;
    let d = Download {
        path: "platform-tools".into(),
        revision: Revision { major: 1, minor: 0, micro: 0, preview: None },
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: format!("file://{}", archive.display()),
        size: bytes.len() as u64,
        sha1: sha1_hex(&bytes),
    };
    std::fs::create_dir_all(sdk.downloads()).expect("downloads");
    let part = sdk.downloads().join("image.zip.part");
    let ballast = sim_core::scratch::Ballast::fill(&full, 2 << 20);
    let err = sdk.fetch_archive(&d, &part).expect_err("the disk is full").to_string();
    assert!(err.contains("the disk is full") && err.contains("free on"), "{err}");
    let have = std::fs::metadata(&part).expect("what arrived is kept").len();
    assert!(have > 0 && have < d.size, "{have}");
    drop(ballast);
    sdk.fetch_archive(&d, &part).expect("there is space again");
    assert_eq!(sha1_file(&part).expect("sha1"), d.sha1, "the resumed file is whole");
    std::fs::remove_dir_all(full.join("sdk")).expect("clean");
}
