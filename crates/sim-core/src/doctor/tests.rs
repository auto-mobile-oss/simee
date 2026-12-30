use super::*;
use crate::support::{Chip, Kvm, Version};

fn healthy_android() -> Android {
    Android {
        sdk_root: Some("/sdk".into()),
        sdk_source: "ANDROID_HOME".into(),
        avd_home: "/avd".into(),
        avd_home_exists: true,
        adb: Some(Tool { path: "/sdk/platform-tools/adb".into(), version: Some("1.0.41".into()) }),
        adb_server: Some(true),
        renderer: Renderer { source: Some("simee's, revision 2".into()), ..Renderer::default() },
        images: vec![Image { id: "system-images;android-36;google_apis;arm64-v8a".into(), abi: "arm64-v8a".into() }],
        emu: Some(Emu { chosen: "/bin/emu".into(), launches: "/bin/emu".into() }),
        ..Android::default()
    }
}

fn mac() -> Facts {
    Facts {
        host: Host {
            os: Some(HostOs::MacOs),
            chip: Some(Chip::AppleSilicon),
            macos: Some(Version::new(26, 0, 0)),
            xcode: Some(Version::new(26, 6, 0)),
            hv_support: Some(true),
            emu_entitled: Some(true),
            ..Host::default()
        },
        arch: "aarch64".into(),
        android: healthy_android(),
        apple: Some(Apple { license_accepted: Some(true), first_launch_done: Some(true), ..Apple::default() }),
        audio: Some(AudioPermission { screen_access: true, app: None }),
        disk: vec![Disk { what: "AVDs", path: "/avd".into(), free_bytes: Some(200 * GIB) }],
        ports: vec![Port { port: 5554, busy: false }, Port { port: 5555, busy: false }],
    }
}

fn linux(kvm: Option<Kvm>, arch: &str, abi: &str) -> Facts {
    let mut android = healthy_android();
    android.images = vec![Image { id: format!("system-images;android-36;google_apis;{abi}"), abi: abi.into() }];
    Facts {
        host: Host { os: Some(HostOs::Linux), kvm, own_cpu: arch == "x86_64", ..Host::default() },
        arch: arch.into(),
        android,
        apple: None,
        audio: None,
        ..mac()
    }
}

fn find<'a>(all: &'a [Finding], id: &str) -> &'a Finding {
    all.iter().find(|f| f.id == id).unwrap_or_else(|| panic!("no `{id}` in {all:#?}"))
}

fn kvm(present: bool, accessible: bool) -> Option<Kvm> {
    Some(Kvm { present, accessible })
}

/// Every host the matrix knows, healthy or not, gives a fix for each warn and fail.
#[test]
fn every_warning_and_failure_has_a_fix() {
    let mut broken_android = Android::default();
    broken_android.sdk_warnings.push("ANDROID_HOME is /nope, which isn't a directory".into());
    broken_android.adb = Some(Tool { path: "adb".into(), version: None });
    broken_android.jdk = Some(JdkReport { rejected: vec![("JAVA_HOME".into(), "there is no /x/bin/java".into())], ..JdkReport::default() });
    broken_android.renderer = Renderer {
        problem: Some("none".into()),
        sdk_over_simee: Some(("/sdk/emulator/lib64".into(), "/sdk/simee/renderer/2/lib64".into())),
        ..Renderer::default()
    };
    let mut hosts = vec![
        mac(),
        linux(kvm(true, true), "x86_64", "x86_64"),
        linux(kvm(false, false), "x86_64", "x86_64"),
        linux(kvm(true, false), "aarch64", "x86_64"),
    ];
    let mut bare_mac = mac();
    bare_mac.host.xcode = None;
    bare_mac.host.emu_entitled = Some(false);
    bare_mac.apple = Some(Apple { license_accepted: Some(false), first_launch_done: Some(false), ..Apple::default() });
    bare_mac.android = Android { avd_home: "/avd".into(), ..broken_android.clone() };
    bare_mac.disk[0].free_bytes = Some(GIB);
    hosts.push(bare_mac);
    let mut win = linux(None, "x86_64", "x86_64");
    win.host = Host { os: Some(HostOs::Windows), whpx: Some(false), ..Host::default() };
    win.android = broken_android;
    hosts.push(win);
    let mut seen = 0;
    for h in &hosts {
        for f in findings(h) {
            if matches!(f.status, Level::Warn | Level::Fail) {
                seen += 1;
                assert!(f.fix.is_some(), "{} has no fix: {f:?}", f.id);
            }
        }
    }
    assert!(seen >= 15, "the broken hosts must exercise the rules: {seen}");
}

#[test]
fn a_healthy_mac_has_nothing_to_fix() {
    let all = findings(&mac());
    assert!(all.iter().all(|f| matches!(f.status, Level::Ok | Level::Info)), "{all:#?}");
    assert_eq!((&summary(&all, None)["fail"], &summary(&all, None)["ready"]), (&json!(0), &json!(true)));
    let mut warned = mac();
    warned.disk[0].free_bytes = Some(5 * GIB);
    let warned = summary(&findings(&warned), None);
    assert_eq!((&warned["warn"], &warned["ready"]), (&json!(1), &json!(true)), "a warning isn't a failure");
    assert_eq!(find(&all, "sdk").finding, "Android SDK at /sdk (chosen by ANDROID_HOME)");
}

#[test]
fn the_saved_setting_is_named_when_it_chose_the_sdk() {
    let mut facts = mac();
    facts.android.sdk_source = "simee's SDK location setting".into();
    let all = findings(&facts);
    assert_eq!(find(&all, "sdk").finding, "Android SDK at /sdk (chosen by simee's SDK location setting)");
}

#[test]
fn linux_reports_kvm_not_a_macs_advice() {
    let ok = findings(&linux(kvm(true, true), "x86_64", "x86_64"));
    assert_eq!(find(&ok, "android").status, Level::Ok);
    assert!(find(&ok, "android").finding.contains("KVM"));
    assert_eq!(find(&ok, "ios").status, Level::Info, "a Mac-only feature isn't a fault on Linux");
    assert!(!ok.iter().any(|f| f.finding.contains("macOS") && f.status == Level::Fail), "{ok:#?}");

    let none = findings(&linux(kvm(false, false), "x86_64", "x86_64"));
    let f = find(&none, "android");
    assert_eq!(f.status, Level::Warn, "guests boot there, on simee's own CPU");
    assert!(f.finding.contains("simee's own x86-64 CPU") && f.finding.contains("/dev/kvm is missing"), "{f:?}");
    let arm = findings(&linux(kvm(false, false), "aarch64", "arm64-v8a"));
    assert_eq!(find(&arm, "android").status, Level::Fail, "nothing else runs an arm64 guest");
    assert!(matches!(&f.fix, Some(Fix::Command { command }) if command.contains("modprobe kvm")), "{f:?}");

    let denied = findings(&linux(kvm(true, false), "x86_64", "x86_64"));
    assert!(matches!(&find(&denied, "android").fix, Some(Fix::Command { command }) if command.contains("usermod -aG kvm")));
}

#[test]
fn windows_reports_the_hypervisor_platform() {
    let mut w = linux(None, "x86_64", "x86_64");
    w.host = Host { os: Some(HostOs::Windows), whpx: Some(false), ..Host::default() };
    let f = findings(&w);
    assert!(matches!(&find(&f, "android").fix, Some(Fix::Command { command }) if command.contains("HypervisorPlatform")), "{f:#?}");
    w.host.whpx = Some(true);
    assert_eq!(find(&findings(&w), "android").status, Level::Ok);

    // The probe's four states, each with its own fix.
    let state = |w: &mut Facts, state| {
        w.host.whpx = Some(state == crate::whpx::State::Enabled);
        w.host.whpx_state = Some(crate::whpx::Report { state, reason: format!("{} here", state.as_str()) });
        find(&findings(w), "android").clone()
    };
    let on = state(&mut w, crate::whpx::State::Enabled);
    assert_eq!((on.status, on.finding.as_str()), (Level::Ok, "Android emulator (emu): enabled here"));
    let off = state(&mut w, crate::whpx::State::FeatureOff);
    assert_eq!(off.status, Level::Fail);
    assert!(matches!(&off.fix, Some(Fix::Command { command }) if command.starts_with("simee tooling setup --platform android")), "{off:?}");
    let pending = state(&mut w, crate::whpx::State::RestartPending);
    assert!(pending.finding.contains("restart_pending here"), "{pending:?}");
    assert!(matches!(&pending.fix, Some(Fix::Command { command }) if command.starts_with("Restart-Computer")), "{pending:?}");
    let firmware = state(&mut w, crate::whpx::State::FirmwareOff);
    assert!(matches!(&firmware.fix, Some(Fix::Doc { doc }) if doc.contains("install.md")), "{firmware:?}");
}

#[test]
fn images_are_judged_against_the_hosts_abi() {
    assert_eq!(image_abi(HostOs::Linux, "x86_64"), Some("x86_64"));
    assert_eq!(image_abi(HostOs::MacOs, "aarch64"), Some("arm64-v8a"));
    assert_eq!(image_abi(HostOs::Windows, "x86_64"), None);
    let wrong = findings(&linux(kvm(true, true), "x86_64", "arm64-v8a"));
    let f = find(&wrong, "images");
    assert_eq!(f.status, Level::Warn);
    assert!(matches!(&f.fix, Some(Fix::Method { method: "tooling_install", params }) if params["abi"] == "x86_64"), "{f:?}");
    let mut none = linux(kvm(true, true), "x86_64", "x86_64");
    none.android.images.clear();
    assert_eq!(find(&findings(&none), "images").status, Level::Fail);
    assert_eq!(summary(&findings(&none), None)["ready"], false);
}

#[test]
fn a_mac_names_each_xcode_and_signing_fix() {
    let mut m = mac();
    m.host.xcode = None;
    m.host.installed_xcode = Some("/Applications/Xcode-27.2.0.app".into());
    m.host.emu_entitled = Some(false);
    m.android.sign_hint = Some("codesign -f -s - --entitlements e.plist /bin/emu".into());
    m.apple = Some(Apple { license_accepted: Some(false), first_launch_done: Some(false), ..Apple::default() });
    let all = findings(&m);
    assert!(
        matches!(&find(&all, "ios").fix, Some(Fix::Command { command }) if command == "simee tooling xcode /Applications/Xcode-27.2.0.app")
    );
    assert!(matches!(&find(&all, "android").fix, Some(Fix::Command { command }) if command.starts_with("codesign")));
    assert!(matches!(&find(&all, "license").fix, Some(Fix::Command { command }) if command == "sudo xcodebuild -license accept"));
    assert!(matches!(&find(&all, "first_launch").fix, Some(Fix::Command { command }) if command == "sudo xcodebuild -runFirstLaunch"));
}

#[test]
fn disk_ports_and_the_emu_binary() {
    let mut m = mac();
    m.disk = vec![
        Disk { what: "AVDs", path: "/avd".into(), free_bytes: Some(5 * GIB) },
        Disk { what: "state", path: "/state".into(), free_bytes: Some(GIB) },
        Disk { what: "unknown", path: "/x".into(), free_bytes: None },
    ];
    m.ports = vec![Port { port: 5554, busy: true }, Port { port: 5555, busy: true }];
    m.android.emu = Some(Emu { chosen: "/t/release/emu".into(), launches: "/t/release/emulator/emu".into() });
    let all = findings(&m);
    let levels: Vec<Level> = all.iter().filter(|f| f.id == "free_space").map(|f| f.status).collect();
    assert_eq!(levels, [Level::Warn, Level::Fail], "an unreadable volume says nothing");
    assert!(find(&all, "console_ports").finding.contains("5554 and 5555"));
    assert!(find(&all, "emu").finding.contains("/t/release/emulator/emu (staged from /t/release/emu)"));
    m.android.emu = None;
    assert_eq!(find(&findings(&m), "emu").status, Level::Fail);
}

/// A healthy host of each OS has nothing failing: the Mac-only features are facts, not faults.
#[test]
fn a_healthy_linux_or_windows_host_has_no_failure() {
    let linux = findings(&linux(kvm(true, true), "x86_64", "x86_64"));
    let mut w = linux_facts_for_windows();
    w.host.whpx = Some(true);
    let windows = findings(&w);
    for (name, all) in [("linux", &linux), ("windows", &windows)] {
        assert!(all.iter().all(|f| f.status != Level::Fail), "{name}: {all:#?}");
        assert_eq!(find(all, "granule_4k").status, Level::Info, "{name}");
    }
}

fn linux_facts_for_windows() -> Facts {
    let mut w = linux(None, "x86_64", "x86_64");
    w.host = Host { os: Some(HostOs::Windows), whpx: Some(true), ..Host::default() };
    w.android.images.clear();
    w.android.images.push(Image { id: "system-images;android-36;google_apis;x86_64".into(), abi: "x86_64".into() });
    w
}

/// #4103: the permission iOS audio capture needs is named where a Mac can tell or not, never claimed
/// missing (System Audio Recording Only reads the same as nothing), and no row off a Mac.
#[test]
fn the_audio_permission_is_ok_or_unknown_never_a_failure() {
    let mut f = mac();
    assert_eq!(find(&findings(&f), "audio_permission").status, Level::Ok);
    f.audio = Some(AudioPermission { screen_access: false, app: Some("Terminal (com.apple.Terminal)".into()) });
    let all = findings(&f);
    let row = find(&all, "audio_permission");
    assert_eq!(row.status, Level::Info);
    for want in ["System Audio Recording", "Terminal (com.apple.Terminal)", "can't be told"] {
        assert!(row.finding.contains(want), "{want}: {}", row.finding);
    }
    assert_eq!(row.fix, doc("docs/ios.md#audio-capture-on-a-headless-mac"));
    assert!(findings(&linux(kvm(true, true), "x86_64", "x86_64")).iter().all(|f| f.id != "audio_permission"));
}

/// The SDK's renderer winning over an installed simee one is flagged, with the fix; the other
/// ways round (simee's chosen, the SDK's the only one) are fine.
#[test]
fn the_sdk_renderer_chosen_over_simees_is_a_warning() {
    let mut f = linux(kvm(true, true), "x86_64", "x86_64");
    f.android.renderer = Renderer {
        source: Some("/sdk/emulator/lib64 (the SDK's package)".into()),
        sdk_over_simee: Some(("/sdk/emulator/lib64".into(), "/sdk/simee/renderer/2/lib64".into())),
        ..Renderer::default()
    };
    let all = findings(&f);
    let w = find(&all, "renderer_sdk");
    assert_eq!(w.status, Level::Warn);
    assert!(
        w.finding.contains("/sdk/emulator/lib64") && w.finding.contains("simee's renderer is installed at /sdk/simee/renderer/2/lib64"),
        "{w:?}"
    );
    assert!(matches!(&w.fix, Some(Fix::Command { command }) if command.starts_with("emu -renderer /sdk/simee/renderer/2/lib64")), "{w:?}");
    f.android.renderer = Renderer { source: Some("simee's".into()), ..Renderer::default() };
    assert!(!findings(&f).iter().any(|f| f.id == "renderer_sdk"), "simee's renderer in use, or the SDK's alone: no warning");
}

/// A bad `SIMEE_RENDERER` fails with its error and the fix to unset or correct it, not to
/// install a renderer; a missing renderer keeps its own fix.
#[test]
fn a_bad_renderer_override_fails_with_its_own_fix() {
    let mut f = linux(kvm(true, true), "x86_64", "x86_64");
    f.android.renderer = Renderer {
        problem: Some("the renderer override bogus is not a directory (named by SIMEE_RENDERER)".into()),
        bad_override: true,
        ..Renderer::default()
    };
    let all = findings(&f);
    let r = find(&all, "renderer");
    assert!(r.status == Level::Fail && r.finding.contains("bogus is not a directory"), "{r:?}");
    assert!(matches!(&r.fix, Some(Fix::Command { command }) if command.starts_with("unset SIMEE_RENDERER")), "{r:?}");
    f.android.renderer = Renderer { problem: Some("none".into()), ..Renderer::default() };
    let all = findings(&f);
    let r = find(&all, "renderer");
    assert!(matches!(&r.fix, Some(Fix::Command { command }) if command == "emu -provision-renderer"), "{r:?}");
}

/// Versions compare number by number, not as text; a part that isn't a number can't be compared.
#[test]
fn versions_compare_numerically() {
    use std::cmp::Ordering::*;
    assert_eq!(compare_versions("1200.10", "1200.9"), Some(Greater));
    assert_eq!(compare_versions("1174.21", "1200.1"), Some(Less));
    assert_eq!(compare_versions("1200", "1200.0"), Some(Equal));
    assert_eq!(compare_versions("1200.1", "1200.1.beta"), None);
}

#[test]
fn the_simulator_helpers_say_where_they_come_from() {
    let mut f = mac();
    let helpers = |n| Apple { prebuilt_helpers: n, ..Apple::default() };
    f.apple = Some(helpers(0));
    assert!(find(&findings(&f), "ios_helpers").finding.contains("on first use"));
    f.apple = Some(helpers(32));
    let all = findings(&f);
    assert_eq!(
        (find(&all, "ios_helpers").status, &*find(&all, "ios_helpers").finding),
        (Level::Info, "32 simulator helpers came with simee already built")
    );
}

/// A system CoreSimulator older than the Xcode's needs warns with the first-launch fix; newer is
/// information with nothing to fix; equal is ok; an unreadable side is information naming it.
#[test]
fn core_simulator_warns_only_when_older_than_xcodes() {
    let mut f = mac();
    let versions = |sys: Option<&str>, xc: Option<&str>| Apple {
        license_accepted: Some(true),
        first_launch_done: Some(true),
        core_simulator: sys.map(Into::into),
        xcode_core_simulator: xc.map(Into::into),
        prebuilt_helpers: 0,
    };
    f.apple = Some(versions(Some("1200.9"), Some("1200.10")));
    let all = findings(&f);
    let r = find(&all, "core_simulator");
    assert!(r.status == Level::Warn && r.finding.contains("1200.9") && r.finding.contains("1200.10"), "{r:?}");
    assert!(matches!(&r.fix, Some(Fix::Command { command }) if command == "sudo xcodebuild -runFirstLaunch"), "{r:?}");
    f.apple = Some(versions(Some("1200.10"), Some("1200.9")));
    let all = findings(&f);
    let r = find(&all, "core_simulator");
    assert!(r.status == Level::Info && r.fix.is_none(), "newer is not a problem: {r:?}");
    f.apple = Some(versions(Some("1200.1"), Some("1200.1")));
    assert_eq!(find(&findings(&f), "core_simulator").status, Level::Ok);
    // Either side unreadable (#3169) is information naming that side, with nothing to fix.
    f.apple = Some(versions(None, Some("1200.1")));
    let all = findings(&f);
    let r = find(&all, "core_simulator");
    assert!(r.status == Level::Info && r.fix.is_none() && r.finding.contains("installed CoreSimulator's version can't be read"), "{r:?}");
    f.apple = Some(versions(None, None));
    let all = findings(&f);
    let r = find(&all, "core_simulator");
    assert!(r.status == Level::Info && r.fix.is_none() && r.finding.starts_with("Neither"), "{r:?}");
    f.apple = Some(versions(Some("1200.1"), Some("beta")));
    let all = findings(&f);
    assert_eq!(find(&all, "core_simulator").status, Level::Info, "versions that aren't numbers aren't compared");
    // An Xcode whose requirement can't be read says so, with nothing to fix, rather than going silent.
    f.apple = Some(versions(Some("1200.1"), None));
    let all = findings(&f);
    let r = find(&all, "core_simulator");
    assert!(r.status == Level::Info && r.fix.is_none() && r.finding.contains("selected Xcode's required version can't be read"), "{r:?}");
}

/// `--fix` runs only an Android `tooling_install`, once per distinct call; commands (sudo) and
/// docs are left to the person, and ok rows never run.
#[test]
fn unattended_fixes_are_android_installs_only() {
    let install = json!({"kind": "method", "method": "tooling_install", "params": {"platform": "android", "items": ["platform-tools"]}});
    let report = json!({"findings": [
        {"area": "android", "id": "sdk", "status": "fail", "fix": install},
        {"area": "android", "id": "adb", "status": "warn", "fix": install},
        {"area": "android", "id": "images", "status": "ok", "fix": install},
        {"area": "xcode", "id": "license", "status": "fail", "fix": {"kind": "command", "command": "sudo xcodebuild -license accept"}},
        {"area": "disk", "id": "avd", "status": "warn", "fix": {"kind": "method", "method": "storage", "params": {}}},
        {"area": "x", "id": "y", "status": "fail", "fix": {"kind": "doc", "doc": "docs/cli.md"}},
    ]});
    let fixes = unattended_fixes(&report);
    assert_eq!(fixes.len(), 1, "{fixes:?}");
    assert_eq!(fixes[0]["id"], "sdk");
    assert_eq!(fixes[0]["params"]["items"], json!(["platform-tools"]));
    assert!(unattended_fixes(&json!({})).is_empty());
}

#[test]
fn the_encoder_report_names_the_encoder_or_the_way_to_get_one() {
    let on = encoder_report(HostOs::Linux, true);
    assert_eq!((on["h264"].as_bool(), on["encoder"].as_str(), on["reason"].is_null()), (Some(true), Some("OpenH264"), true));
    let off = encoder_report(HostOs::Linux, false);
    assert_eq!((off["h264"].as_bool(), off["encoder"].is_null()), (Some(false), true));
    assert!(off["reason"].as_str().is_some_and(|r| r.contains("openh264")), "{off}");
    assert_eq!(encoder_report(HostOs::MacOs, true)["encoder"], "VideoToolbox");
    let win = encoder_report(HostOs::Windows, false);
    assert!(win["reason"].as_str().is_some_and(|r| r.contains("#250")), "{win}");
}

/// #5612: naming another AVD directory moves no device, and `doctor` says where they still are.
#[test]
fn avds_left_in_the_usual_place_are_named() {
    let android = Android { avd_home: "/new".into(), avds_left: Some(("/h/.android/avd".into(), 2)), ..healthy_android() };
    let all = findings(&Facts { android, ..mac() });
    let row = find(&all, "avds_elsewhere");
    assert_eq!(row.status, Level::Info);
    assert!(row.finding.starts_with("2 AVDs in /h/.android/avd aren't used") && row.finding.contains("/new"), "{}", row.finding);
}

#[test]
fn the_jdk_row_says_which_is_used_and_what_was_skipped() {
    let with = |jdk| findings(&Facts { android: Android { jdk: Some(jdk), ..healthy_android() }, ..mac() });
    let used = Some("Java 21.0.13 at /jdk/bin/java, from PATH".to_owned());
    let stale = vec![("JAVA_HOME".to_owned(), "there is no /gone/bin/java".to_owned())];

    let all = with(JdkReport { used: used.clone(), other_on_path: Some("Java 1.8.0_392 at /usr/bin/java".into()), ..JdkReport::default() });
    assert_eq!((find(&all, "jdk").status, find(&all, "jdk_path").status), (Level::Ok, Level::Info));
    let all = with(JdkReport { used, rejected: stale.clone(), ..JdkReport::default() });
    let row = find(&all, "jdk_skipped");
    assert_eq!(row.status, Level::Warn);
    assert!(row.finding.contains("JAVA_HOME: there is no /gone/bin/java") && row.finding.contains("simee uses Java 21"), "{}", row.finding);
    let all = with(JdkReport { rejected: stale, ..JdkReport::default() });
    assert_eq!(find(&all, "jdk").status, Level::Warn);
    assert!(find(&all, "jdk").finding.contains("/gone/bin/java"));
    assert!(findings(&mac()).iter().all(|f| f.id != "jdk"), "not asked without an SDK, or when no program is built here");
}

/// A Mac that only runs simulators: Xcode is ready, and nothing of Android's is there (#6024).
fn ios_only_mac() -> Facts {
    Facts { host: Host { emu_entitled: None, ..mac().host }, android: Android::default(), ..mac() }
}

#[test]
fn an_ios_only_mac_is_ready_for_ios_and_not_for_android() {
    let all = findings(&ios_only_mac());
    let failed: Vec<&str> = all.iter().filter(|f| f.status == Level::Fail).map(|f| f.id).collect();
    assert_eq!(failed, ["android", "granule_4k", "sdk", "adb", "images", "emu"]);
    let ios = scoped(all.clone(), Platform::Ios);
    let sum = summary(&ios, Some(Platform::Ios));
    assert_eq!((&sum["platform"], &sum["ready"], &sum["fail"]), (&json!("ios"), &json!(true), &json!(0)), "{ios:#?}");
    let ids: Vec<&str> = ios.iter().map(|f| f.id).collect();
    assert_eq!(ids, ["ios", "audio_capture", "license", "first_launch", "core_simulator", "ios_helpers", "audio_permission", "free_space"]);
    assert_eq!(unattended_fixes(&json!({"findings": ios})), Vec::<Value>::new(), "no Android install");
    assert!(!unattended_fixes(&json!({"findings": all})).is_empty());

    let android = scoped(all.clone(), Platform::Android);
    let sum = summary(&android, Some(Platform::Android));
    assert_eq!((&sum["platform"], &sum["ready"], &sum["fail"]), (&json!("android"), &json!(false), &json!(6)));
    assert!(android.iter().all(|f| f.area != "xcode"), "{android:#?}");
    assert_eq!(summary(&all, None)["platform"], "all");
}

#[test]
fn a_scope_keeps_its_own_failures_and_the_hosts() {
    let mut facts = ios_only_mac();
    facts.apple = Some(Apple { license_accepted: Some(false), first_launch_done: Some(true), ..Apple::default() });
    let failed =
        |facts: &Facts, scope| scoped(findings(facts), scope).iter().filter(|f| f.status == Level::Fail).map(|f| f.id).collect::<Vec<_>>();
    assert_eq!(failed(&facts, Platform::Ios), ["license"]);
    // A full disk stops either platform.
    let mut full = mac();
    full.disk[0].free_bytes = Some(GIB);
    for scope in [Platform::Ios, Platform::Android] {
        assert_eq!(failed(&full, scope), ["free_space"]);
    }
    for (area, of) in [("volume", None), ("drives", None), ("ports", Some(Platform::Android))] {
        assert_eq!(platform(&row(area, "x", Level::Fail, "", None)), of, "{area}");
    }
}

#[test]
fn a_host_that_cannot_run_ios_is_not_ready_for_it() {
    let facts = linux(kvm(true, true), "x86_64", "x86_64");
    assert_eq!(summary(&findings(&facts), None)["ready"], true, "with no platform, Linux isn't failed for being no Mac");
    let ios = scoped(findings(&facts), Platform::Ios);
    assert_eq!(summary(&ios, Some(Platform::Ios))["ready"], false);
    let row = find(&ios, "ios");
    assert!(row.status == Level::Fail && row.fix.is_some() && row.finding.contains("needs a Mac"), "{row:?}");
    assert_eq!(summary(&scoped(findings(&facts), Platform::Android), Some(Platform::Android))["ready"], true);
}

/// An iOS-only host whose Android drive is away, or mounted `noexec`, is still ready.
#[test]
fn a_drive_counts_for_the_platform_that_uses_it() {
    use crate::volume::Use;
    let (ios, android) = (Some(Platform::Ios), Some(Platform::Android));
    for name in ["avd", "android_sdk"] {
        assert_eq!([None, ios, android].map(|s| directory_counts(name, s)), [true, false, true], "{name}");
    }
    for name in ["ios_device_set", "xcode"] {
        assert_eq!([None, ios, android].map(|s| directory_counts(name, s)), [true, true, false], "{name}");
    }
    for name in ["state", "cache", "run"] {
        assert_eq!([None, ios, android].map(|s| directory_counts(name, s)), [true, true, true], "{name}");
    }
    assert_eq!([None, ios, android].map(|s| use_counts(Use::Sdk, s)), [true, false, true]);
    assert_eq!([None, ios, android].map(|s| use_counts(Use::State, s)), [true, true, true]);
}
