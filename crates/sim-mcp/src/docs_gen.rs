//! The generated blocks of docs/api.md and docs/mcp.md (#1764): the method table, the toolsets and
//! the tools that run as tasks, each printed from the tables that hold the facts (`METHODS`,
//! `catalog`, `tools::LONG_RUNNING`). `cargo xtask docs` rewrites them; this test fails when one
//! is stale, and says so. Resolve a merge conflict inside a block by regenerating it.
use std::path::{Path, PathBuf};

use sim_api::catalog::{self, Group};
use sim_api::{METHODS, deprecation, platforms};
use sim_core::generated::{cell, splice};

use crate::tools::{CORE, LONG_RUNNING, Toolsets, VIEW_TOOL};

/// `docs/api.md`'s method table, a row per method in `METHODS`' order.
fn methods_table() -> String {
    // The header is inside the block: a marker line in the middle of a table ends it.
    let mut rows = vec!["| Method | Platforms | Parameters | Description |".to_owned(), "| --- | --- | --- | --- |".to_owned()];
    for (method, params, doc) in METHODS {
        let labels: Vec<&str> = platforms(method).iter().map(|p| p.label()).collect();
        rows.push(format!("| `{method}` | {} | {} | {} |", labels.join(", "), cell(params), cell(doc)));
    }
    rows.join("\n")
}

/// The tools a toolset serves, in the order its row lists them: `core` in its own order, a group
/// in the method table's, the view where it belongs.
fn members(set: &str) -> Vec<&'static str> {
    let sets = Toolsets::parse(set).expect("a toolset name");
    let mut tools: Vec<&'static str> = if set == CORE {
        catalog::CORE.iter().copied().filter(|t| sets.contains(t)).collect()
    } else {
        METHODS.iter().map(|(m, ..)| *m).filter(|m| sets.contains(m)).collect()
    };
    if sets.contains(VIEW_TOOL) {
        tools.push(VIEW_TOOL);
    }
    tools
}

/// One toolset's tools, one per line so two additions never share a line.
fn toolsets() -> String {
    let mut out = Vec::new();
    let names = std::iter::once(CORE).chain(Group::ALL.iter().map(|g| g.name()));
    for name in names {
        out.push(if name == CORE { format!("- `{name}` (the default)") } else { format!("- `{name}`") });
        for tool in members(name) {
            let note = if deprecation(tool).is_some() { " (deprecated)" } else { "" };
            out.push(format!("  - `{tool}`{note}"));
        }
    }
    out.push("- `all`: every tool".into());
    out.join("\n")
}

/// The tools a Tasks client gets a task for, one per line.
fn tasks() -> String {
    LONG_RUNNING.iter().map(|t| format!("- `{t}`")).collect::<Vec<_>>().join("\n")
}

/// Each generated block: the file under the repository root, the block's name and its text.
fn blocks() -> Vec<(&'static str, &'static str, String)> {
    vec![("docs/api.md", "methods", methods_table()), ("docs/mcp.md", "toolsets", toolsets()), ("docs/mcp.md", "tasks", tasks())]
}

/// The checkout to check or bless: `SIMEE_REPO_ROOT` (`cargo xtask docs` sets it to the checkout it
/// runs in), else the path this test was built at, which a moved worktree or a shared target
/// directory can leave pointing at a different checkout (#3083).
fn root_from(env: Option<std::ffi::OsString>) -> PathBuf {
    env.filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

fn root() -> PathBuf {
    root_from(std::env::var_os("SIMEE_REPO_ROOT"))
}

#[test]
fn the_checkout_comes_from_the_environment_before_the_build_path() {
    assert_eq!(root_from(Some("/work/tree".into())), PathBuf::from("/work/tree"));
    assert!(root_from(Some("".into())).ends_with("../.."));
    assert!(root_from(None).ends_with("../.."));
}

/// The blocks regenerated into the docs, or the names of the ones that are stale. With
/// `SIMEE_BLESS=1` the files are rewritten instead (`cargo xtask docs`).
#[test]
fn generated_docs_are_current() {
    let root = root();
    // docs/ lives outside the published crate: from an unpacked .crate there is nothing to check.
    if !root.join("crates/sim-mcp/Cargo.toml").is_file() {
        eprintln!("skipped: not in the simee workspace, so docs/ isn't here");
        return;
    }
    let bless = std::env::var_os("SIMEE_BLESS").is_some_and(|v| v == "1");
    let mut stale = Vec::new();
    let mut files: Vec<&str> = blocks().iter().map(|(f, ..)| *f).collect();
    files.dedup();
    for file in files {
        let path = root.join(file);
        let old = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{file}: {e}"));
        let mut text = old.clone();
        for (_, name, body) in blocks().into_iter().filter(|(f, ..)| *f == file) {
            text = splice(&text, name, &body).unwrap_or_else(|e| panic!("{file}: {e}"));
        }
        if text != old {
            if bless {
                std::fs::write(&path, text).unwrap_or_else(|e| panic!("{file}: {e}"));
            } else {
                stale.push(file);
            }
        }
    }
    assert!(stale.is_empty(), "{stale:?} hold generated blocks that differ from the tables; run `cargo xtask docs` and commit the result");
}

#[test]
fn every_toolset_lists_each_tool_once_and_core_is_the_default_list() {
    let all: Vec<&str> = members("all");
    let mut seen = std::collections::HashSet::new();
    for set in Group::ALL.iter().map(|g| g.name()) {
        for tool in members(set) {
            assert!(seen.insert(tool), "`{tool}` is in two toolsets");
        }
    }
    assert_eq!(seen.len(), METHODS.len() + 1, "every method and the view is in a toolset");
    assert!(all.contains(&VIEW_TOOL));
    assert_eq!(members(CORE).first(), catalog::CORE.first());
}
