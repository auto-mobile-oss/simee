//! `simee host-app` (#4487, experimental): the `host_app` method (docs/host-app.md). An APK's activity started on
//! host ART with no emulator, or an iOS app built for the simulator started with none booted, steps done in it, and a
//! line for each with what the screen says. What only a stand-in answered is listed after the step that first used it,
//! but for the reviewed harmless ones; the command exits non-zero unless every step was done. `--json` prints the
//! method's answer instead.

use std::io::Write;
use std::path::Path;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

use crate::host_app_move_cli::HostAppCmd;

/// `simee host-app`'s arguments: an app to run here, or one of its commands (`host_app_move_cli.rs`). An app in a file
/// called `push`, `setup`, `step`, `runs` or `stop` is given as `./push`.
#[derive(clap::Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
pub struct HostAppArgs {
    #[command(subcommand)]
    pub command: Option<HostAppCmd>,
    /// The app. Android: its APK, or its bundle (an `.apkm`, `.xapk` or `.apks` file, or a directory of its base and splits). iOS: the
    /// `.app` that Xcode built for the simulator, only one of your own.
    #[arg(required_unless_present = "from", conflicts_with = "from")]
    pub app: Option<String>,
    /// Take the app from this running emulator or simulator, by name or id, instead of from a file. With no DEVICE: the one that runs.
    /// Nothing on the device changes, and the app's data stays there.
    #[arg(long, value_name = "DEVICE", num_args = 0..=1)]
    #[expect(clippy::option_option, reason = "clap's form of a flag whose value may be left out")]
    pub from: Option<Option<String>>,
    /// With `--from`: the app's package or bundle id (default: the app in front).
    #[arg(long = "app", value_name = "ID", requires = "from")]
    pub from_app: Option<String>,
    /// With `--from`: only say whether the app can run here.
    #[arg(long, requires = "from", conflicts_with_all = ["steps", "steps_file"])]
    pub dry_run: bool,
    /// iOS: the version to run on, such as 26.5 (default: the newest installed one that host_app was walked on).
    #[arg(long)]
    pub runtime: Option<String>,
    /// iOS: run on a version nobody walked, where screens may be wrong or missing. Lifts nothing else.
    #[arg(long)]
    pub force: bool,
    /// Let the app use the network. An iOS app stays in the sandbox otherwise; an Android one needs `--no-sandbox`. With `--no-sandbox` this is the default.
    #[arg(long)]
    pub network: bool,
    /// Android: the activity's class (default: the launcher's).
    #[arg(long)]
    pub activity: Option<String>,
    /// A step (repeat): `observe`, `screenshot [PATH]`, `tap TEXT` or `tap X,Y`, `hold ...`, `swipe X,Y X,Y [MS]`, `text TEXT`, `back`.
    #[arg(long = "step")]
    pub steps: Vec<String>,
    /// A file of steps, one a line, done before the `--step`s; empty lines and those that start with # are passed over.
    #[arg(long)]
    pub steps_file: Option<String>,
    /// Android: a permission the app starts with (repeat), as if you had given it before, such as android.permission.MANAGE_EXTERNAL_STORAGE.
    #[arg(long)]
    pub grant: Vec<String>,
    /// Android: turn the phone's animations off, as its developer options do, so that a step doesn't wait for them.
    #[arg(long)]
    pub no_animations: bool,
    /// Android: end the run at the first stand-in that isn't on the reviewed list.
    #[arg(long)]
    pub strict: bool,
    /// Run the app's code as you, with your files and network: only for an app of your own.
    #[arg(long)]
    pub no_sandbox: bool,
    /// Keep the app off the network, though `--no-sandbox` would give it one.
    #[arg(long, conflicts_with = "network")]
    pub no_network: bool,
    /// On a network: the run's own names, as JSON: `{"hosts": {"NAME": "ADDRESS"}, "servers": ["ADDRESS:PORT"]}`.
    #[arg(long)]
    pub dns: Option<String>,
    /// Android, on a network: the network the run starts with, as `network_shape` takes it: `{"preset": "3g"}`.
    #[arg(long)]
    pub network_shape: Option<String>,
    /// How long the run may take (default 120).
    #[arg(long)]
    pub timeout_s: Option<u64>,
    /// Android: fetch the pinned host ART runtime and layoutlib's natives if they aren't installed, and make the boot
    /// image later runs start faster from, once (about 8 s).
    #[arg(long)]
    pub install: bool,
    /// Android: the system image the framework comes from, else the SDK's: API 36 x86_64 on Linux, API 36 arm64-v8a on a Mac.
    #[arg(long)]
    pub system_image: Option<String>,
    /// auto or native; there is no stock path yet.
    #[arg(long)]
    pub backend: Option<String>,
    /// Leave the app running in `simee serve` and print its run's name: `simee host-app step RUN ...` does more steps in it,
    /// `runs` lists such apps and `stop RUN` ends one.
    #[arg(long)]
    pub keep: bool,
    /// With `--keep`: how long the app stays unused, in seconds (default 300, 3600 at the most).
    #[arg(long, requires = "keep")]
    pub idle_s: Option<u64>,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

/// Whether `path` names an iOS app: a directory called `X.app`.
fn is_ios(path: &str) -> bool {
    Path::new(path).extension().is_some_and(|e| e.eq_ignore_ascii_case("app"))
}

/// Steps whose pictures go where this shell's directory says.
pub fn steps_from_here(mut steps: Vec<String>) -> Result<Vec<String>> {
    let cwd = std::env::current_dir()?;
    for step in &mut steps {
        if let Some(path) = step.trim_start().strip_prefix("screenshot ").map(str::trim).filter(|p| !p.is_empty()) {
            *step = format!("screenshot {}", cwd.join(path).display());
        }
    }
    Ok(steps)
}

/// The method's parameters from the flags: paths are named from this shell's directory, since the server may run
/// elsewhere.
pub fn params(a: &HostAppArgs) -> Result<Value> {
    let cwd = std::env::current_dir()?;
    let abs = |p: &str| cwd.join(p).to_string_lossy().into_owned();
    let mut steps = Vec::new();
    if let Some(file) = &a.steps_file {
        let text = std::fs::read_to_string(file).with_context(|| file.clone())?;
        steps.extend(text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')).map(str::to_owned));
    }
    steps.extend(a.steps.iter().cloned());
    let steps = steps_from_here(steps)?;
    let mut p = match (&a.app, &a.from) {
        (Some(app), _) => json!({if is_ios(app) { "app" } else { "apk" }: abs(app)}),
        (None, Some(Some(device))) => json!({"from_device": device}),
        (None, _) => anyhow::bail!("name the app to run"),
    };
    if let Some(id) = &a.from_app {
        p["bundle_id"] = json!(id);
    }
    if !steps.is_empty() {
        p["steps"] = json!(steps);
    }
    if !a.grant.is_empty() {
        p["grant"] = json!(a.grant);
    }
    for (k, v) in [("activity", a.activity.clone()), ("backend", a.backend.clone()), ("system_image", a.system_image.as_deref().map(abs))] {
        if let Some(v) = v {
            p[k] = json!(v);
        }
    }
    if let Some(r) = &a.runtime {
        p["runtime"] = json!(r);
    }
    if let Some(dns) = &a.dns {
        p["dns"] = serde_json::from_str(dns).context("--dns is JSON")?;
    }
    if let Some(shape) = &a.network_shape {
        p["network_shape"] = serde_json::from_str(shape).context("--network-shape is JSON")?;
    }
    for (k, v) in [("timeout_s", a.timeout_s), ("idle_s", a.idle_s)] {
        if let Some(v) = v {
            p[k] = json!(v);
        }
    }
    for (k, v) in
        [("dry_run", a.dry_run), ("keep", a.keep), ("strict", a.strict), ("install", a.install), ("force", a.force), ("network", a.network)]
    {
        if v {
            p[k] = json!(true);
        }
    }
    if a.no_animations {
        p["animations"] = json!(false);
    }
    if a.no_sandbox {
        p["sandbox"] = json!(false);
    }
    if a.no_network {
        p["network"] = json!(false);
    }
    Ok(p)
}

/// The id and name of the one device that runs, or what there is to choose from.
fn the_device(call: &mut dyn FnMut(&str, Value) -> Result<Value>) -> Result<(String, String)> {
    let r = call("devices", json!({"booted": true, "brief": true}))?;
    let name = |d: &Value| d["name"].as_str().or_else(|| d["udid"].as_str()).unwrap_or("?").to_owned();
    // A phone is only ever taken by name.
    let running: Vec<&Value> = r.as_array().into_iter().flatten().filter(|d| d["physical"] != true).collect();
    match running.as_slice() {
        [] => anyhow::bail!("no emulator or simulator is running: `simee boot` starts one"),
        [one] => Ok((one["udid"].as_str().map_or_else(|| name(one), str::to_owned), name(one))),
        several => {
            let names: Vec<String> = several.iter().map(|d| format!("\n  {}", name(d))).collect();
            anyhow::bail!("several devices are running: name one with --from DEVICE{}", names.concat())
        }
    }
}

pub fn run(mut a: HostAppArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let mut device = a.from.clone().flatten();
    if let Some(None) = a.from {
        let (id, name) = the_device(call)?;
        (a.from, device) = (Some(Some(id)), Some(name));
    }
    let mut r = match call("host_app", params(&a)?) {
        Err(e) if e.to_string().contains(BUNDLE_ID) => anyhow::bail!("{}", with_flag(&e.to_string())),
        r => r?,
    };
    // The answer names a simulator by its id.
    if let (Some(device), true, false) = (device, r["from"].is_object(), a.json) {
        r["from"]["device"] = json!(device);
    }
    if !a.dry_run {
        return finish(&r, a.json, true, out);
    }
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else if r["supported"] == true {
        writeln!(out, "{} can run here", from_line(&r["from"]))?;
    }
    anyhow::ensure!(r["supported"] == true, "{}", with_flag(r["reason"].as_str().unwrap_or("the app can't run here")));
    Ok(())
}

/// Writes the answer, of the call that started the app or of a later one, and fails unless every step was done.
pub fn finish(r: &Value, json: bool, starts: bool, out: &mut dyn Write) -> Result<()> {
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(r)?)?;
    } else {
        if starts {
            write_start(r, out)?;
        }
        write_report(r, out)?;
        if let (true, Some(run), true) = (starts, r["run"].as_str(), r["running"] == true) {
            writeln!(out, "it stays as run {run}, for {} s unused: simee host-app step {run} \"tap ...\"", r["idle_s"])?;
        }
    }
    if r["ok"] == json!(true) { Ok(()) } else { anyhow::bail!("{}", r["error"].as_str().unwrap_or("the run didn't finish")) }
}

/// How the method's refusals name the parameter that `--app` is.
const BUNDLE_ID: &str = "`bundle_id`";

/// A refusal with this command's flag in place of the method's parameter.
fn with_flag(why: &str) -> String {
    why.replace(BUNDLE_ID, "`--app ID`")
}

/// `com.example.shop 1.2 from Pixel 9`.
fn from_line(from: &Value) -> String {
    let version = from["version"].as_str().map(|v| format!(" {v}")).unwrap_or_default();
    format!("{}{version} from {}", from["bundle_id"].as_str().unwrap_or("?"), from["device"].as_str().unwrap_or("?"))
}

/// The stand-ins of a step that may have changed what the app did.
fn write_stood_in(v: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    for s in v["stood_in"].as_array().into_iter().flatten().filter(|s| s["harmless"].is_null()) {
        let from = s["from"].as_str().map(|f| format!(" from {f}")).unwrap_or_default();
        writeln!(out, "      stood in: {} {}{from}", s["kind"].as_str().unwrap_or("?"), s["name"].as_str().unwrap_or("?"))?;
    }
    Ok(())
}

/// The app and how it started.
fn write_start(r: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    if let Some(path) = r["from"]["path"].as_str() {
        writeln!(out, "{}, kept at {path}", from_line(&r["from"]))?;
    }
    if let (Some(package), Some(activity)) = (r["package"].as_str(), r["activity"].as_str()) {
        writeln!(out, "{package} {activity} started in {} ms", r["start_ms"])?;
    } else if let (Some(id), Some(ms)) = (r["bundle_id"].as_str(), r["start_ms"].as_u64()) {
        writeln!(out, "{id} started in {ms} ms on iOS {}, pid {}", r["runtime"]["release"].as_str().unwrap_or("?"), r["pid"])?;
    }
    write_stood_in(r, out)
}

/// A line per step with what the screen says, and whether anything unreviewed stood in.
fn write_report(r: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    for s in r["steps"].as_array().into_iter().flatten() {
        let texts: Vec<&str> = s["texts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        let texts = texts.join(" | ").replace('\n', " ");
        let shown: String = texts.chars().take(100).collect();
        let more = if texts.chars().count() > 100 { "..." } else { "" };
        let how = if s["ok"] == json!(true) { "ok  " } else { "FAIL" };
        let home = if s["home"] == json!(true) { " (home)" } else { "" };
        writeln!(out, "{how}  {} [{} ms]{home}  {shown}{more}", s["step"].as_str().unwrap_or("?"), s["ms"])?;
        if let Some(path) = s["screenshot"]["path"].as_str() {
            writeln!(out, "      {path}")?;
        }
        write_stood_in(s, out)?;
    }
    let exact = if r["exact"] == json!(true) { "exact" } else { "not exact: see what stood in" };
    writeln!(out, "{} in {} ms, {exact}", r["status"].as_str().unwrap_or("?"), r["duration_ms"])?;
    match r["no_boot_image"].as_str() {
        Some(why) => writeln!(out, "no boot image: {why}"),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args() -> HostAppArgs {
        HostAppArgs {
            command: None,
            app: Some("app.apk".into()),
            from: None,
            from_app: None,
            dry_run: false,
            runtime: None,
            force: false,
            network: false,
            activity: None,
            steps: vec![],
            steps_file: None,
            grant: vec![],
            no_animations: false,
            strict: false,
            no_sandbox: false,
            no_network: false,
            dns: None,
            network_shape: None,
            timeout_s: None,
            install: false,
            system_image: None,
            backend: None,
            keep: false,
            idle_s: None,
            json: false,
        }
    }

    #[test]
    fn flags_become_the_methods_parameters_with_paths_from_this_directory() {
        let cwd = std::env::current_dir().expect("cwd");
        assert_eq!(params(&args()).expect("params"), json!({"apk": cwd.join("app.apk")}), "what isn't asked for isn't sent");
        let dir = sim_core::scratch::Scratch::new("simee-host-app-cli");
        let file = dir.join("steps");
        std::fs::write(&file, "# first\ntap Skip\n\nback\n").expect("file");
        let p = params(&HostAppArgs {
            steps_file: Some(file.to_string_lossy().into_owned()),
            steps: vec!["screenshot a.png".into(), "screenshot".into(), "text  x ".into()],
            grant: vec!["android.permission.CAMERA".into()],
            no_animations: true,
            strict: true,
            no_sandbox: true,
            no_network: true,
            timeout_s: Some(9),
            keep: true,
            idle_s: Some(60),
            ..args()
        })
        .expect("params");
        let shot = format!("screenshot {}", cwd.join("a.png").display());
        assert_eq!(p["steps"], json!(["tap Skip", "back", shot, "screenshot", "text  x "]));
        assert_eq!(p["grant"], json!(["android.permission.CAMERA"]));
        assert_eq!((&p["animations"], &p["network"]), (&json!(false), &json!(false)));
        assert_eq!((p["strict"].as_bool(), p["sandbox"].as_bool(), p["timeout_s"].as_u64()), (Some(true), Some(false), Some(9)));
        assert_eq!((&p["keep"], &p["idle_s"]), (&json!(true), &json!(60)));
        assert!(params(&HostAppArgs { steps_file: Some("/no/such/steps".into()), ..args() }).is_err());
    }

    #[test]
    fn a_directory_called_app_is_an_ios_app() {
        let cwd = std::env::current_dir().expect("cwd");
        let a = HostAppArgs { app: Some("X.app".into()), runtime: Some("26.5".into()), force: true, network: true, ..args() };
        assert_eq!(params(&a).expect("params"), json!({"app": cwd.join("X.app"), "runtime": "26.5", "force": true, "network": true}));
        let r = json!({"status": "done", "ok": true, "bundle_id": "a.b", "start_ms": 700, "duration_ms": 900, "exact": false, "pid": 7,
            "runtime": {"release": "26.5"}, "steps": [], "stood_in": []});
        let mut out = Vec::new();
        run(a, &mut |_, _| Ok(r.clone()), &mut out).expect("done");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.starts_with("a.b started in 700 ms on iOS 26.5, pid 7\n"), "{text}");
    }

    #[test]
    fn the_report_shows_each_step_and_what_stood_in_and_a_failed_step_fails_the_command() {
        let r = json!({
            "status": "step_failed", "ok": false, "package": "a.b", "activity": "a.b.Main", "start_ms": 800, "duration_ms": 2000, "exact": false,
            "error": "step 2 (`tap Bye`): nothing on the screen says \"Bye\"",
            "stood_in": [{"kind": "native", "name": "N.x", "harmless": "statistics"}, {"kind": "library", "name": "libz.so"}],
            "steps": [
                {"step": "tap Hi", "ok": true, "ms": 60, "texts": ["Hi", "there"], "stood_in": [{"kind": "service", "name": "IFoo.bar", "from": "a.b.Main.go(Main.kt:3)"}]},
                {"step": "tap Bye", "ok": false, "ms": 1, "home": true, "texts": []}
            ],
        });
        let mut out = Vec::new();
        let e = run(
            args(),
            &mut |m, _| {
                assert_eq!(m, "host_app");
                Ok(r.clone())
            },
            &mut out,
        )
        .expect_err("a step failed");
        assert!(e.to_string().contains("nothing on the screen says"), "{e}");
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(
            text,
            "a.b a.b.Main started in 800 ms\n      stood in: library libz.so\nok    tap Hi [60 ms]  Hi | there\n      stood in: service IFoo.bar from a.b.Main.go(Main.kt:3)\nFAIL  tap Bye [1 ms] (home)  \nstep_failed in 2000 ms, not exact: see what stood in\n"
        );
        let kept = json!({"ok": true, "status": "done", "steps": [], "exact": true, "duration_ms": 1, "run": "7-1", "running": true, "idle_s": 300});
        let mut out = Vec::new();
        run(HostAppArgs { keep: true, ..args() }, &mut |_, _| Ok(kept.clone()), &mut out).expect("done");
        let text = String::from_utf8(out).expect("utf8");
        assert!(text.ends_with("it stays as run 7-1, for 300 s unused: simee host-app step 7-1 \"tap ...\"\n"), "{text}");
        let mut out = Vec::new();
        run(HostAppArgs { json: true, ..args() }, &mut |_, _| Ok(json!({"ok": true, "status": "done"})), &mut out).expect("done");
        assert_eq!(serde_json::from_slice::<Value>(&out).expect("json")["status"], "done");
    }

    /// Runs `--from` against `devices` that run and a `host_app` that answers `answer`; the parameters it got, how it ended, what it printed.
    fn from(a: HostAppArgs, devices: &Value, answer: &Value) -> (Value, Result<()>, String) {
        let (mut sent, mut out) = (Value::Null, Vec::new());
        let r = run(
            HostAppArgs { app: None, ..a },
            &mut |method, p| {
                if method == "devices" {
                    assert_eq!(p, json!({"booted": true, "brief": true}));
                    return Ok(devices.clone());
                }
                sent = p;
                Ok(answer.clone())
            },
            &mut out,
        );
        (sent, r, String::from_utf8(out).expect("utf8"))
    }

    #[test]
    fn an_app_is_taken_from_the_device_named_or_the_one_that_runs() {
        let done = json!({"ok": true, "status": "done", "package": "a.b", "activity": "a.b.Main", "start_ms": 5, "duration_ms": 9, "exact": true,
            "from": {"device": "emulator-5554", "bundle_id": "a.b", "version": "1.2", "copied": true, "path": "/c/app"}});
        let named = HostAppArgs { from: Some(Some("Pixel 9".into())), from_app: Some("a.b".into()), ..args() };
        let (sent, r, out) = from(named, &Value::Null, &done);
        r.expect("runs");
        assert_eq!(sent, json!({"from_device": "Pixel 9", "bundle_id": "a.b"}));
        assert!(out.starts_with("a.b 1.2 from Pixel 9, kept at /c/app\na.b a.b.Main started in 5 ms\n"), "{out}");

        let one = json!({"name": "Pixel 9", "udid": "emulator-5554"});
        let unnamed = || HostAppArgs { from: Some(None), ..args() };
        let (sent, r, out) = from(unnamed(), &json!([one, {"name": "My phone", "udid": "S", "physical": true}]), &done);
        r.expect("runs");
        assert!(out.starts_with("a.b 1.2 from Pixel 9, "), "{out}");
        assert_eq!(sent, json!({"from_device": "emulator-5554"}));
        let (sent, r, _) = from(unnamed(), &json!([one, {"name": "iPhone 17", "udid": "U"}]), &done);
        assert_eq!(r.expect_err("two").to_string(), "several devices are running: name one with --from DEVICE\n  Pixel 9\n  iPhone 17");
        assert!(sent.is_null(), "nothing was run");
        let (_, r, _) = from(unnamed(), &json!([]), &done);
        assert!(r.expect_err("none").to_string().contains("simee boot"));
    }

    #[test]
    fn a_dry_run_says_whether_the_app_can_run_here_and_why_not() {
        let dry = |json| HostAppArgs { from: Some(Some("p".into())), dry_run: true, json, ..args() };
        let app = json!({"device": "p", "bundle_id": "a.b"});
        let (sent, r, out) = from(dry(false), &Value::Null, &json!({"supported": true, "from": app}));
        r.expect("it can");
        assert_eq!((sent, out.as_str()), (json!({"from_device": "p", "dry_run": true}), "a.b from p can run here\n"));
        let no = json!({"supported": false, "reason": "a.b is a system app", "from": app});
        for json in [false, true] {
            let (_, r, out) = from(dry(json), &Value::Null, &no);
            assert_eq!(r.expect_err("it can't").to_string(), "a.b is a system app");
            assert_eq!(out.is_empty(), !json, "{out}");
        }
    }

    #[test]
    fn a_refusal_names_the_flag_and_not_the_methods_parameter() {
        let why = "l is the device's launcher: open an app, or name it with `bundle_id`";
        let (_, r, _) = from(
            HostAppArgs { from: Some(Some("p".into())), dry_run: true, ..args() },
            &Value::Null,
            &json!({"supported": false, "reason": why, "from": {"device": "p"}}),
        );
        assert!(r.expect_err("dry run").to_string().ends_with("or name it with `--app ID`"));
        let a = HostAppArgs { app: None, from: Some(Some("p".into())), ..args() };
        let r = run(a, &mut |_, _| anyhow::bail!("{why}"), &mut Vec::new());
        assert!(r.expect_err("run").to_string().ends_with("or name it with `--app ID`"));
    }
}
