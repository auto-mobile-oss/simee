//! The `#if DEBUG` initialize call in an app's Swift sources.

use regex::Regex;

use super::coords::*;
use super::scan::{self, TextEdit};
use super::{FileChange, Files, Step};

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

/// The entry point's edits, or the lines to add by hand when no entry point is found in `files`
/// (the Swift files that belong to the app target).
pub fn plan(files: &Files, sources: &[&String]) -> Result<Option<FileChange>, Step> {
    let import = re(&format!(r"(?m)^\s*(?:@testable\s+)?import\s+{IOS_IMPORT}\b"));
    if sources.iter().any(|p| import.is_match(&scan::mask(&files[*p], true, false))) {
        return Ok(None);
    }
    for p in sources {
        if let Some(edits) = entry_edits(&files[*p]) {
            return Ok(Some(FileChange { path: (*p).clone(), before: Some(files[*p].clone()), edits }));
        }
    }
    Err(manual_step())
}

/// What to add when the app's entry point isn't found.
pub fn manual_step() -> Step {
    Step {
        file: "the app's entry point".into(),
        place: "the @main App's init(), or the app delegate's application(_:didFinishLaunchingWithOptions:), and an import at the top of that file".into(),
        lines: vec![
            "#if DEBUG".into(),
            format!("import {IOS_IMPORT}"),
            "#endif".into(),
            String::new(),
            "#if DEBUG".into(),
            IOS_INIT_STATEMENT.into(),
            "#endif".into(),
        ],
    }
}

fn call_lines(indent: &str) -> Vec<String> {
    vec![format!("{indent}#if DEBUG"), format!("{indent}{IOS_INIT_STATEMENT}"), format!("{indent}#endif")]
}

fn entry_edits(text: &str) -> Option<Vec<TextEdit>> {
    let masked = scan::mask(text, false, false);
    let body_edit = match swiftui_edit(text, &masked) {
        Some(edit) => edit?,
        None => uikit_edit(text, &masked)?,
    };
    Some(vec![import_edit(text, &masked), body_edit])
}

/// `@main struct Name: App { ... }`: the call goes in its `init()`, which is added if missing.
///
/// `None` is not a SwiftUI app; `Some(None)` is one whose `init` can't take the call safely.
fn swiftui_edit(text: &str, masked: &str) -> Option<Option<TextEdit>> {
    let m = re(r"@main\s+(?:final\s+)?(?:struct|class)\s+\w+\s*:[^{]*\bApp\b[^{]*\{").find(masked)?;
    let open = m.end() - 1;
    let close = scan::close_of(masked, open)?;
    let depths = scan::depths(masked);
    let body_depth = depths[open] + 1;
    let at_body = |pattern: &str| {
        re(pattern).find_iter(&masked[open..close]).map(|f| (open + f.start(), open + f.end())).find(|(s, _)| depths[*s] == body_depth)
    };
    if let Some((s, e)) = at_body(r"\binit\s*\(\s*\)\s*\{") {
        if !opens_line(masked, e) {
            return Some(None);
        }
        let indent = format!("{}    ", scan::indent_of(text, s));
        return Some(Some(scan::insert_lines(text, scan::next_line_start(text, e), &call_lines(&indent))));
    }
    // Another init exists: a new `init()` would be preferred over it and its own would stop running.
    if at_body(r"\binit\s*[?!]?\s*\(").is_some() {
        return Some(None);
    }
    let indent = format!("{}    ", scan::indent_of(text, m.start()));
    let mut lines = vec![format!("{indent}init() {{")];
    lines.extend(call_lines(&format!("{indent}    ")));
    lines.push(format!("{indent}}}"));
    lines.push(String::new());
    Some(Some(scan::insert_lines(text, scan::next_line_start(text, open), &lines)))
}

/// Whether nothing but space follows offset `after` (just past a `{`) on its line, so a line
/// inserted below it lands inside the braces.
fn opens_line(masked: &str, after: usize) -> bool {
    let end = masked[after..].find('\n').map_or(masked.len(), |n| after + n);
    masked[after..end].trim().is_empty()
}

/// `application(_:didFinishLaunchingWithOptions:)` of the app delegate.
fn uikit_edit(text: &str, masked: &str) -> Option<TextEdit> {
    if !masked.contains("@main") && !masked.contains("@UIApplicationMain") {
        return None;
    }
    let m = re(r"func\s+application\s*\([^{]*didFinishLaunchingWithOptions[^{]*\{").find(masked)?;
    if !opens_line(masked, m.end()) {
        return None;
    }
    let indent = format!("{}    ", scan::indent_of(text, m.start()));
    Some(scan::insert_lines(text, scan::next_line_start(text, m.end() - 1), &call_lines(&indent)))
}

/// The debug-only import, after the last import (or first in the file).
fn import_edit(text: &str, masked: &str) -> TextEdit {
    let lines = vec!["#if DEBUG".to_string(), format!("import {IOS_IMPORT}"), "#endif".to_string()];
    let last = masked.match_indices("import ").map(|(i, _)| i).filter(|&i| i == scan::line_start(masked, i)).last();
    match last {
        Some(i) => scan::insert_lines(text, scan::next_line_start(text, i), &lines),
        None => {
            let mut with_blank = lines;
            with_blank.push(String::new());
            scan::insert_lines(text, 0, &with_blank)
        }
    }
}
