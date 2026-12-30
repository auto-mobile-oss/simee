//! `simee doctor`: renders the `doctor` API method's report as text (`--json` prints it as is).
//! The host's facts and what they mean are `sim-api`'s `doctor` and `sim_core::doctor`; this
//! file only lays them out: a line per fact, a line per feature, then each finding with its fix.

use std::io::Write;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};

fn s(v: &Value) -> String {
    v.as_str().map_or_else(|| if v.is_null() { "unknown".to_owned() } else { v.to_string() }, str::to_owned)
}

/// How `doctor --check` ends when the host isn't ready, and when it couldn't be checked (a panic is 101).
const NOT_READY: i32 = 1;
pub const NOT_CHECKED: i32 = 2;

/// The method's parameters: a `platform` only when one was named.
pub fn params(platform: Option<&str>, recommend: bool, project: Option<&std::path::Path>) -> Value {
    let mut params = json!({});
    if let Some(p) = platform {
        params["platform"] = json!(p);
    }
    if recommend {
        params["recommend"] = json!(true);
        set_project(&mut params, project);
    }
    params
}

/// Adds the project file (`simee.toml` or `.simee/android.toml`) found from `dir`, for its pinned settings (#6174): a server doesn't
/// run in the caller's directory.
pub fn set_project(params: &mut Value, dir: Option<&std::path::Path>) {
    if let Some(file) = dir.and_then(sim_core::android_project::find_up) {
        params["project_file"] = json!(file);
    }
}

/// The line for a boot (`r`) that started with a project's pinned settings.
pub fn pins_line(r: &Value) -> Option<String> {
    r["project_file"].as_str().map(|file| format!("simee: settings pinned in {file}"))
}

/// What the report judged, for a sentence: ` for ios`, or nothing when it was both platforms.
fn judged(r: &Value) -> String {
    r["summary"]["platform"].as_str().filter(|p| *p != "all").map(|p| format!(" for {p}")).unwrap_or_default()
}

/// `doctor --check`'s verdict on the report `r`: fine when the host is ready, else an exit with
/// [`NOT_READY`]. An error of any other kind means the check didn't run, a report with no verdict included.
pub fn check(r: &Value) -> Result<()> {
    if r["summary"]["ready"].as_bool().context("doctor's report has no verdict (`summary.ready`)")? {
        return Ok(());
    }
    let failed = r["findings"].as_array().into_iter().flatten().filter(|f| f["status"] == "fail").map(|f| s(&f["id"]));
    let message = format!("simee: this host isn't ready{}: {}", judged(r), failed.collect::<Vec<_>>().join(", "));
    Err(crate::perf_cli::CheckExit { code: NOT_READY, message }.into())
}

/// A fix as one line: the command, the method call, or the doc.
fn fix_text(fix: &Value) -> String {
    match fix["kind"].as_str() {
        Some("command") => s(&fix["command"]),
        Some("method") => format!("simee call {} '{}'", s(&fix["method"]), fix["params"]),
        Some("doc") => format!("see {}", s(&fix["doc"])),
        _ => String::new(),
    }
}

/// How one fix went, as a line: each result's status with its reason, or the error.
fn outcome(reply: &Result<Value>) -> String {
    let reply = match reply {
        Ok(v) => v,
        Err(e) => return format!("failed: {e}"),
    };
    let results: Vec<String> = reply["results"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| {
            let status = s(&r["status"]);
            match r["reason"].as_str().or(r["note"].as_str()) {
                Some(why) => format!("{status} ({why})"),
                None => status,
            }
        })
        .collect();
    if reply["needs_confirmation"] == json!(true) {
        return "not run: it still needs a person's yes".to_owned();
    }
    if results.is_empty() { format!("{} done", s(&reply["done"])) } else { format!("{} done: {}", s(&reply["done"]), results.join(", ")) }
}

/// `doctor --fix`: lists the fixes that need no sudo or Apple ID, asks once (`yes` answers; no
/// terminal and no `yes` runs nothing and says so), runs each with `confirm`, and says how each
/// went. A fix that fails doesn't stop the rest. Returns whether any ran, so the caller checks again.
pub fn run_fixes(
    report: &Value,
    yes: bool,
    ask: &mut dyn FnMut(&str) -> Result<Option<bool>>,
    call: &mut dyn FnMut(&str, Value) -> Result<Value>,
    err: &mut dyn Write,
) -> Result<bool> {
    let fixes = sim_core::doctor::unattended_fixes(report);
    if fixes.is_empty() {
        writeln!(err, "simee: nothing to fix without sudo or an Apple ID")?;
        return Ok(false);
    }
    let id = |f: &Value| s(&f["id"]);
    for f in &fixes {
        writeln!(err, "simee: {}: {}", id(f), fix_text(&json!({"kind": "method", "method": f["method"], "params": f["params"]})))?;
    }
    if !yes {
        match ask(&format!("run {} fix(es)?", fixes.len()))? {
            Some(true) => {}
            Some(false) => {
                writeln!(err, "simee: nothing ran")?;
                return Ok(false);
            }
            None => {
                writeln!(err, "simee: nothing ran: there is no terminal to ask on; pass --yes to run the fixes above")?;
                return Ok(false);
            }
        }
    }
    for f in &fixes {
        let mut params = f["params"].clone();
        params["confirm"] = json!(true);
        let reply = call(f["method"].as_str().unwrap_or(""), params);
        writeln!(err, "simee: {}: {}", id(f), outcome(&reply))?;
    }
    Ok(true)
}

/// The hypervisor line for the report's OS.
fn hypervisor(r: &Value) -> String {
    let h = &r["hypervisor"];
    let hv = match r["os"].as_str() {
        Some("linux") => match (h["kvm"]["present"].as_bool(), h["kvm"]["accessible"].as_bool()) {
            (Some(true), Some(true)) => "KVM available (/dev/kvm)",
            (Some(true), _) => "KVM present, but this user can't open /dev/kvm",
            _ => "no KVM (/dev/kvm is missing)",
        },
        Some("windows") => match h["whpx"].as_bool() {
            Some(true) => "Windows Hypervisor Platform on",
            Some(false) => "Windows Hypervisor Platform off",
            None => "Windows Hypervisor Platform unknown",
        },
        _ => match h["hv_support"].as_bool() {
            Some(true) => "available (kern.hv_support 1)",
            Some(false) => "unavailable (kern.hv_support 0)",
            None => "none",
        },
    };
    let emu = match (&h["emu"], h["emu_entitled"].as_bool()) {
        (Value::String(p), Some(true)) => format!("{p}, signed with com.apple.security.hypervisor"),
        (Value::String(p), Some(false)) => format!("{p}, NOT signed with com.apple.security.hypervisor"),
        (Value::String(p), None) => p.clone(),
        _ => "no emu found".to_owned(),
    };
    format!("hypervisor:  {hv}; emu: {emu}\n")
}

/// The report as text: a line per fact, a line per feature, then the findings that aren't fine
/// with their fixes (`ok` ones are counted in the summary line).
pub fn text(r: &Value) -> String {
    let mut out = format!("host:        {} ({})\n", s(&r["os"]).replace("mac_os", "macOS"), s(&r["arch"]));
    if r["os"] == json!("mac_os") {
        let c = &r["chip"];
        let family = match c["family"].as_str() {
            Some("apple_silicon") => "Apple silicon",
            Some("intel") => "Intel",
            _ => "not a Mac",
        };
        out.push_str(&format!("chip:        {} ({}), {family}", s(&c["cpu"]), s(&c["model"])));
        if c["translated"] == json!(true) {
            out.push_str(", this simee runs under Rosetta");
        }
        out.push_str(&format!("\nmacOS:       {} ({})\n", s(&r["macos"]["version"]), s(&r["macos"]["build"])));
        let x = &r["xcode"];
        match (&x["version"], &x["developer_dir"]) {
            (Value::String(v), dir) => {
                out.push_str(&format!("Xcode:       {v} ({}) at {} ({})\n", s(&x["build"]), s(dir), s(&x["selected_by"])))
            }
            (_, Value::String(dir)) => out.push_str(&format!("Xcode:       none: {dir} ({}) is not an Xcode\n", s(&x["selected_by"]))),
            _ => {
                out.push_str("Xcode:       none selected\n");
                if let Value::String(why) = &x["reason"] {
                    out.push_str(&format!("             {why}\n"));
                }
            }
        }
    }
    // Each Xcode a privileged step is left for (#6016).
    for x in r["xcode"]["installed"].as_array().into_iter().flatten().filter(|x| x["needs_root"] == json!(true)) {
        let left: Vec<&str> = [("license_accepted", "license not accepted"), ("first_launch_done", "first launch not done")]
            .into_iter()
            .filter(|(k, _)| x[*k] == json!(false))
            .map(|(_, what)| what)
            .collect();
        out.push_str(&format!("             {} needs root once ({}): `simee tooling xcode prepare`\n", s(&x["app"]), left.join(", ")));
    }
    out.push_str(&hypervisor(r));
    if let Some(health) = r["health"].as_object() {
        out.push_str(&format!(
            "health:      thermal {}, power {}, {} ({})\n",
            s(&health["thermal_state"]),
            s(&health["power"]),
            s(&health["verdict"]),
            s(&health["reason"])
        ));
    }
    // Only what someone set: the defaults are in docs/api.md.
    for d in r["directories"].as_array().into_iter().flatten().filter(|d| d["set_by"] != json!("default")) {
        out.push_str(&format!("{:<13}{} ({})\n", format!("{}:", s(&d["name"])), s(&d["path"]), s(&d["set_by"])));
    }
    // simee's own names for the platform's: what another shell needs to see the same devices.
    let of = |key: &str| {
        r["directories"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|d| d["set_by"] == json!(key))
            .map(|d| sim_core::shell::quote(&s(&d["path"])))
    };
    let avd = of("SIMEE_AVD_DIR").map(|p| format!(" ANDROID_AVD_HOME={p}")).unwrap_or_default();
    let sdk = of("SIMEE_ANDROID_SDK_DIR").map(|p| format!(" ANDROID_HOME={p} ANDROID_SDK_ROOT={p}")).unwrap_or_default();
    if !avd.is_empty() || !sdk.is_empty() {
        out.push_str(&format!("other tools: export{avd}{sdk}\n"));
    }
    out.push_str("features:\n");
    for f in r["features"].as_array().into_iter().flatten() {
        let on = if f["on"] == json!(true) { "on " } else { "off" };
        out.push_str(&format!("  {on}  {:<14} {}: {}\n", s(&f["id"]), s(&f["name"]), s(&f["reason"])));
    }
    let sum = &r["summary"];
    out.push_str(&format!(
        "findings:    {} ok, {} info, {} warn, {} fail{}\n",
        sum["ok"].as_u64().unwrap_or(0),
        sum["info"].as_u64().unwrap_or(0),
        sum["warn"].as_u64().unwrap_or(0),
        sum["fail"].as_u64().unwrap_or(0),
        judged(r)
    ));
    for f in r["findings"].as_array().into_iter().flatten() {
        let status = s(&f["status"]);
        if status == "ok" {
            continue;
        }
        out.push_str(&format!("  {:<4} {}: {}\n", status, s(&f["area"]), s(&f["finding"])));
        if f["fix"].is_object() {
            out.push_str(&format!("       fix: {}\n", fix_text(&f["fix"])));
        }
    }
    if r["recommended"].is_object() {
        out.push_str(&recommended(&r["recommended"]));
    }
    out
}

/// The recommended settings (`--recommend`), a row and its reason each.
fn recommended(r: &Value) -> String {
    let mut out = format!("recommended for Android on {}:\n", s(&r["host_class"]));
    let mut line = |label: &str, v: &Value| {
        if let Value::String(text) = v {
            out.push_str(&format!("  {label}{text}\n"));
        }
    };
    line(if r["supported"] == json!(false) { "boots no guest: " } else { "" }, &r["why"]);
    line("instead: ", &r["instead"]);
    if r["fix"].is_object() {
        out.push_str(&format!("  fix: {}\n", fix_text(&r["fix"])));
    }
    for row in r["settings"].as_array().into_iter().flatten() {
        let status = s(&row["status"]);
        // One entry per image goes on lines of its own.
        let value = match &row["value"] {
            Value::Null => "not known".to_owned(),
            Value::Array(items) => format!("{} images", items.len()),
            v => s(v),
        };
        out.push_str(&format!("  {status:<4} {}: {value}", s(&row["key"])));
        if !row["after_fix"].is_null() {
            out.push_str(&format!(", {} once fixed", s(&row["after_fix"])));
        }
        if row["applied_by_default"] == json!(false) {
            out.push_str(" (not applied by itself)");
        }
        let e = &row["evidence"];
        let from = if e["kind"] == json!("measured") { &e["doc"] } else { &e["from"] };
        out.push_str(&format!("\n       {}\n       {}: {}\n", s(&row["why"]), s(&e["kind"]), s(from)));
        for i in row["value"].as_array().into_iter().flatten() {
            let boots = if i["boots"] == json!(true) { "" } else { ", can't boot here" };
            out.push_str(&format!("       {}: {}{boots}\n", s(&i["image"]), s(&i["egl"])));
        }
        if let Value::String(by) = &row["overridden_by"] {
            out.push_str(&format!("       {by} decides it instead\n"));
        }
        if row["pinned"].is_object() {
            let p = &row["pinned"];
            let differs = if p["differs"] == json!(true) { ", which differs" } else { "" };
            let why = p["why"].as_str().map(|w| format!(": {w}")).unwrap_or_default();
            out.push_str(&format!("       pinned: {} in {}{differs}{why}\n", s(&p["value"]), s(&p["file"])));
        }
        if row["fix"].is_object() {
            out.push_str(&format!("       fix: {}\n", fix_text(&row["fix"])));
        }
    }
    if let Value::String(stock) = &r["stock_equivalent"] {
        out.push_str(&format!("  the SDK's emulator, nearest: {stock}\n"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(os: &str) -> Value {
        json!({
            "os": os, "arch": "x86_64",
            "chip": {"family": null, "cpu": null, "model": null, "translated": null},
            "macos": {"version": null, "build": null},
            "xcode": {"version": null, "developer_dir": null, "reason": null},
            "hypervisor": {"hv_support": null, "kvm": {"present": true, "accessible": false}, "whpx": null, "emu": "/bin/emu", "emu_entitled": null},
            "health": {"thermal_state": "nominal", "power": "AC", "verdict": "admit", "reason": "ok"},
            "features": [{"id": "android", "name": "Android emulator (emu)", "platform": "android", "on": false, "reason": "this user can't open /dev/kvm"}],
            "findings": [
                {"area": "host", "id": "android", "status": "fail", "finding": "no KVM access",
                 "fix": {"kind": "command", "command": "sudo usermod -aG kvm $USER"}},
                {"area": "android", "id": "sdk", "status": "ok", "finding": "SDK", "fix": null},
                {"area": "android", "id": "images", "status": "fail", "finding": "no image",
                 "fix": {"kind": "method", "method": "tooling_install", "params": {"api": 36}}},
                {"area": "android", "id": "x", "status": "warn", "finding": "see docs", "fix": {"kind": "doc", "doc": "docs/android.md#quick-start"}}
            ],
            "summary": {"ok": 1, "info": 0, "warn": 1, "fail": 2, "ready": false},
        })
    }

    #[test]
    fn check_tells_ready_from_not_ready_from_not_checked() {
        let code = |r: &Value| check(r).map_err(|e| e.downcast::<crate::perf_cli::CheckExit>().map(|c| (c.code, c.message)).ok());
        let mut r = report("linux");
        assert_eq!(code(&r), Err(Some((1, "simee: this host isn't ready: android, images".into()))));
        r["summary"]["ready"] = json!(true);
        assert_eq!(code(&r), Ok(()));
        // No verdict in it: `main` ends these with NOT_CHECKED.
        assert_eq!(code(&json!({"summary": {}})), Err(None));
    }

    /// #6024: the method's own rules on a Mac with Xcode ready and nothing of Android's.
    #[test]
    fn check_for_ios_passes_a_host_whose_only_failures_are_androids() {
        use sim_core::doctor::{self as core, Android, Apple, Facts};
        use sim_core::support::{Chip, Host, HostOs, Version};
        let facts = Facts {
            host: Host {
                os: Some(HostOs::MacOs),
                chip: Some(Chip::AppleSilicon),
                macos: Some(Version::new(26, 0, 0)),
                xcode: Some(Version::new(26, 6, 0)),
                hv_support: Some(true),
                ..Host::default()
            },
            arch: "aarch64".into(),
            android: Android::default(),
            apple: Some(Apple { license_accepted: Some(true), first_launch_done: Some(true), ..Apple::default() }),
            ..Facts::default()
        };
        let all = core::findings(&facts);
        let both = json!({"findings": all, "summary": core::summary(&all, None)});
        assert!(check(&both).is_err());
        let ios = core::scoped(all, sim_core::platform::Platform::Ios);
        let ios = json!({"findings": ios, "summary": core::summary(&ios, Some(sim_core::platform::Platform::Ios))});
        check(&ios).expect("ready for iOS");
        assert!(text(&ios).contains(" 0 fail for ios\n"), "{}", text(&ios));
        // --fix has nothing of Android's to run, and says so without asking.
        let mut err = Vec::new();
        let ran = run_fixes(&ios, true, &mut |_| panic!("asked"), &mut |m, _| panic!("{m} ran"), &mut err).expect("run_fixes");
        assert!(!ran && String::from_utf8_lossy(&err).contains("nothing to fix"));
        assert_eq!((params(Some("ios"), false, None), params(None, false, None)), (json!({"platform": "ios"}), json!({})));
        assert_eq!(params(None, true, None), json!({"recommend": true}));
        assert_eq!(pins_line(&json!({"project_file": "/p/simee.toml"})).as_deref(), Some("simee: settings pinned in /p/simee.toml"));
        assert_eq!((pins_line(&json!({})), pins_line(&Value::Null)), (None, None));
        let dir = sim_core::scratch::Scratch::new("simee-doctor-project");
        let file = dir.join("simee.toml");
        std::fs::write(&file, "").expect("write");
        std::fs::create_dir(dir.join("app")).expect("mkdir");
        assert_eq!(params(None, true, Some(&dir.join("app"))), json!({"recommend": true, "project_file": file}));
        assert_eq!(params(None, false, Some(&dir.join("app"))), json!({}), "pins are for the recommended settings");
    }

    fn report_with_fixes() -> Value {
        let install =
            json!({"kind": "method", "method": "tooling_install", "params": {"platform": "android", "items": ["platform-tools"]}});
        json!({"findings": [{"area": "android", "id": "sdk", "status": "fail", "finding": "no SDK", "fix": install}]})
    }

    /// Runs `run_fixes` with a fake host: `answer` to the question, `reply` to each call.
    fn fix_run(yes: bool, answer: Option<bool>, reply: Result<Value, &str>) -> (bool, Vec<(String, Value)>, String, usize) {
        let (mut calls, mut err, mut asked) = (Vec::new(), Vec::new(), 0);
        let ran = run_fixes(
            &report_with_fixes(),
            yes,
            &mut |_| {
                asked += 1;
                Ok(answer)
            },
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                reply.clone().map_err(|e| anyhow::anyhow!(e.to_owned()))
            },
            &mut err,
        )
        .expect("run_fixes");
        (ran, calls, String::from_utf8(err).expect("utf8"), asked)
    }

    #[test]
    fn fix_asks_once_then_runs_each_fix_with_confirm() {
        let (ran, calls, err, asked) = fix_run(false, Some(true), Ok(json!({"done": 1, "results": [{"status": "installed"}]})));
        assert!(ran && asked == 1, "{err}");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, "tooling_install");
        assert_eq!(calls[0].1["confirm"], json!(true));
        assert!(err.contains("sdk: 1 done: installed"), "{err}");
    }

    #[test]
    fn fix_with_yes_does_not_ask() {
        let (ran, calls, _, asked) = fix_run(true, None, Ok(json!({"done": 1, "results": []})));
        assert!(ran && asked == 0 && calls.len() == 1);
    }

    #[test]
    fn fix_declined_or_without_a_terminal_runs_nothing_and_says_so() {
        let (ran, calls, err, _) = fix_run(false, Some(false), Ok(json!({})));
        assert!(!ran && calls.is_empty() && err.contains("nothing ran"), "{err}");
        let (ran, calls, err, _) = fix_run(false, None, Ok(json!({})));
        assert!(!ran && calls.is_empty() && err.contains("no terminal") && err.contains("--yes"), "{err}");
    }

    #[test]
    fn a_refused_unconfirmed_or_failed_fix_says_why() {
        let refused = json!({"done": 0, "results": [{"status": "refused", "reason": "not enough free space"}]});
        let (_, _, err, _) = fix_run(true, None, Ok(refused));
        assert!(err.contains("0 done: refused (not enough free space)"), "{err}");
        let (_, _, err, _) = fix_run(true, None, Ok(json!({"needs_confirmation": true, "done": 0, "results": []})));
        assert!(err.contains("not run: it still needs a person's yes"), "{err}");
        let (ran, _, err, _) = fix_run(true, None, Err("offline"));
        assert!(ran && err.contains("sdk: failed: offline"), "{err}");
    }

    #[test]
    fn a_linux_report_says_kvm_and_lists_each_fix_but_not_the_ok_rows() {
        let t = text(&report("linux"));
        assert!(t.starts_with("host:        linux (x86_64)\n"), "{t}");
        assert!(!t.contains("chip:") && !t.contains("macOS:") && !t.contains("Xcode:"), "no Mac facts on Linux: {t}");
        assert!(t.contains("hypervisor:  KVM present, but this user can't open /dev/kvm; emu: /bin/emu\n"), "{t}");
        assert!(t.contains("findings:    1 ok, 0 info, 1 warn, 2 fail\n"), "{t}");
        assert!(t.contains("  fail host: no KVM access\n       fix: sudo usermod -aG kvm $USER\n"), "{t}");
        assert!(t.contains("fix: simee call tooling_install '{\"api\":36}'") && t.contains("fix: see docs/android.md#quick-start"), "{t}");
        assert!(!t.contains("SDK\n"), "ok rows are only counted: {t}");
    }

    #[test]
    fn a_mac_report_keeps_its_chip_macos_and_xcode_lines() {
        let mut r = report("mac_os");
        r["chip"] = json!({"family": "apple_silicon", "cpu": "Apple M3", "model": "Mac15,3", "translated": false});
        r["macos"] = json!({"version": "26.0", "build": "25A1"});
        r["xcode"] = json!({"version": null, "developer_dir": null, "reason": "no Xcode with SimulatorKit found"});
        r["hypervisor"] = json!({"hv_support": true, "emu": "/bin/emu", "emu_entitled": false});
        r["xcode"]["installed"] = json!([
            {"app": "/A/Xcode-26.6.0.app", "license_accepted": false, "first_launch_done": false, "needs_root": true},
            {"app": "/A/Xcode-27.2.0.app", "license_accepted": true, "first_launch_done": true, "needs_root": false},
        ]);
        let t = text(&r);
        assert!(t.contains("/A/Xcode-26.6.0.app needs root once (license not accepted, first launch not done)"), "{t}");
        assert!(!t.contains("Xcode-27.2.0.app"), "{t}");
        assert!(
            t.starts_with("host:        macOS (x86_64)\nchip:        Apple M3 (Mac15,3), Apple silicon\nmacOS:       26.0 (25A1)\n"),
            "{t}"
        );
        assert!(t.contains("Xcode:       none selected\n             no Xcode with SimulatorKit found\n"), "{t}");
        assert!(
            t.contains("hypervisor:  available (kern.hv_support 1); emu: /bin/emu, NOT signed with com.apple.security.hypervisor\n"),
            "{t}"
        );
    }

    #[test]
    fn the_recommended_settings_are_a_row_each_with_reason_evidence_and_fix() {
        let row = |key: &str, value: Value, more: Value| {
            let mut row = json!({"key": key, "value": value, "after_fix": null, "applied_by_default": true, "why": "because",
                "evidence": {"kind": "probe", "from": "ldd"}, "status": "ok", "fix": null, "overridden_by": null});
            row.as_object_mut().expect("row").extend(more.as_object().expect("more").clone());
            row
        };
        let r = json!({"host_class": "linux-x86_64-kvm-container", "supported": true, "why": null, "instead": null, "fix": null,
            "settings": [
                row("gpu", json!("swiftshader"), json!({"after_fix": "lavapipe", "status": "warn",
                    "evidence": {"kind": "measured", "doc": "docs/x.md#y"}, "fix": {"kind": "command", "command": "apt-get install -y libxshmfence1"}})),
                row("cores", json!(2), json!({"applied_by_default": false, "overridden_by": "X=1",
                    "pinned": {"value": 4, "file": "/p/simee.toml", "differs": true, "why": "because"}})),
                row("guest_egl", json!([{"image": "i28", "egl": "emulation", "boots": false}]), json!({})),
                row("devices_that_fit", Value::Null, json!({})),
            ],
            "stock_equivalent": "emulator -avd NAME"});
        let text = recommended(&r);
        for want in [
            "recommended for Android on linux-x86_64-kvm-container:\n",
            "  warn gpu: swiftshader, lavapipe once fixed\n       because\n       measured: docs/x.md#y\n",
            "apt-get install -y libxshmfence1",
            "  ok   cores: 2 (not applied by itself)\n",
            "       X=1 decides it instead\n",
            "       pinned: 4 in /p/simee.toml, which differs: because\n",
            "       i28: emulation, can't boot here\n",
            "devices_that_fit: not known\n",
            "the SDK's emulator, nearest: emulator -avd NAME\n",
        ] {
            assert!(text.contains(want), "{want:?} in\n{text}");
        }
        let none = json!({"host_class": "windows-arm64", "supported": false, "why": "no build", "instead": "a Mac", "fix": null, "settings": [],
            "stock_equivalent": null});
        assert_eq!(recommended(&none), "recommended for Android on windows-arm64:\n  boots no guest: no build\n  instead: a Mac\n");
    }
}
