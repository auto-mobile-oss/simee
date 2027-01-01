//! `simee-api-engine`'s `recommend::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::bounded;
    pub(super) use crate::session::Session;
    pub(super) use emu_avd::Avd;
    pub(super) use emu_avd::pick::{self, Drivers};
    pub(super) use emu_avd::recommend::{Facts, Fit, Image, OVERRIDES, Place, Renderer, Source, decided_by, recommend};
    pub(super) use serde_json::Value;
    pub(super) use sim_api_engine::recommend::*;
    pub(super) use sim_core::android_pins::{self, Pinned};
    pub(super) use sim_core::form_factor::FormFactor;
    pub(super) use sim_core::host_class::HostClass;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::support::Kvm;
    pub(super) use sim_host::admission::{Item, Profile};
    pub(super) use std::collections::BTreeMap;
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::process::Command;
    pub(super) use std::sync::Arc;
}
use of_source::*;

use sim_core::scratch::Scratch;

#[test]
fn emus_answer_is_read_and_anything_else_is_no_answer() {
    assert_eq!(accel_answer(true, "accel:\n0\nKVM is usable\naccel\n"), Some(Ok(())));
    assert_eq!(accel_answer(true, "accel:\n0\nHypervisor.framework is usable\n4 KiB is off\naccel\n"), Some(Ok(())));
    assert_eq!(accel_answer(false, "a line before\naccel:\n1\n-accel on: no /dev/kvm\naccel\n"), Some(Err("no /dev/kvm".into())));
    for (ok, text) in [
        (true, ""),
        (true, "accel:\n1\nx\naccel\n"),
        (false, "accel:\n0\nx\naccel\n"),
        (false, "emu: unknown option\n"),
        (true, "accel:\n0\n"),
    ] {
        assert_eq!(accel_answer(ok, text), None, "{ok} {text:?}");
    }
    assert_eq!(accel_check(Path::new("/no/such/emu"), None), None);
}

#[test]
fn a_place_is_told_by_what_is_in_it() {
    let root = Scratch::new("simee-recommend-place");
    assert_eq!((place(&root, false), place(&root, true)), (Place::Headless, Place::Container));
    std::fs::create_dir_all(root.join("dev/dri")).expect("mkdir");
    std::fs::write(root.join("dev/dri/card0"), "").expect("card");
    assert_eq!(place(&root, false), Place::Headless, "a display controller alone draws nothing");
    std::fs::write(root.join("dev/dri/renderD128"), "").expect("node");
    assert_eq!(place(&root, false), Place::Gpu);
    std::fs::write(root.join(".dockerenv"), "").expect("mark");
    assert_eq!(place(&root, false), Place::Container);
}

#[test]
fn a_project_file_becomes_a_flag_once_it_reads() {
    let dir = Scratch::new("simee-recommend-project");
    let file = dir.join("simee.toml");
    let p = serde_json::json!({"project_file": file});
    assert!(project(&p).is_err_and(|e| e.contains("simee.toml")), "no such file");
    std::fs::write(&file, "[android.host.linux-x86_64]\ngpus = \"host\"\n").expect("write");
    assert!(project(&p).is_err_and(|e| e.contains("simee.toml") && e.contains("android.host.linux-x86_64.gpus")));
    std::fs::write(&file, "[android.host.linux-x86_64]\ngpu = \"host\"\n").expect("write");
    let read = project(&p).expect("reads");
    let here = HostClass::HOST == HostClass::LinuxX86_64;
    let named = ["-project-file".to_owned(), file.to_str().expect("utf8").to_owned()];
    assert_eq!(read.flags, if here { &named[..] } else { &[] }, "an older emu refuses the flag, so only where it pins something");
    assert_eq!(read.pinned_in.is_some(), here);
    assert_eq!(pinned(&p).expect("a path").expect("reads").is_some(), here);
    std::fs::write(&file, "[android]\nimages = [\"36\"]\n").expect("write");
    assert!(project(&p).is_ok_and(|p| p.flags.is_empty() && p.pinned_in.is_none()), "an images-only file");
    let none = project(&serde_json::json!({})).expect("none");
    assert!(none.flags.is_empty() && none.pinned_in.is_none());
    assert_eq!(pinned(&serde_json::json!({})), Ok(Ok(None)));
    assert!(project(&serde_json::json!({"project_file": "simee.toml"})).is_err_and(|e| e.contains("absolute")));
}

/// With both renderers installed either pin boots; with Google's alone a pin to simee's stops, in the words `emu` stops with.
#[test]
fn the_pinned_renderer_is_the_one_a_boot_with_the_pin_loads() {
    use emu_sdk::fork;
    let sdk = Scratch::new("simee-recommend-renderers");
    let google = sdk.join("emulator/lib64");
    std::fs::create_dir_all(&google).expect("mkdir");
    std::fs::write(google.join(emu_sdk::renderer::BACKEND), "x").expect("google's");
    let pin = |source: &str| Pinned {
        file: "/p/simee.toml".into(),
        pins: android_pins::Pins { renderer_source: Some(source.into()), ..Default::default() },
    };
    let loads = |source: &str| pinned_renderer(Some(&sdk), Some(&pin(source)), |_| None).expect("pinned");
    let source = |r: Result<Option<Renderer>, String>| r.map(|r| r.map(|r| r.source));
    assert_eq!(source(loads("prebuilt")), Ok(Some(Source::Prebuilt)));
    assert!(loads("fork").is_err_and(|e| e.contains("renderer_source = \"fork\" in the project file")));
    let release = fork::pin().expect("pin").release;
    let own = fork::dir(&sdk, &release);
    std::fs::create_dir_all(own.join("lib64")).expect("mkdir");
    std::fs::write(own.join("lib64").join(emu_sdk::renderer::BACKEND), "x").expect("simee's");
    let marker = fork::Marker { release, asset: "a".into(), sha256: "ab".into(), base: "none".into(), lavapipe: None };
    std::fs::write(own.join(fork::MARKER), marker.to_string()).expect("marker");
    for (name, want) in [("prebuilt", Source::Prebuilt), ("fork", Source::Fork)] {
        assert_eq!(source(loads(name)), Ok(Some(want)), "{name}");
    }
    assert_eq!(pinned_renderer(Some(&sdk), None, |_| None), None);
    let env = |var: &str| (var == "SIMEE_RENDERER").then(|| "/r".to_owned());
    assert_eq!(pinned_renderer(Some(&sdk), Some(&pin("fork")), env), None, "the variable decides");
}

#[test]
fn the_kernels_choice_is_the_word_in_brackets() {
    assert_eq!(in_brackets("always [madvise] never\n").as_deref(), Some("madvise"));
    assert_eq!(in_brackets("always madvise never"), None);
}

/// Of a made-up SDK: each image of this ABI gets the driver a boot would give it.
#[test]
fn installed_images_get_their_guest_driver() {
    let sdk = Scratch::new("simee-recommend-images");
    let mut found = Vec::new();
    for (api, features) in [(33, "AndroidbootProps2 = on\n"), (36, "AndroidbootProps2 = on\nVulkanVirtualQueue = on\n")] {
        let dir = sdk.join(format!("system-images/android-{api}/google_apis/arm64-v8a"));
        std::fs::create_dir_all(&dir).expect("mkdir");
        std::fs::write(dir.join("source.properties"), format!("AndroidVersion.ApiLevel={api}\nSystemImage.TagId=google_apis\n"))
            .expect("props");
        std::fs::write(dir.join("advancedFeatures.ini"), features).expect("features");
        found.push(sim_core::doctor::Image { id: format!("system-images;android-{api};google_apis;arm64-v8a"), abi: "arm64-v8a".into() });
    }
    let known = Known { sdk: Some(&sdk), images: &found, emu: None, kvm: None, whpx: None, cpus: None, pinned: None };
    for (class, lacks) in [(HostClass::MacosArm64, false), (HostClass::LinuxArm64, true)] {
        let got: Vec<_> = images(&known, class).into_iter().map(|i| (i.api, i.egl, i.lacks_host_gl)).collect();
        assert_eq!(got, [(Some(33), "emulation", lacks), (Some(36), "angle", false)], "{class}");
    }
    assert!(images(&known, HostClass::LinuxX86_64).is_empty(), "none of its ABI");
}

/// On this host, whatever it has: the block is whole, and its class is this one's.
#[test]
fn this_host_gets_a_block() {
    crate::table::register_table();
    let r = here(&Session::default(), &Known { sdk: None, images: &[], emu: None, kvm: None, whpx: None, cpus: Some(4), pinned: None })
        .expect("block");
    assert!(r["host_class"].as_str().is_some_and(|c| c.starts_with(HostClass::HOST.as_str())), "{r:#}");
    let want = if HostClass::HOST.boots_guests() { Value::Null } else { Value::Bool(false) };
    assert_eq!(r["supported"], want, "no emu was given to ask");
}
