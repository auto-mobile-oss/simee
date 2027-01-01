use std::cell::{Cell, RefCell};
use std::path::Path;

use sim_core::scratch::Scratch;
use sim_core::script::write_script;

use super::super::tests::host;
use super::*;

/// What a fake host has and how its calls answer.
struct Fake {
    dir: Scratch,
    host: Host,
    compiler: bool,
    sandbox: bool,
    /// Makes the boot image or says why not.
    make: Result<Option<String>, String>,
    /// Each tooling call: its method and parameters.
    calls: RefCell<Vec<(String, Value)>>,
    /// The result a tooling call gives.
    tooling: Value,
    made: Cell<bool>,
}

impl Fake {
    /// A Linux host with the runtime and layoutlib; `image`: the system image too.
    fn new(image: bool) -> Fake {
        let dir = Scratch::new("simee-host-app-setup");
        let host = host(&dir, "");
        let profile = host.support().expect("supported").profile;
        let put = |p: PathBuf| {
            std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
            std::fs::write(p, "x").expect("file");
        };
        put(emu_sdk::hostart::layoutlib_dir(&host.sdk_root, profile.layoutlib).join(profile.native_lib));
        if image {
            put(host.sdk_root.join(format!("system-images/android-{}/default/{}/system.img", profile.api, profile.image_abi)));
        }
        Fake {
            dir,
            host,
            compiler: true,
            sandbox: true,
            make: Ok(None),
            calls: RefCell::default(),
            tooling: json!({"id": "x", "status": "would_install", "license": "L (l): https://l", "license_terms": {"id": "l", "name": "L", "url": "https://l"}}),
            made: Cell::new(false),
        }
    }

    /// The same with nothing in its SDK.
    fn bare() -> Fake {
        let f = Fake::new(false);
        std::fs::remove_dir_all(&f.host.sdk_root).expect("removed");
        f
    }

    fn run(&self, p: Value) -> Value {
        let program = self.dir.join("sandbox-exec");
        write_script(&program, "exit 71\n");
        let no = |why: &str| emu_hostart::Error::Setup(why.into());
        let pinned = |p: &Pinned<'_>, dry: bool, confirm: bool, _: &dyn Fn() -> Result<PathBuf, String>| {
            let status = if dry {
                "would_install"
            } else if confirm {
                "installed"
            } else {
                "needs_confirmation"
            };
            Ok(item(p.id, status, json!({"archive_bytes": p.bytes, "url": "https://example.com/a.tar.gz"})))
        };
        let on = Android {
            host: &self.host,
            compiler: &|| if self.compiler { Ok("/usr/bin/cc".into()) } else { Err(no("no C compiler")) },
            sandbox: &|| if self.sandbox { Sandbox::at(&program) } else { Err(no("this kernel has no Landlock")) },
            pinned: &pinned,
            make: &|_, _, image, _| {
                assert!(image.is_file());
                self.made.set(true);
                self.make.clone()
            },
        };
        android_setup(&on, &Request::parse(&p).expect("parses"), &mut |m, p| self.answer(m, p)).expect("an answer")
    }

    fn answer(&self, method: &str, p: &Value) -> Result<Value, String> {
        self.calls.borrow_mut().push((method.into(), p.clone()));
        Ok(json!({"results": [self.tooling]}))
    }
}

fn statuses(v: &Value) -> Vec<(&str, &str)> {
    let text = |i: &'static str| move |v: &'_ Value| v[i].as_str().map(str::to_owned).expect("text").leak() as &str;
    v["items"].as_array().expect("items").iter().map(|i| (text("id")(i), text("status")(i))).collect()
}

fn tree(at: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(at) else { return Vec::new() };
    let mut all: Vec<PathBuf> = read.flatten().flat_map(|e| std::iter::once(e.path()).chain(tree(&e.path()))).collect();
    all.sort();
    all
}

#[test]
fn a_call_is_checked_first() {
    for (p, wants) in [
        (json!({}), "needs `platform`"),
        (json!({"platform": "tvos"}), "android or ios"),
        (json!({"platform": "android", "runtime": "26.5"}), "`runtime` is for `platform: ios`"),
        (json!({"platform": "ios", "renderer": true}), "`renderer` is for `platform: android`"),
        (json!({"platform": "android", "dry_run": "yes"}), "dry_run"),
    ] {
        let e = Request::parse(&p).expect_err("refused");
        assert!(e.contains(wants), "{p}: {e}");
    }
}

#[test]
fn a_dry_run_lists_everything_an_empty_host_lacks_and_changes_nothing() {
    let f = Fake::bare();
    let v = f.run(json!({"platform": "android", "dry_run": true}));
    let wants = [
        ("c-compiler", "have"),
        ("host-art", "would_install"),
        ("layoutlib", "would_install"),
        ("system-image", "would_install"),
        ("simee-renderer", "would_install"),
        ("boot-image", "would_make"),
    ];
    assert_eq!(statuses(&v), wants);
    assert_eq!((&v["supported"], &v["ready"]), (&json!(true), &json!(false)));
    assert!(v["next"].as_str().is_some_and(|n| n.contains("without `dry_run`")), "{v}");
    assert_eq!(v["items"][4]["license"], json!({"title": "L", "url": "https://l"}));
    assert!(v["items"][4]["license_terms"].is_null() && v["items"][4]["name"] == "OpenGL renderer", "{v}");
    let sources: Vec<&Value> = v["items"].as_array().expect("items").iter().map(|i| &i["source"]).collect();
    let (pinned, none) = (json!("example.com"), Value::Null);
    assert_eq!(sources, [&none, &pinned, &pinned, &json!("dl.google.com"), &none, &none]);
    assert!(!f.made.get() && tree(&f.host.sdk_root).is_empty(), "nothing was made");
    let calls = f.calls.borrow();
    assert!(calls.iter().all(|(m, p)| m == "tooling_install" && p["dry_run"] == true && p["accept_android_sdk_license"] == false));
    assert_eq!((&calls[0].1["api"], &calls[0].1["tag"], &calls[0].1["abi"]), (&json!(36), &json!("default"), &json!("x86_64")));
}

#[test]
fn a_host_with_everything_is_ready_without_the_optional_renderer() {
    let f = Fake { tooling: json!({"id": "x", "status": "failed", "reason": "offline"}), ..Fake::new(true) };
    let v = f.run(json!({"platform": "android"}));
    assert_eq!(v["ready"], true, "{v}");
    assert_eq!(statuses(&v)[4..], [("simee-renderer", "failed"), ("boot-image", "made")]);
    assert!(f.made.get() && v["next"].is_null(), "{v}");

    f.calls.borrow_mut().clear();
    let v = f.run(json!({"platform": "android", "renderer": false, "dry_run": true}));
    assert!(v["ready"] == true && f.calls.borrow().is_empty() && statuses(&v).len() == 5, "nothing was asked of the network: {v}");
}

#[test]
fn a_license_is_passed_on_and_never_made_up() {
    let f = Fake {
        tooling: json!({"id": "x", "status": "needs_license", "license": {"id": "l", "name": "L", "url": "https://l"}}),
        ..Fake::new(false)
    };
    let v = f.run(json!({"platform": "android", "renderer": false, "confirm": true}));
    assert_eq!((&v["needs_license"], &v["ready"]), (&json!(true), &json!(false)));
    assert!(v["next"].as_str().is_some_and(|n| n.contains("accept_android_sdk_license")), "{v}");
    assert_eq!(v["items"][3]["license"], json!({"title": "L", "url": "https://l"}));
    assert_eq!(statuses(&v)[3..], [("system-image", "needs_license"), ("boot-image", "waits")]);
    assert!(!f.made.get());
    f.run(json!({"platform": "android", "renderer": false, "accept_android_sdk_license": true}));
    let said: Vec<bool> = f.calls.borrow().iter().map(|(_, p)| p["accept_android_sdk_license"] == true).collect();
    assert_eq!(said, [false, true]);
}

#[test]
fn a_missing_compiler_is_the_persons_to_install() {
    let f = Fake { compiler: false, ..Fake::new(true) };
    let v = f.run(json!({"platform": "android", "renderer": false}));
    assert_eq!((&v["ready"], &v["items"][0]["status"]), (&json!(false), &json!("needs_action")));
    assert!(v["items"][0]["action"].is_string() && !f.made.get(), "{v}");
}

#[test]
fn a_host_that_cant_is_told_before_anything_is_looked_for() {
    let none = Fake { sandbox: false, ..Fake::bare() };
    let v = none.run(json!({"platform": "android"}));
    assert!(v["supported"] == false && v["reason"].as_str().is_some_and(|r| r.contains("Landlock")), "{v}");
    let mut other = Fake::bare();
    for (os, arch) in [("linux", "aarch64"), ("macos", "x86_64"), ("windows", "x86_64")] {
        other.host.gate = Some((os.into(), arch.into()));
        let v = other.run(json!({"platform": "android"}));
        assert!(v["supported"] == false && v["reason"].as_str().is_some_and(|r| r.contains(arch)), "{v}");
    }
    assert!(none.calls.borrow().is_empty() && other.calls.borrow().is_empty());
}

#[test]
fn what_cant_be_built_is_an_item_and_a_boot_image_that_isnt_there_stops_nothing() {
    let p = || json!({"platform": "android", "renderer": false});
    let v = Fake { make: Err("cc failed".into()), ..Fake::new(true) }.run(p());
    assert!(v["ready"] == false && statuses(&v).contains(&("native-library", "failed")), "{v}");
    let v = Fake { make: Ok(Some("no room".into())), ..Fake::new(true) }.run(p());
    assert!(v["ready"] == true && v["items"][4]["status"] == "skipped", "{v}");
}

/// An iOS setup on a Mac with the iOS versions `have`, where a tooling call about the runtime gives `said` in turn.
fn ios_on(xcode: bool, have: &[(&str, &str)], said: &[&str], p: Value) -> (Value, Vec<String>) {
    let all: serde_json::Map<String, Value> = have
        .iter()
        .map(|(version, build)| {
            let r = json!({"identifier": build, "runtimeIdentifier": "x", "platformIdentifier": "com.apple.platform.iphonesimulator", "version": version, "build": build, "state": "Ready"});
            ((*build).to_owned(), r)
        })
        .collect();
    let on = Ios {
        support: &|| Ok(()),
        xcode: &|| {
            let none = || sim_hostapp::Error::Setup("there is none to use".into());
            let there = Toolchain { xcrun: &|| panic!("nothing is built"), developer_dir: "/X".into(), identity: "x".into() };
            xcode.then_some(there).ok_or_else(none)
        },
        runtimes: &|| Ok(sim_core::apple_runtime::parse_runtimes(&Value::Object(all.clone()).to_string()).expect("a list")),
        make: &|_, _| Ok(()),
    };
    let mut said = said.iter();
    let mut calls = Vec::new();
    let v = ios_setup(&on, &Request::parse(&p).expect("parses"), &mut |m, p| {
        calls.push(format!("{m} {}", p["items"][0].as_str().expect("an item")));
        Ok(json!({"results": [{"id": "x", "status": said.next().expect("a call too many")}]}))
    });
    (v.unwrap_or_else(|e| json!({"error": e})), calls)
}

#[test]
fn an_ios_runtime_is_named_with_its_size_and_then_staged_and_added() {
    let (v, calls) = ios_on(true, &[("18.0", "22A1")], &[], json!({"platform": "ios", "dry_run": true}));
    let (version, build) = ios::WALKED[0];
    let runtime = &v["items"][1];
    assert_eq!((&runtime["status"], &runtime["version"], &runtime["revision"]), (&json!("would_install"), &json!(version), &json!(build)));
    assert!(runtime["archive_bytes_at_most"].as_u64().is_some_and(|b| b > 1 << 30) && v["ready"] == false && calls.is_empty(), "{v}");

    let (v, calls) = ios_on(true, &[], &["staged", "applied"], json!({"platform": "ios", "runtime": "26.5", "confirm": true}));
    assert_eq!(calls, ["tooling_stage ios:23F77", "tooling_apply ios:23F77"]);
    assert_eq!(statuses(&v), [("xcode", "have"), ("ios-runtime", "installed"), ("native-library", "made")]);
    assert_eq!(v["ready"], true);

    let (v, calls) = ios_on(true, &[], &["needs_confirmation"], json!({"platform": "ios"}));
    assert!(v["needs_confirmation"] == true && v["items"][2]["status"] == "waits" && calls.len() == 1, "{v}");
}

#[test]
fn an_ios_runtime_that_is_there_is_used_and_an_unknown_one_refused() {
    let (v, calls) = ios_on(true, &[("26.5", "23F77")], &[], json!({"platform": "ios"}));
    assert!(v["ready"] == true && v["items"][1]["version"] == "26.5" && calls.is_empty(), "{v}");
    let (v, _) = ios_on(true, &[("18.0", "22A1")], &[], json!({"platform": "ios", "runtime": "18.0"}));
    assert!(v["error"].as_str().is_some_and(|e| e.contains("26.5")), "{v}");
    let (v, calls) = ios_on(false, &[], &[], json!({"platform": "ios"}));
    assert!(v["items"][0]["status"] == "needs_action" && v["ready"] == false && calls.is_empty(), "{v}");
}

#[test]
fn an_intel_mac_or_linux_runs_no_ios_app() {
    let on = Ios {
        support: &|| Err(sim_hostapp::Error::Unavailable("Apple silicon Macs only".into())),
        xcode: &|| panic!("looked for Xcode"),
        runtimes: &|| panic!("looked for runtimes"),
        make: &|_, _| panic!("built"),
    };
    let req = Request::parse(&json!({"platform": "ios"})).expect("parses");
    let v = ios_setup(&on, &req, &mut |_, _| panic!("called")).expect("an answer");
    assert_eq!((&v["supported"], &v["reason"]), (&json!(false), &json!("Apple silicon Macs only")));
}
