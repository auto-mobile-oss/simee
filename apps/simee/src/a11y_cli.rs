//! `simee a11y` (#671): a device's accessibility tree over the `a11y_tree` and `a11y_element`
//! methods, and `audit` (#672) over `a11y_audit` (docs/api.md); `--backend` picks the reader (#2746, #5160). Text output is one line per element, indented by depth, in reading order.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

#[derive(clap::Subcommand)]
pub enum A11yCmd {
    /// The screen's accessibility tree: role, label, value, bounds (screen pixels, what `tap`
    /// takes) and state of each element, in reading order
    Tree {
        /// A UDID, AVD name or `booted`.
        device: String,
        /// A list in reading order instead of an indented tree.
        #[arg(long)]
        flat: bool,
        /// Only controls and the elements that lead to them.
        #[arg(long)]
        interactive_only: bool,
        /// Most elements to print; deeper ones are left out first (default 2000).
        #[arg(long)]
        max_nodes: Option<u64>,
        /// Android: only this package's windows.
        #[arg(long)]
        app: Option<String>,
        /// Which reader: `native` (observe's), `stock` (Android: `uiautomator dump`; iOS: the host's
        /// accessibility translator) or `auto` (Android: stock unless observe's runs; iOS: native, else stock).
        #[arg(long)]
        backend: Option<String>,
        /// The method's answer as is.
        #[arg(long)]
        json: bool,
    },
    /// WCAG rules over the screen's tree and screenshot: missing labels, small touch targets,
    /// unlabeled inputs and low contrast per element. Exits 1 when the run fails (any error, or
    /// with `--baseline` and `--compare` any new finding)
    Audit {
        device: String,
        /// Only these rules (repeat the flag): `missing-content-description`,
        /// `touch-target-too-small`, `unlabeled-form-input`, `insufficient-contrast`,
        /// `duplicate-label`, `missing-heading`, `focus-order`.
        #[arg(long = "rule")]
        rules: Vec<String>,
        /// A baseline's name, in simee's state directory.
        #[arg(long)]
        baseline: Option<String>,
        /// Save this run's findings as the baseline (it passes).
        #[arg(long, requires = "baseline", conflicts_with = "compare")]
        record: bool,
        /// Report only what is new since the baseline (the default with `--baseline`).
        #[arg(long, requires = "baseline")]
        compare: bool,
        /// What fails the run: `error` (the default), `warning` or `never`.
        #[arg(long)]
        fail_on: Option<String>,
        /// The contrast level: `aa` (1.4.3, the default) or `aaa` (1.4.6).
        #[arg(long)]
        level: Option<String>,
        /// Audit only the elements that overlap this screen box in pixels: `x,y,width,height`.
        #[arg(long, value_parser = parse_region)]
        region: Option<Value>,
        /// Android: only this package's windows.
        #[arg(long)]
        app: Option<String>,
        /// Which reader, as `tree`'s: `native`, `stock` or `auto`.
        #[arg(long)]
        backend: Option<String>,
        /// Android: audit the software keyboard's keys too (left out by default).
        #[arg(long)]
        include_keyboard: bool,
        /// The method's answer as is.
        #[arg(long)]
        json: bool,
    },
    /// The deepest element at a screen pixel and its ancestors
    Element {
        device: String,
        x: i64,
        y: i64,
        /// Which reader: `native` (observe's), `stock` (Android: `uiautomator dump`; iOS: the host's
        /// accessibility translator) or `auto` (Android: stock unless observe's runs; iOS: native, else stock).
        #[arg(long)]
        backend: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// One element as a line: `button "Save" [60,470 144x144] enabled focused actions=click id=0.0.1`.
fn line(n: &Value) -> String {
    let mut s = n["role"].as_str().unwrap_or("?").to_owned();
    for (key, name) in [("label", ""), ("value", "value="), ("hint", "hint="), ("identifier", "id=")] {
        if let Some(v) = n[key].as_str() {
            s.push_str(&format!(" {name}{v:?}"));
        }
    }
    let b = &n["bounds"];
    if b.is_object() {
        s.push_str(&format!(" [{},{} {}x{}]", b["x"], b["y"], b["width"], b["height"]));
    }
    if n["enabled"].as_bool() == Some(false) {
        s.push_str(" disabled");
    }
    for key in ["focusable", "focused", "selected", "checked", "heading"] {
        if n[key].as_bool() == Some(true) {
            s.push_str(&format!(" {key}"));
        }
    }
    if n["checked"].as_bool() == Some(false) {
        s.push_str(" unchecked");
    }
    if let Some(a) = n["actions"].as_array().filter(|a| !a.is_empty()) {
        let names: Vec<&str> = a.iter().filter_map(Value::as_str).collect();
        s.push_str(&format!(" actions={}", names.join(",")));
    }
    s
}

fn tree_lines(n: &Value, depth: usize, out: &mut dyn Write) -> Result<()> {
    writeln!(out, "{}{}", "  ".repeat(depth), line(n))?;
    for c in n["children"].as_array().into_iter().flatten() {
        tree_lines(c, depth + 1, out)?;
    }
    Ok(())
}

/// One line per finding (new ones first under a baseline), the fixed ones, then the notes.
fn audit_lines(r: &Value, out: &mut dyn Write) -> Result<()> {
    let diff = &r["baseline_diff"];
    let new: Vec<&str> = diff["new"].as_array().into_iter().flatten().filter_map(|f| f["fingerprint"].as_str()).collect();
    for f in r["findings"].as_array().into_iter().flatten() {
        let mark = if !diff.is_object() {
            ""
        } else if f["fingerprint"].as_str().is_some_and(|p| new.contains(&p)) {
            "new "
        } else {
            "known "
        };
        writeln!(
            out,
            "{mark}{} {} {} {}: {}",
            f["severity"].as_str().unwrap_or("?"),
            f["rule"].as_str().unwrap_or("?"),
            f["criterion"].as_str().unwrap_or("?"),
            f["node"].as_str().unwrap_or("?"),
            f["message"].as_str().unwrap_or("")
        )?;
    }
    for f in diff["fixed"].as_array().into_iter().flatten() {
        writeln!(
            out,
            "fixed {} {}: {}",
            f["rule"].as_str().unwrap_or("?"),
            f["node"].as_str().unwrap_or("?"),
            f["message"].as_str().unwrap_or("")
        )?;
    }
    for n in r["not_evaluated"].as_array().into_iter().flatten() {
        writeln!(out, "not evaluated {}: {}", n["rule"].as_str().unwrap_or("?"), n["reason"].as_str().unwrap_or(""))?;
    }
    if let Some(t) = r["truncated"]["omitted"].as_u64() {
        writeln!(out, "{t} more finding(s) not listed")?;
    }
    if diff.is_object() {
        writeln!(
            out,
            "{} new, {} fixed, {} unchanged since baseline {}",
            diff["new"].as_array().map_or(0, Vec::len),
            diff["fixed"].as_array().map_or(0, Vec::len),
            diff["unchanged"],
            r["baseline"]["name"].as_str().unwrap_or("?")
        )?;
    } else if let Some(b) = r["baseline"]["name"].as_str() {
        writeln!(out, "recorded baseline {b}")?;
    }
    writeln!(out, "{} via {}", if r["passed"].as_bool() == Some(true) { "passed" } else { "failed" }, r["source"].as_str().unwrap_or("?"))?;
    Ok(())
}

pub fn run(command: A11yCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    match command {
        A11yCmd::Tree { device, flat, interactive_only, max_nodes, app, backend, json } => {
            let mut params = json!({"device": device, "flat": flat, "interactive_only": interactive_only});
            if let Some(n) = max_nodes {
                params["max_nodes"] = json!(n);
            }
            if let Some(app) = app {
                params["app"] = json!(app);
            }
            if let Some(backend) = backend {
                params["backend"] = json!(backend);
            }
            let r = call("a11y_tree", params)?;
            if json {
                return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
            }
            if flat {
                for e in r["elements"].as_array().into_iter().flatten() {
                    writeln!(out, "{} {}", e["id"].as_str().unwrap_or("?"), line(e))?;
                }
            } else {
                tree_lines(&r["tree"], 0, out)?;
            }
            let truncated = r["truncated"].as_u64().unwrap_or(0);
            let note = if truncated > 0 { format!(", {truncated} deeper left out (--max-nodes)") } else { String::new() };
            writeln!(out, "{} elements via {} in {} ms{note}", r["nodes"], r["source"].as_str().unwrap_or("?"), r["read_ms"])?;
        }
        A11yCmd::Audit { device, rules, baseline, record, compare: _, fail_on, level, region, app, backend, include_keyboard, json } => {
            let mut params = json!({"device": device});
            if !rules.is_empty() {
                params["rules"] = json!(rules);
            }
            for (key, value) in [("baseline", baseline), ("fail_on", fail_on), ("level", level), ("app", app), ("backend", backend)] {
                if let Some(v) = value {
                    params[key] = json!(v);
                }
            }
            if let Some(r) = region {
                params["region"] = r;
            }
            if record {
                params["mode"] = json!("record");
            }
            if include_keyboard {
                params["include_keyboard"] = json!(true);
            }
            let r = call("a11y_audit", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                audit_lines(&r, out)?;
            }
            if r["passed"].as_bool() != Some(true) {
                let shown = if r["baseline_diff"].is_object() { &r["baseline_diff"]["new"] } else { &r["findings"] };
                let n = shown.as_array().map_or(0, Vec::len);
                let what = if r["baseline_diff"].is_object() { "new finding(s)" } else { "finding(s)" };
                return Err(crate::perf_cli::CheckExit { code: 1, message: format!("audit failed: {n} {what}") }.into());
            }
        }
        A11yCmd::Element { device, x, y, backend, json } => {
            let mut params = json!({"device": device, "x": x, "y": y});
            if let Some(backend) = backend {
                params["backend"] = json!(backend);
            }
            let r = call("a11y_element", params)?;
            if json {
                return Ok(writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?);
            }
            if r["element"].is_null() {
                writeln!(out, "no element at {x},{y}")?;
                return Ok(());
            }
            for a in r["ancestors"].as_array().into_iter().flatten() {
                writeln!(out, "in {}", line(a))?;
            }
            writeln!(out, "{}", line(&r["element"]))?;
            writeln!(out, "tap at {},{}", r["center"]["x"], r["center"]["y"])?;
        }
    }
    Ok(())
}

/// `x,y,width,height` as the method's `region`.
fn parse_region(s: &str) -> Result<Value, String> {
    let n: Vec<i64> = s
        .split(',')
        .map(|p| p.trim().parse::<i64>().map_err(|_| format!("`{s}`: expected x,y,width,height as whole numbers")))
        .collect::<Result<_, _>>()?;
    match n[..] {
        [x, y, width, height] => Ok(json!({"x": x, "y": y, "width": width, "height": height})),
        _ => Err(format!("`{s}`: expected x,y,width,height")),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::*;

    #[derive(clap::Parser)]
    struct Wrap {
        #[command(subcommand)]
        cmd: A11yCmd,
    }

    fn run_with(args: &[&str], answer: Value) -> (String, Vec<(String, Value)>) {
        let cmd = Wrap::try_parse_from(std::iter::once("a11y").chain(args.iter().copied())).expect("args").cmd;
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(answer.clone())
            },
            &mut out,
        )
        .expect("run");
        (String::from_utf8(out).expect("utf8"), calls)
    }

    fn tree() -> Value {
        json!({"source": "ax", "read_ms": 9, "nodes": 2, "truncated": 3, "tree": {
            "id": "0", "role": "application", "label": "App", "bounds": {"x": 0, "y": 0, "width": 10, "height": 20}, "enabled": true, "actions": [],
            "children": [{"id": "0.0", "role": "switch", "label": "Wi-Fi", "checked": false, "enabled": false, "actions": ["press"],
                          "bounds": {"x": 1, "y": 2, "width": 3, "height": 4}}]}})
    }

    #[test]
    fn tree_prints_an_indented_line_per_element_and_the_cost() {
        let (out, calls) = run_with(&["tree", "booted", "--max-nodes", "5"], tree());
        assert_eq!(calls[0].1, json!({"device": "booted", "flat": false, "interactive_only": false, "max_nodes": 5}));
        assert_eq!(
            out,
            "application \"App\" [0,0 10x20]\n  switch \"Wi-Fi\" [1,2 3x4] disabled unchecked actions=press\n\
             2 elements via ax in 9 ms, 3 deeper left out (--max-nodes)\n"
        );
    }

    #[test]
    fn flat_and_app_go_to_the_method_and_each_line_leads_with_its_id() {
        let answer = json!({"source": "uiautomator", "read_ms": 1900, "nodes": 1, "truncated": 0,
                            "elements": [{"id": "0.2", "role": "button", "label": "OK", "actions": ["click"]}]});
        let (out, calls) = run_with(&["tree", "pixel", "--flat", "--interactive-only", "--app", "a.b"], answer);
        assert_eq!(calls[0].1, json!({"device": "pixel", "flat": true, "interactive_only": true, "app": "a.b"}));
        assert!(out.starts_with("0.2 button \"OK\" actions=click\n1 elements via uiautomator in 1900 ms"), "{out}");
    }

    #[test]
    fn element_prints_the_ancestors_and_where_to_tap() {
        let answer =
            json!({"element": {"role": "button", "label": "S"}, "ancestors": [{"role": "application"}], "center": {"x": 285, "y": 555}});
        let (out, _) = run_with(&["element", "booted", "290", "560"], answer);
        assert_eq!(out, "in application\nbutton \"S\"\ntap at 285,555\n");
        let (out, _) = run_with(&["element", "booted", "1", "2"], json!({"element": null, "ancestors": []}));
        assert_eq!(out, "no element at 1,2\n");
    }

    /// iOS reads through observe's in-device helper by default (#2746); `--backend stock` asks for
    /// the host's accessibility translator, and the summary line says which read it.
    #[test]
    fn backend_goes_to_both_methods() {
        let (out, calls) = run_with(&["tree", "booted", "--backend", "stock"], tree());
        assert_eq!(calls[0].1, json!({"device": "booted", "flat": false, "interactive_only": false, "backend": "stock"}));
        assert!(out.ends_with("2 elements via ax in 9 ms, 3 deeper left out (--max-nodes)\n"), "{out}");
        let (_, calls) = run_with(&["element", "booted", "1", "2", "--backend", "native"], json!({"element": null, "ancestors": []}));
        assert_eq!(calls[0].1, json!({"device": "booted", "x": 1, "y": 2, "backend": "native"}));
    }

    fn audit_answer() -> Value {
        json!({"source": "fake", "passed": false, "findings": [
            {"severity": "error", "rule": "missing-content-description", "criterion": "1.1.1", "node": "0.2", "message": "no label", "fingerprint": "aa"},
            {"severity": "warning", "rule": "touch-target-too-small", "criterion": "2.5.5", "node": "0.3", "message": "small", "fingerprint": "bb"}],
            "not_evaluated": []})
    }

    #[test]
    fn audit_sends_include_keyboard_only_when_asked() {
        for (args, want) in [(&["a11y", "audit", "booted"][..], false), (&["a11y", "audit", "booted", "--include-keyboard"][..], true)] {
            let cmd = Wrap::try_parse_from(args).expect("args").cmd;
            let mut sent = Value::Null;
            let _ = run(
                cmd,
                &mut |_, p| {
                    Ok({
                        sent = p;
                        audit_answer()
                    })
                },
                &mut Vec::new(),
            );
            assert_eq!(sent.get("include_keyboard").is_some(), want, "{sent}");
        }
    }

    #[test]
    fn audit_sends_its_flags_and_prints_each_finding_then_exits_1_when_it_fails() {
        let cmd = Wrap::try_parse_from([
            "a11y",
            "audit",
            "booted",
            "--rule",
            "insufficient-contrast",
            "--baseline",
            "home",
            "--record",
            "--fail-on",
            "never",
            "--level",
            "aaa",
            "--region",
            "0,10,200,300",
        ])
        .expect("args")
        .cmd;
        let mut sent = Value::Null;
        let mut out = Vec::new();
        let e = run(
            cmd,
            &mut |_, p| {
                Ok({
                    sent = p;
                    audit_answer()
                })
            },
            &mut out,
        )
        .expect_err("failed run");
        assert_eq!(
            sent,
            json!({"device": "booted", "rules": ["insufficient-contrast"], "baseline": "home", "fail_on": "never", "level": "aaa", "region": {"x": 0, "y": 10, "width": 200, "height": 300}, "mode": "record"})
        );
        let exit = e.downcast_ref::<crate::perf_cli::CheckExit>().expect("exit");
        assert_eq!((exit.code, exit.message.as_str()), (1, "audit failed: 2 finding(s)"));
        let out = String::from_utf8(out).expect("utf8");
        assert!(
            out.starts_with("error missing-content-description 1.1.1 0.2: no label\nwarning touch-target-too-small 2.5.5 0.3: small\n"),
            "{out}"
        );
        assert!(out.ends_with("failed via fake\n"), "{out}");
    }

    #[test]
    fn a_compare_marks_new_findings_and_a_pass_exits_0() {
        let mut answer = audit_answer();
        answer["passed"] = json!(true);
        answer["baseline"] = json!({"name": "home", "mode": "compare"});
        answer["baseline_diff"] =
            json!({"new": [], "fixed": [{"rule": "unlabeled-form-input", "node": "0.4", "message": "gone"}], "unchanged": 2});
        let (out, calls) = run_with(&["audit", "booted", "--baseline", "home", "--compare"], answer);
        assert_eq!(calls[0].1, json!({"device": "booted", "baseline": "home"}));
        assert!(out.starts_with("known error missing-content-description"), "{out}");
        assert!(out.contains("fixed unlabeled-form-input 0.4: gone\n"), "{out}");
        assert!(out.ends_with("0 new, 1 fixed, 2 unchanged since baseline home\npassed via fake\n"), "{out}");
    }

    #[test]
    fn record_and_compare_need_a_baseline_and_exclude_each_other() {
        assert!(Wrap::try_parse_from(["a11y", "audit", "booted", "--record"]).is_err());
        assert!(Wrap::try_parse_from(["a11y", "audit", "booted", "--baseline", "b", "--record", "--compare"]).is_err());
    }
}
