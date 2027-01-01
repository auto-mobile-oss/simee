//! `simee-api-engine`'s `doctor::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::bounded;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::doctor::*;
    pub(super) use sim_core::doctor::{self as core, Facts};
    pub(super) use sim_core::support::{self, Host, HostOs, Kvm, Version};
    pub(super) use sim_core::volume::{Use, Volume};
    pub(super) use std::net::{SocketAddr, TcpListener, TcpStream};
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::process::Command;
    pub(super) use std::time::Duration;
}
use of_source::*;

use sim_core::platform::Platform;

#[test]
fn the_entitlement_must_be_true() {
    let yes = "<plist><dict><key>com.apple.security.hypervisor</key>\n\t<true/></dict></plist>";
    assert!(has_hypervisor_entitlement(yes));
    assert!(!has_hypervisor_entitlement(&yes.replace("<true/>", "<false/>")));
    assert!(!has_hypervisor_entitlement("<plist><dict><key>com.apple.security.get-task-allow</key><true/></dict></plist>"));
    assert!(!has_hypervisor_entitlement(""));
}

#[test]
fn directories_on_one_file_system_are_tried_once() {
    let dir = sim_core::scratch::Scratch::new("simee-doctor-volumes");
    let dirs = [(Use::Avd, dir.join("a")), (Use::State, dir.join("b"))];
    let v = volumes_of(dirs.into_iter());
    assert!(v.len() == 1 || cfg!(windows), "{v:?}");
    assert_eq!((v[0].0[0], &v[0].1.problem), (Use::Avd, &None));
    assert_eq!(std::fs::read_dir(&*dir).expect("dir").count(), 0, "nothing is left");
}

#[test]
fn avds_in_the_usual_place_are_counted_when_simee_looks_elsewhere() {
    let dir = sim_core::scratch::Scratch::new("simee-doctor-avds");
    std::fs::create_dir_all(dir.join("a.avd")).expect("mkdir");
    std::fs::write(dir.join("a.ini"), b"").expect("ini");
    std::fs::write(dir.join("stray.ini"), b"").expect("ini");
    assert_eq!(avds_left(&dir.join("other"), &dir), Some((dir.display().to_string(), 1)));
    assert_eq!(avds_left(&dir, &dir), None);
    assert_eq!(avds_left(&dir, &dir.join("none")), None);
}

#[test]
fn images_are_found_by_their_folders_and_adb_by_its_version_line() {
    let dir = sim_core::scratch::Scratch::new("simee-doctor-images");
    let abi = dir.join("system-images/android-36/google_apis/arm64-v8a");
    std::fs::create_dir_all(&abi).expect("mkdir");
    std::fs::write(abi.join("system.img"), b"s").expect("img");
    std::fs::create_dir_all(dir.join("system-images/android-35/google_apis/x86_64")).expect("empty");
    let found = images(&dir);
    assert_eq!(found, [core::Image { id: "system-images;android-36;google_apis;arm64-v8a".into(), abi: "arm64-v8a".into() }]);
    assert!(images(&dir.join("none")).is_empty());
}

/// Every API call `doctor` can print as a fix runs as printed (#5485): on each host with nothing
/// set up, with only another ABI's image, and with an adb that doesn't answer.
#[test]
fn every_method_fix_passes_the_methods_own_type_check() {
    let mut calls = Vec::new();
    for (os, arch) in [(HostOs::MacOs, "aarch64"), (HostOs::Linux, "x86_64"), (HostOs::Linux, "aarch64"), (HostOs::Windows, "x86_64")] {
        let other_abi = core::Android {
            adb: Some(core::Tool { path: "adb".into(), version: None }),
            images: vec![core::Image { id: "system-images;android-36;google_apis;riscv64".into(), abi: "riscv64".into() }],
            ..core::Android::default()
        };
        for android in [core::Android::default(), other_abi] {
            let facts = Facts {
                host: Host { os: Some(os), ..Host::default() },
                arch: arch.into(),
                android,
                disk: vec![core::Disk { what: "AVDs", path: "/avd".into(), free_bytes: Some(1) }],
                ..Facts::default()
            };
            calls.extend(core::findings(&facts).into_iter().filter_map(|f| match f.fix {
                Some(core::Fix::Method { method, params }) => Some((method, params)),
                _ => None,
            }));
        }
    }
    assert!(calls.iter().any(|(_, p)| p["api"] == json!(36) && p["abi"].is_null()), "the fix for no image");
    assert!(calls.iter().any(|(_, p)| p["api"] == json!(36) && p["abi"] == json!("x86_64")), "the fix for another ABI's image");
    for (method, params) in calls {
        assert!(crate::METHODS.iter().any(|(m, ..)| *m == method), "{method}");
        assert_eq!(crate::schema::check_params(method, &params), Ok(()), "{method} {params}");
    }
}

/// On a made-up host: nothing of this one is asked.
#[test]
fn a_platform_scopes_the_features() {
    let host = support::Host::default();
    for scope in [Platform::Ios, Platform::Android] {
        let rows = features(&host, Some(scope));
        assert!(!rows.is_empty() && rows.iter().all(|f| f.platform == scope.as_str()), "{scope:?}");
    }
    assert_eq!(features(&host, None).len(), support::FLOORS.len());
    // Refused before anything is read.
    assert!(call(&mut crate::session::Session::default(), &json!({"platform": "windows"})).is_err());
    let ios = json!({"platform": "ios", "recommend": true});
    assert!(call(&mut crate::session::Session::default(), &ios).is_err_and(|e| e.contains("Android")));
}

/// The method on this host: the report holds every part, and each warning or failure a fix.
#[test]
fn the_report_on_this_host() {
    crate::table::register_table();
    let mut s = crate::session::Session::default();
    let dir = sim_core::scratch::Scratch::new("simee-doctor-project");
    let file = dir.join("simee.toml");
    std::fs::write(&file, "[android.host.linux-x86_64]\ngpus = \"host\"\n").expect("write");
    // A typo in the project file is one finding of a whole report.
    let r = call(&mut s, &json!({"recommend": true, "project_file": file})).expect("doctor");
    assert!(r["recommended"]["host_class"].is_string(), "{r:#}");
    let typo = r["findings"].as_array().and_then(|f| f.iter().find(|f| f["id"] == "project_file")).expect("the finding");
    assert!(typo["status"] == "fail" && typo["finding"].as_str().is_some_and(|f| f.contains("android.host.linux-x86_64.gpus")), "{typo}");
    let os = r["os"].as_str().expect("os");
    assert_eq!(
        os,
        if cfg!(target_os = "macos") {
            "mac_os"
        } else if cfg!(windows) {
            "windows"
        } else {
            "linux"
        }
    );
    assert!(r["features"].as_array().is_some_and(|f| f.len() == support::FLOORS.len()), "{r:#}");
    let findings = r["findings"].as_array().expect("findings");
    assert!(findings.iter().any(|f| f["area"] == "host" && f["id"] == "android"), "{r:#}");
    assert!(findings.iter().all(|f| matches!(f["status"].as_str(), Some("ok" | "info")) || f["fix"].is_object()), "{r:#}");
    assert_eq!(
        r["summary"]["ok"].as_u64().unwrap_or(0)
            + r["summary"]["info"].as_u64().unwrap_or(0)
            + r["summary"]["warn"].as_u64().unwrap_or(0)
            + r["summary"]["fail"].as_u64().unwrap_or(0),
        findings.len() as u64
    );
    assert_eq!(r["encoder"]["h264"], sim_encode::available(), "{r:#}");
    if cfg!(target_os = "linux") {
        assert!(r["hypervisor"]["kvm"].is_object(), "{r:#}");
        assert!(findings.iter().all(|f| !f["finding"].as_str().unwrap_or("").contains("needs macOS") || f["id"] != "android"), "{r:#}");
    }
}

/// A fake SDK, optionally with the SDK's own renderer and one of simee's installed.
fn sdk(name: &str, sdk_lib64: bool, simee: bool) -> sim_core::scratch::Scratch {
    use emu_sdk::renderer::{BACKEND, MARKER, Marker};
    let dir = sim_core::scratch::Scratch::new(name);
    if sdk_lib64 {
        std::fs::create_dir_all(dir.join("emulator/lib64")).expect("mkdir");
        std::fs::write(dir.join("emulator/lib64").join(BACKEND), b"x").expect("backend");
    }
    if simee {
        let marker = Marker { revision: "36.1.1".parse().expect("rev"), sha1: "a".into(), url: "u".into() };
        let at = emu_sdk::renderer::dir(&dir, marker.revision);
        std::fs::create_dir_all(at.join("lib64")).expect("mkdir");
        std::fs::write(at.join("lib64").join(BACKEND), b"x").expect("backend");
        std::fs::write(at.join(MARKER), marker.to_string()).expect("marker");
    }
    dir
}

/// The SDK's renderer winning over an installed simee one is the case to flag; the SDK's alone
/// and simee's alone are fine, and neither is a problem.
#[test]
fn the_renderer_flags_the_sdks_winning_over_simees() {
    if std::env::var_os(emu_sdk::renderer::OVERRIDE_ENV).is_some() {
        return;
    }
    let both = renderer(&sdk("simee-doctor-both", true, true));
    let (sdk_lib, simee_lib) = both.sdk_over_simee.expect("the SDK's wins over an installed simee one");
    // Compared as paths: Windows spells them with backslashes.
    assert!(Path::new(&sdk_lib).ends_with("emulator/lib64"), "{sdk_lib}");
    assert!(Path::new(&simee_lib).ends_with("simee/renderer/36.1.1/lib64"), "{simee_lib}");
    assert!(both.source.is_some() && both.problem.is_none());
    let sdk_only = renderer(&sdk("simee-doctor-sdk", true, false));
    assert!(sdk_only.sdk_over_simee.is_none());
    let own_missing = emu_sdk::fork::preference() == emu_sdk::fork::Preference::Fork;
    let said = sdk_only.source.expect("the SDK's");
    assert_eq!(said.contains("emu -provision-renderer"), own_missing, "{said}");
    let simee_only = renderer(&sdk("simee-doctor-simee", false, true));
    assert!(simee_only.source.as_deref().is_some_and(|s| s.contains("simee")) && simee_only.sdk_over_simee.is_none());
    assert!(renderer(&sdk("simee-doctor-none", false, false)).problem.is_some());
}

/// `SIMEE_RENDERER` is judged by the strict choice: unset changes nothing, a good one is the
/// renderer, and an unknown value or a missing path is a problem naming the variable.
#[test]
fn the_renderer_override_is_judged_strictly() {
    use emu_sdk::renderer::BACKEND;
    let sdk = sdk("simee-doctor-ovr", true, false);
    let unset = renderer_with(&sdk, None);
    assert!(unset.problem.is_none() && !unset.bad_override && unset.source.is_some());

    let good = sim_core::scratch::Scratch::new("simee-doctor-ovr-good");
    std::fs::write(good.join(BACKEND), b"x").expect("backend");
    let ok = renderer_with(&sdk, Some(good.as_ref()));
    assert!(ok.problem.is_none() && !ok.bad_override, "{ok:?}");
    assert!(ok.source.as_deref().is_some_and(|s| s.contains("SIMEE_RENDERER")), "{ok:?}");

    for bad in [Path::new("bogus"), &sdk.join("missing")] {
        let r = renderer_with(&sdk, Some(bad));
        let why = r.problem.expect("a bad override is a problem");
        assert!(r.bad_override && why.contains("not a directory") && why.contains("SIMEE_RENDERER"), "{why}");
    }
    let empty = sim_core::scratch::Scratch::new("simee-doctor-ovr-empty");
    let r = renderer_with(&sdk, Some(empty.as_ref()));
    assert!(r.bad_override && r.problem.is_some_and(|w| w.contains(BACKEND)));
}
