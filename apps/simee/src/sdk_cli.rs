//! `simee sdk add` (#3892): adds the in-app SDK to an Android or iOS project over the `sdk_add`
//! method. Without `--apply` it prints the diff and writes nothing.

use std::io::Write;

use anyhow::{Result, bail};
use serde_json::{Value, json};

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

#[derive(clap::Subcommand)]
pub enum SdkCmd {
    /// Add the in-app SDK to the Android or iOS project at `path`: a debug-only dependency and
    /// initializer (Gradle, Package.swift or XcodeGen's project.yml). Prints the diff and changes
    /// nothing unless `--apply`; never commits; refuses a file with uncommitted changes
    Add {
        /// The project's directory (default: the current one).
        path: Option<String>,
        /// `android` or `ios`; left out, the project says which.
        #[arg(long, value_parser = ["android", "ios"])]
        platform: Option<String>,
        /// The Gradle module (`app`, `:app`) or Xcode target, when the project has several.
        #[arg(long)]
        module: Option<String>,
        /// Write the plan.
        #[arg(long)]
        apply: bool,
        /// With `--apply`: edit files that have uncommitted changes too.
        #[arg(long)]
        allow_dirty: bool,
        /// Print the method's JSON answer.
        #[arg(long)]
        json: bool,
    },
}

pub fn run(command: SdkCmd, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let SdkCmd::Add { path, platform, module, apply, allow_dirty, json } = command;
    // The server may run elsewhere: name the directory from this shell's.
    let path = std::env::current_dir()?.join(path.as_deref().unwrap_or(".")).to_string_lossy().into_owned();
    let r = call("sdk_add", json!({"path": path, "platform": platform, "module": module, "apply": apply, "allow_dirty": allow_dirty}))?;
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
    } else {
        print(&r, out)?;
    }
    match r["status"].as_str() {
        Some("choose" | "manual" | "no_project") => bail!("nothing was changed"),
        _ => Ok(()),
    }
}

fn strings(v: &Value) -> impl Iterator<Item = &str> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str)
}

fn print(r: &Value, out: &mut dyn Write) -> Result<()> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    match r["status"].as_str().unwrap_or_default() {
        "plan" | "applied" => {
            let applied = r["applied"] == true;
            writeln!(
                out,
                "{} ({}, module {})",
                if applied { "Added the SDK" } else { "Plan, nothing written (--apply writes it)" },
                text(&r["platform"]),
                text(&r["module"])
            )?;
            for c in r["changes"].as_array().into_iter().flatten() {
                write!(out, "{}", text(&c["diff"]))?;
            }
            if applied {
                for f in strings(&r["written"]) {
                    writeln!(out, "wrote {f}")?;
                }
            } else if let Some(d) = strings(&r["dirty"]).next().map(|_| strings(&r["dirty"]).collect::<Vec<_>>().join(", ")) {
                writeln!(out, "uncommitted changes in {d}: --apply refuses them unless --allow-dirty")?;
            }
            steps(&r["manual"], "Also by hand:", out)?;
            for w in strings(&r["warnings"]) {
                writeln!(out, "warning: {w}")?;
            }
        }
        "already_added" => writeln!(out, "{}", text(&r["text"]))?,
        "choose" => {
            writeln!(out, "{}: pass --module with one of {}", text(&r["reason"]), strings(&r["options"]).collect::<Vec<_>>().join(", "))?
        }
        "manual" => {
            writeln!(out, "{}", text(&r["reason"]))?;
            steps(&r["manual"], "Add by hand:", out)?;
        }
        _ => writeln!(out, "{}", text(&r["text"]))?,
    }
    Ok(())
}

fn steps(v: &Value, title: &str, out: &mut dyn Write) -> Result<()> {
    let list = v.as_array().map(Vec::as_slice).unwrap_or_default();
    if list.is_empty() {
        return Ok(());
    }
    writeln!(out, "{title}")?;
    for s in list {
        writeln!(out, "  {}: {}", s["file"].as_str().unwrap_or_default(), s["place"].as_str().unwrap_or_default())?;
        for l in strings(&s["lines"]) {
            writeln!(out, "      {l}")?;
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn shown(r: Value) -> String {
        let mut out = Vec::new();
        print(&r, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn a_plan_prints_the_diff_and_says_nothing_was_written() {
        let s = shown(json!({"status": "plan", "applied": false, "platform": "android", "module": ":app",
            "changes": [{"path": "a", "created": false, "diff": "--- a/a\n+++ b/a\n"}], "dirty": ["a"], "warnings": ["minSdk"]}));
        assert!(
            s.contains("nothing written")
                && s.contains("+++ b/a")
                && s.contains("uncommitted changes in a")
                && s.contains("warning: minSdk"),
            "{s}"
        );
    }

    #[test]
    fn manual_and_choose_say_what_to_do() {
        let s = shown(json!({"status": "manual", "reason": "odd", "manual": [{"file": "f", "place": "dependencies", "lines": ["x"]}]}));
        assert!(s.contains("odd") && s.contains("f: dependencies") && s.contains("      x"), "{s}");
        let s = shown(json!({"status": "choose", "reason": "two", "options": [":app", ":wear"]}));
        assert!(s.contains("--module") && s.contains(":app, :wear"), "{s}");
    }

    #[test]
    fn the_command_asks_the_method_with_an_absolute_path_and_exits_nonzero_when_nothing_changed() {
        let mut seen = Value::Null;
        let mut call = |m: &str, p: Value| -> Result<Value> {
            assert_eq!(m, "sdk_add");
            seen = p;
            Ok(json!({"status": "choose", "reason": "two", "options": [":app"]}))
        };
        let mut out = Vec::new();
        let cmd = SdkCmd::Add { path: None, platform: None, module: None, apply: true, allow_dirty: false, json: false };
        assert!(run(cmd, &mut call, &mut out).is_err());
        assert!(std::path::Path::new(seen["path"].as_str().unwrap()).is_absolute());
        assert_eq!(seen["apply"], true);
    }
}
