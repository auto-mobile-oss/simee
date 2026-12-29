//! `emu`'s provisioning end to end, offline: a `file://` mirror of the SDK repository
//! (`SDK_TEST_BASE_URL`, as sdkmanager honors) with platform-tools and an Android TV image,
//! provisioned into an empty SDK, made into an AVD and planned, as a user would on any host.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use emu_sdk::testing::{have_tools, stored_zip};

/// What provisioning runs on the host: curl fetches the mirror's `file://` URLs (emu unpacks them itself).
const PROVISION_TOOLS: &[&str] = &["curl"];

struct Mirror {
    root: PathBuf,
}

impl Drop for Mirror {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn archive(name: &str, zip: &[u8], host: Option<&str>) -> String {
    let host = host.map(|h| format!("<host-os>{h}</host-os>")).unwrap_or_default();
    format!(
        "<archives><archive><complete><size>{}</size><checksum type=\"sha1\">{}</checksum><url>{name}</url></complete>{host}</archive></archives>",
        zip.len(),
        emu_sdk::sha1_hex(zip)
    )
}

fn mirror(tag: &str) -> Mirror {
    let root = std::env::temp_dir().join(format!("emu-mirror-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("sys-img/android-tv")).expect("mirror dirs");

    let tools = stored_zip(&[("platform-tools/source.properties", b"Pkg.Revision=37.0.3\n"), ("platform-tools/adb", b"#!/bin/sh\n")]);
    let archives: String = ["linux", "macosx", "windows"]
        .iter()
        .map(|h| {
            std::fs::write(repo.join(format!("platform-tools-{h}.zip")), &tools).expect("tools zip");
            archive(&format!("platform-tools-{h}.zip"), &tools, Some(h))
        })
        .collect::<Vec<_>>()
        .join("")
        .replace("</archives><archives>", "");
    std::fs::write(
        repo.join("repository2-3.xml"),
        format!(
            r#"<sdk:sdk-repository xmlns:sdk="http://schemas.android.com/sdk/android/repo/repository2/03" xmlns:generic="http://schemas.android.com/repository/android/generic/02" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <channel id="channel-0">stable</channel>
  <remotePackage path="platform-tools"><type-details xsi:type="generic:genericDetailsType"/><revision><major>37</major><minor>0</minor><micro>3</micro></revision><display-name>Platform-Tools</display-name><channelRef ref="channel-0"/>{archives}</remotePackage>
</sdk:sdk-repository>"#
        ),
    )
    .expect("repository manifest");

    let mut system = vec![0u8; 4 << 20];
    system[8192..12288].fill(1);
    let image = stored_zip(&[
        ("arm64-v8a/source.properties", b"Pkg.Revision=3\nSystemImage.TagId=android-tv\nAndroidVersion.ApiLevel=34\n"),
        ("arm64-v8a/advancedFeatures.ini", b"VirtioSndCard = on\n"),
        ("arm64-v8a/kernel-ranchu", b"k"),
        ("arm64-v8a/ramdisk.img", b"r"),
        ("arm64-v8a/system.img", &system),
        ("arm64-v8a/vendor.img", b"v"),
    ]);
    std::fs::write(repo.join("sys-img/android-tv/tv-34.zip"), &image).expect("image zip");
    std::fs::write(
        repo.join("sys-img/android-tv/sys-img2-3.xml"),
        format!(
            r#"<sys-img:sdk-sys-img xmlns:sys-img="http://schemas.android.com/sdk/android/repo/sys-img2/03" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <channel id="channel-0">stable</channel>
  <remotePackage path="system-images;android-34;android-tv;arm64-v8a"><type-details xsi:type="sys-img:sysImgDetailsType"><api-level>34</api-level><tag><id>android-tv</id><display>Android TV</display></tag><abi>arm64-v8a</abi></type-details><revision><major>3</major></revision><display-name>Android TV ARM 64 v8a System Image</display-name><channelRef ref="channel-0"/>{}</remotePackage>
</sys-img:sdk-sys-img>"#,
            archive("tv-34.zip", &image, None)
        ),
    )
    .expect("sys-img manifest");
    std::fs::write(
        repo.join("addons_list-5.xml"),
        r#"<common:site-list xmlns:sdk="http://schemas.android.com/sdk/android/addons-list/5" xmlns:common="http://schemas.android.com/repository/android/sites-common/1" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
  <site xsi:type="sdk:sysImgSiteType"><displayName>Android TV</displayName><url>sys-img/android-tv/sys-img2-3.xml</url></site>
</common:site-list>"#,
    )
    .expect("site list");
    std::fs::create_dir_all(root.join("home")).expect("home");
    Mirror { root }
}

impl Mirror {
    fn emu(&self, args: &[&str]) -> Output {
        self.emu_with(args, &[])
    }

    /// With `vars` set, and otherwise nothing that says what is to run a guest.
    fn emu_with(&self, args: &[&str], vars: &[(&str, &str)]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_emu"))
            .args(args)
            .env("SDK_TEST_BASE_URL", format!("file://{}/repo", self.root.display()))
            .env("ANDROID_HOME", self.root.join("sdk"))
            .env("ANDROID_AVD_HOME", self.root.join("avd"))
            .env("HOME", self.root.join("home"))
            .env_remove("ANDROID_SDK_ROOT")
            .env_remove("SIMEE_ACCEPT_ANDROID_SDK_LICENSE")
            .env_remove("EMU_X86_BOARD")
            .env_remove("EMU_X86_CPU")
            .env_remove("EMU_QEMU")
            .envs(vars.iter().copied())
            .output()
            .expect("emu runs")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.emu(args);
        assert!(out.status.success(), "emu {args:?}:\n{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn err(&self, args: &[&str]) -> String {
        let out = self.emu(args);
        assert!(!out.status.success(), "emu {args:?} should fail");
        String::from_utf8_lossy(&out.stderr).into_owned()
    }

    fn sdk(&self, rel: &str) -> PathBuf {
        self.root.join("sdk").join(rel)
    }
}

#[test]
fn provisions_an_image_into_an_empty_sdk_and_plans_its_avd() {
    if !have_tools("provisions_an_image_into_an_empty_sdk_and_plans_its_avd", PROVISION_TOOLS) {
        return;
    }
    let m = mirror("tv");
    let listed = m.ok(&["-list-images", "-tag", "android-tv", "-abi", "arm64-v8a"]);
    assert!(listed.lines().any(|l| l.starts_with("34 ") && l.contains("android-tv")), "{listed}");

    let dry = m.ok(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer", "-dry-run"]);
    assert!(dry.contains("tv-34.zip") && !m.sdk("system-images").exists(), "a dry run downloads nothing:\n{dry}");

    // No acceptance, no terminal: the license is named and nothing is downloaded (#3029).
    let refused = m.err(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer"]);
    assert!(refused.contains("-accept-licenses") && refused.contains("developer.android.com/studio/terms"), "{refused}");
    assert!(!m.sdk("system-images").exists(), "refused before the image was downloaded");

    let out =
        m.ok(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer", "-create-avd", "TV", "-accept-licenses"]);
    assert!(out.contains("created TV") && out.contains("license: Android Software Development Kit License Agreement"), "{out}");
    assert!(m.sdk("licenses/android-sdk-license").is_file(), "the acceptance is recorded where sdkmanager records it");
    assert!(m.sdk("platform-tools/adb").is_file());
    let sysdir = m.sdk("system-images/android-34/android-tv/arm64-v8a");
    let system = std::fs::read(sysdir.join("system.img")).expect("system.img");
    assert_eq!((system.len(), system[8192], system[0]), (4 << 20, 1, 0), "the image, byte for byte");
    assert!(!m.sdk(".downloads").read_dir().expect("downloads").flatten().any(|e| e.path().extension().is_some_and(|x| x == "part")));

    assert_eq!(m.ok(&["-list-avds"]).trim(), "TV");
    let config = std::fs::read_to_string(m.root.join("avd/TV.avd/config.ini")).expect("config");
    for key in ["hw.lcd.width=1920", "hw.dPad=yes", "hw.screen=no-touch", "hw.device.name=tv_1080p"] {
        assert!(config.contains(key), "{key} missing from\n{config}");
    }
    // Its GLES needs a host GL, which arm64 Linux lacks: there only `-no-renderer` boots it.
    let plan = m.ok(&["-avd", "TV", "-no-renderer", "-dry-run"]);
    assert!(plan.contains("avd       TV (Android TV · TV)") && !plan.contains("multi-touch"), "{plan}");

    // The acceptance was remembered for this SDK root: a later download is not asked about again.
    let again = m.ok(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer"]);
    assert!(again.contains("have system-images;android-34;android-tv;arm64-v8a") && again.contains("have platform-tools"), "{again}");
    assert!(
        m.err(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-create-avd", "TV"]).contains("AVD 'TV' already exists")
    );
    let missing = m.err(&["-provision", "99", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer"]);
    assert!(
        missing.contains("system-images;android-99;android-tv;arm64-v8a") && missing.contains("emu -list-images -tag android-tv"),
        "{missing}"
    );
}

#[test]
fn a_dry_run_names_what_a_boot_would_miss() {
    if !have_tools("a_dry_run_names_what_a_boot_would_miss", PROVISION_TOOLS) {
        return;
    }
    let m = mirror("missing");
    m.ok(&["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer", "-create-avd", "TV", "-accept-licenses"]);
    std::fs::remove_file(m.sdk("system-images/android-34/android-tv/arm64-v8a/vendor.img")).expect("rm");
    let out = m.emu(&["-avd", "TV", "-dry-run"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("missing") && String::from_utf8_lossy(&out.stderr).contains("vendor.img"));
    assert!(m.err(&["-avd", "nope", "-dry-run"]).contains("nope"));
    assert!(Path::new(&m.root).exists());
}

/// What asked for a guest in QEMU ends every start with the same error, before anything is downloaded, created or started.
#[cfg(soft)]
#[test]
fn a_setting_that_asks_for_qemu_ends_the_start_with_nothing_done() {
    if !have_tools("a_setting_that_asks_for_qemu_ends_the_start_with_nothing_done", PROVISION_TOOLS) {
        return;
    }
    let m = mirror("noqemu");
    let provision =
        ["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer", "-create-avd", "TV", "-accept-licenses"];
    let asked = [("EMU_X86_BOARD", "qemu"), ("EMU_QEMU", "/opt/no-such-qemu")];
    let refused = |args: &[&str], (var, value): (&str, &str)| {
        let out = m.emu_with(args, &[(var, value)]);
        // `-accel-check` answers on stdout, as stock's does.
        let said = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned()).concat();
        assert_eq!(out.status.code(), Some(1), "{var} {args:?}: {said}");
        for want in [format!("{var}={value}: emu no longer runs guests in QEMU"), format!("Unset {var}"), "v0.6.0 was the last".into()] {
            assert!(said.contains(&want), "{want} missing from: {said}");
        }
    };
    for var in asked {
        refused(&provision, var);
        assert!(!m.sdk("platform-tools").exists() && !m.sdk("system-images").exists() && !m.root.join("avd").exists(), "{var:?}");
    }
    m.ok(&provision);
    let files = || {
        let mut names: Vec<_> = m.root.join("avd/TV.avd").read_dir().expect("avd").flatten().map(|e| e.file_name()).collect();
        names.sort();
        names
    };
    let before = files();
    for var in asked {
        refused(&["-avd", "TV", "-no-renderer", "-dry-run"], var);
        refused(&["-avd", "TV", "-no-renderer", "-no-window"], var);
        refused(&["-accel-check"], var);
        assert_eq!(files(), before, "{var:?}: nothing was made for a start");
    }
}

/// Nobody else hears of QEMU, and settings with which no guest starts don't keep an image from being installed.
#[cfg(soft)]
#[test]
fn provisioning_without_qemu_named_says_nothing_of_it() {
    if !have_tools("provisioning_without_qemu_named_says_nothing_of_it", PROVISION_TOOLS) {
        return;
    }
    let m = mirror("ownboard");
    let warning = "emu: warning: no guest starts here as things are: ";
    for (accel, board, warned) in
        [(None, "", None), (Some("off"), "", None), (Some("off"), "native", Some("drop -accel off")), (None, "qemuu", Some("use native"))]
    {
        let mut args = vec!["-provision", "34", "-tag", "android-tv", "-abi", "arm64-v8a", "-no-renderer", "-accept-licenses"];
        args.extend(accel.iter().flat_map(|a| ["-accel", a]));
        let out = m.emu_with(&args, &[("EMU_X86_BOARD", board), ("EMU_QEMU", "")]);
        let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{accel:?} {board:?}:\n{stdout}{stderr}");
        assert_eq!(stderr.contains(warning), warned.is_some(), "{accel:?} {board:?}: {stderr}");
        assert!(warned.is_none_or(|why| stderr.contains(why)), "{accel:?} {board:?}: {stderr}");
        assert!(!stdout.contains("QEMU") && !stderr.contains("QEMU"), "{accel:?} {board:?}: {stdout}{stderr}");
    }
}
