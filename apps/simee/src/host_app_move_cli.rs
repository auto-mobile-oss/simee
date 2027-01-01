//! `simee host-app push` and `simee host-app setup` (#6470), beside the commands for an app that stays (`host_app_runs_cli.rs`): the command line of `host_app_push` and `host_app_setup`.
//! Setup shows what is missing with its size and source, asks once before it downloads and once more for a license, and
//! never answers either for the person.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

use crate::license_cli as license;
use crate::tooling_cli::{Ask, size};

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

#[derive(clap::Subcommand)]
pub enum HostAppCmd {
    /// Put an app on an emulator or simulator and open it there, booting the device if it is off.
    Push(PushArgs),
    /// What this computer needs to run an app here: what is missing, and getting it.
    Setup(SetupArgs),
    /// Do steps in an app that `--keep` left running.
    Step(crate::host_app_runs_cli::StepArgs),
    /// The apps that `--keep` left running.
    Runs(crate::host_app_runs_cli::RunsArgs),
    /// End an app that `--keep` left running.
    Stop(crate::host_app_runs_cli::StopArgs),
}

#[derive(clap::Args)]
pub struct PushArgs {
    /// The app. Android: an `.apk` or a directory of its base and splits. iOS: the `.app` that Xcode built for the simulator.
    pub app: String,
    /// The emulator or simulator, by name or id. Without it, the devices that can take the app are listed.
    #[arg(long, value_name = "DEVICE")]
    pub to: Option<String>,
    /// Only say whether the device can take the app.
    #[arg(long)]
    pub dry_run: bool,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct SetupArgs {
    /// android or ios: the kind of app to run.
    #[arg(long, default_value = "android", value_parser = ["android", "ios"])]
    pub platform: String,
    /// iOS: the version to get, such as 26.5.
    #[arg(long)]
    pub runtime: Option<String>,
    /// Android: leave out the OpenGL renderer.
    #[arg(long)]
    pub no_renderer: bool,
    /// Only list what is missing.
    #[arg(long)]
    pub dry_run: bool,
    /// Download without asking. It doesn't accept a license.
    #[arg(long)]
    pub yes: bool,
    /// You have read and accept the Android SDK license.
    #[arg(long)]
    pub accept_android_sdk_license: bool,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

pub fn push(a: PushArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let app = std::env::current_dir()?.join(&a.app);
    let mut p = json!({"app": app.to_string_lossy()});
    if let Some(to) = &a.to {
        p["device"] = json!(to);
    }
    let lists = a.dry_run || a.to.is_none();
    if lists {
        p["dry_run"] = json!(true);
    }
    let r = call("host_app_push", p)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else if lists {
        write_devices(&r, out)?;
    } else {
        let did = match (r["booted"] == true, r["installed"] == true) {
            (true, true) => "booted, installed, opened",
            (true, false) => "booted, already installed, opened",
            (false, true) => "installed, opened",
            (false, false) => "already installed, opened",
        };
        writeln!(out, "{} on {}: {did}", text(&r["bundle_id"]), text(&r["name"]))?;
    }
    if a.to.is_none() && !a.dry_run {
        anyhow::bail!("name the device to put it on: --to DEVICE");
    }
    if let (Some(_), Some(reason)) = (&a.to, r["devices"][0]["reason"].as_str()) {
        anyhow::bail!("{reason}");
    }
    Ok(())
}

fn write_devices(r: &Value, out: &mut dyn Write) -> std::io::Result<()> {
    let app = &r["app"];
    let version = app["version"].as_str().map(|v| format!(" {v}")).unwrap_or_default();
    writeln!(out, "{}{version} ({})", text(&app["bundle_id"]), text(&app["platform"]))?;
    let devices = r["devices"].as_array().map(Vec::as_slice).unwrap_or_default();
    if devices.is_empty() {
        return writeln!(out, "no {} device here: `simee create` makes one", text(&app["platform"]));
    }
    for d in devices {
        let can = d["reason"].as_str().map_or_else(|| "can take it".to_owned(), |why| format!("can't: {why}"));
        writeln!(out, "  {} ({}): {can}", text(&d["name"]), text(&d["state"]).to_lowercase())?;
    }
    Ok(())
}

pub fn setup(a: SetupArgs, call: Call<'_>, out: &mut dyn Write, err: &mut dyn Write, ask: Ask<'_>) -> Result<()> {
    let mut p = json!({"platform": a.platform, "dry_run": true});
    if let Some(r) = &a.runtime {
        p["runtime"] = json!(r);
    }
    if a.no_renderer {
        p["renderer"] = json!(false);
    }
    license::param(&mut p, a.accept_android_sdk_license);
    let plan = call("host_app_setup", p.clone())?;
    if a.dry_run || plan["supported"] != true {
        return finish(&plan, a.json, a.dry_run, out);
    }
    let gets = items(&plan, |i| matches!(i["status"].as_str(), Some("would_install" | "needs_confirmation" | "needs_license")));
    // What only the person can install comes first: the downloads are no use without it.
    if !items(&plan, |i| i["status"] == "needs_action").is_empty() {
        return finish(&plan, a.json, false, out);
    }
    if !gets.is_empty() {
        let lines: Vec<String> = gets.iter().map(|i| line(i)).collect();
        if a.yes {
            writeln!(err, "{}", lines.join("\n"))?;
        } else {
            match ask(&format!("{}\nDownload and install this?", lines.join("\n")))? {
                Some(true) => {}
                Some(false) => anyhow::bail!("nothing was downloaded"),
                None => anyhow::bail!("{}\ndownloading this needs a person's yes: run it in a terminal, or pass --yes", lines.join("\n")),
            }
        }
        p["confirm"] = json!(true);
        if p["accept_android_sdk_license"] != true {
            let mut terms: Vec<String> = Vec::new();
            for i in &gets {
                let l = &i["license"];
                let line = format!("{}: {}", text(&l["title"]), text(&l["url"]));
                if l.is_object() && !terms.contains(&line) {
                    terms.push(line);
                }
            }
            if license::ask_lines(&terms, a.yes, ask)? {
                p["accept_android_sdk_license"] = json!(true);
            }
        }
    }
    p["dry_run"] = json!(false);
    let done = call("host_app_setup", p)?;
    finish(&done, a.json, false, out)
}

/// Prints the answer. Only a dry run succeeds with something missing.
fn finish(r: &Value, as_json: bool, dry_run: bool, out: &mut dyn Write) -> Result<()> {
    if as_json {
        writeln!(out, "{}", serde_json::to_string_pretty(r)?)?;
    } else {
        for i in items(r, |_| true) {
            writeln!(out, "{}", line(i))?;
        }
        if r["ready"] == true {
            writeln!(out, "ready: an {} app can run here", text(&r["platform"]))?;
        }
    }
    if r["supported"] != true {
        anyhow::bail!("this computer can't run an app this way: {}", text(&r["reason"]));
    }
    if r["ready"] != true && !dry_run {
        anyhow::bail!("not ready: see what is missing above");
    }
    Ok(())
}

fn items(r: &Value, keep: impl Fn(&Value) -> bool) -> Vec<&Value> {
    r["items"].as_array().into_iter().flatten().filter(|i| keep(i)).collect()
}

/// `Android 36 system image: to download, 1.6 GB, from dl.google.com`.
fn line(i: &Value) -> String {
    let status = match i["status"].as_str().unwrap_or("?") {
        "have" => "there",
        "would_install" | "needs_confirmation" => "to download",
        "needs_license" => "to download, its license needs your acceptance",
        "would_make" => "made here",
        "needs_action" => "for you to install",
        "waits" => "waits for the rest",
        other => other,
    };
    let mut s = format!("{}: {status}", text(&i["name"]));
    if let Some(bytes) = i["archive_bytes"].as_u64() {
        s += &format!(", {}", size(bytes));
    } else if let Some(bytes) = i["archive_bytes_at_most"].as_u64() {
        s += &format!(", at most {}", size(bytes));
    }
    if let Some(from) = i["source"].as_str() {
        s += &format!(", from {from}");
    }
    let there = matches!(i["status"].as_str(), Some("have" | "installed" | "made"));
    if i["optional"] == true && !there {
        s += " (optional)";
    }
    if let Some(action) = i["action"].as_str().filter(|_| !there) {
        s += &format!("\n    {action}");
    } else if let Some(why) = i["reason"].as_str().filter(|_| matches!(i["status"].as_str(), Some("failed" | "skipped" | "held"))) {
        s += &format!("\n    {why}");
    }
    s
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(flatten)]
        host_app: crate::host_app_cli::HostAppArgs,
    }

    #[test]
    fn push_and_setup_are_commands_and_a_path_is_still_an_app() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["host-app"], args].concat()).map(|c| c.host_app);
        let run = parse(&["app.apk", "--step", "observe"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(run.command.is_none() && run.app.as_deref() == Some("app.apk"));
        assert!(parse(&["./push"]).unwrap_or_else(|e| panic!("{e}")).command.is_none(), "a file with a command's name");
        let to = parse(&["push", "app.apk", "--to", "Pixel 9"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(to.command, Some(HostAppCmd::Push(p)) if p.to.as_deref() == Some("Pixel 9")));
        let setup = parse(&["setup", "--platform", "ios", "--dry-run"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(setup.command, Some(HostAppCmd::Setup(s)) if s.platform == "ios" && s.dry_run));
        let step = parse(&["step", "7-1", "tap Hi", "observe"]).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(step.command, Some(HostAppCmd::Step(s)) if s.run == "7-1" && s.steps == ["tap Hi", "observe"]));
        assert!(matches!(parse(&["runs"]).map(|r| r.command), Ok(Some(HostAppCmd::Runs(_)))));
        assert!(matches!(parse(&["stop", "7-1"]).map(|r| r.command), Ok(Some(HostAppCmd::Stop(s))) if s.run == "7-1"));
        assert!(parse(&["app.apk", "--idle-s", "9"]).is_err(), "only with --keep");
        assert!(parse(&[]).is_err() && parse(&["setup", "--platform", "windows"]).is_err());
    }

    fn pushed(to: Option<&str>, answer: &Value) -> (Result<()>, String, Value) {
        let (mut out, mut sent) = (Vec::new(), Value::Null);
        let a = PushArgs { app: "app.apk".into(), to: to.map(str::to_owned), dry_run: false, json: false };
        let r = push(
            a,
            &mut |_, p| {
                sent = p;
                Ok(answer.clone())
            },
            &mut out,
        );
        (r, String::from_utf8(out).expect("utf8"), sent)
    }

    #[test]
    fn a_push_says_what_it_did() {
        let r = json!({"bundle_id": "a.b", "name": "Pixel 9", "booted": true, "installed": false});
        let (done, out, sent) = pushed(Some("Pixel 9"), &r);
        done.expect("pushes");
        assert_eq!(out, "a.b on Pixel 9: booted, already installed, opened\n");
        assert_eq!(sent, json!({"app": std::env::current_dir().expect("cwd").join("app.apk"), "device": "Pixel 9"}));
    }

    #[test]
    fn a_push_to_nowhere_lists_the_devices_and_fails() {
        let r = json!({"dry_run": true, "app": {"platform": "android", "bundle_id": "a.b", "version": "1.2"}, "devices": [
            {"device": "p", "name": "Pixel 9", "state": "Shutdown", "supported": true},
            {"device": "o", "name": "Old", "state": "Booted", "supported": false, "reason": "too old"}]});
        let (done, out, sent) = pushed(None, &r);
        assert!(done.expect_err("no device").to_string().contains("--to DEVICE"));
        assert_eq!(out, "a.b 1.2 (android)\n  Pixel 9 (shutdown): can take it\n  Old (booted): can't: too old\n");
        assert_eq!(sent["dry_run"], true);
    }

    const IMAGE: &str = "Android 36 system image: to download, 1.6 GB, from dl.google.com";

    /// Runs setup over a host that lacks the system image; the calls made, the questions asked, and how it ended.
    fn set_up(a: SetupArgs, says: Option<bool>) -> (Result<()>, Vec<Value>, Vec<String>, String) {
        let image = |status: &str| {
            json!({"id": "system-image", "name": "Android 36 system image", "status": status, "archive_bytes": 1_600_000_000_u64,
                "source": "dl.google.com", "license": {"title": "L", "url": "https://l"}})
        };
        let (mut calls, mut asked, mut out) = (Vec::new(), Vec::new(), Vec::new());
        let r = setup(
            a,
            &mut |_, p| {
                let dry = p["dry_run"] == true;
                calls.push(p);
                let status = if dry { "would_install" } else { "installed" };
                Ok(json!({"platform": "android", "supported": true, "ready": !dry, "items": [image(status)]}))
            },
            &mut out,
            &mut Vec::new(),
            &mut |q: &str| {
                asked.push(q.to_owned());
                Ok(says)
            },
        );
        (r, calls, asked, String::from_utf8(out).expect("utf8"))
    }

    fn args() -> SetupArgs {
        SetupArgs {
            platform: "android".into(),
            runtime: None,
            no_renderer: false,
            dry_run: false,
            yes: false,
            accept_android_sdk_license: false,
            json: false,
        }
    }

    #[test]
    fn a_person_says_yes_to_the_download_and_then_to_the_license() {
        let (r, calls, asked, out) = set_up(args(), Some(true));
        r.expect("sets up");
        assert!(asked.len() == 2 && asked[0].starts_with(IMAGE) && asked[1].contains("L: https://l"), "{asked:?}");
        assert_eq!(calls[1], json!({"platform": "android", "dry_run": false, "confirm": true, "accept_android_sdk_license": true}));
        assert!(out.ends_with("ready: an android app can run here\n"), "{out}");
    }

    #[test]
    fn a_no_or_no_terminal_downloads_nothing() {
        for (says, why) in [(Some(false), "nothing was downloaded"), (None, "--yes")] {
            let (r, calls, _, _) = set_up(args(), says);
            assert!(r.expect_err(why).to_string().contains(why));
            assert_eq!(calls.len(), 1, "only the dry run");
        }
    }

    #[test]
    fn yes_doesnt_accept_a_license() {
        let (r, calls, asked, _) = set_up(SetupArgs { yes: true, ..args() }, Some(true));
        assert!(r.expect_err("license").to_string().contains("--accept-android-sdk-license"));
        assert!(calls.len() == 1 && asked.is_empty());
        let (r, calls, asked, _) = set_up(SetupArgs { yes: true, accept_android_sdk_license: true, ..args() }, None);
        r.expect("both were given");
        assert!(calls.len() == 2 && asked.is_empty());
    }

    #[test]
    fn a_dry_run_lists_and_an_unsupported_computer_says_why() {
        let (r, calls, asked, out) = set_up(SetupArgs { dry_run: true, ..args() }, None);
        r.expect("lists");
        assert!(calls.len() == 1 && asked.is_empty());
        assert_eq!(out, format!("{IMAGE}\n"));
        let mut out = Vec::new();
        let no = |_: &str, _: Value| Ok(json!({"platform": "ios", "supported": false, "reason": "it needs a Mac", "items": []}));
        let e = setup(args(), &mut { no }, &mut out, &mut Vec::new(), &mut |_: &str| panic!("asked")).expect_err("unsupported");
        assert!(e.to_string().contains("it needs a Mac"));
    }

    #[test]
    fn what_only_a_person_can_install_stops_before_a_download() {
        let plan = json!({"platform": "android", "supported": true, "ready": false, "items": [
            {"id": "c-compiler", "name": "C compiler", "status": "needs_action", "action": "xcode-select --install"},
            {"id": "host-art", "name": "Runtime", "status": "would_install", "archive_bytes": 20_000_000}]});
        let mut out = Vec::new();
        let r = setup(args(), &mut |_, _| Ok(plan.clone()), &mut out, &mut Vec::new(), &mut |_: &str| panic!("asked"));
        r.expect_err("not ready");
        let out = String::from_utf8(out).expect("utf8");
        assert!(out.contains("C compiler: for you to install\n    xcode-select --install\n"), "{out}");
    }
}
