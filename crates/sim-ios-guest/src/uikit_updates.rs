//! UIKit's own update signposts, for `ui_updates {source: "uikit"}` on iOS (#741): how many
//! update cycles a running app went through over a window, what they cost, and which UIKit and
//! Core Animation work ran in them, from `log stream --signpost --style ndjson` in the device. No
//! library in the app: UIKit and Core Animation emit these while a stream is attached.
//!
//! What the stream carries for an app on iOS 27.2 (docs/research/swiftui-updates.md, "UIKit
//! screens"): UIKit's `UpdateSequence` (one per main run loop update cycle that had work, its
//! message ending `instructionCountDelta=<n>`), Core Animation's `Commit` (one per transaction
//! committed), and UIKit intervals such as `TableView`/`CellForRow` (a cell dequeued and
//! configured). A long cycle or commit is logged under the category's `.Stalls` twin
//! (`UpdateCycle.Stalls`, `Transaction.Stalls`) instead of the plain one, so both count. Each is an `event` whose message begins with the interval's begin time in mach
//! ticks and whose `machTimestamp` is its end (as `hitches` reads them), or a begin/end pair.
//!
//! Pure: lines and a [`StreamClock`] in, a [`Summary`] out; the stream is `sim-api`'s.

use std::collections::BTreeMap;

use sim_core::signpost::StreamClock;
use sim_core::signposts::{Kind, Pairer, parse_line};

/// UIKit's subsystem.
pub const UIKIT: &str = "com.apple.UIKit";
/// Core Animation's subsystem.
pub const CORE_ANIMATION: &str = "com.apple.coreanimation";

/// The device `log` predicate for one process's UIKit and Core Animation signposts.
pub fn predicate(pid: u32) -> String {
    format!("(subsystem == \"{UIKIT}\" OR subsystem == \"{CORE_ANIMATION}\") AND processID == {pid}")
}

/// The arguments of the in-device `log` that streams them.
pub fn log_args(pid: u32) -> Vec<String> {
    sim_core::signpost::stream_args(Some(&predicate(pid)))
}

/// An event longer than this isn't read as an interval: its message's leading number is
/// something other than a begin time.
const MAX_EVENT_S: f64 = 60.0;

/// One kind of signpost over the window.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Row {
    pub subsystem: String,
    pub category: String,
    pub name: String,
    /// How many ended in the window.
    pub count: u64,
    /// Their summed length, for those that have one.
    pub total_ms: f64,
    /// Their summed `instructionCountDelta`, when their messages carry it.
    pub instructions: Option<u64>,
}

/// One Core Animation commit and the UIKit update cycles that ended since the one before it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frame {
    pub t_s: f64,
    pub cycles: u32,
    pub cycle_ms: f64,
}

/// What a window's signposts say.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// UIKit `UpdateSequence`s: the app's update cycles that had work.
    pub cycles: u64,
    /// Their summed length.
    pub cycle_ms: f64,
    /// Their summed `instructionCountDelta` (CPU instructions), when given.
    pub instructions: Option<u64>,
    /// Of them, those UIKit logged as stalls (category `UpdateCycle.Stalls`: a long cycle is
    /// logged there instead of `UpdateCycle`, not as well).
    pub stalls: u64,
    /// Core Animation `Commit`s.
    pub commits: u64,
    /// Every kind seen, most frequent first.
    pub rows: Vec<Row>,
    /// One per commit, in order.
    pub frames: Vec<Frame>,
    /// Signpost lines of the app the stream delivered, in the window or not.
    pub lines: u64,
}

/// `instructionCountDelta=<n>` in a message.
fn instructions(message: &str) -> Option<u64> {
    let at = message.find("instructionCountDelta=")? + "instructionCountDelta=".len();
    let digits: String = message[at..].chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// An event's begin, from its message's leading mach-tick number, on `clock`; `None` when there is
/// none or it isn't a plausible begin for an end at `end_s`.
fn event_begin(message: &str, end_s: f64, clock: StreamClock) -> Option<f64> {
    let ticks: u64 = message.split_whitespace().next()?.parse().ok()?;
    let begin = clock.seconds(ticks);
    (begin <= end_s && end_s - begin < MAX_EVENT_S).then_some(begin)
}

/// One ended signpost: what, when it ended, how long, its instructions.
struct Ended {
    key: (String, String, String),
    end_s: f64,
    ms: Option<f64>,
    instructions: Option<u64>,
}

/// The signposts of process `pid` in `text` that ended within `[from_s, to_s]` (seconds on the
/// host's uptime clock), summed.
pub fn summarize(text: &str, pid: u32, clock: StreamClock, from_s: f64, to_s: f64) -> Summary {
    let mut pairer = Pairer::default();
    let mut ended: Vec<Ended> = Vec::new();
    let mut lines = 0;
    for sp in text.lines().filter_map(|l| parse_line(l, clock)) {
        if sp.pid != pid || (sp.subsystem != UIKIT && sp.subsystem != CORE_ANIMATION) {
            continue;
        }
        lines += 1;
        if sp.kind == Kind::Event {
            let begin = event_begin(&sp.message, sp.at_s, clock);
            ended.push(Ended {
                key: (sp.subsystem.clone(), sp.category.clone(), sp.name.clone()),
                end_s: sp.at_s,
                ms: begin.map(|b| (sp.at_s - b) * 1e3),
                instructions: instructions(&sp.message),
            });
        } else {
            pairer.push(sp);
        }
    }
    for i in pairer.finish().intervals {
        let instructions = instructions(&i.message);
        ended.push(Ended { ms: Some(i.duration_ms()), instructions, end_s: i.end_s, key: (i.subsystem, i.category, i.name) });
    }
    ended.retain(|e| e.end_s >= from_s && e.end_s <= to_s);
    ended.sort_by(|a, b| a.end_s.total_cmp(&b.end_s));

    let mut s = Summary { lines, ..Summary::default() };
    let mut rows: BTreeMap<(String, String, String), Row> = BTreeMap::new();
    let (mut cycles, mut cycle_ms) = (0u32, 0.0);
    for e in &ended {
        let row = rows.entry(e.key.clone()).or_insert_with(|| Row {
            subsystem: e.key.0.clone(),
            category: e.key.1.clone(),
            name: e.key.2.clone(),
            ..Row::default()
        });
        row.count += 1;
        row.total_ms += e.ms.unwrap_or(0.0);
        if let Some(n) = e.instructions {
            *row.instructions.get_or_insert(0) += n;
        }
        match (e.key.0.as_str(), e.key.2.as_str()) {
            (UIKIT, "UpdateSequence") => {
                s.cycles += 1;
                s.stalls += u64::from(e.key.1.ends_with(".Stalls"));
                s.cycle_ms += e.ms.unwrap_or(0.0);
                if let Some(n) = e.instructions {
                    *s.instructions.get_or_insert(0) += n;
                }
                cycles += 1;
                cycle_ms += e.ms.unwrap_or(0.0);
            }
            (CORE_ANIMATION, "Commit") => {
                s.commits += 1;
                s.frames.push(Frame { t_s: e.end_s, cycles, cycle_ms });
                (cycles, cycle_ms) = (0, 0.0);
            }
            _ => {}
        }
    }
    s.rows = rows.into_values().collect();
    s.rows.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| b.total_ms.total_cmp(&a.total_ms)));
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::signpost::Timebase;

    /// 24 MHz, as on Apple silicon: 24,000 ticks a millisecond.
    const CLOCK: StreamClock = StreamClock { timebase: Timebase { numer: 125, denom: 3 }, slept_ns: 0 };
    const MS: u64 = 24_000;

    fn event(pid: u32, subsystem: &str, category: &str, name: &str, end: u64, message: &str) -> String {
        format!(
            r#"{{"eventType":"signpostEvent","subsystem":"{subsystem}","category":"{category}","signpostName":"{name}","signpostType":"event","signpostID":1,"processID":{pid},"machTimestamp":{end},"eventMessage":"{message}"}}"#
        )
    }

    fn cycle(pid: u32, begin_ms: u64, end_ms: u64, n: u64) -> String {
        event(pid, UIKIT, "UpdateCycle", "UpdateSequence", end_ms * MS, &format!("{} instructionCountDelta={n}", begin_ms * MS))
    }

    fn commit(pid: u32, at_ms: u64) -> String {
        event(pid, CORE_ANIMATION, "Transaction", "Commit", at_ms * MS, &format!("{} seed=4", (at_ms - 1) * MS))
    }

    fn pair(pid: u32, id: u64, begin_ms: u64, end_ms: u64) -> String {
        let line = |kind: &str, at: u64, msg: &str| {
            format!(
                r#"{{"subsystem":"{UIKIT}","category":"TableView","signpostName":"CellForRow","signpostType":"{kind}","signpostID":{id},"processID":{pid},"machTimestamp":{at},"eventMessage":"{msg}"}}"#
            )
        };
        format!("{}\n{}", line("begin", begin_ms * MS, "section=0, row=48"), line("end", end_ms * MS, "reused=1"))
    }

    #[test]
    fn counts_cycles_commits_and_cells_of_one_app_in_the_window() {
        let text = [
            "Filtering the log data using \"subsystem == ...\"".to_owned(),
            cycle(7, 1000, 1004, 28261),
            pair(7, 5, 1001, 1003),
            commit(7, 1005),
            cycle(7, 1016, 1018, 59137),
            commit(7, 1021),
            event(7, UIKIT, "UpdateCycle.Stalls", "UpdateSequence", 1060 * MS, &format!("{} instructionCountDelta=1", 1030 * MS)),
            // Another app's, and one before the window.
            cycle(8, 1016, 1020, 1),
            cycle(7, 900, 901, 5),
            "{not json".to_owned(),
        ]
        .join("\n");
        let s = summarize(&text, 7, CLOCK, 0.95, 2.0);
        assert_eq!((s.cycles, s.stalls, s.commits, s.lines), (3, 1, 2, 8));
        assert!((s.cycle_ms - 36.0).abs() < 1e-6, "{}", s.cycle_ms);
        assert_eq!(s.instructions, Some(28261 + 59137 + 1));
        let cells = s.rows.iter().find(|r| r.name == "CellForRow").expect("cells");
        assert_eq!((cells.count, cells.category.as_str()), (1, "TableView"));
        assert!((cells.total_ms - 2.0).abs() < 1e-6);
        assert_eq!(s.frames.len(), 2);
        assert_eq!(s.frames[0].cycles, 1);
        assert!((s.frames[0].cycle_ms - 4.0).abs() < 1e-6);
        assert!((s.frames[1].t_s - 1.021).abs() < 1e-9);
        // Most frequent first: two cycles, two commits, then one cell and one stall, longest first.
        assert_eq!(s.rows.last().map(|r| r.name.as_str()), Some("CellForRow"));
    }

    #[test]
    fn an_idle_window_counts_nothing() {
        let s = summarize("Filtering the log data\n", 7, CLOCK, 0.0, 10.0);
        assert_eq!((s.cycles, s.commits, s.instructions, s.rows.len(), s.frames.len()), (0, 0, None, 0, 0));
    }

    #[test]
    fn an_event_with_no_begin_time_counts_with_no_length() {
        let text = event(7, UIKIT, "ScrollView", "Scroll", 1000 * MS, "deceleration");
        let s = summarize(&text, 7, CLOCK, 0.0, 2.0);
        assert_eq!(s.rows.len(), 1);
        assert_eq!((s.rows[0].count, s.rows[0].total_ms, s.rows[0].instructions), (1, 0.0, None));
        // A leading number that would put the begin a minute or more back isn't a begin time.
        let far = event(7, UIKIT, "ScrollView", "Scroll", 100_000 * MS, &format!("{} x", MS));
        assert_eq!(summarize(&far, 7, CLOCK, 0.0, 200.0).rows[0].total_ms, 0.0);
    }

    #[test]
    fn reads_the_instruction_count_wherever_the_message_has_it() {
        assert_eq!(instructions("123 instructionCountDelta=28261"), Some(28261));
        assert_eq!(instructions("instructionCountDelta=7, other=1"), Some(7));
        assert_eq!(instructions("seed=4"), None);
        assert_eq!(instructions("instructionCountDelta="), None);
    }

    #[test]
    fn the_stream_asks_for_one_apps_uikit_and_core_animation_signposts() {
        let p = predicate(42);
        assert_eq!(p, "(subsystem == \"com.apple.UIKit\" OR subsystem == \"com.apple.coreanimation\") AND processID == 42");
        assert_eq!(log_args(42).last(), Some(&p));
    }
}
