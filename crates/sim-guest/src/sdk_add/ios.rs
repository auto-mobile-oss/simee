//! The iOS plan: `Package.swift` and XcodeGen's `project.yml` are edited; an `.xcodeproj` is only
//! described, because `project.pbxproj` is never rewritten.

use regex::Regex;

use super::coords::*;
use super::scan;
use super::{Answer, FileChange, Files, Manual, Options, Plan, Platform, Step, swift};

const PACKAGE_SWIFT: &str = "Package.swift";
const PROJECT_YML: &str = "project.yml";

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

fn xcodeproj(files: &Files) -> Option<&str> {
    files.keys().find_map(|p| p.strip_suffix("/project.pbxproj").filter(|d| d.ends_with(".xcodeproj") && !d.contains('/')))
}

/// Whether the root holds an iOS project this module knows.
pub fn detected(files: &Files) -> bool {
    files.contains_key(PACKAGE_SWIFT) || files.contains_key(PROJECT_YML) || xcodeproj(files).is_some()
}

pub fn plan(files: &Files, opts: &Options) -> Answer {
    // XcodeGen's spec wins: its `.xcodeproj` is generated from it.
    if files.contains_key(PROJECT_YML) {
        project_yml(files, opts)
    } else if let Some(dir) = xcodeproj(files) {
        Answer::Manual(xcodeproj_steps(dir))
    } else {
        package_swift(files, opts)
    }
}

fn manual_package_step() -> Vec<Step> {
    vec![Step {
        file: "Package.swift".into(),
        place: "in the package's dependencies: [ ] and the app target's dependencies: [ ]".into(),
        lines: vec![
            format!(".package(url: \"{IOS_PACKAGE_URL}\", from: \"{IOS_PACKAGE_VERSION}\"),"),
            format!(".product(name: \"{IOS_PRODUCT}\", package: \"{IOS_PACKAGE_NAME}\"),"),
        ],
    }]
}

fn xcodeproj_steps(dir: &str) -> Manual {
    Manual {
        reason: format!("{dir} is an Xcode project; simee doesn't edit project.pbxproj"),
        steps: vec![
            Step {
                file: format!("Xcode ({dir})"),
                place: "File > Add Package Dependencies..., then add the product to the app target".into(),
                lines: vec![
                    format!("URL: {IOS_PACKAGE_URL}"),
                    format!("Dependency Rule: Up to Next Major Version, from {IOS_PACKAGE_VERSION}"),
                    format!("Add to Target: your app, product {IOS_PRODUCT}"),
                ],
            },
            swift::manual_step(),
        ],
    }
}

fn swift_sources<'a>(files: &'a Files, dirs: &[String]) -> Vec<&'a String> {
    files.keys().filter(|p| p.ends_with(".swift") && dirs.iter().any(|d| d.is_empty() || p.starts_with(&format!("{d}/")))).collect()
}

fn finish(files: &Files, module: String, mut changes: Vec<FileChange>, dirs: &[String], mut manual: Vec<Step>) -> Answer {
    match swift::plan(files, &swift_sources(files, dirs)) {
        Ok(Some(c)) => changes.push(c),
        Ok(None) => {}
        Err(step) => manual.push(step),
    }
    if changes.is_empty() && manual.is_empty() {
        return Answer::AlreadyAdded(format!("{module} already has the SDK package and its debug initialize call"));
    }
    Answer::Plan(Plan { platform: Platform::Ios, module, changes, manual, warnings: vec![] })
}

// --- Package.swift ---

fn package_swift(files: &Files, opts: &Options) -> Answer {
    let text = &files[PACKAGE_SWIFT];
    let manual = |reason: &str| Answer::Manual(Manual { reason: reason.into(), steps: manual_package_step() });
    let masked = scan::mask(text, false, false);
    let depths = scan::depths(&masked);
    let Some(pkg) = scan::words_at_depth(&masked, &depths, "Package", 0).into_iter().next() else {
        return manual("Package.swift has no Package(...) declaration");
    };
    let Some(pkg_open) = masked[pkg..].find('(').map(|n| pkg + n) else {
        return manual("Package.swift has no Package(...) declaration");
    };
    let Some(pkg_close) = scan::close_of(&masked, pkg_open) else {
        return manual("Package.swift's Package(...) isn't closed");
    };
    // The executable targets and their names.
    let mut targets = vec![];
    for (at, _) in masked[pkg_open..pkg_close].match_indices(".executableTarget(") {
        let open = pkg_open + at + ".executableTarget".len();
        if let Some(close) = scan::close_of(&masked, open) {
            let name = re(r#"name:\s*"([^"]+)""#).captures(&text[open..close]).map(|c| c[1].to_string());
            if let Some(name) = name {
                targets.push((name, open, close));
            }
        }
    }
    let wanted = opts.module.as_deref().map(str::trim);
    let chosen = match (wanted, targets.len()) {
        (_, 0) => return manual("Package.swift has no .executableTarget (an app target)"),
        (Some(w), _) => match targets.iter().find(|t| t.0 == w) {
            Some(t) => t,
            None => {
                return Answer::Choose {
                    reason: format!("{w} is not an executable target"),
                    options: targets.iter().map(|t| t.0.clone()).collect(),
                };
            }
        },
        (None, 1) => &targets[0],
        (None, _) => {
            return Answer::Choose {
                reason: "the package has several executable targets; pass one as the module".into(),
                options: targets.iter().map(|t| t.0.clone()).collect(),
            };
        }
    };
    let (name, t_open, t_close) = chosen;
    let array = |open: usize, close: usize| -> Option<(usize, usize)> {
        let depth = depths[open] + 1;
        let at = scan::words_at_depth(&masked[..close], &depths, "dependencies", depth).into_iter().find(|&a| a > open)?;
        let colon = scan::skip_space(&masked, at + "dependencies".len())?;
        if masked.as_bytes()[colon] != b':' {
            return None;
        }
        let b = scan::skip_space(&masked, colon + 1)?;
        (masked.as_bytes()[b] == b'[').then_some(b).and_then(|b| Some((b, scan::close_of(&masked, b)?)))
    };
    let (Some(pkg_deps), Some(target_deps)) = (array(pkg_open, pkg_close), array(*t_open, *t_close)) else {
        return manual("Package.swift's package or app target has no dependencies: [ ] array to add to");
    };
    let mut edits = vec![];
    let code = scan::mask(text, true, false);
    if !code.contains(IOS_PACKAGE_URL) {
        edits.push(scan::push_array_element(
            text,
            &masked,
            pkg_deps.0,
            pkg_deps.1,
            &format!(".package(url: \"{IOS_PACKAGE_URL}\", from: \"{IOS_PACKAGE_VERSION}\")"),
        ));
    }
    if !code[*t_open..*t_close].contains(&format!("\"{IOS_PRODUCT}\"")) {
        edits.push(scan::push_array_element(
            text,
            &masked,
            target_deps.0,
            target_deps.1,
            &format!(".product(name: \"{IOS_PRODUCT}\", package: \"{IOS_PACKAGE_NAME}\")"),
        ));
    }
    let changes =
        if edits.is_empty() { vec![] } else { vec![FileChange { path: PACKAGE_SWIFT.into(), before: Some(text.clone()), edits }] };
    let path = re(r#"path:\s*"([^"]+)""#).captures(&text[*t_open..*t_close]).map(|c| c[1].trim_matches('/').to_string());
    let dir = path.unwrap_or_else(|| format!("Sources/{name}"));
    finish(files, name.clone(), changes, &[dir], vec![])
}

// --- project.yml ---

struct Line<'a> {
    start: usize,
    text: &'a str,
}

impl Line<'_> {
    fn indent(&self) -> usize {
        self.text.len() - self.text.trim_start().len()
    }

    fn blank(&self) -> bool {
        let t = self.text.trim();
        t.is_empty() || t.starts_with('#')
    }
}

fn lines(text: &str) -> Vec<Line<'_>> {
    let mut start = 0;
    text.split_inclusive('\n')
        .map(|l| {
            let line = Line { start, text: l.trim_end_matches(['\n', '\r']) };
            start += l.len();
            line
        })
        .collect()
}

/// The end (exclusive, trailing blanks and comments trimmed) of the block that starts at line `i`.
fn block_end(ls: &[Line], i: usize) -> usize {
    let base = ls[i].indent();
    let mut end = i + 1;
    for (j, l) in ls.iter().enumerate().skip(i + 1) {
        if l.blank() {
            continue;
        }
        if l.indent() <= base {
            break;
        }
        end = j + 1;
    }
    end
}

/// `text` without YAML comments (`#` at a line's start or after a space).
fn yaml_code(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|l| {
            let cut = if l.trim_start().starts_with('#') { Some(0) } else { l.find(" #") };
            cut.map_or(l, |n| &l[..n])
        })
        .collect()
}

fn unquote(s: &str) -> String {
    s.trim().trim_matches(['"', '\'']).to_string()
}

fn value(line: &str, key: &str) -> Option<String> {
    let t = line.trim_start();
    let rest = t.strip_prefix(key)?.strip_prefix(':')?;
    Some(unquote(rest.split('#').next().unwrap_or("")))
}

fn project_yml(files: &Files, opts: &Options) -> Answer {
    let text = &files[PROJECT_YML];
    let ls = lines(text);
    let manual_steps = || {
        vec![
            Step {
                file: PROJECT_YML.into(),
                place: "under the top-level packages: key".into(),
                lines: vec![
                    "packages:".into(),
                    format!("  {IOS_PACKAGE_NAME}:"),
                    format!("    url: {IOS_PACKAGE_URL}"),
                    format!("    from: \"{IOS_PACKAGE_VERSION}\""),
                ],
            },
            Step {
                file: PROJECT_YML.into(),
                place: "in the app target's dependencies:".into(),
                lines: vec![format!("- package: {IOS_PACKAGE_NAME}"), format!("  product: {IOS_PRODUCT}")],
            },
        ]
    };
    let Some(targets_at) = ls.iter().position(|l| l.indent() == 0 && l.text.trim_end() == "targets:") else {
        return Answer::Manual(Manual { reason: "project.yml has no targets:".into(), steps: manual_steps() });
    };
    let targets_end = block_end(&ls, targets_at);
    let Some(child) = ls[targets_at + 1..targets_end].iter().find(|l| !l.blank()).map(Line::indent) else {
        return Answer::Manual(Manual { reason: "project.yml's targets: is empty".into(), steps: manual_steps() });
    };
    // Each iOS application target: (name, line index, block end).
    let mut apps = vec![];
    for i in targets_at + 1..targets_end {
        let l = &ls[i];
        if l.blank() || l.indent() != child || !l.text.trim_end().ends_with(':') {
            continue;
        }
        let end = block_end(&ls, i);
        let body = &ls[i + 1..end];
        let inner = body.iter().find(|x| !x.blank()).map_or(child + 2, Line::indent);
        let find = |k: &str| body.iter().filter(|b| b.indent() == inner).find_map(|b| value(b.text, k));
        if find("type").as_deref() == Some("application") && find("platform").as_deref() == Some("iOS") {
            apps.push((unquote(l.text.trim_end().trim_end_matches(':')), i, end));
        }
    }
    let chosen = match (opts.module.as_deref().map(str::trim), apps.len()) {
        (_, 0) => {
            return Answer::Manual(Manual {
                reason: "project.yml has no target with type: application and platform: iOS".into(),
                steps: manual_steps(),
            });
        }
        (Some(w), _) => match apps.iter().find(|a| a.0 == w) {
            Some(a) => a,
            None => {
                return Answer::Choose {
                    reason: format!("{w} is not an iOS application target"),
                    options: apps.iter().map(|a| a.0.clone()).collect(),
                };
            }
        },
        (None, 1) => &apps[0],
        (None, _) => {
            return Answer::Choose {
                reason: "the project has several iOS application targets; pass one as the module".into(),
                options: apps.iter().map(|a| a.0.clone()).collect(),
            };
        }
    };
    let (name, t_at, t_end) = chosen;
    let mut pkg_edit = None;
    let mut edits = vec![];

    // The package under `packages:`.
    if !yaml_code(text).contains(IOS_PACKAGE_URL) {
        let pkg_lines = |unit: &str, base: &str| {
            vec![
                format!("{base}{IOS_PACKAGE_NAME}:"),
                format!("{base}{unit}url: {IOS_PACKAGE_URL}"),
                format!("{base}{unit}from: \"{IOS_PACKAGE_VERSION}\""),
            ]
        };
        match ls.iter().position(|l| l.indent() == 0 && l.text.trim_end() == "packages:") {
            Some(p) => {
                let end = block_end(&ls, p);
                let base = ls[p + 1..end].iter().find(|l| !l.blank()).map_or(2, Line::indent);
                let at = ls.get(end).map_or(text.len(), |l| l.start);
                pkg_edit = Some(scan::insert_lines(text, at, &pkg_lines("  ", &" ".repeat(base))));
            }
            None => {
                let mut v = vec![String::new(), "packages:".to_string()];
                v.extend(pkg_lines("  ", "  "));
                pkg_edit = Some(scan::insert_lines(text, text.len(), &v));
            }
        }
    }

    // The product in the target's `dependencies:`.
    let body_indent = ls[t_at + 1..*t_end].iter().find(|l| !l.blank()).map_or(child + 2, Line::indent);
    let deps_at =
        ls[t_at + 1..*t_end].iter().position(|l| l.indent() == body_indent && l.text.trim() == "dependencies:").map(|n| t_at + 1 + n);
    let already = match deps_at {
        Some(d) => ls[d + 1..block_end(&ls, d)]
            .iter()
            .any(|l| value(l.text.trim_start().trim_start_matches('-'), "package").as_deref() == Some(IOS_PACKAGE_NAME)),
        None => false,
    };
    if !already {
        match deps_at {
            Some(d) => {
                let end = block_end(&ls, d);
                let item = ls[d + 1..end].iter().find(|l| !l.blank()).map_or(body_indent + 2, Line::indent);
                let pad = " ".repeat(item);
                let at = ls.get(end).map_or(text.len(), |l| l.start);
                edits.push(scan::insert_lines(
                    text,
                    at,
                    &[format!("{pad}- package: {IOS_PACKAGE_NAME}"), format!("{pad}  product: {IOS_PRODUCT}")],
                ));
            }
            None => {
                let pad = " ".repeat(body_indent);
                let at = ls.get(*t_end).map_or(text.len(), |l| l.start);
                edits.push(scan::insert_lines(
                    text,
                    at,
                    &[
                        format!("{pad}dependencies:"),
                        format!("{pad}  - package: {IOS_PACKAGE_NAME}"),
                        format!("{pad}    product: {IOS_PRODUCT}"),
                    ],
                ));
            }
        }
    }
    // The target's lines come first when both land at the end of the file.
    edits.extend(pkg_edit);
    let changes = if edits.is_empty() { vec![] } else { vec![FileChange { path: PROJECT_YML.into(), before: Some(text.clone()), edits }] };

    // The target's source directories, for the entry point.
    let mut dirs = vec![];
    if let Some(s) = ls[t_at + 1..*t_end]
        .iter()
        .position(|l| l.indent() == body_indent && l.text.trim_start().starts_with("sources:"))
        .map(|n| t_at + 1 + n)
    {
        let inline = ls[s].text.trim_start().trim_start_matches("sources:").trim();
        if !inline.is_empty() {
            dirs.extend(inline.trim_matches(['[', ']']).split(',').map(unquote));
        }
        for l in &ls[s + 1..block_end(&ls, s)] {
            let t = l.text.trim_start().trim_start_matches('-').trim();
            if let Some(p) = value(t, "path") {
                dirs.push(p);
            } else if !t.is_empty() && !t.starts_with('#') && !t.contains(':') {
                dirs.push(unquote(t));
            }
        }
    }
    if dirs.is_empty() {
        dirs.push(name.clone());
    }
    let dirs = dirs.into_iter().map(|d| d.trim_matches('/').trim_start_matches("./").to_string()).collect::<Vec<_>>();
    finish(files, name.clone(), changes, &dirs, vec![])
}
