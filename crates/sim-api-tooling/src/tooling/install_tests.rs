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
    InstallView { sdk, state, free, minute: None, have, resolve, terms: &|_| Terms::android_sdk(), env_accepts: false }
}

/// A scratch directory, removed on drop.
struct Tmp(sim_core::scratch::Scratch);

impl Tmp {
    fn new() -> Tmp {
        Tmp(sim_core::scratch::Scratch::new("simee-install"))
    }

    fn path(&self) -> &Path {
        &self.0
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
    assert_eq!(opts(json!({"api": "android-Baklava"})).api.as_deref(), Some("Baklava"));
    assert_eq!(opts(json!({"api": "Baklava"})).api.as_deref(), Some("Baklava"));
    assert!(options(&json!({"api": "bak lava"})).expect_err("refused").contains("API level"));
    // A word that is no API level and no codename is refused before the manifest is asked (#4209).
    for bad in ["banana", "baklava", "android-banana", "36 ", "-ext17", "B4klava"] {
        let e = options(&json!({"api": bad, "dry_run": true})).expect_err(bad);
        assert!(e.starts_with("invalid argument: `api` is an API level") && e.contains("Baklava"), "{bad}: {e}");
    }
    for good in ["36", "36.1", "36-ext17", "Baklava", "VanillaIceCream", "android-36"] {
        assert!(options(&json!({"api": good})).is_ok(), "{good}");
    }
    assert_eq!(opts(json!({"api": "android-36.1"})).api.as_deref(), Some("36.1"));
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
fn a_dry_run_says_what_a_real_run_would_ask() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = |_: &str, _: &InstallOptions| Ok(Some((download(PLATFORM_TOOLS, 10), How::Package)));
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let out = run(&v, &opts(json!({"items": ["platform-tools"], "dry_run": true}))).expect("run");
    assert_eq!(status(&out, 0), "would_install");
    assert_eq!(out["needs_confirmation"], true, "the default policy asks before a download");
    assert_eq!(out["needs_license"], true, "no license is accepted yet");
    let yes = run(&v, &opts(json!({"items": ["platform-tools"], "dry_run": true, "confirm": true, "accept_android_sdk_license": true})))
        .expect("run");
    assert_eq!((yes["needs_confirmation"].clone(), yes["needs_license"].clone()), (json!(false), json!(false)));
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

fn one_package() -> impl Fn(&str, &InstallOptions) -> Resolved {
    |_, _| Ok(Some((download(PLATFORM_TOOLS, 10), How::Package)))
}

#[test]
fn a_download_without_the_license_is_refused_naming_the_license_and_the_param() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = one_package();
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let out = run(&v, &opts(json!({"items": ["platform-tools"], "confirm": true}))).expect("run");
    assert_eq!(status(&out, 0), "needs_license");
    assert_eq!(out["needs_license"], true);
    let item = &out["results"][0];
    let reason = item["reason"].as_str().expect("reason");
    assert!(reason.contains("accept_android_sdk_license: true"), "{reason}");
    assert_eq!(item["license"]["id"], "android-sdk-license");
    assert_eq!(item["license"]["url"], "https://developer.android.com/studio/terms");
    assert!(out["license_note"].as_str().is_some_and(|n| n.contains("SIMEE_ACCEPT_ANDROID_SDK_LICENSE=1")));
    assert!(!emu_sdk::license::is_remembered(sdk.root(), &Terms::android_sdk()));
}

#[test]
fn the_param_the_variable_and_a_remembered_acceptance_each_let_the_download_start() {
    let reached_the_download = |out: &Value| {
        // The fake archive isn't there: the item fails after the license, in the download.
        status(out, 0) == "failed" && !out["results"][0]["reason"].as_str().unwrap_or_default().contains("license")
    };
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = one_package();
    let items = json!({"items": ["platform-tools"], "confirm": true});

    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let mut with_param = items.clone();
    with_param["accept_android_sdk_license"] = json!(true);
    assert!(reached_the_download(&run(&v, &opts(with_param)).expect("param")));
    // Remembered for this SDK root: the same call without the param goes on.
    assert!(emu_sdk::license::is_remembered(sdk.root(), &Terms::android_sdk()));
    assert!(reached_the_download(&run(&v, &opts(items.clone())).expect("remembered")));

    let other = Sdk::new(dir.path().join("other-sdk")).expect("sdk");
    let mut v = view(&other, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    v.env_accepts = true;
    assert!(reached_the_download(&run(&v, &opts(items)).expect("env")));
}

#[test]
fn a_package_under_another_license_names_that_license() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = one_package();
    let mut v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let preview = |_: &Download| Terms {
        id: "android-sdk-preview-license".into(),
        name: "Preview License Agreement".into(),
        url: "https://example.com/sys-img.xml".into(),
        hash: None,
    };
    v.terms = &preview;
    let accepted_the_sdk_one = {
        let mut o = opts(json!({"items": ["platform-tools"], "confirm": true}));
        emu_sdk::license::require(sdk.root(), &Terms::android_sdk(), &mut Consent { flag: true, env: false, how: "", ask: None })
            .expect("sdk");
        o.accept_license = false;
        run(&v, &o).expect("run")
    };
    assert_eq!(status(&accepted_the_sdk_one, 0), "needs_license", "the SDK License doesn't cover the preview one");
    assert_eq!(accepted_the_sdk_one["results"][0]["license"]["id"], "android-sdk-preview-license");
    assert!(accepted_the_sdk_one["results"][0]["reason"].as_str().is_some_and(|r| r.contains("Preview License Agreement")));
}

#[test]
fn a_dry_run_names_the_license_and_needs_no_acceptance() {
    let dir = Tmp::new();
    let sdk = Sdk::new(dir.path().join("sdk")).expect("sdk");
    let resolve = one_package();
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let out = run(&v, &opts(json!({"items": ["platform-tools"], "confirm": true, "dry_run": true}))).expect("run");
    assert_eq!(status(&out, 0), "would_install");
    assert!(out["results"][0]["license"].as_str().is_some_and(|l| l.contains("android-sdk-license")));
}

#[test]
fn the_param_must_be_a_boolean() {
    assert!(opts(json!({"accept_android_sdk_license": true})).accept_license);
    assert!(!opts(json!({})).accept_license);
    assert!(options(&json!({"accept_android_sdk_license": "yes"})).is_err());
}

/// A boot that should load simee's own renderer needs more than Google's: until the pinned release is
/// installed the item isn't there, and what is fetched is that release alone, under no Google license.
#[test]
fn googles_renderer_alone_is_not_enough_where_simees_own_is_the_default() {
    use emu_sdk::fork::{self, Preference};
    use emu_sdk::renderer::{self, BACKEND};
    let pin = fork::pin().expect("pin");
    let Some(asset) = pin.asset_for(renderer::host()) else { return };
    let dir = Tmp::new();
    let root = dir.path().join("sdk");
    let touch = |lib64: &Path| {
        std::fs::create_dir_all(lib64).expect("mkdir");
        std::fs::write(lib64.join(BACKEND), b"").expect("backend");
    };
    touch(&root.join("emulator/lib64"));
    let choose = |prefer| renderer::choose_with(&root, None, prefer).expect("ok");
    let missing = |prefer| missing_own_renderer(&root, prefer, choose(prefer).as_ref());

    let d = missing(Preference::Fork).expect("Google's is all there is");
    assert!(d.url.ends_with(&format!("{}/{}", pin.release, asset.file)) && d.size >= asset.size, "{d:?}");
    assert!(missing(Preference::Prebuilt).is_none(), "Google's was asked for");
    // An override is the user's own answer.
    let other = dir.path().join("mine");
    touch(&other);
    let over = renderer::choose_with(&root, Some(&other), Preference::Fork).expect("ok");
    assert!(missing_own_renderer(&root, Preference::Fork, over.as_ref()).is_none());

    // The call names the release by its tag, and asks for no license.
    let sdk = Sdk::new(root.clone()).expect("sdk");
    let resolve = |_: &str, _: &InstallOptions| Ok(Some((d.clone(), How::Fork)));
    let v = view(&sdk, dir.path(), &|_| Some(u64::MAX), &|_, _| None, &resolve);
    let out = run(&v, &opts(json!({"items": [RENDERER_ID], "dry_run": true}))).expect("run");
    assert_eq!(status(&out, 0), "would_install");
    assert_eq!(out["results"][0]["revision"], pin.release.as_str());
    assert!(out["results"][0]["license"].is_null() && out["needs_license"] == false, "{out}");

    // An older release of simee's isn't the pinned one; the pinned one is.
    let install = |tag: &str| {
        let m = fork::Marker { release: tag.into(), asset: "a".into(), sha256: "0".repeat(64), base: "none".into(), lavapipe: None };
        touch(&fork::dir(&root, tag).join("lib64"));
        std::fs::write(fork::dir(&root, tag).join(fork::MARKER), m.to_string()).expect("marker");
    };
    install("simee-2020.01.01");
    assert!(missing(Preference::Fork).is_some());
    install(&pin.release);
    assert!(missing(Preference::Fork).is_none());
}

#[test]
fn a_pinned_download_follows_the_policy_and_the_space_check() {
    let (tmp, sdk_dir) = (Tmp::new(), Tmp::new());
    let sdk = Sdk::at(sdk_dir.path());
    let (none, never) = (|_: &str, _: &InstallOptions| None, |_: &str, _: &InstallOptions| Ok(None));
    let item = Pinned { id: "host-art", revision: "r1", bytes: 1000, url: "https://x" };
    let got = Cell::new(0);
    let run = |free: u64, dry: bool, confirm: bool| {
        let free = |_: &Path| Some(free);
        pinned(&view(&sdk, tmp.path(), &free, &none, &never), &item, dry, confirm, &|| {
            got.set(got.get() + 1);
            Ok("/there".into())
        })
    };
    let asked = run(u64::MAX, false, false);
    assert_eq!((&asked["status"], &asked["archive_bytes"]), (&json!("needs_confirmation"), &json!(1000)));
    let dry = run(u64::MAX, true, false);
    assert_eq!((&dry["status"], &dry["needs_confirmation"]), (&json!("would_install"), &json!(true)));
    assert_eq!(run(10, false, true)["status"], "refused");
    assert_eq!(got.get(), 0);
    assert_eq!(run(u64::MAX, false, true)["status"], "installed");
    assert_eq!(got.get(), 1);
}
