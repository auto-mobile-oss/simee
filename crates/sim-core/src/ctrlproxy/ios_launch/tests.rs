#![allow(clippy::unwrap_used)]
use std::cell::Cell;
use std::rc::Rc;

use super::*;

const PS: &str = include_str!("../../../testdata/ctrlproxy-ios-launch/ps-captured.txt");
const OUTPUT: &str = include_str!("../../../testdata/ctrlproxy-ios-launch/runner-output-captured.txt");

const UDID: &str = "18A2D9B1-CDFA-445A-93AA-A532EA4B5498";
const RUNNER_APP: &str = "/Users/user/Library/Developer/CoreSimulator/Devices/18A2D9B1-CDFA-445A-93AA-A532EA4B5498/data/Containers/Bundle/Application/AAAA/CtrlProxyUITests-Runner.app/CtrlProxyUITests-Runner";

/// The `ps -axo pid=,ppid=,time=` shape of the captured `pid ppid time args` rows.
fn without_args(rows: &str) -> String {
    rows.lines().map(|l| l.split_whitespace().take(3).collect::<Vec<_>>().join(" ")).collect::<Vec<_>>().join("\n")
}

#[test]
fn cpu_time_parses_ps_formats() {
    for (value, ms) in [
        ("00:01.23", Some(1230)),
        ("2:03", Some(123_000)),
        ("01:02:03", Some(3_723_000)),
        ("2-01:02:03", Some(176_523_000)),
        ("0:27.98", Some(27_980)),
    ] {
        assert_eq!(cpu_time_ms(value), ms, "{value}");
    }
}

#[test]
fn cpu_time_refuses_bad_fields() {
    for value in [
        "bad",
        "",
        "1:99",
        "1:60.00",
        "01:60:00",
        "5-01:02",
        "-01:02:03",
        "1:2:3:4",
        "1:",
        ":10",
        "1:2.",
        "1:.5",
        "1:-2",
        "99999999999999999999:00",
    ] {
        assert_eq!(cpu_time_ms(value), None, "{value}");
    }
    // Minutes are unbounded without an hours field.
    assert_eq!(cpu_time_ms("100:00"), Some(6_000_000));
}

#[test]
fn captured_table_counts_the_runner_tree_and_leaves_out_launchd_sim() {
    let rows = without_args(&format!(
        "{PS}\n90001 1 00:01.00 xcodebuild -destination id={UDID}\n90002 90001 00:02.00 child\n90003 51665 00:04.00 {RUNNER_APP}\n90004 90003 00:08.00 helper\n"
    ));
    // xcodebuild 1 + child 2 + runner app 4 + its child 8; launchd_sim (27.98) and its other
    // children and unrelated host rows excluded.
    assert_eq!(runner_tree_cpu_ms(&rows, 90001, &[90003]), Some(15_000));
    assert_eq!(runner_tree_cpu_ms(&rows, 90001, &[]), Some(3_000));
    // The fixture itself has no xcodebuild row.
    assert_eq!(runner_tree_cpu_ms(&without_args(PS), 90001, &[]), None);
}

#[test]
fn rows_with_a_command_column_are_skipped_and_a_bad_time_fails_the_sum() {
    assert_eq!(runner_tree_cpu_ms("1 0 0:01.00\n2 1 0:02.00 extra\n", 1, &[]), Some(1000));
    assert_eq!(runner_tree_cpu_ms("1 0 0:01.00\n2 1 bad\n", 1, &[]), None);
    assert_eq!(runner_tree_cpu_ms("1 0 0:01.00\n2 1 1:99\n", 1, &[]), None);
    assert_eq!(runner_tree_cpu_ms("1 0 0:01.00\n", 7, &[]), None);
    assert_eq!(runner_tree_cpu_ms("", 1, &[]), None);
}

#[test]
fn a_pid_reachable_twice_counts_once() {
    let table = "1 0 0:01.00\n2 1 0:02.00\n";
    assert_eq!(runner_tree_cpu_ms(table, 1, &[2, 1]), Some(3000));
}

#[test]
fn only_a_command_line_naming_ctrlproxy_is_a_device_root() {
    let rows = format!("51665 launchd_sim /x/Devices/{UDID}/data/var/run/launchd_bootstrap.plist\n90003 {RUNNER_APP}\n");
    assert_eq!(ctrlproxy_roots(&rows), [90003]);
    assert!(ctrlproxy_roots("").is_empty());
    assert_eq!(ctrlproxy_roots("  42   /a/CtrlProxy b\nnot a row CtrlProxy\n7"), [42]);
}

fn chunks() -> Vec<&'static str> {
    OUTPUT.trim_end().lines().map(|l| l.split_once('\t').map_or(l, |(_, c)| c)).collect()
}

#[test]
fn each_captured_chunk_classifies_by_what_it_says() {
    let chunks = chunks();
    assert_eq!(chunks.len(), 7);
    for chunk in chunks {
        let expected = if chunk.contains("listener failed") {
            Some(FailureReason::ListenerBindFailed)
        } else if chunk.contains("Restarting after unexpected exit") {
            Some(FailureReason::RunnerLost)
        } else {
            None
        };
        assert_eq!(classify_output(chunk).map(|f| f.reason), expected, "{chunk}");
    }
}

#[test]
fn captured_output_is_a_listener_bind_failure_with_its_diagnostic() {
    let failure = classify_output(&chunks().join("\n")).unwrap();
    assert_eq!(failure.reason, FailureReason::ListenerBindFailed);
    assert_eq!(failure.reason.as_str(), "listener-bind-failed");
    assert!(failure.detail.contains("Address already in use"));
    assert!(!failure.detail.contains('\n'));
}

#[test]
fn half_a_bind_failure_is_nothing_and_a_restart_is_runner_lost() {
    assert_eq!(classify_output("listener failed"), None);
    assert_eq!(classify_output("Address already in use"), None);
    assert_eq!(
        classify_output("nw_listener_socket_inbox_create_socket setsockopt SO_NECP_LISTENUUID failed [2: No such file or directory]"),
        None
    );
    let lost = classify_output("Restarting after unexpected exit, crash, or test timeout; summary").unwrap();
    assert_eq!(lost.reason, FailureReason::RunnerLost);
    assert_eq!(lost.reason.as_str(), "runner-lost");
}

#[test]
fn the_first_failure_per_pid_wins_until_cleared() {
    let lost = LaunchFailure { reason: FailureReason::RunnerLost, detail: "lost".into() };
    let bind = LaunchFailure { reason: FailureReason::ListenerBindFailed, detail: "bind".into() };
    let mut failures = LaunchFailures::default();
    failures.record(1, lost.clone());
    failures.record(1, bind.clone());
    failures.record(2, bind.clone());
    assert_eq!(failures.get(1), Some(&lost));
    failures.clear(1);
    assert_eq!(failures.get(1), None);
    assert_eq!(failures.get(2), Some(&bind));
    failures.record(1, bind.clone());
    assert_eq!(failures.get(1), Some(&bind));
}

/// A clock the test advances; the window holds a clone.
#[derive(Clone, Default)]
struct FakeClock(Rc<Cell<u64>>);

impl Clock for FakeClock {
    fn now_ms(&self) -> u64 {
        self.0.get()
    }
}

fn window(window_ms: u64) -> (FakeClock, LaunchWindow<FakeClock>) {
    let clock = FakeClock::default();
    clock.0.set(1_000);
    let mut w = LaunchWindow::new(clock.clone(), window_ms);
    w.initialize(|| Some(0));
    (clock, w)
}

#[test]
fn window_extends_only_on_100ms_of_new_cpu() {
    let (clock, mut w) = window(30_000);
    assert_eq!(w.deadline_ms(), 31_000);
    clock.0.set(30_000);
    assert!(!w.extend(u64::MAX, || Some(99)));
    assert_eq!(w.deadline_ms(), 31_000);
    // The baseline moved to 99, so +100 more is progress.
    assert!(w.extend(u64::MAX, || Some(199)));
    assert_eq!(w.deadline_ms(), 61_000);
    // An unavailable sample is no progress, and the baseline is lost with it.
    assert!(!w.extend(u64::MAX, || None));
    assert!(!w.extend(u64::MAX, || Some(10_000)));
    // CPU going backwards (a restarted tree) is no progress either.
    assert!(!w.extend(u64::MAX, || Some(5)));
}

#[test]
fn window_without_a_baseline_has_no_progress_to_compare() {
    let clock = FakeClock::default();
    let mut w = LaunchWindow::new(clock.clone(), 1_000);
    w.initialize(|| None);
    clock.0.set(900);
    assert!(!w.extend(u64::MAX, || Some(5_000)));
    assert!(w.extend(u64::MAX, || Some(6_000)));
}

#[test]
fn extensions_back_off_exponentially_up_to_60s() {
    let (clock, mut w) = window(20_000);
    let mut cpu = 0;
    let mut deadlines = vec![];
    for _ in 0..4 {
        clock.0.set(w.deadline_ms());
        cpu += 1_000;
        assert!(w.extend(u64::MAX, || Some(cpu)));
        deadlines.push(w.deadline_ms() - 1_000);
    }
    // 20 s, then +20 s, +40 s, +60 s (80 s capped).
    assert_eq!(deadlines, [40_000, 80_000, 140_000, 200_000]);
}

#[test]
fn window_stops_at_the_300s_ceiling() {
    let (clock, mut w) = window(60_000);
    let mut cpu = 0;
    let mut last = 0;
    while w.deadline_ms() != last {
        last = w.deadline_ms();
        clock.0.set(last.min(1_000 + MAX_PROGRESS_LAUNCH_MS - 1));
        cpu += 1_000;
        w.extend(u64::MAX, || Some(cpu));
        assert!(w.deadline_ms() <= 1_000 + MAX_PROGRESS_LAUNCH_MS);
    }
    assert_eq!(w.deadline_ms(), 1_000 + MAX_PROGRESS_LAUNCH_MS);
    clock.0.set(1_000 + MAX_PROGRESS_LAUNCH_MS);
    assert!(w.ceiling_reached());
    let mut sampled = false;
    assert!(!w.extend(u64::MAX, || {
        sampled = true;
        Some(u64::MAX)
    }));
    assert!(!sampled, "no sample once the ceiling is reached");
}

#[test]
fn window_never_passes_the_callers_deadline() {
    let (clock, mut w) = window(30_000);
    clock.0.set(30_000);
    assert!(w.extend(40_000, || Some(1_000)));
    assert_eq!(w.deadline_ms(), 40_000);
    clock.0.set(40_000);
    let mut sampled = false;
    assert!(!w.extend(40_000, || {
        sampled = true;
        Some(9_000)
    }));
    assert!(!sampled);
}
