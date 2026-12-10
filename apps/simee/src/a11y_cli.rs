//! `simee a11y` (#671): a device's accessibility tree over the `a11y_tree` and `a11y_element`
//! methods (docs/api.md); `--backend` picks iOS's reader (#2746). Text output is one line per element, indented by depth, in reading order.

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
        /// iOS: which reader: `native` (observe's in-device helper, the default), `stock` (the
        /// host's accessibility translator) or `auto` (native, else stock).
        #[arg(long)]
        backend: Option<String>,
        /// The method's answer as is.
        #[arg(long)]
        json: bool,
    },
    /// The deepest element at a screen pixel and its ancestors
    Element {
        device: String,
        x: i64,
        y: i64,
        /// iOS: which reader: `native` (observe's in-device helper, the default), `stock` (the
        /// host's accessibility translator) or `auto` (native, else stock).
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
}
