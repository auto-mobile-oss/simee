//! `prototype` with `device: host-art` end to end (#5769): a running app takes patches, answers them as an emulator does,
//! and doesn't outlive simee. Skipped unless `SIMEE_E2E_PROTOTYPE_TEMPLATE` names a template whose app takes its agent's
//! streams. With `SIMEE_E2E_AVD`, a booted AVD with CtrlProxy enabled, the same calls go there too and the answers are compared.
//! Needs what `host_app` needs (docs/host-app.md).
//!
//! ```text
//! SIMEE_E2E_PROTOTYPE_TEMPLATE=/path/template.apk cargo nextest run -p simee --test e2e_prototype_host_art --run-ignored all
//! ```
#![cfg(target_os = "macos")]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::scratch::Scratch;

/// A `simee serve` of the test's own, killed with it.
struct Serve {
    process: Child,
    to: UnixStream,
    from: BufReader<UnixStream>,
}

impl Serve {
    fn start(dir: &Path, template: &str) -> Serve {
        let socket = dir.join("s");
        std::fs::remove_file(&socket).ok();
        let process = Command::new(env!("CARGO_BIN_EXE_simee"))
            .args(["serve", "--socket"])
            .arg(&socket)
            .env("SIMEE_STATE_DIR", dir.join("state"))
            .env("SIMEE_PROTOTYPE_TEMPLATE", template)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("simee serve");
        let end = Instant::now() + Duration::from_secs(20);
        let to = loop {
            match UnixStream::connect(&socket) {
                Ok(to) => break to,
                Err(e) => assert!(Instant::now() < end, "no answer from simee serve: {e}"),
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let from = BufReader::new(to.try_clone().expect("a second handle"));
        Serve { process, to, from }
    }

    fn call(&mut self, params: &Value) -> Result<Value, String> {
        writeln!(self.to, "{}", json!({"id": 1, "method": "prototype", "params": params})).expect("sent");
        loop {
            let mut line = String::new();
            assert!(self.from.read_line(&mut line).expect("an answer") > 0, "simee serve closed the connection");
            let mut v: Value = serde_json::from_str(&line).expect("JSON");
            if v.get("error").is_some() {
                return Err(v["error"].as_str().map_or_else(|| v["error"]["message"].to_string(), str::to_owned));
            }
            if v.get("result").is_some() {
                return Ok(v["result"].take());
            }
        }
    }

    fn kill(&mut self) {
        self.process.kill().ok();
        self.process.wait().ok();
    }
}

impl Drop for Serve {
    fn drop(&mut self) {
        self.kill();
    }
}

fn template() -> Option<String> {
    let found = std::env::var("SIMEE_E2E_PROTOTYPE_TEMPLATE").ok();
    if found.is_none() {
        eprintln!("skipped: SIMEE_E2E_PROTOTYPE_TEMPLATE isn't set");
    }
    found
}

fn spec() -> Value {
    json!({
        "id": "host-art-e2e",
        "window": {"placement": {"type": "fullscreen"}},
        "state": {"count": 1},
        "data": {"title": "First title"},
        "root": {"type": "column", "children": [
            {"type": "text", "id": "title", "text": "{data:/title}"},
            {"type": "text", "id": "count", "text": "Count {count}"}
        ]}
    })
}

fn set(path: &str, value: &Value, base: u64) -> Value {
    json!({"action": "patch", "id": "host-art-e2e", "base_revision": base, "patch": [{"op": "replace", "path": path, "value": value}]})
}

/// The same prototype in another window, which only a new app has.
fn other_window() -> Value {
    let mut spec = spec();
    spec["window"]["placement"]["scrim"] = json!("#80000000");
    spec
}

/// The patches that land come first, then the refused ones, then a new start and a patch to it.
fn calls() -> Vec<Value> {
    let node = json!({"type": "text", "id": "title", "text": "Now {data:/title}"});
    vec![
        json!({"action": "show", "spec": spec()}),
        set("/state/count", &json!(7), 1),
        set("/data/title", &json!("Second title"), 2),
        json!({"action": "patch", "id": "host-art-e2e", "base_revision": 3, "patch": [{"op": "replaceNode", "id": "title", "node": node}]}),
        // Built on a revision that is gone, about what changed since.
        set("/data/title", &json!("Late title"), 2),
        json!({"action": "patch", "id": "host-art-e2e", "patch": [{"op": "replace", "path": "/window/placement/type", "value": "sheet"}]}),
        json!({"action": "patch", "id": "host-art-e2e", "patch": [{"op": "replace", "path": "/data/nothing", "value": 1}]}),
        json!({"action": "show", "spec": other_window()}),
        // The revisions go on, so that a late patch for the app before can't land on this one.
        set("/data/title", &json!("Third title"), 5),
    ]
}

fn on(device: &str, serve: &mut Serve) -> Vec<Result<Value, String>> {
    let all = calls().into_iter().map(|mut call| {
        call["device"] = json!(device);
        serve.call(&call)
    });
    let all = all.collect();
    serve.call(&json!({"device": device, "action": "dismiss", "id": "host-art-e2e"})).ok();
    all
}

/// The PIDs of the apps simee recorded.
fn running(dir: &Path) -> Vec<i32> {
    let entries = std::fs::read_dir(dir.join("state/prototype-apps/running")).into_iter().flatten().flatten();
    entries.filter_map(|e| e.path().file_stem()?.to_str()?.parse().ok()).collect()
}

fn signal(name: &str, pid: i32) -> bool {
    Command::new("kill").args([name, &pid.to_string()]).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

fn ends(pid: i32, within: Duration) -> bool {
    let end = Instant::now() + within;
    while signal("-0", pid) {
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

#[test]
#[ignore = "needs host ART, a system image and a template in SIMEE_E2E_PROTOTYPE_TEMPLATE"]
fn a_running_app_takes_patches_and_answers_as_an_emulator_does() {
    let Some(template) = template() else { return };
    let dir = Scratch::new("pha");
    let mut serve = Serve::start(&dir, &template);
    let here = on("host-art", &mut serve);
    let shown = here[0].as_ref().expect("shown");
    assert_eq!((&shown["via"], &shown["restarted"], &shown["revision"]), (&json!("host_art"), &json!(false), &json!(1)), "{shown:#}");
    // Each says what it changed and, but for the first, the state the app had: a new start goes back to the spec's.
    for (i, texts) in [
        (1, ["First title", "Count 7"]),
        (2, ["Second title", "Count 7"]),
        (3, ["Now Second title", "Count 7"]),
        (8, ["Third title", "Count 1"]),
    ] {
        let patched = here[i].as_ref().expect("patched");
        let screen = &patched["screen"];
        assert_eq!(screen["texts"], json!(texts), "{patched:#}");
        assert!(screen["drawn"] == true && screen["first_frame_ms"].as_f64() <= screen["last_frame_ms"].as_f64(), "{patched:#}");
    }
    for refused in &here[5..7] {
        assert!(refused.is_err(), "{refused:?}");
    }
    let again = here[7].as_ref().expect("shown again");
    assert_eq!((&again["restarted"], &again["revision"]), (&json!(true), &json!(5)), "{again:#}");
    assert!(running(&dir).is_empty(), "a dismissed app is gone when the answer comes");

    let Ok(avd) = std::env::var("SIMEE_E2E_AVD") else { return eprintln!("not compared: SIMEE_E2E_AVD isn't set") };
    let there = on(&avd, &mut serve);
    for ((call, here), there) in calls().iter().zip(here).zip(there) {
        // What only one of the two has, and what each says of itself.
        let same = |v: Result<Value, String>| {
            v.map(|mut v| {
                for own in ["via", "device", "restarted", "stood_in", "screen", "device_revision"] {
                    v.as_object_mut().expect("an object").remove(own);
                }
                v
            })
        };
        assert_eq!(same(here), same(there), "{call}");
    }
}

/// An app ends with its simee, also one that was killed (`left.rs` tests the end of one that doesn't).
#[test]
#[ignore = "needs host ART, a system image and a template in SIMEE_E2E_PROTOTYPE_TEMPLATE"]
fn an_app_does_not_outlive_a_killed_simee() {
    let Some(template) = template() else { return };
    let dir = Scratch::new("phk");
    let show = json!({"device": "host-art", "action": "show", "spec": spec()});
    let mut serve = Serve::start(&dir, &template);
    serve.call(&show).expect("shown");
    let pid = running(&dir)[0];
    serve.kill();
    assert!(ends(pid, Duration::from_secs(10)), "{pid} runs though its simee was killed");

    let mut serve = Serve::start(&dir, &template);
    serve.call(&show).expect("shown");
    let now = running(&dir);
    assert!(now.len() == 1 && now[0] != pid, "one app, and the record of the one before is gone: {now:?}");
}
