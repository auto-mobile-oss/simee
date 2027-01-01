//! `simee host-app step`, `runs` and `stop` (#5838): apps that `simee host-app APP --keep` left running in `simee serve`.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

use crate::host_app_cli::{finish, steps_from_here};

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

#[derive(clap::Args)]
pub struct StepArgs {
    /// The run, as `--keep` or `runs` named it.
    pub run: String,
    /// The steps, each as one argument: `"tap Next"` `observe` (default: one `observe`).
    pub steps: Vec<String>,
    /// How long they may take (default 120). Past it the app is ended.
    #[arg(long)]
    pub timeout_s: Option<u64>,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct RunsArgs {
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

#[derive(clap::Args)]
pub struct StopArgs {
    /// The run, as `--keep` or `runs` named it.
    pub run: String,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

pub fn step(a: StepArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let mut p = json!({"run": a.run});
    if !a.steps.is_empty() {
        p["steps"] = json!(steps_from_here(a.steps)?);
    }
    if let Some(s) = a.timeout_s {
        p["timeout_s"] = json!(s);
    }
    finish(&call("host_app", p)?, a.json, false, out)
}

pub fn runs(a: RunsArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let r = call("host_app_runs", json!({}))?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
        return Ok(());
    }
    let runs = r["runs"].as_array().map(Vec::as_slice).unwrap_or_default();
    if runs.is_empty() {
        writeln!(out, "no app is kept running: `simee host-app APP --keep` keeps one")?;
    }
    for run in runs {
        let name = run["package"].as_str().or(run["bundle_id"].as_str()).or(run["app"].as_str()).unwrap_or("?");
        let used = if run["busy"] == true { "in use".to_owned() } else { format!("unused for {} of {} s", run["unused_s"], run["idle_s"]) };
        writeln!(out, "{}  {name} ({}), pid {}, {used}", text(&run["run"]), text(&run["platform"]), run["pid"])?;
    }
    Ok(())
}

pub fn stop(a: StopArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let r = call("host_app_stop", json!({"run": a.run}))?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        writeln!(out, "{} stopped", text(&r["run"]))?;
    }
    Ok(())
}

fn text(v: &Value) -> &str {
    v.as_str().unwrap_or("?")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_go_to_the_run_with_paths_from_this_directory() {
        let mut sent = Vec::new();
        let mut out = Vec::new();
        let a = StepArgs { run: "7-1".into(), steps: vec!["tap Hi".into(), "screenshot a.png".into()], timeout_s: Some(9), json: false };
        let r = json!({"ok": true, "status": "done", "run": "7-1", "running": true, "idle_s": 300, "package": "a.b", "activity": "a.b.M", "start_ms": 5,
            "duration_ms": 3, "exact": true, "steps": [{"step": "tap Hi", "ok": true, "ms": 2, "texts": ["Ho"]}]});
        step(
            a,
            &mut |m, p| {
                sent.push((m.to_owned(), p));
                Ok(r.clone())
            },
            &mut out,
        )
        .expect("done");
        let shot = format!("screenshot {}", std::env::current_dir().expect("cwd").join("a.png").display());
        assert_eq!(sent, [("host_app".to_owned(), json!({"run": "7-1", "steps": ["tap Hi", shot], "timeout_s": 9}))]);
        let text = String::from_utf8(out).expect("utf8");
        assert_eq!(text, "ok    tap Hi [2 ms]  Ho\ndone in 3 ms, exact\n", "the start was told by the first call");
    }

    #[test]
    fn the_list_says_what_runs_and_for_how_long() {
        let said = |r: Value| {
            let mut out = Vec::new();
            runs(RunsArgs { json: false }, &mut |_, _| Ok(r.clone()), &mut out).expect("lists");
            String::from_utf8(out).expect("utf8")
        };
        assert!(said(json!({"runs": [], "most": 4})).contains("--keep"));
        let one = json!({"run": "7-1", "platform": "ios", "bundle_id": "a.b", "app": "/x.app", "pid": 9, "busy": false, "unused_s": 3, "idle_s": 300});
        let other = json!({"run": "7-2", "platform": "android", "app": "/x.apk", "pid": 8, "busy": true});
        assert_eq!(
            said(json!({"runs": [one, other], "most": 4})),
            "7-1  a.b (ios), pid 9, unused for 3 of 300 s\n7-2  /x.apk (android), pid 8, in use\n"
        );
        let mut out = Vec::new();
        stop(StopArgs { run: "7-1".into(), json: false }, &mut |_, p| Ok(json!({"run": p["run"], "stopped": true})), &mut out)
            .expect("stops");
        assert_eq!(out, b"7-1 stopped\n");
    }
}
