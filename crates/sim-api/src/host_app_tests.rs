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
fn host(root: &Path, script: &str) -> Host {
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
    let native = app::Native { dir: root.into(), library: root.join("libhostapp.so") };
    let app = apk(root, &["classes.dex"]);
    // Read for who signed the system.
    let resources = root.join("framework-res.apk");
    std::fs::copy(&app, &resources).expect("copied");
    launch(
        &h,
        &req,
        &LINUX_X86_64,
        vec![StoodIn::library("libmine.so")],
        &Ready {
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
        },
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
    let v = step_json(&root, 1, &req, &done).expect("json");
    assert!(v["screenshot"]["png"].is_string() && v["screenshot"]["width"] == json!(host_app::WIDTH), "{v}");
}

#[test]
fn network_shape_takes_a_network_that_is_there_or_gone_and_refuses_the_rest_by_name() {
    let parse = |p: Value| Request::parse(&p).map(|r| r.shape);
    let online = |shape: Value| parse(json!({"apk": "/a", "sandbox": false, "network_shape": shape}));
    assert_eq!(parse(json!({"apk": "/a", "sandbox": false})), Ok(None));
    assert_eq!(online(json!({"preset": "offline"})), Ok(Some(true)));
    assert_eq!(online(json!({"offline": true})), Ok(Some(true)));
    for there in [
        json!({}),
        json!({"preset": "none"}),
        json!({"preset": "offline", "offline": false}),
        json!({"latency_ms": 0, "rules": [], "fail": {"kind": "none"}}),
    ] {
        assert_eq!(online(there.clone()), Ok(Some(false)), "{there}");
    }
    for (shape, why) in [
        (json!("offline"), "is an object"),
        (json!({"preset": "3g"}), "preset `3g`: host_app doesn't shape `latency_ms`, `down_kbps`, `up_kbps` yet"),
        (json!({"preset": "lossy"}), "`loss_pct` yet"),
        (json!({"latency_ms": 500}), "doesn't shape `latency_ms` yet"),
        (json!({"down_kbps": 256}), "doesn't shape `down_kbps` yet"),
        (json!({"up_kbps": 1}), "doesn't shape `up_kbps` yet"),
        (json!({"loss_pct": 5}), "doesn't shape `loss_pct` yet"),
        (json!({"rules": [{"pattern": "a.test"}]}), "doesn't shape `rules` yet"),
        (json!({"fail": {"kind": "dns"}}), "doesn't shape `fail` yet"),
        (json!({"bundle_id": "a.b"}), "takes no `bundle_id`"),
        (json!({"proxy": false}), "takes no `proxy`"),
        (json!({"preset": "5g"}), "unknown preset `5g`"),
        (json!({"preset": 3}), "is a preset's name"),
        (json!({"offline": "yes"}), "is true or false"),
        // The method's own checks, with its words.
        (json!({"loss_pct": 200}), "`loss_pct` 200 is out of range"),
        (json!({"latency_ms": -1}), "whole number of 0 or more"),
        (json!({"fail": {"kind": "slow"}}), "bad `fail`"),
    ] {
        let e = online(shape.clone()).expect_err("refused");
        assert!(e.contains(why), "{shape}: {e}");
    }
    // Both the parameter and the step are for a run with a network.
    for p in [
        json!({"apk": "/a", "network_shape": {"preset": "none"}}),
        json!({"apk": "/a", "sandbox": false, "network": false, "network_shape": {"preset": "offline"}}),
        json!({"apk": "/a", "steps": ["network offline"]}),
    ] {
        assert!(parse(p).expect_err("refused").contains("needs a network"));
    }
    let steps = |line: &str| parse(json!({"apk": "/a", "sandbox": false, "steps": ["observe", line]}));
    assert_eq!(steps("network offline"), Ok(None));
    for (line, why) in
        [("network edge", "preset `edge`"), ("network latency_ms=800", "`latency_ms` yet"), ("network wifi6", "unknown preset")]
    {
        let e = steps(line).expect_err(line);
        assert!(e.contains(why) && e.contains(line), "{line}: {e}");
    }
}

#[test]
fn each_step_of_a_shaped_run_says_the_network_after_it() {
    let root = dir("shaped");
    let step = r#"echo '{"event":"step","ok":true}' >> "$R""#;
    let script = format!(
        r#"echo '{{"event":"started","package":"a.b","activity":"a.b.Main","ms":1}}' >> "$R"
{step}
{step}
{step}
echo '{{"event":"done"}}' >> "$R""#
    );
    let p = json!({"apk": "/a.apk", "sandbox": false, "steps": ["observe", "network offline", "back"]});
    let v = answer(&root, &script, p);
    assert_eq!(v["steps"][0].get("network"), None, "{v}");
    assert_eq!(v["steps"][1]["network"]["profile"]["offline"], true, "{v}");
    assert_eq!(v["steps"][2]["network"]["profile"]["offline"], true, "{v}");
}
