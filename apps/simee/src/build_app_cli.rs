//! `simee build-app` (#4784): the `build_app` method's flags. Prints the artifact's path alone on stdout, so
//! `simee install <device> "$(simee build-app ...)"` works; a failed build's errors go to stderr.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

#[derive(clap::Args)]
pub struct BuildAppArgs {
    /// The project's directory, or its .xcodeproj or .xcworkspace.
    #[arg(default_value = ".")]
    pub project: String,
    /// xcode, gradle or bazel (default: the one the options or the directory show).
    #[arg(long)]
    pub tool: Option<String>,
    /// ios, tvos, watchos, visionos or android.
    #[arg(long)]
    pub target_os: Option<String>,
    /// Xcode's build configuration (default Debug), or Bazel's `--config`.
    #[arg(long)]
    pub configuration: Option<String>,
    /// Xcode: the scheme to build.
    #[arg(long)]
    pub scheme: Option<String>,
    /// Xcode: build for the simulator with this UDID (default: any).
    #[arg(long)]
    pub simulator: Option<String>,
    /// Xcode: the derived data directory (default `build/SimeeDerivedData` beside the project).
    #[arg(long)]
    pub derived_data: Option<String>,
    /// Gradle: the app's module (default `app`).
    #[arg(long)]
    pub module: Option<String>,
    /// Gradle: the build variant (default `debug`).
    #[arg(long)]
    pub variant: Option<String>,
    /// Bazel: the app's label, `//app:app`.
    #[arg(long)]
    pub target: Option<String>,
    /// How long the build may take (default 1200).
    #[arg(long)]
    pub timeout_s: Option<u64>,
    /// Print the method's JSON answer.
    #[arg(long)]
    pub json: bool,
}

/// The method's parameters from the flags: paths are named from this shell's directory.
fn params(a: &BuildAppArgs) -> Result<Value> {
    let cwd = std::env::current_dir()?;
    let abs = |p: &str| cwd.join(p).to_string_lossy().into_owned();
    let mut p = json!({"project": abs(&a.project)});
    let named = [
        ("tool", &a.tool),
        ("target_os", &a.target_os),
        ("configuration", &a.configuration),
        ("scheme", &a.scheme),
        ("simulator", &a.simulator),
        ("module", &a.module),
        ("variant", &a.variant),
        ("target", &a.target),
    ];
    for (k, v) in named {
        if let Some(v) = v {
            p[k] = json!(v);
        }
    }
    if let Some(d) = &a.derived_data {
        p["derived_data"] = json!(abs(d));
    }
    if let Some(t) = a.timeout_s {
        p["timeout_s"] = json!(t);
    }
    Ok(p)
}

pub fn run(a: &BuildAppArgs, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write, err: &mut dyn Write) -> Result<()> {
    let r = call("build_app", params(a)?)?;
    if a.json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        for e in r["errors"].as_array().into_iter().flatten() {
            writeln!(err, "{}", e.as_str().unwrap_or_default())?;
        }
        if let Some(app) = r["artifact"].as_str() {
            writeln!(out, "{app}")?;
        }
    }
    if r["built"] == json!(true) { Ok(()) } else { anyhow::bail!("{}", r["failure"].as_str().unwrap_or("the build left no app")) }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        a: BuildAppArgs,
    }

    #[test]
    fn the_flags_become_parameters_and_the_path_is_all_that_is_printed() {
        // Absolute on this host, so sent as given: on Windows `/p` has no drive and gets the current one (#5016).
        let (project, dd) = if cfg!(windows) { ("C:/p", "C:/dd") } else { ("/p", "/dd") };
        let a = Cli::parse_from(["t", project, "--scheme", "App", "--derived-data", dd, "--timeout-s", "9"]).a;
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut built = |m: &str, p: Value| {
            assert_eq!((m, p), ("build_app", json!({"project": project, "scheme": "App", "derived_data": dd, "timeout_s": 9})));
            Ok(json!({"built": true, "artifact": "/dd/App.app"}))
        };
        run(&a, &mut built, &mut out, &mut err).unwrap();
        assert_eq!((String::from_utf8(out).unwrap().as_str(), err.len()), ("/dd/App.app\n", 0));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let mut failed =
            |_: &str, _: Value| Ok(json!({"built": false, "errors": ["a.swift:1: error: x"], "failure": "the build failed: x"}));
        let e = run(&a, &mut failed, &mut out, &mut err).unwrap_err().to_string();
        assert_eq!((e.as_str(), out.len(), String::from_utf8(err).unwrap().as_str()), ("the build failed: x", 0, "a.swift:1: error: x\n"));
    }
}
