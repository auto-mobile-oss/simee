use std::path::Path;

use emu_sdk::hostart::Pinned;
use sim_core::host_art::LINUX_X86_64;
use sim_core::script::write_script;

use super::*;

fn dir(tag: &str) -> sim_core::scratch::Scratch {
    sim_core::scratch::Scratch::new(&format!("simee-host-app-{tag}"))
}

/// A Linux host with the runtime, layoutlib and the framework in place, all fakes: `script` is what `dalvikvm64`
/// does, with `$R` the results file and the program's arguments after `--main CLASS`.
pub(super) fn host(root: &Path, script: &str) -> Host {
    let none = Pinned { url: "file:///none", size: 1, sha256: "0000000000000000000000000000000000000000000000000000000000000000" };
    let sdk = root.join("sdk");
    let art = sdk.join("simee/host-art").join(LINUX_X86_64.release);
    let put = |p: PathBuf| {
        std::fs::create_dir_all(p.parent().expect("parent")).expect("dirs");
        std::fs::write(&p, "x").expect("file");
    };
    for f in LINUX_X86_64.files {
        put(art.join(f));
    }
    for d in LINUX_X86_64.dirs {
        std::fs::create_dir_all(art.join(d)).expect("dir");
    }
    write_script(
        &art.join("bin/dalvikvm64"),
        &format!("while [ \"$1\" != --results ]; do shift; done\nR=$2\nwhile [ \"$1\" != --main ]; do shift; done\nshift 2\n{script}\n"),
    );
    Host {
        sdk_root: sdk,
        runtime: none,
        layoutlib: none,
        work_root: root.join("work"),
        python: None,
        bazel: None,
        gate: Some(("linux".into(), "x86_64".into())),
    }
}

fn apk(root: &Path, entries: &[&str]) -> String {
    let path = root.join("app.apk");
    let entries: Vec<(&str, &[u8])> = entries.iter().map(|e| (*e, b"x".as_slice())).collect();
    std::fs::write(&path, emu_sdk::testing::stored_zip(&entries)).expect("apk");
    path.to_string_lossy().into_owned()
}

/// A sandbox that is found, for the parts that never start one.
fn here(root: &Path) -> impl Fn() -> emu_hostart::Result<Sandbox> {
    let program = root.join("sandbox-exec");
    write_script(&program, "exit 71\n");
    move || Sandbox::at(&program)
}

fn request() -> Request {
    Request::parse(&json!({"apk": "/a.apk", "steps": ["observe", "screenshot /tmp/x.png", "tap Hi"]})).expect("parses")
}

#[test]
fn a_call_is_checked_before_anything_runs() {
    let r = Request::parse(&json!({"apk": "/a.apk"})).expect("parses");
    assert_eq!((r.steps, r.timeout.as_secs(), r.strict, r.install), (vec![Step::Observe], 120, false, false));
    for (p, needle) in [
        (json!({}), "needs `apk`"),
        (json!({"apk": ""}), "`apk` is empty"),
        (json!({"apk": "/a", "activity": "Main"}), "with its package"),
        (json!({"apk": "/a", "activity": "a.b/.Main"}), "with its package"),
        (json!({"apk": "/a", "steps": "tap Hi"}), "is a list"),
        (json!({"apk": "/a", "steps": [{"tap": "Hi"}]}), "holds strings"),
        (json!({"apk": "/a", "steps": ["fly"]}), "no such step"),
        (json!({"apk": "/a", "steps": ["screenshot /no/such/dir/x.png"]}), "/no/such/dir"),
        (json!({"apk": "/a", "timeout_s": 0}), "from 1 to 3600"),
        (json!({"apk": "/a", "strict": "yes"}), "strict"),
        (json!({"apk": "/a", "grant": "android.permission.CAMERA"}), "is a list"),
        (json!({"apk": "/a", "grant": ["CAMERA"]}), "holds permissions"),
        (json!({"apk": "/a", "grant": ["a.b\nc.d"]}), "holds permissions"),
    ] {
        let e = Request::parse(&p).err().unwrap_or_else(|| panic!("{p} parsed"));
        assert!(e.contains(needle), "{p}: {e}");
    }
}

#[test]
fn what_is_missing_is_said_with_how_to_get_it() {
    let root = dir("missing");
    let app = apk(&root, &["classes.dex"]);
    let cc: Compiler<'_> = &|| panic!("nothing is built");
    let go = |h: &Host, p: Value| run_with(h, cc, &here(&root), &p).expect_err("refused");
    let mut h = host(&root, "");
    assert!(go(&h, json!({"apk": "/no/such.apk"})).contains("isn't there"));
    let e = go(&h, json!({"apk": app}));
    assert!(e.contains("layoutlib") && e.contains("install: true"), "{e}");
    assert!(go(&h, json!({"apk": app, "backend": "stock"})).contains("stock"));
    h.sdk_root = root.join("empty");
    let e = go(&h, json!({"apk": app}));
    assert!(e.contains("host ART isn't installed") && e.contains("install: true"), "{e}");
    h.gate = Some(("windows".into(), "x86_64".into()));
    assert!(go(&h, json!({"apk": app})).contains("unsupported"));
    std::fs::write(&app, "no zip").expect("file");
    assert!(go(&host(&root, ""), json!({"apk": app})).contains("not an APK"));
}

#[test]
fn a_strict_run_refuses_an_unreviewed_library_up_front() {
    let root = dir("strict");
    // A library for the other host's ABI, which this one doesn't load.
    let other = if cfg!(target_os = "macos") { "lib/x86_64/libmine.so" } else { "lib/arm64-v8a/libmine.so" };
    let app = apk(&root, &["classes.dex", other]);
    let cc: Compiler<'_> = &|| panic!("nothing is built");
    let e = run_with(&host(&root, ""), cc, &here(&root), &json!({"apk": app, "strict": true})).expect_err("refused");
    assert!(e.contains("libmine.so") && e.contains("5573"), "{e}");
}

#[test]
fn an_app_is_confined_unless_the_call_says_no_and_not_run_when_it_cant_be() {
    let root = dir("sandbox");
    let app = apk(&root, &["classes.dex"]);
    let cc: Compiler<'_> = &|| panic!("nothing is built");
    let none: FindSandbox<'_> = &|| Sandbox::at("/no/such/sandbox-exec");
    let e = run_with(&host(&root, ""), cc, none, &json!({"apk": app})).expect_err("refused");
    assert!(e.contains("isn't started") && e.contains("sandbox: false"), "{e}");
    let e = run_with(&host(&root, ""), cc, none, &json!({"apk": app, "sandbox": false})).expect_err("goes on");
    assert!(e.contains("layoutlib"), "to what is missing next: {e}");
    assert!(Request::parse(&json!({"apk": "/a"})).expect("parses").sandbox);
    assert!(Request::parse(&json!({"apk": "/a", "sandbox": "off"})).is_err());
}

#[test]
fn an_app_is_online_only_without_the_sandbox() {
    let network = |p: Value| Request::parse(&p).map(|r| r.network);
    assert_eq!(network(json!({"apk": "/a"})), Ok(false));
    assert_eq!(network(json!({"apk": "/a", "sandbox": false})), Ok(true));
    assert_eq!(network(json!({"apk": "/a", "sandbox": false, "network": false})), Ok(false), "flight mode");
    for p in [json!({"apk": "/a", "network": true}), json!({"apk": "/a", "network": true, "sandbox": true})] {
        assert!(network(p).expect_err("refused").contains("sandbox: false"));
    }
    assert!(network(json!({"apk": "/a", "network": "on"})).is_err());
    // `dns` is for a run with a network.
    let dns = json!({"hosts": {"a.test": "127.0.0.1"}});
    assert!(network(json!({"apk": "/a", "sandbox": false, "dns": dns})).is_ok());
    for p in [json!({"apk": "/a", "dns": dns}), json!({"apk": "/a", "sandbox": false, "network": false, "dns": dns})] {
        assert!(network(p).expect_err("refused").contains("needs a network"));
    }
}

/// The answer over a fake runtime, past the parts that read a system image.
fn answer(root: &Path, script: &str, p: Value) -> Value {
    let h = host(root, script);
    let req = Request::parse(&p).expect("parses");
    let framework = sim_core::host_art::Framework {
        boot_jars: vec![],
        native_lib: "/ll/lib.so".into(),
        icu_data: "/ll/icu.dat".into(),
        keyboard: "/ll/k.kcm".into(),
        build_prop: "/fw/build.prop".into(),
        fonts: "/ll/fonts".into(),
        profile: *LINUX_X86_64.profile,
    };
    let runtime = h.open_runtime(&LINUX_X86_64, h.installed_runtime(&LINUX_X86_64, false).expect("there")).expect("opens");
    let native = app::Native { dir: root.into(), library: root.join("libhostapp.so"), shaper: PathBuf::new() };
    let app = apk(root, &["classes.dex"]);
    // Read for who signed the system.
    let resources = root.join("framework-res.apk");
    std::fs::copy(&app, &resources).expect("copied");
    start(
        &h,
        &req,
        vec![StoodIn::library("libmine.so")],
        &std::sync::Arc::new(Ready {
            certificates: None,
            codecs: None,
            runtime,
            framework,
            resources,
            native,
            sandbox: None,
            stubs: root.join("missing.so"),
            opengl: None,
            image: None,
            code: None,
            apk: app.into(),
        }),
    )
    .expect("answers")
}

const XML: &str = r#"<hierarchy rotation=\"0\"><node text=\"Hi\" class=\"android.widget.Button\" clickable=\"true\" bounds=\"[0,0][10,20]\"></node></hierarchy>"#;

#[test]
fn the_answer_has_each_steps_screen_and_what_stood_in() {
    let root = dir("answer");
    let shot = root.join("kept.png");
    let script = format!(
        r#"cat > "$R" <<'E'
{{"event":"started","package":"a.b","activity":"a.b.Main","ms":700,"stood_in":[{{"kind":"service","name":"android.x.IUnknown.y","from":"a.b.Main.on(Main.kt:4)"}}]}}
{{"event":"step","ok":true,"ms":5,"activities":["a.b.Main"],"texts":["Hi"],"xml":"{XML}","stood_in":[]}}
{{"event":"step","ok":true,"ms":6,"activities":["a.b.Main"],"texts":["Hi"],"stood_in":[]}}
{{"event":"step","ok":true,"ms":7,"x":5,"y":10,"activities":["a.b.Main","a.b.Next"],"home":true,"texts":["Next"],"stood_in":[{{"kind":"outside","name":"the share sheet"}}]}}
{{"event":"done"}}
E
printf PNG > step-1.png
echo printed"#
    );
    let v = answer(&root, &script, json!({"apk": "/a.apk", "steps": ["observe", format!("screenshot {}", shot.display()), "tap Hi"]}));
    assert_eq!((v["status"].as_str(), v["ok"].as_bool(), v["exact"].as_bool()), (Some("done"), Some(true), Some(false)), "{v}");
    assert_eq!((v["package"].as_str(), v["start_ms"].as_u64(), v["output"].as_str()), (Some("a.b"), Some(700), Some("printed\n")));
    assert_eq!(v["sandboxed"], false);
    assert_eq!(v["stood_in"][0], json!({"kind": "library", "name": "libmine.so"}));
    assert_eq!(v["stood_in"][1]["from"], "a.b.Main.on(Main.kt:4)");
    let elements = v["steps"][0]["elements"].as_array().expect("elements");
    assert!(elements.iter().any(|e| e["label"] == "Hi"), "{elements:?}");
    assert_eq!(v["steps"][1]["screenshot"]["path"], json!(shot));
    assert_eq!(std::fs::read(&shot).expect("kept"), b"PNG");
    let tap = &v["steps"][2];
    assert_eq!(
        (tap["step"].as_str(), tap["activity"].as_str(), tap["home"].as_bool(), tap["x"].as_i64()),
        (Some("tap Hi"), Some("a.b.Next"), Some(true), Some(5))
    );
    assert_eq!(tap["stood_in"][0]["name"], "the share sheet");
    assert_eq!(crate::failure::of("host_app", &json!({}), &v), None);
    assert_eq!(std::fs::read_dir(root.join("work")).expect("work").count(), 0, "the run's folder is gone");
}

/// The whole way of an app that stays, but for the app: its first call, one more with a picture, and its end (`host_app/runs_tests.rs` has the rest).
#[test]
fn an_app_that_stays_answers_each_call_as_a_run_does() {
    let root = dir("kept");
    let script = r#"[ -f fed ] && echo '{"event":"started","package":"a.b","activity":"a.b.Main","ms":700,"stood_in":[]}' >> "$R"
n=0
while read -r step; do
  printf PNG > step-$n.png
  n=$((n+1))
  echo "{\"event\":\"step\",\"ok\":true,\"ms\":1,\"activities\":[\"a.b.Main\"],\"texts\":[\"$n\"],\"stood_in\":[]}" >> "$R"
done"#;
    let v = answer(&root, script, json!({"apk": "/a.apk", "steps": ["tap Hi"], "keep": true, "idle_s": 60}));
    assert_eq!((&v["ok"], &v["running"], &v["idle_s"], &v["start_ms"]), (&json!(true), &json!(true), &json!(60), &json!(700)), "{v}");
    assert_eq!(v["stood_in"][0]["name"], "libmine.so");
    let shot = root.join("kept.png");
    let p = json!({"run": v["run"], "steps": ["observe", format!("screenshot {}", shot.display())]});
    let then = runs::act(&p).expect("goes on");
    assert_eq!((&then["steps"][0]["step"], &then["steps"][1]["texts"]), (&json!("observe"), &json!(["3"])), "{then}");
    assert_eq!((&then["stood_in"], &then["exact"]), (&json!([]), &json!(false)), "the library was told of, and still counts");
    assert_eq!(std::fs::read(&shot).expect("kept"), b"PNG");
    let e = runs::act(&json!({"run": v["run"], "steps": ["network offline"]})).expect_err("no network to change");
    assert!(e.contains("network"), "{e}");
    runs::call("host_app_stop", &json!({"run": v["run"]})).expect("stops");
    assert_eq!(std::fs::read_dir(root.join("work")).expect("work").count(), 0, "the run's folder is gone");
}

#[test]
fn a_run_that_stops_says_where() {
    let root = dir("stops");
    let started = r#"echo '{"event":"started","package":"a.b","activity":"a.b.Main","ms":1}' >> "$R""#;
    let steps = json!({"apk": "/a.apk", "steps": ["tap Hi", "back"], "timeout_s": 1});
    let failed = format!(
        "{started}\n{}\necho '{{\"event\":\"done\"}}' >> \"$R\"",
        r#"echo '{"event":"step","ok":false,"error":"nothing on the screen says Hi"}' >> "$R""#
    );
    let v = answer(&root, &failed, steps.clone());
    assert_eq!((v["status"].as_str(), v["steps"].as_array().map(Vec::len)), (Some("step_failed"), Some(1)), "{v}");
    assert_eq!(crate::failure::of("host_app", &json!({}), &v).as_deref(), Some("step 1 (`tap Hi`): nothing on the screen says Hi"));
    let v = answer(&root, &format!("{started}\nsleep 30"), steps.clone());
    assert_eq!(v["status"], "timeout", "{v}");
    let v = answer(&root, "echo no >&2; exit 3", steps);
    assert_eq!((v["status"].as_str(), v["output"].as_str(), v.get("package")), (Some("exit"), Some("no\n"), None), "{v}");
}

#[test]
fn a_png_with_no_path_comes_inline() {
    let root = dir("inline");
    std::fs::write(app::screenshot(&root, 1), b"PNG").expect("file");
    let mut req = request();
    req.steps[1] = Step::Screenshot(None);
    let done = host_app::StepResult { ok: true, ..Default::default() };
    let v = step_json(&root, 0, 1, &req, &done).expect("json");
    assert!(v["screenshot"]["png"].is_string() && v["screenshot"]["width"] == json!(host_app::WIDTH), "{v}");
}

#[test]
fn network_shape_takes_the_methods_fields_and_presets_and_refuses_what_it_refuses() {
    let parse = |p: Value| Request::parse(&p);
    let online = |shape: Value| parse(json!({"apk": "/a", "sandbox": false, "network_shape": shape})).map(|r| r.shape);
    let shape = |v: Value| online(v.clone()).unwrap_or_else(|e| panic!("{v}: {e}")).expect("shaped");
    assert_eq!(parse(json!({"apk": "/a", "sandbox": false})).map(|r| r.shape), Ok(None));
    for gone in [json!({"preset": "offline"}), json!({"offline": true}), json!({"offline": true, "rules": [{"pattern": "a.test"}]})] {
        assert!(shape(gone).flight);
    }
    for there in [
        json!({}),
        json!({"preset": "none"}),
        json!({"preset": "offline", "offline": false}),
        json!({"offline": true, "rules": [{"pattern": "a.test", "offline": false}]}),
    ] {
        assert!(!shape(there.clone()).flight, "{there}");
    }
    for name in ["3g", "edge", "lte", "lossy", "very-bad", "offline", "none"] {
        let want = sim_netshape::Profile::preset(name).expect("preset").to_conf();
        assert_eq!(shape(json!({"preset": name})).conf, want, "{name}");
    }
    let all = shape(json!({"latency_ms": 500, "down_kbps": 256, "up_kbps": 1, "loss_pct": 5,
        "rules": [{"pattern": "a.test", "offline": true}], "fail": {"kind": "dns", "host": "b.test", "limit": 2}}));
    for line in ["latency_ms=500", "down_kbps=256", "up_kbps=1", "loss_pct=5", "rule a.test offline=1"] {
        assert!(all.conf.lines().any(|l| l == line), "{line}: {}", all.conf);
    }
    // The app's process writes the `fail` line, with the time it starts.
    assert!(!all.conf.contains("fail"), "{}", all.conf);
    assert_eq!((all.fail.as_deref(), all.set_fail), (Some("dns b.test 2 0"), true));
    for (given, why) in [
        (json!("offline"), "is an object"),
        (json!({"bundle_id": "a.b"}), "takes no `bundle_id`"),
        (json!({"proxy": false}), "takes no `proxy`"),
        (json!({"preset": 3}), "is a preset's name"),
        (json!({"offline": "yes"}), "is true or false"),
    ] {
        let e = online(given.clone()).expect_err("refused");
        assert!(e.contains(why), "{given}: {e}");
    }
    // What the method refuses, with its own words.
    for bad in [
        json!({"preset": "5g"}),
        json!({"loss_pct": 200}),
        json!({"latency_ms": -1}),
        json!({"down_kbps": 1.5}),
        json!({"rules": [{"pattern": ""}]}),
        json!({"rules": [{"pattern": "a", "loss_pct": 101}]}),
        json!({"rules": "a"}),
        json!({"fail": {"kind": "slow"}}),
        json!({"fail": {"kind": "dns", "limit": 0}}),
        json!({"fail": {"kind": "dns", "host": "a b"}}),
    ] {
        let method = crate::params::shape_profile(&bad, Default::default())
            .and_then(|_| crate::params::network_fail(&bad))
            .expect_err("the method refuses it");
        assert_eq!(online(bad.clone()).expect_err("refused"), method, "{bad}");
    }
    // Both the parameter and the step are for a run with a network.
    for p in [
        json!({"apk": "/a", "network_shape": {"preset": "none"}}),
        json!({"apk": "/a", "sandbox": false, "network": false, "network_shape": {"preset": "offline"}}),
        json!({"apk": "/a", "steps": ["network offline"]}),
    ] {
        assert!(parse(p).map(|r| r.shape).expect_err("refused").contains("needs a network"));
    }
    // A step the method would refuse is one that can't be done: the run ends at it.
    for (line, why) in
        [("network speed=5", "takes no `speed`"), ("network loss_pct=200", "out of range"), ("network wifi6", "unknown preset")]
    {
        let r = parse(json!({"apk": "/a", "sandbox": false, "steps": ["observe", line]})).expect(line);
        let Step::Network { shape: Some(shape), .. } = &r.steps[1] else { panic!("{:?}", r.steps) };
        assert!(shape.error.as_deref().is_some_and(|e| e.contains(why)), "{line}: {shape:?}");
    }
}

#[test]
fn a_network_step_changes_what_the_one_before_it_left() {
    let steps = [
        "network latency_ms=800",
        "network offline",
        "network online",
        r#"network fail={"kind":"refused","limit":1}"#,
        "back",
        "network 3g",
    ];
    let r = Request::parse(&json!({"apk": "/a", "sandbox": false, "steps": steps})).expect("parses");
    let after: Vec<_> = r.networks.iter().map(|n| n.clone().expect("shaped")).collect();
    assert_eq!((after[1].latency_ms, after[1].offline, after[2].latency_ms, after[2].offline), (800, true, 800, false));
    assert!(after[3].fail.is_some() && after[4].fail.is_some() && after[5].fail.is_none());
    assert_eq!((after[5].latency_ms, after[5].down_kbps), (200, 780));
    let set: Vec<_> =
        r.steps.iter().filter_map(|s| if let Step::Network { shape: Some(s), .. } = s { Some(s.set_fail) } else { None }).collect();
    assert_eq!(set, [false, false, false, true, false], "only the step that sets `fail` starts its count");
}

#[test]
fn each_step_of_a_shaped_run_says_the_network_after_it() {
    let root = dir("shaped");
    let step = r#"echo '{"event":"step","ok":true}' >> "$R""#;
    let counted = r#"echo '{"event":"step","ok":true,"net":{"hits":3,"timed_out":false}}' >> "$R""#;
    let script = format!(
        r#"echo '{{"event":"started","package":"a.b","activity":"a.b.Main","ms":1}}' >> "$R"
{step}
{step}
{counted}
echo '{{"event":"done"}}' >> "$R""#
    );
    let steps = ["observe", "network offline", r#"network fail={"kind":"dns","host":"a.test","limit":2}"#];
    let p = json!({"apk": "/a.apk", "sandbox": false, "steps": steps});
    let v = answer(&root, &script, p);
    assert_eq!(v["steps"][0].get("network"), None, "{v}");
    assert_eq!(v["steps"][1]["network"]["profile"]["offline"], true, "{v}");
    assert_eq!(v["steps"][1]["network"]["hits"], 0, "{v}");
    assert_eq!(v["steps"][2]["network"]["hits"], 2, "{v}");
    assert_eq!(v["steps"][2]["network"]["fail"], json!({"kind": "dns", "host": "a.test", "limit": 2, "hits": 2, "ended": true}), "{v}");
}
