//! `xctrace`, Instruments' command line: the arguments of a recording and an export, which Xcode
//! and device pairs it can't serve, and the reading of an exported table. Running it is the
//! caller's (`sim-api`'s `xctrace.rs`); nothing here touches a process or a file.
//!
//! An export (`xctrace export --input x.trace --xpath '/trace-toc/run[@number="1"]/data/table[@schema="…"]'`)
//! is one `<node>` per table: a `<schema>` naming its columns, then `<row>`s whose cells are in
//! column order. A cell carries its value as text and as `fmt`; the first time a value appears it
//! has an `id`, and later cells point at it with `ref`; a missing value is `<sentinel/>`.
//!
//! The SwiftUI instrument's tables, as Xcode 27.2 exports them (the fixtures in `testdata/` are
//! from a host recording): `swiftui-updates` has one row per graph update (start and duration in
//! nanoseconds, the node's description, the view's name and module when Instruments resolved
//! them, the process, the root causes), and `swiftui-update-groups` one row per update
//! transaction.

use std::collections::HashMap;

use crate::agtrace::{Pass, Summary, View, body_of};

/// The template `ui_updates` records with.
pub const SWIFTUI_TEMPLATE: &str = "SwiftUI";
/// The exported table of single updates.
pub const SWIFTUI_UPDATES: &str = "swiftui-updates";
/// The exported table of update transactions.
pub const SWIFTUI_GROUPS: &str = "swiftui-update-groups";

/// An Xcode (and so `xctrace`) version.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
}

/// The version in `xctrace version`'s output (`xctrace version 27.2 (27B52)`).
pub fn version(text: &str) -> Option<Version> {
    let number = text.split_whitespace().skip_while(|w| *w != "version").nth(1)?;
    let mut parts = number.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().map_or(Some(0), |m| m.parse().ok())?;
    Some(Version { major, minor })
}

/// `(major, minor)` of a simulator runtime from its identifier or version
/// (`com.apple.CoreSimulator.SimRuntime.iOS-26-5`, `26.5`).
pub fn runtime_version(runtime: &str) -> Option<(u32, u32)> {
    let tail = runtime.rsplit('.').next().filter(|t| t.contains('-')).unwrap_or(runtime);
    let mut numbers = tail.split(['-', '.']).filter_map(|p| p.parse::<u32>().ok());
    Some((numbers.next()?, numbers.next().unwrap_or(0)))
}

/// Why `xctrace` can't record a simulator of this runtime with this Xcode, and what to do, when it
/// is known not to: each entry was measured (docs/research/swiftui-updates.md,
/// docs/automobile-tool-matrix.md). `None` means not known to fail, not known to work.
pub fn unsupported(xcode: Option<Version>, runtime: Option<(u32, u32)>, default_set: bool) -> Option<&'static str> {
    if !default_set {
        return Some(
            "xctrace only sees the default device set: a device of another set is not in `xctrace list devices`, `--device <udid>` \
             answers `No devices found`, and the app's host pid can't be attached to (measured with Xcode 27.2). Use a device in the \
             default set",
        );
    }
    if let (Some(Version { major: 26, minor: 6 }), Some((26, 5))) = (xcode, runtime) {
        return Some(
            "xctrace with Xcode 26.6 never finishes saving a trace on an iOS 26.5 simulator (docs/automobile-tool-matrix.md): \
             select Xcode 27 or later",
        );
    }
    None
}

/// What SwiftUI, UIKit and Core Animation load to write the SwiftUI instrument's data, under a runtime's
/// root. Without it they write none, whatever `xctrace` does (#739).
pub const SWIFTUI_TRACING: &str = "System/Library/PrivateFrameworks/SwiftUITracingSupport.framework";

/// [`unsupported`] as `ui_updates` says it, which has a source that needs no `xctrace`, and whether the
/// device's runtime has [`SWIFTUI_TRACING`].
pub fn refusal(xcode: Option<Version>, runtime: Option<(u32, u32)>, default_set: bool, has_tracing: bool) -> Option<String> {
    if !has_tracing {
        return Some(
            "this simulator runtime has no SwiftUITracingSupport.framework, which SwiftUI loads to write what Instruments' SwiftUI \
             template records, so a recording of its apps is empty: use source `trace`"
                .to_owned(),
        );
    }
    unsupported(xcode, runtime, default_set).map(|why| format!("{why}, or use source `trace`"))
}

/// `xctrace record`'s arguments: `template` on the device `udid`, attached to `pid`, for `seconds`,
/// saved to `output` (a `.trace` path that doesn't exist yet).
pub fn record_args(template: &str, udid: &str, pid: i32, seconds: u64, output: &str) -> Vec<String> {
    ["record", "--template", template, "--device", udid, "--attach", &pid.to_string(), "--time-limit", &format!("{seconds}s")]
        .into_iter()
        .map(str::to_owned)
        .chain(["--output".to_owned(), output.to_owned(), "--no-prompt".to_owned()])
        .collect()
}

/// A capture template, the same five names on both platforms (#668).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Template {
    /// Android: sched, freq, gfx, view, am, wm, binder. iOS: Time Profiler and System Trace.
    System,
    /// Android: `android_startups`. iOS: App Launch.
    AppLaunch,
    /// Frame times. Android: the app's `Choreographer#doFrame` slices
    /// ([`crate::choreographer`]). Not an Instruments template on a simulator.
    Frames,
    /// Android: callstack sampling. iOS: Time Profiler.
    Cpu,
    /// Android: heapprofd. iOS: Allocations.
    Allocations,
}

impl Template {
    pub const ALL: [Template; 5] = [Template::System, Template::AppLaunch, Template::Frames, Template::Cpu, Template::Allocations];

    pub fn name(self) -> &'static str {
        match self {
            Template::System => "system",
            Template::AppLaunch => "app_launch",
            Template::Frames => "frames",
            Template::Cpu => "cpu",
            Template::Allocations => "allocations",
        }
    }

    pub fn parse(name: &str) -> Option<Template> {
        Template::ALL.into_iter().find(|t| t.name() == name)
    }
}

/// How `xctrace record` is asked for a template: the Instruments template it records with, extra
/// instruments, and whether it launches the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IosTemplate {
    /// The template `--template` names.
    pub template: &'static str,
    /// Instruments added with `--instrument` on top of `template`.
    pub instruments: &'static [&'static str],
    /// `--launch -- <bundle id>` instead of `--attach`: App Launch measures the launch itself.
    pub launches: bool,
    /// Roughly what a trace of this template weighs per second recorded, in MB, from the sizes
    /// measured on an iOS 27.2 simulator with Xcode 27.2 (System Trace 136 MB for 3 s, App Launch
    /// 210 MB for 5 s, Time Profiler 15 MB, Allocations 25 MB): the caller bounds `max_s` with it.
    pub mb_per_second: u32,
}

/// The Instruments template for `template` on an iOS simulator, or why there is none (measured on
/// Xcode 27.2 against an iOS 27.2 simulator, #668). `Frames` is refused: Animation Hitches answers
/// `Hitches is not supported on this platform.` and saves a 616 KB stub; the frame monitor
/// (`frames`, #665) is the way to frame times there.
pub fn ios_template(template: Template) -> Result<IosTemplate, String> {
    Ok(match template {
        Template::System => IosTemplate { template: "System Trace", instruments: &["Time Profiler"], launches: false, mb_per_second: 45 },
        Template::AppLaunch => IosTemplate { template: "App Launch", instruments: &[], launches: true, mb_per_second: 42 },
        Template::Cpu => IosTemplate { template: "Time Profiler", instruments: &[], launches: false, mb_per_second: 5 },
        Template::Allocations => IosTemplate { template: "Allocations", instruments: &[], launches: false, mb_per_second: 8 },
        Template::Frames => {
            return Err("the `frames` template is not available on an iOS simulator: Instruments' Animation Hitches answers \
                 `Hitches is not supported on this platform.` (Xcode 27.2). Use the frame monitor (`frames`) for frame times"
                .into());
        }
    })
}

/// The longest trace of `template` worth recording: `requested` seconds, at least 1, and no more
/// than keeps a trace near 256 MB (System Trace and App Launch write 136 MB and 210 MB for a few
/// seconds).
pub fn ios_max_seconds(template: IosTemplate, requested: u64) -> u64 {
    let cap = (256 / u64::from(template.mb_per_second.max(1))).max(1);
    requested.clamp(1, cap)
}

/// What a template records.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target<'a> {
    /// A running process, by its host pid.
    Attach(i32),
    /// The app to launch: its `.app` bundle on the host. On a simulator a bundle id is refused with
    /// `Path not found` (auto-mobile-oss/auto-mobile#18790).
    Launch(&'a str),
    AllProcesses,
}

/// `xctrace record`'s arguments for a template, stopping by itself after `limit_ms`.
pub fn template_record_args(t: IosTemplate, udid: &str, target: Target<'_>, limit_ms: u64, output: &str) -> Vec<String> {
    let mut args: Vec<String> = ["record", "--template", t.template].into_iter().map(str::to_owned).collect();
    for i in t.instruments {
        args.extend(["--instrument".to_owned(), (*i).to_owned()]);
    }
    args.extend(["--device".to_owned(), udid.to_owned(), "--time-limit".to_owned(), format!("{limit_ms}ms")]);
    args.extend(["--output".to_owned(), output.to_owned(), "--no-prompt".to_owned()]);
    match target {
        Target::Attach(pid) => args.extend(["--attach".to_owned(), pid.to_string()]),
        Target::Launch(app) => args.extend(["--launch".to_owned(), "--".to_owned(), app.to_owned()]),
        Target::AllProcesses => args.push("--all-processes".to_owned()),
    }
    args
}

/// `xctrace export`'s arguments for one table of the first run.
pub fn export_args(trace: &str, schema: &str, output: &str) -> Vec<String> {
    vec![
        "export".into(),
        "--input".into(),
        trace.into(),
        "--xpath".into(),
        format!("/trace-toc/run[@number=\"1\"]/data/table[@schema=\"{schema}\"]"),
        "--output".into(),
        output.into(),
    ]
}

/// One cell of an exported row.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    /// The element's name: its engineering type (`start-time`, `string`, `process`), or
    /// `sentinel` for a missing value.
    pub kind: String,
    /// The value as Instruments shows it.
    pub fmt: String,
    /// The value as stored (nanoseconds for times and durations).
    pub text: String,
    /// A `process` cell's pid.
    pub pid: Option<i64>,
}

impl Cell {
    pub fn is_missing(&self) -> bool {
        self.kind == "sentinel"
    }

    fn number(&self) -> Option<u64> {
        self.text.trim().parse().ok()
    }
}

/// One exported table.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Table {
    pub schema: String,
    /// The columns' mnemonics, in cell order.
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Cell>>,
}

impl Table {
    fn column(&self, mnemonic: &str) -> Option<usize> {
        self.columns.iter().position(|c| c == mnemonic)
    }
}

fn own_text(node: roxmltree::Node<'_, '_>) -> String {
    node.children().filter(roxmltree::Node::is_text).filter_map(|t| t.text()).collect::<String>().trim().to_owned()
}

/// The element a cell stands for: itself, or the earlier one its `ref` names.
fn resolve<'a, 'input>(
    by_id: &HashMap<&str, roxmltree::Node<'a, 'input>>,
    node: roxmltree::Node<'a, 'input>,
) -> Result<roxmltree::Node<'a, 'input>, String> {
    match node.attribute("ref") {
        Some(id) => by_id.get(id).copied().ok_or_else(|| format!("an xctrace export cell refers to id {id}, which no earlier cell has")),
        None => Ok(node),
    }
}

/// The tables of an export.
pub fn tables(xml: &str) -> Result<Vec<Table>, String> {
    let doc = roxmltree::Document::parse(xml).map_err(|e| format!("not an xctrace export: {e}"))?;
    let root = doc.root_element();
    if root.tag_name().name() != "trace-query-result" {
        return Err(format!("not an xctrace export: the root element is <{}>", root.tag_name().name()));
    }
    let mut tables = Vec::new();
    for node in root.children().filter(|n| n.has_tag_name("node")) {
        let Some(schema) = node.children().find(|n| n.has_tag_name("schema")) else { continue };
        let columns = schema
            .children()
            .filter(|n| n.has_tag_name("col"))
            .map(|c| c.children().find(|n| n.has_tag_name("mnemonic")).map(own_text).unwrap_or_default())
            .collect();
        // Ids are scoped to the table; a ref always points at an earlier element.
        let mut by_id: HashMap<&str, roxmltree::Node<'_, '_>> = HashMap::new();
        let mut rows = Vec::new();
        for row in node.children().filter(|n| n.has_tag_name("row")) {
            let mut cells = Vec::new();
            for cell in row.children().filter(roxmltree::Node::is_element) {
                for inner in cell.descendants().filter(roxmltree::Node::is_element) {
                    if let Some(id) = inner.attribute("id") {
                        by_id.insert(id, inner);
                    }
                }
                let value = resolve(&by_id, cell)?;
                let pid = match value.children().find(|n| n.has_tag_name("pid")) {
                    Some(pid) => own_text(resolve(&by_id, pid)?).parse().ok(),
                    None => None,
                };
                cells.push(Cell {
                    kind: value.tag_name().name().to_owned(),
                    fmt: value.attribute("fmt").unwrap_or_default().to_owned(),
                    text: own_text(value),
                    pid,
                });
            }
            rows.push(cells);
        }
        tables.push(Table { schema: schema.attribute("name").unwrap_or_default().to_owned(), columns, rows });
    }
    Ok(tables)
}

/// The table named `schema` in an export, or why it isn't there.
pub fn table(xml: &str, schema: &str) -> Result<Table, String> {
    tables(xml)?
        .into_iter()
        .find(|t| t.schema == schema)
        .ok_or_else(|| format!("the trace has no `{schema}` table: this Xcode's SwiftUI instrument didn't record one"))
}

/// The items of a description set (`<transaction>, State<Int>, Body<A, B>`): split at the commas
/// outside angle brackets and parentheses.
fn descriptions(fmt: &str) -> Vec<&str> {
    let (mut depth, mut start, mut out) = (0i32, 0usize, Vec::new());
    for (i, c) in fmt.char_indices() {
        match c {
            '<' | '(' | '[' => depth += 1,
            '>' | ')' | ']' => depth -= 1,
            ',' if depth <= 0 => {
                out.push(fmt[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(fmt[start..].trim());
    out.retain(|s| !s.is_empty());
    out
}

/// The view a `swiftui-updates` row is a body evaluation of: the name Instruments resolved, or the
/// one in the node's description when it couldn't (a view made before the recording began).
fn view_of<'a>(update_type: &str, description: &'a str, view_name: &'a str) -> Option<&'a str> {
    let resolved = Some(view_name).filter(|n| !n.is_empty() && !n.starts_with('[') && !n.starts_with('<'));
    match body_of(description) {
        Some(body) => Some(resolved.unwrap_or(body)),
        None => resolved.filter(|_| update_type == "View Body Updates"),
    }
}

/// The evaluations a pass from `start_ns` to `end_ns` holds. `spans` is sorted by start, so they
/// are the run from the first one at or after its start: each pass costs its own evaluations, not
/// every one (#746's review). `visited` counts the evaluations looked at past the binary search,
/// the one that ends the run included, so a test holds the work to linear without a clock (#1698).
fn evaluations_of<'a>(spans: &'a [(u64, u64)], start_ns: u64, end_ns: u64, visited: &mut u64) -> Vec<&'a (u64, u64)> {
    let first = spans.partition_point(|(s, _)| *s < start_ns);
    spans[first..].iter().inspect(|_| *visited += 1).take_while(|(s, _)| *s <= end_ns).collect()
}

/// How many causes a view keeps.
const MAX_CAUSES: usize = 5;

/// Sums the view body evaluations of a `swiftui-updates` table (and, for the passes, a
/// `swiftui-update-groups` table) for the process `pid` (`None`: every process in the trace).
/// Times in the result are on the recording's clock: seconds from its start.
pub fn swiftui_summary(updates: &Table, groups: Option<&Table>, pid: Option<i64>) -> Result<Summary, String> {
    summarize(updates, groups, pid, &mut 0)
}

/// [`swiftui_summary`], counting in `visited` the evaluations its passes look at (see
/// [`evaluations_of`]).
fn summarize(updates: &Table, groups: Option<&Table>, pid: Option<i64>, visited: &mut u64) -> Result<Summary, String> {
    let need = |name: &str| {
        updates.column(name).ok_or_else(|| format!("the `{}` table has no `{name}` column: a schema this Xcode changed", updates.schema))
    };
    let (start, duration, kind, description) = (need("start")?, need("duration")?, need("update-type")?, need("description")?);
    let (view_name, process, causes) = (need("view-name")?, need("process")?, updates.column("root-causes"));

    static MISSING: Cell = Cell { kind: String::new(), fmt: String::new(), text: String::new(), pid: None };
    struct Sum {
        updates: u64,
        ns: u64,
        causes: HashMap<String, u64>,
    }
    let mut by_view: HashMap<String, Sum> = HashMap::new();
    let mut spans: Vec<(u64, u64)> = Vec::new();
    let mut summary = Summary::default();
    for row in &updates.rows {
        let cell = |i: usize| row.get(i).unwrap_or(&MISSING);
        summary.events += 1;
        let (Some(start_ns), Some(ns)) = (cell(start).number(), cell(duration).number()) else { continue };
        let at = start_ns as f64 / 1e9;
        summary.first_s = Some(summary.first_s.map_or(at, |f: f64| f.min(at)));
        summary.last_s = Some(summary.last_s.map_or(at, |l: f64| l.max(at)));
        if pid.is_some() && cell(process).pid != pid {
            continue;
        }
        let description = cell(description).text.as_str();
        let Some(view) = view_of(&cell(kind).text, description, &cell(view_name).text) else { continue };
        if !by_view.contains_key(view) {
            by_view.insert(view.to_owned(), Sum { updates: 0, ns: 0, causes: HashMap::new() });
        }
        let sum = by_view.get_mut(view).expect("inserted above");
        sum.updates += 1;
        sum.ns += ns;
        if let Some(causes) = causes {
            let fmt = cell(causes).fmt.as_str();
            let mut seen: Vec<&str> = Vec::new();
            for cause in descriptions(fmt) {
                // The node itself ends its own cause chain; once per row is enough.
                if cause != description && !seen.contains(&cause) {
                    seen.push(cause);
                    *sum.causes.entry(cause.to_owned()).or_default() += 1;
                }
            }
        }
        summary.updates += 1;
        spans.push((start_ns, ns));
    }

    // Time in outermost evaluations: an evaluation inside another's span is already counted.
    spans.sort_unstable();
    let mut covered_until = 0u64;
    for &(start_ns, ns) in &spans {
        if start_ns >= covered_until {
            summary.update_ms += ns as f64 / 1e6;
            covered_until = start_ns + ns;
        }
    }

    // A pass is an update group of the process with an evaluation in it; with no groups table,
    // every outermost evaluation is its own.
    let mut passes: Vec<(u64, u64)> = Vec::new();
    if let Some(groups) = groups
        && let (Some(start), Some(duration)) = (groups.column("start"), groups.column("duration"))
    {
        let process = groups.column("process");
        for row in &groups.rows {
            let of_process = match (pid, process) {
                (Some(pid), Some(i)) => row.get(i).is_some_and(|c| c.pid == Some(pid)),
                _ => true,
            };
            if let (true, Some(s), Some(d)) = (of_process, row.get(start).and_then(Cell::number), row.get(duration).and_then(Cell::number))
            {
                passes.push((s, d));
            }
        }
        passes.sort_unstable();
    }
    for (start_ns, ns) in passes {
        let inside = evaluations_of(&spans, start_ns, start_ns.saturating_add(ns), visited);
        if inside.is_empty() {
            continue;
        }
        summary.timeline.push(Pass {
            t_s: start_ns as f64 / 1e9,
            updates: u32::try_from(inside.len()).unwrap_or(u32::MAX),
            update_ms: inside.iter().map(|(_, d)| *d as f64 / 1e6).sum(),
        });
    }
    if summary.timeline.is_empty() {
        summary.timeline = spans.iter().map(|&(s, d)| Pass { t_s: s as f64 / 1e9, updates: 1, update_ms: d as f64 / 1e6 }).collect();
    }
    summary.passes = u32::try_from(summary.timeline.len()).unwrap_or(u32::MAX);

    summary.views = by_view
        .into_iter()
        .map(|(name, sum)| {
            let mut causes: Vec<(String, u64)> = sum.causes.into_iter().collect();
            causes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            View {
                name,
                updates: sum.updates,
                total_ms: sum.ns as f64 / 1e6,
                instances: 0,
                skips: None,
                causes: causes.into_iter().take(MAX_CAUSES).map(|(c, _)| c).collect(),
                by_cause: None,
                module: None,
                app: None,
            }
        })
        .collect();
    summary.views.sort_by(|a, b| b.updates.cmp(&a.updates).then_with(|| a.name.cmp(&b.name)));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first 14 rows of the `swiftui-updates` table and the first 6 of `swiftui-update-groups`,
    /// as Xcode 27.2's `xctrace export` wrote them for a host recording
    /// (`xctrace record --instrument SwiftUI --all-processes`): macOS's NotificationCenter, pid 780.
    const UPDATES: &str = include_str!("../testdata/xctrace-swiftui-updates-xcode27.2.xml");
    const GROUPS: &str = include_str!("../testdata/xctrace-swiftui-update-groups-xcode27.2.xml");

    #[test]
    fn templates_name_instruments_and_frames_is_refused_on_a_simulator() {
        for t in Template::ALL {
            assert_eq!(Template::parse(t.name()), Some(t));
        }
        assert_eq!(Template::parse("hitches"), None);
        assert_eq!(ios_template(Template::AppLaunch).map(|t| (t.template, t.launches)), Ok(("App Launch", true)));
        assert_eq!(ios_template(Template::Cpu).map(|t| t.template), Ok("Time Profiler"));
        assert_eq!(ios_template(Template::Allocations).map(|t| t.template), Ok("Allocations"));
        assert_eq!(ios_template(Template::System).map(|t| t.template), Ok("System Trace"));
        let why = ios_template(Template::Frames).expect_err("refused");
        assert!(why.contains("Hitches is not supported") && why.contains("frame monitor"), "{why}");
    }

    #[test]
    fn heavy_templates_are_bounded_and_args_launch_or_attach() {
        let system = ios_template(Template::System).expect("template");
        assert!(ios_max_seconds(system, 30) < 30);
        assert_eq!(ios_max_seconds(system, 3), 3);
        assert_eq!(ios_max_seconds(ios_template(Template::Cpu).expect("template"), 30), 30);
        assert_eq!(ios_max_seconds(system, 0), 1);
        let launch =
            template_record_args(ios_template(Template::AppLaunch).expect("template"), "U", Target::Launch("/a/X.app"), 5000, "o.trace");
        assert_eq!(&launch[launch.len() - 3..], ["--launch", "--", "/a/X.app"]);
        let attach = template_record_args(system, "U", Target::Attach(42), 3000, "o.trace");
        assert!(attach.windows(2).any(|w| w == ["--instrument", "Time Profiler"]));
        assert!(attach.windows(2).any(|w| w == ["--time-limit", "3000ms"]));
        assert_eq!(&attach[attach.len() - 2..], ["--attach", "42"]);
        let all = template_record_args(system, "U", Target::AllProcesses, 3000, "o.trace");
        assert_eq!(all.last().map(String::as_str), Some("--all-processes"));
    }

    #[test]
    fn reads_xctrace_and_runtime_versions() {
        assert_eq!(version("xctrace version 27.2 (27B52)\n"), Some(Version { major: 27, minor: 2 }));
        assert_eq!(version("xctrace version 26.6 (17F42)"), Some(Version { major: 26, minor: 6 }));
        assert_eq!(version("xctrace version 28 (28A1)"), Some(Version { major: 28, minor: 0 }));
        assert_eq!(version("xcrun: error: unable to find utility \"xctrace\""), None);
        assert_eq!(runtime_version("com.apple.CoreSimulator.SimRuntime.iOS-26-5"), Some((26, 5)));
        assert_eq!(runtime_version("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), Some((27, 2)));
        assert_eq!(runtime_version("27.2"), Some((27, 2)));
        assert_eq!(runtime_version("iOS"), None);
    }

    #[test]
    fn refuses_only_what_was_measured() {
        let xcode = |major, minor| Some(Version { major, minor });
        assert!(refusal(xcode(27, 2), Some((27, 2)), false, true).expect("custom set").contains("default device set"));
        assert!(refusal(xcode(26, 6), Some((26, 5)), true, true).expect("known bad pair").contains("never finishes saving"));
        assert_eq!(refusal(xcode(27, 2), Some((27, 2)), true, true), None);
        assert_eq!(refusal(xcode(27, 2), Some((26, 5)), true, true), None);
        let empty = refusal(xcode(27, 2), Some((27, 2)), true, false).expect("a runtime that writes no data");
        assert!(empty.contains("SwiftUITracingSupport") && empty.contains("source `trace`"), "{empty}");
        // An unknown version is tried, under the runner's deadline.
        assert_eq!(refusal(None, None, true, true), None);
    }

    #[test]
    fn builds_the_record_and_export_commands() {
        assert_eq!(
            record_args(SWIFTUI_TEMPLATE, "UDID-1", 4242, 5, "/tmp/x.trace").join(" "),
            "record --template SwiftUI --device UDID-1 --attach 4242 --time-limit 5s --output /tmp/x.trace --no-prompt"
        );
        assert_eq!(
            export_args("/tmp/x.trace", SWIFTUI_UPDATES, "/tmp/u.xml"),
            [
                "export",
                "--input",
                "/tmp/x.trace",
                "--xpath",
                "/trace-toc/run[@number=\"1\"]/data/table[@schema=\"swiftui-updates\"]",
                "--output",
                "/tmp/u.xml"
            ]
        );
    }

    #[test]
    fn reads_a_real_export_and_resolves_its_refs() {
        let t = table(UPDATES, SWIFTUI_UPDATES).expect("table");
        assert_eq!(t.columns.len(), 18);
        assert_eq!(&t.columns[..6], ["start", "duration", "id", "update-type", "allocations", "description"]);
        assert_eq!(t.rows.len(), 14);
        let col = |name: &str| t.column(name).expect(name);
        let first = &t.rows[0];
        assert_eq!((first[col("start")].text.as_str(), first[col("start")].fmt.as_str()), ("8520197292", "00:08.520.197"));
        assert_eq!(first[col("description")].text, "DynamicBody<ViewBodyAccessor<MainView>, MainThreadFlags>");
        assert_eq!((first[col("process")].fmt.as_str(), first[col("process")].pid), ("NotificationCenter (780)", Some(780)));
        // The second row's process, update type and view name are refs to the first's.
        let second = &t.rows[1];
        assert_eq!(second[col("process")], first[col("process")]);
        assert_eq!(second[col("update-type")].text, "Other Updates");
        assert_eq!(second[col("view-name")].text, "[unknown view: created before tracing started?]");
        // A missing value.
        assert!(second[col("downstream-cost")].is_missing() && !first[col("downstream-cost")].is_missing());
        assert!(table(UPDATES, SWIFTUI_GROUPS).expect_err("other table").contains("no `swiftui-update-groups` table"));
        assert!(tables("<plist/>").expect_err("not an export").contains("not an xctrace export"));
        assert!(tables("nope").expect_err("not xml").contains("not an xctrace export"));
    }

    #[test]
    fn sums_the_body_evaluations_of_a_real_export() {
        let updates = table(UPDATES, SWIFTUI_UPDATES).expect("updates");
        let groups = table(GROUPS, SWIFTUI_GROUPS).expect("groups");
        let s = swiftui_summary(&updates, Some(&groups), Some(780)).expect("summary");
        // 14 rows; 6 are bodies (5 views and a modifier), the rest are other graph updates.
        assert_eq!((s.events, s.updates), (14, 6));
        let names: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.updates)).collect();
        assert_eq!(
            names,
            [
                ("MainView", 1),
                ("ModalModifier", 1),
                ("NotificationAndWidgetStack", 1),
                ("NotificationsList", 1),
                ("NotificationsListView", 1),
                ("_GlassEffectContainer", 1)
            ]
        );
        let main = &s.views[0];
        assert!((main.total_ms - 0.112_416).abs() < 1e-9, "{}", main.total_ms);
        // Its own node is not its cause; the transaction that started the update is, once.
        assert_eq!(main.causes, ["<transaction>"]);
        let modal = &s.views[1];
        assert_eq!(modal.causes, ["<transaction>", "DynamicBody<ViewBodyAccessor<MainView>, MainThreadFlags>"]);
        // All six are inside the first group, a 0.63 ms transaction.
        assert_eq!(s.passes, 1);
        assert_eq!(s.timeline[0].updates, 6);
        assert!((s.timeline[0].t_s - 8.520_143).abs() < 1e-3, "{}", s.timeline[0].t_s);
        assert!(s.update_ms > 0.0 && s.update_ms <= s.views.iter().map(|v| v.total_ms).sum::<f64>() + 1e-9);
        // Another process's rows are not this app's.
        let other = swiftui_summary(&updates, Some(&groups), Some(1)).expect("summary");
        assert_eq!((other.events, other.updates, other.passes), (14, 0, 0));
        // Without the groups table every outermost evaluation is a pass of its own.
        assert_eq!(swiftui_summary(&updates, None, None).expect("summary").passes, 6);
    }

    #[test]
    fn a_resolved_view_name_wins_and_a_changed_schema_is_named() {
        let xml = r#"<?xml version="1.0"?>
<trace-query-result>
<node xpath='//trace-toc[1]/run[1]/data[1]/table[1]'><schema name="swiftui-updates"><col><mnemonic>start</mnemonic></col><col><mnemonic>duration</mnemonic></col><col><mnemonic>update-type</mnemonic></col><col><mnemonic>description</mnemonic></col><col><mnemonic>view-name</mnemonic></col><col><mnemonic>process</mnemonic></col><col><mnemonic>root-causes</mnemonic></col></schema>
<row><start-time id="1" fmt="00:00.001">1000000</start-time><duration id="2" fmt="1 ms">1000000</duration><swiftui-update id="3" fmt="View Body Updates">View Body Updates</swiftui-update><string id="4" fmt="x">StaticBody&lt;ViewBodyAccessor&lt;CounterLabel&gt;, MainThreadFlags&gt;</string><string id="5" fmt="CounterLabel">CounterLabel</string><process id="6" fmt="App (7)"><pid id="7" fmt="7">7</pid></process><description-set id="8" fmt="@State RootView.tick, Dictionary&lt;A, B&gt;, @State RootView.tick"/></row>
<row><start-time id="9" fmt="00:00.0015">1500000</start-time><duration id="10" fmt="0.1 ms">100000</duration><swiftui-update ref="3"/><string id="11" fmt="x">Layout</string><string id="12" fmt="Row">Row</string><process ref="6"/><sentinel/></row>
<row><start-time id="13" fmt="00:00.003">3000000</start-time><duration ref="2"/><swiftui-update id="14" fmt="Other Updates">Other Updates</swiftui-update><string ref="11"/><string ref="12"/><process ref="6"/><sentinel/></row>
</node></trace-query-result>"#;
        let t = table(xml, SWIFTUI_UPDATES).expect("table");
        let s = swiftui_summary(&t, None, Some(7)).expect("summary");
        // Row 2 is a view body by its type and resolved name, nested in row 1's span; row 3 is
        // neither a body node nor typed as one.
        assert_eq!(s.views.iter().map(|v| (v.name.as_str(), v.updates)).collect::<Vec<_>>(), [("CounterLabel", 1), ("Row", 1)]);
        assert_eq!(s.views[0].causes, ["@State RootView.tick", "Dictionary<A, B>"]);
        assert!((s.update_ms - 1.0).abs() < 1e-9, "{}", s.update_ms);
        assert_eq!(s.passes, 2);
        let broken = xml.replace("<col><mnemonic>view-name</mnemonic></col>", "");
        let e = swiftui_summary(&table(&broken, SWIFTUI_UPDATES).expect("table"), None, None).expect_err("schema");
        assert!(e.contains("no `view-name` column"), "{e}");
        let dangling = xml.replace(
            "<process ref=\"6\"/><sentinel/></row>\n<row><start-time id=\"13\"",
            "<process ref=\"99\"/><sentinel/></row>\n<row><start-time id=\"13\"",
        );
        assert!(tables(&dangling).expect_err("ref").contains("refers to id 99"));
    }

    /// A long recording's passes are found in work linear in its rows: scanning every body for
    /// every group is quadratic (300 s at 60 groups and 1,200 bodies a second: ~1e10 comparisons).
    /// The work is counted, not timed, so a busy host can't fail it (#1698): 30 s here, where a
    /// quadratic scan would look at 6.5e7 bodies instead of under 4e4.
    #[test]
    fn a_long_recording_builds_its_passes_in_linear_work() {
        let cell = |kind: &str, text: String| Cell { kind: kind.into(), fmt: text.clone(), text, pid: None };
        let process = Cell { kind: "process".into(), pid: Some(7), ..Cell::default() };
        let (groups_n, per_group) = (1_800u64, 20u64);
        let mut updates = Table {
            schema: SWIFTUI_UPDATES.into(),
            columns: ["start", "duration", "update-type", "description", "view-name", "process"].map(str::to_owned).to_vec(),
            rows: Vec::new(),
        };
        let mut groups = Table {
            schema: SWIFTUI_GROUPS.into(),
            columns: ["start", "duration", "process"].map(str::to_owned).to_vec(),
            rows: Vec::new(),
        };
        // A group every 16.6 ms, 1 ms long, with `per_group` 10 us bodies inside it; listed newest
        // first, so the sort is exercised too.
        for g in (0..groups_n).rev() {
            let start = g * 16_600_000;
            groups.rows.push(vec![cell("start-time", start.to_string()), cell("duration", "1000000".into()), process.clone()]);
            for b in 0..per_group {
                updates.rows.push(vec![
                    cell("start-time", (start + b * 40_000).to_string()),
                    cell("duration", "10000".into()),
                    cell("swiftui-update", "View Body Updates".into()),
                    cell("string", "x".into()),
                    cell("string", format!("V{b}")),
                    process.clone(),
                ]);
            }
        }
        let mut visited = 0;
        let s = summarize(&updates, Some(&groups), Some(7), &mut visited).expect("summary");
        assert_eq!((s.passes, s.updates), (groups_n as u32, groups_n * per_group));
        assert!(s.timeline.iter().all(|p| p.updates == per_group as u32));
        assert!((s.timeline[1].t_s - 0.0166).abs() < 1e-9, "{}", s.timeline[1].t_s);
        // Each pass looks at its own bodies and the one after them that ends its run; the last
        // pass has none after it.
        assert_eq!(visited, groups_n * (per_group + 1) - 1);
        assert_eq!(swiftui_summary(&updates, Some(&groups), Some(7)).expect("summary"), s, "the public call is the same summary");
    }

    #[test]
    fn a_pass_looks_only_at_its_own_run_of_evaluations() {
        let spans = [(10, 1), (20, 1), (30, 1), (40, 1), (50, 1)];
        let mut visited = 0;
        assert_eq!(evaluations_of(&spans, 20, 30, &mut visited), [&(20, 1), &(30, 1)]);
        assert_eq!(visited, 3, "two inside and the one that ends the run");
        let mut visited = 0;
        assert!(evaluations_of(&spans, 31, 39, &mut visited).is_empty());
        assert_eq!(visited, 1);
        let mut visited = 0;
        assert!(evaluations_of(&spans, 60, 70, &mut visited).is_empty());
        assert_eq!(visited, 0, "past the last one there is nothing to look at");
        let mut visited = 0;
        assert_eq!(evaluations_of(&spans, 45, u64::MAX, &mut visited), [&(50, 1)]);
        assert_eq!(visited, 1);
    }

    #[test]
    fn splits_a_description_set_outside_brackets() {
        assert_eq!(descriptions("<transaction>, Body<A, B>, (X Y, Z), plain"), ["<transaction>", "Body<A, B>", "(X Y, Z)", "plain"]);
        assert_eq!(descriptions(""), Vec::<&str>::new());
        assert_eq!(descriptions("one"), ["one"]);
    }
}
