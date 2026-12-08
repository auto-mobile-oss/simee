//! `tooling_install`'s decisions with fake lookups: no network, no archive.

use std::cell::Cell;
use std::path::Path;

use emu_sdk::Download;
use serde_json::json;

use super::*;

fn opts(p: Value) -> InstallOptions {
    options(&p).expect("options")
}

fn download(path: &str, size: u64) -> Download {
    Download {
        path: path.into(),
        revision: "1".parse().expect("revision"),
        api_level: None,
        tags: Vec::new(),
        channel: "stable".into(),
        url: "file:///nowhere.zip".into(),
        size,
        sha1: "0".repeat(40),
    }
}

fn view<'a>(
    sdk: &'a Sdk,
    state: &'a Path,
    free: &'a dyn Fn(&Path) -> Option<u64>,
    have: &'a dyn Fn(&str, &InstallOptions) -> Option<String>,
    resolve: &'a dyn Fn(&str, &InstallOptions) -> Resolved,
) -> InstallView<'a> {
    InstallView { sdk, state, free, minute: None, have, resolve }
}

/// A scratch directory, removed on drop.
struct Tmp(std::path::PathBuf);

impl Tmp {
    fn new() -> Tmp {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("simee-install-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmp");
        Tmp(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn status(out: &Value, i: usize) -> &str {
    out["results"][i]["status"].as_str().expect("status")
}

#[test]
fn api_takes_a_number_and_tag_and_abi_are_checked() {
    assert_eq!(opts(json!({"api": 36})).api.as_deref(), Some("36"));
    assert!(options(&json!({"api": true})).expect_err("refused").contains("API level"));
    assert!(options(&json!({"api": 36, "tag": "../x"})).expect_err("refused").contains("`tag`"));
    assert!(options(&json!({"api": 36, "abi": 5})).expect_err("refused").contains("`abi`"));
}

#[test]
fn the_defaults_name_the_image_only_when_an_api_is_given() {
    let o = opts(json!({}));
    assert_eq!(o.items, [PLATFORM_TOOLS, RENDERER_ID]);
    let o = opts(json!({"api": "android-36"}));
    assert_eq!(o.items, [IMAGE, PLATFORM_TOOLS, RENDERER_ID]);
    assert_eq!(o.api.as_deref(), Some("36"));
    assert_eq!((o.tag.as_str(), o.abi.as_str()), ("google_apis", host_abi()));
}

#[test]
fn a_bad_call_is_refused_before_it_touches_anything() {
    assert!(options(&json!({"items": ["system-image"]})).expect_err("refused").contains("needs `api`"));
    assert!(options(&json!({"items": ["emulator"]})).expect_err("refused").contains("sdkmanager"));
    assert!(options(&json!({"platform": "ios"})).expect_err("refused").contains("tooling_stage"));
    assert!(options(&json!({"api": "36/../x"})).expect_err("refused").contains("API level"));
    assert!(options(&json!({"channel": "nightly"})).is_err());
}

#[test]
fn an_installed_package_is_never_fetched() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolved = Cell::new(0);
    let resolve = |_: &str, _: &InstallOptions| {
        resolved.set(resolved.get() + 1);
        Ok(None)
    };
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|item, _| Some(item.to_owned()), &resolve);
    let out = run(&v, &opts(json!({"api": "36"}))).expect("run");
    assert_eq!(out["done"], 0);
    assert!((0..3).all(|i| status(&out, i) == "have"));
    assert_eq!(resolved.get(), 0);
}

#[test]
fn the_policy_asks_before_a_download_and_a_yes_goes_on_to_the_space_check() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve =
        |_: &str, _: &InstallOptions| Ok(Some((download("system-images;android-36;google_apis;arm64-v8a", 2_000_000_000), How::Package)));
    let v = view(&sdk, dir.path(), &|_| Some(1_000), &|_, _| None, &resolve);
    let ask = run(&v, &opts(json!({"items": ["system-image"], "api": "36"}))).expect("run");
    assert_eq!(status(&ask, 0), "needs_confirmation");
    assert_eq!(ask["needs_confirmation"], true);
    assert!(ask["results"][0]["would"].as_str().is_some_and(|w| w.contains("system-images;android-36")));

    let full = run(&v, &opts(json!({"items": ["system-image"], "api": "36", "confirm": true}))).expect("run");
    assert_eq!(status(&full, 0), "refused");
    assert!(full["results"][0]["reason"].as_str().is_some_and(|r| r.contains("not enough disk space")));
}

#[test]
fn a_dry_run_names_what_it_would_fetch_and_a_missing_archive_is_skipped() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = |item: &str, _: &InstallOptions| Ok((item == PLATFORM_TOOLS).then(|| (download(PLATFORM_TOOLS, 10), How::Package)));
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let out = run(&v, &opts(json!({"confirm": true, "dry_run": true}))).expect("run");
    assert_eq!(status(&out, 0), "would_install");
    assert_eq!(status(&out, 1), "skipped");
    assert_eq!(out["done"], 0);
}

#[test]
fn a_resolve_error_fails_the_item_not_the_call() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let v = view(&sdk, dir.path(), &|_| None, &|_, _| None, &|_, _| Err("offline".into()));
    let out = run(&v, &opts(json!({"items": ["platform-tools"]}))).expect("run");
    assert_eq!(status(&out, 0), "failed");
    assert_eq!(out["results"][0]["reason"], "offline");
}
