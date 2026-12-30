#![allow(clippy::unwrap_used)]

use serde_json::json;
use sim_core::support::Version;

use super::*;

#[test]
fn an_install_names_a_release_and_a_xip_and_refuses_what_it_does_not_take() {
    let base = json!({"action": "install", "version": "26.4", "xip": "/x/Xcode_26.4.xip"});
    let with = |k: &str, v: Value| {
        let mut p = base.clone();
        p[k] = v;
        options(&p)
    };
    let got = with("dir", json!("/apps")).unwrap();
    assert_eq!((got.request.version, got.request.dir, got.pin), (Version::new(26, 4, 0), PathBuf::from("/apps"), false));
    assert_eq!((got.request.backend, got.request.sha256), (Requested::Auto, None));
    let sha = "A".repeat(64);
    assert_eq!(with("xip_sha256", json!(sha)).unwrap().request.sha256, Some("a".repeat(64)));
    assert!(with("pin", json!(true)).unwrap().pin);
    for (k, v, why) in [
        ("version", json!(null), "needs `version`"),
        ("version", json!("27.2 beta 2"), "betas"),
        ("timeout_ms", json!(1000), "your browser's download"),
        ("xip", json!("Downloads"), "absolute"),
        ("xip", json!("https://example.com/Xcode_26.4.xip"), "on this host"),
        ("xip_sha256", json!("abc"), "64 hex digits"),
        ("dir", json!("apps"), "absolute"),
        ("backend", json!("xcodes"), "backend must be"),
        ("developer_dir", json!("/x"), "not `developer_dir`"),
        ("dry_run", json!(true), "no `dry_run`"),
    ] {
        let e = with(k, v).unwrap_err();
        assert!(e.contains(why), "{k}: {e}");
    }
    // Without a .xip the browser gets it, and the wait has a bound.
    let get = |extra: Value| {
        let mut p = json!({"action": "install", "version": "26.4"});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        options(&p)
    };
    assert_eq!(get(json!({})).unwrap().fetch.unwrap().wait, xcode_get::WAIT);
    assert_eq!(get(json!({"timeout_ms": 0})).unwrap().fetch.unwrap().wait, std::time::Duration::ZERO);
    assert!(get(json!({"timeout_ms": 99_999_999_999u64})).unwrap_err().contains("at most"));
    assert!(get(json!({"timeout_ms": 5, "backend": "stock"})).unwrap_err().contains("backend: stock"));
    assert!(with("backend", json!("stock")).unwrap().fetch.is_none());
    // Elsewhere an install's own parameters are refused, not ignored.
    for p in [
        json!({"xip": "/x"}),
        json!({"backend": "native"}),
        json!({"action": "list", "pin": true}),
        json!({"action": "remove", "version": "26.4", "dir": "/x"}),
    ] {
        assert!(crate::tooling::xcode::action(&p).unwrap_err().contains("is for `action: install`"), "{p}");
    }
    assert!(crate::tooling::xcode_sets(&base));
}

/// Real processes for Apple's tools: scripts that answer as the tools do, and note how they were called.
#[cfg(unix)]
mod tools {
    use std::path::Path;

    use sim_apple_tooling::fake_xip;
    use sim_core::scratch::Scratch;
    use sim_core::script::write_script;

    use super::super::unix::{Tools, with};
    use super::*;

    const PLIST: &str = "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>26.4</string><key>ProductBuildVersion</key><string>17E1</string></dict></plist>";
    const SIGNED: &str = "echo 'Package \"Xcode.xip\":'\necho '   Status: signed Apple Software'\necho '   Certificate Chain:'\necho '    1. Software Update'\necho '    2. Apple Software Update Certification Authority'\necho '    3. Apple Root CA'\n";

    struct Bench {
        dir: Scratch,
        tools: Tools,
    }

    impl Bench {
        fn new() -> Bench {
            let dir = Scratch::new("simee-xcode-install-api");
            std::fs::create_dir(dir.join("apps")).unwrap();
            let xip = fake_xip::xip(
                &fake_xip::cpio(&[
                    ("Xcode.app", 0o040_755, 1, 2, b""),
                    ("Xcode.app/Contents", 0o040_755, 2, 2, b""),
                    ("Xcode.app/Contents/version.plist", 0o100_644, 3, 1, PLIST.as_bytes()),
                    ("Xcode.app/Contents/run", 0o100_755, 4, 1, b"#!/bin/sh\n"),
                    ("Xcode.app/Contents/link", 0o120_777, 5, 1, b"run"),
                ]),
                64,
            );
            std::fs::write(dir.join("Xcode_26.4.xip"), xip).unwrap();
            let calls = dir.join("calls");
            let tool = |name: &str, body: &str| {
                let path = dir.join(name);
                write_script(&path, &format!("echo \"{name} $*\" >> '{}'\n{body}", calls.display()));
                path
            };
            let expand = format!(
                "mkdir -p Xcode.app/Contents && printf '%s' '{PLIST}' > Xcode.app/Contents/version.plist\nprintf '#!/bin/sh\\n' > Xcode.app/Contents/run\nchmod 755 Xcode.app/Contents/run\nln -s run Xcode.app/Contents/link\n"
            );
            let tools = Tools { pkgutil: tool("pkgutil", SIGNED), codesign: tool("codesign", ""), xip: tool("xip", &expand) };
            Bench { dir, tools }
        }

        fn install(&self, extra: Value) -> Result<Value, String> {
            let mut p = json!({"action": "install", "version": "26.4", "xip": self.dir.path(), "dir": self.dir.join("apps")});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let i = options(&p).unwrap();
            with(&self.tools, &|_| (Some(false), None), &self.dir.join("state"), &[], &i)
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
        }

        fn empty(&self) -> bool {
            std::fs::read_dir(self.dir.join("apps")).unwrap().count() == 0
        }
    }

    /// What a reader left: each path with its mode, link target and bytes.
    fn tree(dir: &Path) -> Vec<(String, u32, Option<PathBuf>, Vec<u8>)> {
        use std::os::unix::fs::PermissionsExt;
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let (path, meta) = (e.path(), e.metadata().unwrap());
            let link = std::fs::read_link(&path).ok();
            let bytes = if meta.is_file() { std::fs::read(&path).unwrap() } else { Vec::new() };
            let mode = if meta.is_file() { meta.permissions().mode() & 0o777 } else { 0 };
            out.push((e.file_name().into_string().unwrap(), mode, link, bytes));
            if meta.is_dir() {
                out.extend(tree(&path));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn both_backends_install_the_same_app_and_say_which_ran_and_what_is_left() {
        let (mut trees, mut answers) = (Vec::new(), Vec::new());
        for backend in ["native", "stock"] {
            let b = Bench::new();
            let r = b.install(json!({"backend": backend})).unwrap();
            assert_eq!((&r["status"], &r["backend_used"], &r["build"]), (&json!("installed"), &json!(backend), &json!("17E1")));
            assert_eq!(r["pinned"], json!(false));
            assert_eq!(r["signature"]["status"], json!("signed Apple Software"));
            assert_eq!((&r["license_accepted"], &r["first_launch_done"], &r["needs_root"]), (&json!(false), &json!(null), &json!(true)));
            assert!(r["next"].as_str().unwrap().contains("simee tooling xcode prepare"), "{r}");
            assert!(r.get("fallback_reason").is_none() && r.get("simee_pin").is_none(), "{r}");
            let calls = b.calls();
            assert!(calls.contains("pkgutil --check-signature ") && calls.contains("anchor apple and identifier"), "{calls}");
            assert_eq!(calls.contains("xip --expand "), backend == "stock", "{calls}");
            trees.push(tree(&b.dir.join("apps/Xcode-26.4.0.app")));
            answers.push(r["sha256"].clone());
        }
        assert_eq!(trees[0], trees[1]);
        assert_eq!(answers[0], answers[1]);
    }

    #[test]
    fn a_tool_that_refuses_ends_it_and_its_words_are_in_the_answer() {
        let mut b = Bench::new();
        write_script(&b.tools.codesign, "echo 'a sealed resource is missing or invalid' >&2\nexit 1\n");
        let e = b.install(json!({})).unwrap_err();
        assert!(e.contains("was not installed") && e.contains("a sealed resource"), "{e}");
        assert!(b.empty());
        // A pkgutil that says all the right words but exits with an error.
        write_script(&b.tools.pkgutil, &format!("{SIGNED}exit 1\n"));
        assert!(b.install(json!({"backend": "stock"})).unwrap_err().contains("pkgutil"));
        assert!(b.empty());
        b.tools.pkgutil = b.dir.join("none");
        assert!(b.install(json!({})).unwrap_err().contains("not started"));
        assert!(b.empty() && !b.calls().contains("xip --expand"));
    }

    #[test]
    fn a_canceled_call_stops_the_tool_it_waits_on() {
        use crate::progress::{CallHooks, with_call_hooks};
        let b = Bench::new();
        let started = b.dir.join("started");
        write_script(&b.tools.xip, &format!("touch '{}'\nmkdir half\nexec sleep 60\n", started.display()));
        let t = std::time::Instant::now();
        let hooks = CallHooks { canceled: Box::new(move || started.exists()), progress: Box::new(|_| {}) };
        let e = with_call_hooks(hooks, || b.install(json!({"backend": "stock"}))).unwrap_err();
        assert!(e.starts_with("canceled"), "{e}");
        assert!(b.empty() && t.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn a_pin_that_cannot_be_saved_leaves_the_install() {
        // The fake app has no developer directory, which a pin needs.
        let b = Bench::new();
        let r = b.install(json!({"pin": true})).unwrap();
        assert_eq!(r["status"], json!("installed"));
        assert!(r["pin_error"].as_str().unwrap().contains("doesn't exist"), "{r}");
        let again = b.install(json!({})).unwrap();
        assert_eq!((&again["status"], &again["app"]), (&json!("already_installed"), &r["app"]));
        assert!(again.get("sha256").is_none());
        // With one, a repeated call only pins it.
        let app = b.dir.join("apps/Xcode-26.4.0.app/Contents");
        std::fs::create_dir_all(app.join("Developer")).unwrap();
        std::fs::create_dir_all(app.join("SharedFrameworks/SimulatorKit.framework")).unwrap();
        std::fs::write(app.join("SharedFrameworks/SimulatorKit.framework/SimulatorKit"), "").unwrap();
        let r = b.install(json!({"pin": true})).unwrap();
        assert_eq!((&r["status"], &r["simee_pin"]), (&json!("already_installed"), &json!(app.join("Developer"))));
    }
}
