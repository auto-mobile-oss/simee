//! `devtools` (#3862, part of #3842): a panel of the desktop's DevTools host, as the JSON its
//! `snapshot` gives. The host is a debug-build feature of the desktop window (a different process
//! from this server), so it publishes its panels to `<state dir>/devtools/host.json`
//! (`sim_core::devtools_store`) and this reads them back. A machine with no host running, which
//! includes every release build of the desktop, gets an error that says so and how to start one.
//!
//! No device and no stock tool is involved: there is one path, so `backend` doesn't apply.

use serde_json::{Value, json};
use sim_core::devtools::{self, Level, PANELS};
use sim_core::devtools_elements;
use sim_core::devtools_store::{self, ConsoleQuery};
use sim_core::highlight_store::now_ms;

use crate::params::{opt_bool, opt_u64, str_param};

pub const METHODS: &[&str] = &["devtools"];

/// A panel the host doesn't register: the Elements panel's selected element, as its own answer.
const STYLES: &str = "styles";

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

pub fn call(p: &Value) -> Result<Value, String> {
    let state = sim_core::state_dir::state_dir()
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())?;
    run(&devtools_store::dir_in(&state), now_ms(), p)
}

/// One call against the host's folder at `now_ms`.
pub fn run(dir: &std::path::Path, now_ms: u64, p: &Value) -> Result<Value, String> {
    let query = query(p)?;
    let panel = str_param(p, "panel").filter(|s| !s.is_empty());
    if let Some(id) = panel
        && id != STYLES
        && !PANELS.iter().any(|i| i.id == id)
    {
        return Err(format!("no panel `{id}`: the host has {}, {STYLES}", PANELS.iter().map(|i| i.id).collect::<Vec<_>>().join(", ")));
    }
    let host = devtools_store::read(dir, now_ms)?;
    let Some(id) = panel else {
        let panels: Vec<Value> = PANELS
            .iter()
            .map(|i| json!({"id": i.id, "name": i.name, "summary": i.summary, "published": host.panels.contains_key(i.id)}))
            .collect();
        return Ok(json!({"host": {"pid": host.pid, "age_ms": host.age_ms, "version": devtools::SNAPSHOT_VERSION}, "panels": panels}));
    };
    // `styles` is the Elements panel's selected element, answered on its own.
    let source = if id == STYLES { "elements" } else { id };
    let snapshot = host.panels.get(source).ok_or_else(|| format!("the host hasn't published `{source}` yet"))?;
    let out = match id {
        "console" => devtools_store::console_view(snapshot, &query)?,
        "actions" => devtools_store::actions_view(snapshot, &query)?,
        "elements" => devtools_elements::elements_view(snapshot, query.find.as_deref(), query.limit)?,
        STYLES => devtools_elements::styles_view(snapshot)?,
        _ => snapshot.clone(),
    };
    Ok(json!({"panel": id, "host": {"pid": host.pid, "age_ms": host.age_ms}, "snapshot": out}))
}

fn query(p: &Value) -> Result<ConsoleQuery, String> {
    let level = match str_param(p, "min_level").filter(|s| !s.is_empty()) {
        Some(l) => Some(Level::parse(l).ok_or_else(|| format!("min_level: `{l}` is not a level (trace, debug, info, warn, error)"))?),
        None => None,
    };
    Ok(ConsoleQuery {
        level,
        target: str_param(p, "target").filter(|s| !s.is_empty()).map(str::to_owned),
        find: str_param(p, "find").filter(|s| !s.is_empty()).map(str::to_owned),
        regex: opt_bool(p, "regex")?.unwrap_or(false),
        case: opt_bool(p, "case")?.unwrap_or(false),
        limit: opt_u64(p, "limit").map(|n| usize::try_from(n).unwrap_or(usize::MAX)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::devtools::Ring;

    fn dir(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("simee-devtools-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn publish(d: &std::path::Path, now: u64) {
        let mut ring = Ring::default();
        ring.push(1, Level::Info, "simee_desktop::boot", "started", &[]);
        ring.push(2, Level::Error, "simee_desktop::health", "doctor failed", &[("token", "hunter2")]);
        devtools_store::publish(d, 99, now, &[("console", devtools_store::console_snapshot(&ring))]).expect("publish");
    }

    #[test]
    fn a_build_without_the_host_answers_a_clear_error() {
        let d = dir("none");
        let e = run(&d, 0, &json!({"panel": "console"})).expect_err("an error");
        assert!(e.contains("no DevTools host is running") && e.contains("release builds"), "{e}");
        assert_eq!(run(&d, 0, &json!({})).expect_err("an error"), e, "listing the panels needs a host too");
    }

    #[test]
    fn returns_the_consoles_snapshot_filtered_and_redacted() {
        let d = dir("console");
        publish(&d, 1_000);
        let all = run(&d, 2_000, &json!({"panel": "console"})).expect("console");
        assert_eq!(all["snapshot"]["shown"], 2);
        assert_eq!((all["host"]["pid"].as_u64(), all["host"]["age_ms"].as_u64()), (Some(99), Some(1_000)));
        let errors = run(&d, 2_000, &json!({"panel": "console", "min_level": "error", "find": "doctor"})).expect("filtered");
        assert_eq!(errors["snapshot"]["events"].as_array().map(Vec::len), Some(1));
        assert!(!all.to_string().contains("hunter2"), "a secret field never leaves the host: {all}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn returns_the_actions_ring_and_the_gate() {
        let d = dir("actions");
        let mut log = sim_core::devtools_actions::ActionLog::default();
        log.record(1, "Select(\"A1\")", 120, Some(true), false);
        log.record(2, "Refresh", 80, Some(false), false);
        log.set_gate(true, &["Boot(\"B2\")".to_owned()], 0);
        devtools_store::publish(&d, 99, 1_000, &[("actions", log.snapshot(200))]).expect("publish");
        let out = run(&d, 1_500, &json!({"panel": "actions", "limit": 1})).expect("actions");
        assert_eq!(out["snapshot"]["actions"][0]["name"], "Refresh");
        assert_eq!(out["snapshot"]["actions"][0]["changed"], false);
        assert_eq!(out["snapshot"]["gate"]["paused"], true);
        assert_eq!(out["snapshot"]["gate"]["held"][0], "Boot(\"B2\")");
        let list = run(&d, 1_500, &json!({})).expect("list");
        assert_eq!(list["panels"].as_array().map(Vec::len), Some(4));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn answers_elements_and_the_selected_elements_styles() {
        use sim_core::devtools_elements::{Node, Paint, Tree};
        let d = dir("elements");
        let node = Node {
            index: 0,
            parent: None,
            depth: 0,
            path: "root/save".into(),
            key: Some("save".into()),
            role: "button".into(),
            label: Some("Save".into()),
            text: None,
            rect: [1.0, 2.0, 30.0, 20.0],
            visible: [1.0, 2.0, 30.0, 20.0],
            inset: [4.0; 4],
            margin: [0.0; 4],
            clips: false,
            scroll_axes: [false; 2],
            scrolled: [0.0; 2],
            opacity: 1.0,
            layer_opacity: 1.0,
            scale: 1.0,
            radius: 6.0,
            fill: Some(Paint { hex: "#000000ff".into(), token: Some("theme.card".into()) }),
            border: None,
            text_color: None,
            font: None,
            focusable: true,
        };
        let tree = Tree { nodes: vec![node], truncated: false };
        let none = devtools_elements::snapshot(&tree, None, true);
        devtools_store::publish(&d, 99, 1_000, &[("elements", none)]).expect("publish");
        let all = run(&d, 1_500, &json!({"panel": "elements", "find": "SAVE"})).expect("elements");
        assert_eq!((all["snapshot"]["shown"].as_u64(), all["snapshot"]["nodes"][0]["key"].as_str()), (Some(1), Some("save")));
        assert!(run(&d, 1_500, &json!({"panel": "styles"})).expect_err("an error").contains("no element is selected"));
        let picked = devtools_elements::snapshot(&tree, Some("root/save"), false);
        devtools_store::publish(&d, 99, 1_000, &[("elements", picked)]).expect("publish");
        let styles = run(&d, 1_500, &json!({"panel": "styles"})).expect("styles");
        assert_eq!(styles["snapshot"]["styles"]["fill"]["token"], "theme.card");
        assert_eq!(styles["snapshot"]["styles"]["radius"]["token"], "radius::SM");
        assert_eq!(styles["snapshot"]["box"]["padding_and_border"][0], 4.0);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn lists_the_panels_and_refuses_a_bad_call() {
        let d = dir("list");
        publish(&d, 1_000);
        let list = run(&d, 1_500, &json!({})).expect("list");
        assert_eq!(list["panels"][0]["id"], "console");
        assert_eq!(list["panels"][0]["published"], true);
        assert!(run(&d, 1_500, &json!({"panel": "network"})).expect_err("an error").contains("no panel `network`"));
        assert!(run(&d, 1_500, &json!({"panel": "console", "min_level": "loud"})).expect_err("an error").contains("not a level"));
        assert!(run(&d, 1_500, &json!({"panel": "console", "find": "(", "regex": true})).expect_err("an error").starts_with("find: "));
        let _ = std::fs::remove_dir_all(&d);
    }
}
