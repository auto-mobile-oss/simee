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
    if sources.iter().any(|p| files[*p].contains(&format!("import {IOS_IMPORT}"))) {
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
    let body_edit = swiftui_edit(text, &masked).or_else(|| uikit_edit(text, &masked))?;
    Some(vec![import_edit(text, &masked), body_edit])
}

/// `@main struct Name: App { ... }`: the call goes in its `init()`, which is added if missing.
fn swiftui_edit(text: &str, masked: &str) -> Option<TextEdit> {
    let m = re(r"@main\s+(?:final\s+)?(?:struct|class)\s+\w+\s*:[^{]*\bApp\b[^{]*\{").find(masked)?;
    let open = m.end() - 1;
    let close = scan::close_of(masked, open)?;
    let depths = scan::depths(masked);
    let body_depth = depths[open] + 1;
    let init = re(r"\binit\s*\(\s*\)\s*\{")
        .find_iter(&masked[open..close])
        .map(|f| (open + f.start(), open + f.end()))
        .find(|(s, _)| depths[*s] == body_depth);
    match init {
        Some((s, e)) => {
            let indent = format!("{}    ", scan::indent_of(text, s));
            Some(scan::insert_lines(text, scan::next_line_start(text, e), &call_lines(&indent)))
        }
        None => {
            let indent = format!("{}    ", scan::indent_of(text, m.start()));
            let mut lines = vec![format!("{indent}init() {{")];
            lines.extend(call_lines(&format!("{indent}    ")));
            lines.push(format!("{indent}}}"));
            lines.push(String::new());
            Some(scan::insert_lines(text, scan::next_line_start(text, open), &lines))
        }
    }
}

/// `application(_:didFinishLaunchingWithOptions:)` of the app delegate.
fn uikit_edit(text: &str, masked: &str) -> Option<TextEdit> {
    if !masked.contains("@main") && !masked.contains("@UIApplicationMain") {
        return None;
    }
    let m = re(r"func\s+application\s*\([^{]*didFinishLaunchingWithOptions[^{]*\{").find(masked)?;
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
