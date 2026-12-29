//! On-demand system traces (#668): what each capture template and category asks of the device's
//! `perfetto`, and the summary a finished trace gets without `trace_processor_shell`. The iOS side
//! of a template (its Instruments template, its refusal, `xctrace`'s arguments) is in
//! [`crate::xctrace`]. Pure: `sim-android`'s `perfetto.rs` and `sim-api`'s `trace.rs` run the tools.

use std::collections::BTreeSet;

use serde::Serialize;

use crate::perfetto::Trace;
use crate::query::{self, Profile, Window};
use crate::xctrace::{Table, Template};
use crate::{choreographer, xctrace_stream};

/// The longest trace, in seconds, and the length when a call names none: AutoMobile's.
pub const MAX_SECONDS: f64 = 300.0;
pub const DEFAULT_SECONDS: f64 = 30.0;
/// The largest trace buffer, and the defaults for a template and for categories: AutoMobile's.
pub const MAX_BUFFER_MB: u32 = 256;
pub const TEMPLATE_BUFFER_MB: u32 = 64;
pub const CATEGORIES_BUFFER_MB: u32 = 32;
/// The functions a summary lists.
pub const TOP: usize = 10;

/// The template `name` names, or what to give instead.
pub fn template(name: &str) -> Result<Template, String> {
    Template::parse(name).ok_or_else(|| {
        let names = Template::ALL.map(Template::name).join(", ");
        match name {
            "hangs" => "there is no `hangs` template: Xcode 27.2's Instruments has none (`xctrace list templates`). Record `cpu`, \
                 then `perf_record_query {query: \"hangs\"}` reads the main thread's stalls from it"
                .to_owned(),
            "hitches" => "there is no `hitches` template: `frames` is the one for frame times".to_owned(),
            _ => format!("template `{name}` isn't one of {names}"),
        }
    })
}

/// Atrace categories and ftrace events a caller may pick instead of a template, Android only.
pub const CATEGORIES: [&str; 8] = ["sched", "gfx", "view", "am", "wm", "binder_driver", "memory", "app"];

const SCHED: &[&str] = &[
    "sched/sched_switch",
    "sched/sched_waking",
    "sched/sched_wakeup",
    "sched/sched_process_exit",
    "sched/sched_process_free",
    "task/task_newtask",
    "task/task_rename",
];

/// What a trace records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum What {
    Template(Template),
    /// Some of [`CATEGORIES`].
    Categories(Vec<String>),
}

impl What {
    /// The buffer when the caller names none, in MB.
    pub fn buffer_mb(&self) -> u32 {
        match self {
            What::Template(_) => TEMPLATE_BUFFER_MB,
            What::Categories(_) => CATEGORIES_BUFFER_MB,
        }
    }
}

/// `names` as categories: each one known, no repeats, and `app` only with an app to trace.
pub fn categories(names: Vec<String>, app: Option<&str>) -> Result<What, String> {
    if names.is_empty() {
        return Err(format!("`categories` names at least one of {}", CATEGORIES.join(", ")));
    }
    let mut out: Vec<String> = Vec::new();
    for name in names {
        if !CATEGORIES.contains(&name.as_str()) {
            return Err(format!("category `{name}` isn't one of {}", CATEGORIES.join(", ")));
        }
        if name == "app" && app.is_none() {
            return Err("give `bundle_id`: the `app` category traces one app's own sections".into());
        }
        if !out.contains(&name) {
            out.push(name);
        }
    }
    Ok(What::Categories(out))
}

/// `text` as a protobuf text-format string. An app's id is checked before it gets here; this keeps
/// the config whole whatever it is.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The text config `perfetto --txt -c -` takes for `what`, about `app` when there is one.
/// `duration_ms` is the recorder's own limit: it stops by itself then, whoever started it.
pub fn perfetto_config(what: &What, app: Option<&str>, buffer_mb: u32, duration_ms: u64) -> String {
    let mut events: BTreeSet<&str> = BTreeSet::from(["ftrace/print", "power/suspend_resume"]);
    let mut atrace: Vec<&str> = Vec::new();
    let mut sources: Vec<String> = Vec::new();
    match what {
        What::Template(t) => {
            events.extend(["sched/sched_switch", "sched/sched_waking", "sched/sched_wakeup"]);
            match t {
                Template::System => {
                    events.extend(SCHED);
                    events.extend(["power/cpu_frequency", "power/cpu_idle"]);
                    atrace.extend(["gfx", "view", "am", "wm", "binder_driver"]);
                }
                Template::AppLaunch => atrace.extend(["am", "wm", "gfx", "view", "dalvik", "binder_driver"]),
                Template::Frames => {
                    atrace.extend(["gfx", "view", "input"]);
                    // A physical device's; simee's emulator writes none (measured 2026-12-04).
                    sources.push("data_sources { config { name: \"android.surfaceflinger.frametimeline\" } }".into());
                }
                Template::Cpu => {
                    atrace.extend(["gfx", "view"]);
                    // With no app, every process is sampled.
                    let scope = app.map(|a| format!(" scope {{ target_cmdline: {} }}", quoted(a))).unwrap_or_default();
                    sources.push(format!(
                        "data_sources {{ config {{ name: \"linux.perf\" perf_event_config {{ timebase {{ frequency: 100 }} \
                         callstack_sampling {{{scope} }} }} }} }}"
                    ));
                }
                Template::Allocations => sources.push(format!(
                    "data_sources {{ config {{ name: \"android.heapprofd\" heapprofd_config {{ sampling_interval_bytes: 4096 \
                     process_cmdline: {} shmem_size_bytes: 8388608 }} }} }}",
                    quoted(app.unwrap_or_default())
                )),
            }
        }
        What::Categories(names) => {
            for name in names {
                match name.as_str() {
                    "sched" => events.extend(SCHED),
                    "binder_driver" => {
                        events.extend(["binder/binder_transaction", "binder/binder_transaction_received"]);
                        atrace.push("binder_driver");
                    }
                    "memory" => {
                        events.extend(["kmem/rss_stat", "oom/oom_score_adj_update"]);
                        sources.push(
                            "data_sources { config { name: \"linux.sys_stats\" sys_stats_config { meminfo_period_ms: 1000 \
                             vmstat_period_ms: 1000 } } }"
                                .into(),
                        );
                    }
                    // `atrace_apps` below.
                    "app" => {}
                    other => atrace.push(other),
                }
            }
        }
    }
    // A template's app sections are every app's when it names none; categories say `app` for that.
    let apps = app.or(matches!(what, What::Template(_)).then_some("*"));
    let ftrace: String = events
        .iter()
        .map(|e| format!("  ftrace_events: \"{e}\"\n"))
        .chain(atrace.iter().map(|c| format!("  atrace_categories: \"{c}\"\n")))
        .chain(apps.map(|a| format!("  atrace_apps: {}\n", quoted(a))))
        .collect();
    let extra: String = sources.iter().map(|s| format!("{s}\n")).collect();
    format!(
        "buffers {{ size_kb: {} fill_policy: RING_BUFFER }}\n\
         data_sources {{ config {{ name: \"linux.process_stats\" process_stats_config {{ scan_all_processes_on_start: true }} }} }}\n\
         data_sources {{ config {{ name: \"android.packages_list\" }} }}\n\
         data_sources {{ config {{ name: \"linux.ftrace\" ftrace_config {{\n{ftrace}}} }} }}\n\
         {extra}duration_ms: {duration_ms}\nflush_period_ms: 1000\n",
        buffer_mb * 1024
    )
}

/// The app's frames in a trace.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Frames {
    pub count: usize,
    /// Frames whose own work took longer than `budget_ms`.
    pub over_budget: usize,
    pub budget_ms: f64,
    /// The display's refresh rate, whose period is the budget.
    pub refresh_hz: f64,
    pub p50_ms: f64,
    pub p95_ms: f64,
    pub worst_ms: f64,
}

/// A function and the samples whose innermost named frame it was.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Function {
    pub function: String,
    pub samples: u64,
    pub pct: f64,
}

/// One phase of an app's launch.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Phase {
    pub phase: String,
    pub start_ms: f64,
    pub duration_ms: f64,
}

/// What a trace says, in brief. With none of the three, `no_summary` says why.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<Frames>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub functions: Option<Vec<Function>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub launch: Option<Vec<Phase>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub no_summary: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub limits: Vec<String>,
}

impl Summary {
    /// A summary that isn't one, and why.
    pub fn none(why: impl Into<String>) -> Summary {
        Summary { no_summary: Some(why.into()), ..Summary::default() }
    }
}

fn ms(ns: u64) -> f64 {
    (ns as f64 / 1e4).round() / 100.0
}

/// The summary of an Android trace: frames of the process `pid` (every process's with `None`) and,
/// where callstacks were sampled, the functions they were in. The display ran at `refresh_hz`.
pub fn perfetto_summary(what: &What, trace: &Trace, pid: Option<u32>, refresh_hz: f64) -> Summary {
    let mut out = Summary::default();
    let found = choreographer::frames(trace, pid);
    if !found.is_empty() {
        let s = choreographer::summarize(&found, refresh_hz);
        out.frames = Some(Frames {
            count: s.frames,
            over_budget: s.over_budget,
            budget_ms: ms(s.budget_ns),
            refresh_hz,
            p50_ms: ms(s.p50_ns),
            p95_ms: ms(s.p95_ns),
            worst_ms: ms(s.worst.as_ref().map_or(0, choreographer::Frame::duration_ns)),
        });
        out.limits.push(format!(
            "frames are the app's own work (Choreographer#doFrame) against a {refresh_hz} Hz budget, not the time to display"
        ));
        if pid.is_none() {
            out.limits.push("frames are every process's: no running app was named".into());
        }
    }
    if !trace.perf_samples.is_empty() {
        let top = query::top(&Profile::from_perfetto(trace, query::DEFAULT_HANG_MS), Window::default(), TOP);
        out.functions = Some(
            top.functions
                .into_iter()
                .filter(|f| f.self_weight > 0)
                .map(|f| Function { function: f.function, samples: f.self_weight, pct: f.self_pct })
                .collect(),
        );
    }
    if trace.lost {
        out.limits.push("the trace lost data: its buffer filled before it was read (give a larger `buffer_mb`)".into());
    }
    let template = match what {
        What::Template(t) => Some(*t),
        What::Categories(_) => None,
    };
    if template == Some(Template::AppLaunch) {
        out.limits.push(
            "launch phases need the optional trace_processor_shell (its android_startups table), which simee doesn't run: \
             `startup_time` measures the launch"
                .into(),
        );
    }
    if out.frames.is_none() && out.functions.is_none() {
        out.no_summary = Some(match template {
            Some(Template::Allocations) => {
                "heap samples need the optional trace_processor_shell (its heap_profile_allocation table), which simee doesn't run: \
                 open the trace in ui.perfetto.dev"
                    .into()
            }
            Some(Template::Cpu) => {
                "no callstack was sampled: the app did nothing, or it is a release build that isn't profileable from the shell".into()
            }
            None if !matches!(what, What::Categories(c) if c.iter().any(|c| c == "view")) => {
                "frames come from the `view` category, which this trace doesn't have: open it in ui.perfetto.dev".into()
            }
            _ => "the app drew no frame while the trace ran".into(),
        });
    }
    out
}

/// The summary of a Time Profiler export's functions.
pub fn profile_summary(top: xctrace_stream::Leaves) -> Summary {
    if top.samples == 0 {
        return Summary::none("Time Profiler took no sample: the app did nothing while the trace ran");
    }
    let pct = |n: u64| (n as f64 * 1000.0 / top.samples as f64).round() / 10.0;
    let functions = top.functions.into_iter().map(|(function, samples)| Function { pct: pct(samples), function, samples }).collect();
    Summary { functions: Some(functions), ..Summary::default() }
}

/// The exported table of an app's launch phases.
pub const LIFE_CYCLE: &str = "life-cycle-period";

/// The summary of an App Launch export's phases ([`LIFE_CYCLE`]).
pub fn launch_summary(table: &Table) -> Summary {
    let column = |name: &str| table.columns.iter().position(|c| c == name);
    let (Some(start), Some(duration), Some(period)) = (column("start"), column("duration"), column("period")) else {
        return Summary::none(format!("the `{LIFE_CYCLE}` table has other columns than Xcode 27.2's: open the trace in Instruments"));
    };
    let phases: Vec<Phase> = table
        .rows
        .iter()
        .filter_map(|row| {
            let ns = |i: usize| row.get(i).and_then(|c| c.text.trim().parse::<u64>().ok());
            let name = row.get(period).map(|c| if c.fmt.is_empty() { c.text.clone() } else { c.fmt.clone() })?;
            // `Initializing - …` is the process before `main`; the life after the launch
            // (`Foreground - Active`) is not a phase of it.
            let launching = name.starts_with("Initializing") || name.starts_with("Launching");
            launching.then_some(Phase { phase: name, start_ms: ms(ns(start)?), duration_ms: ms(ns(duration)?) })
        })
        .collect();
    if phases.is_empty() {
        return Summary::none(
            "the trace holds no launch phase: the app may have been launched before it began, or didn't finish launching",
        );
    }
    Summary { launch: Some(phases), ..Summary::default() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::perfetto::testing::{prints, trace};
    use crate::perfetto::{CpuMode, PerfSample, read};

    fn config(what: &What, app: Option<&str>) -> String {
        perfetto_config(what, app, what.buffer_mb(), 30_000)
    }

    /// Every config bounds itself, whoever asked for it, and closes what it opens.
    #[test]
    fn each_template_asks_for_its_sources_and_its_own_end() {
        for t in Template::ALL {
            let c = config(&What::Template(t), Some("com.example.app"));
            assert!(c.contains("duration_ms: 30000\n") && c.contains("size_kb: 65536 "), "{c}");
            assert!(c.contains("atrace_apps: \"com.example.app\"") && c.contains("ftrace_events: \"ftrace/print\""), "{c}");
            assert_eq!(c.matches('{').count(), c.matches('}').count(), "{c}");
            assert_eq!(c.contains("linux.perf"), t == Template::Cpu, "{c}");
            assert_eq!(c.contains("android.heapprofd"), t == Template::Allocations, "{c}");
            assert_eq!(c.contains("frametimeline"), t == Template::Frames, "{c}");
            assert_eq!(c.contains("power/cpu_frequency"), t == Template::System, "{c}");
        }
        let cpu = config(&What::Template(Template::Cpu), Some("com.example.app"));
        assert!(cpu.contains("callstack_sampling { scope { target_cmdline: \"com.example.app\" } }"), "{cpu}");
        let all = config(&What::Template(Template::Cpu), None);
        assert!(all.contains("callstack_sampling { }") && all.contains("atrace_apps: \"*\""), "{all}");
    }

    #[test]
    fn categories_add_only_what_they_name() {
        let names = |n: &[&str]| n.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        let c = config(&categories(names(&["gfx", "memory", "gfx"]), None).expect("categories"), None);
        assert_eq!(c.matches("atrace_categories: \"gfx\"").count(), 1, "{c}");
        assert!(c.contains("kmem/rss_stat") && c.contains("linux.sys_stats") && c.contains("size_kb: 32768 "), "{c}");
        assert!(!c.contains("sched_switch") && !c.contains("atrace_apps"), "{c}");
        let app = config(&categories(names(&["app"]), Some("a.b")).expect("app"), Some("a.b"));
        assert!(app.contains("atrace_apps: \"a.b\"") && !app.contains("atrace_categories"), "{app}");
        assert!(categories(names(&["app"]), None).expect_err("no app").starts_with("give `bundle_id`"));
        assert!(categories(names(&["disk"]), None).expect_err("unknown").contains("`disk` isn't one of sched"));
        assert!(categories(Vec::new(), None).is_err());
    }

    #[test]
    fn a_template_that_does_not_exist_names_what_to_use() {
        assert_eq!(template("cpu"), Ok(Template::Cpu));
        assert!(template("hangs").expect_err("hangs").contains("Record `cpu`"));
        assert!(template("hitches").expect_err("hitches").contains("`frames`"));
        assert!(template("nope").expect_err("nope").contains("system, app_launch, frames, cpu, allocations"));
    }

    #[test]
    fn an_android_summary_counts_the_apps_own_frames() {
        const MS: u64 = 1_000_000;
        let t = read(&trace(&[prints(&[
            (10 * MS, 100, "B|100|Choreographer#doFrame 1"),
            (15 * MS, 100, "E|100"),
            (20 * MS, 200, "B|200|Choreographer#doFrame 9"),
            (22 * MS, 200, "E|200"),
            (30 * MS, 100, "B|100|Choreographer#doFrame 2"),
            (70 * MS, 100, "E|100"),
        ])]))
        .expect("trace");
        let frames = What::Template(Template::Frames);
        let s = perfetto_summary(&frames, &t, Some(100), 60.0);
        let f = s.frames.expect("frames");
        assert_eq!((f.count, f.over_budget, f.worst_ms, f.budget_ms), (2, 1, 40.0, 16.67));
        assert_eq!((s.no_summary, s.limits.len()), (None, 1));
        assert_eq!(perfetto_summary(&frames, &t, None, 60.0).frames.expect("all").count, 3);
        let quiet = perfetto_summary(&frames, &t, Some(300), 60.0);
        assert!(quiet.frames.is_none() && quiet.no_summary.expect("why").contains("drew no frame"));
        let heap = perfetto_summary(&What::Template(Template::Allocations), &Trace::default(), Some(1), 60.0);
        assert!(heap.no_summary.expect("why").contains("trace_processor_shell"));
        let sched = perfetto_summary(&What::Categories(vec!["sched".into()]), &Trace::default(), None, 60.0);
        assert!(sched.no_summary.expect("why").contains("`view` category"));
    }

    #[test]
    fn sampled_callstacks_become_the_top_functions() {
        let sample = |ts, leaf: &str| PerfSample {
            ts,
            cpu: 0,
            pid: 1,
            tid: 1,
            mode: CpuMode::User,
            frames: vec!["main".into(), leaf.into()],
            mappings: vec!["app".into(), "app".into()],
            unwind_error: None,
        };
        let t = Trace { perf_samples: vec![sample(1, "parse"), sample(2, "parse"), sample(3, "draw")], ..Trace::default() };
        let s = perfetto_summary(&What::Template(Template::Cpu), &t, Some(1), 60.0);
        let got: Vec<(String, u64)> = s.functions.expect("functions").into_iter().map(|f| (f.function, f.samples)).collect();
        assert_eq!(got, [("parse".to_owned(), 2), ("draw".to_owned(), 1)]);
    }

    /// The fixture is AutoMobile's (`xctrace-life-cycle-period.xml`): the table's shape, not a capture.
    #[test]
    fn a_launch_lists_its_phases_and_not_the_life_after_it() {
        let xml = include_str!("../testdata/xctrace-life-cycle-period-synthetic.xml");
        let s = launch_summary(&crate::xctrace::table(xml, LIFE_CYCLE).expect("table"));
        let phases = s.launch.expect("phases");
        let got: Vec<(&str, f64, f64)> = phases.iter().map(|p| (p.phase.as_str(), p.start_ms, p.duration_ms)).collect();
        assert_eq!(
            got,
            [
                ("Launching - Process Creation", 100.0, 120.0),
                ("Launching - UIKit Initialization", 220.0, 300.0),
                ("Launching - Initial Frame Rendering", 520.0, 80.0)
            ]
        );
        assert!(launch_summary(&Table::default()).no_summary.expect("why").contains("other columns"));
    }

    #[test]
    fn no_sample_is_a_reason_and_samples_are_shares() {
        let top = |samples, functions| profile_summary(xctrace_stream::Leaves { samples, functions });
        assert!(top(0, Vec::new()).no_summary.is_some());
        let s = top(3, vec![("parse".to_owned(), 2)]);
        assert_eq!(s.functions.expect("functions"), [Function { function: "parse".into(), samples: 2, pct: 66.7 }]);
    }
}
