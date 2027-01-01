use super::*;

const LOG: &str = "\
12-13 10:00:01.000   900   950 I ActivityManager: Start proc 4321:com.example.app/u0a123
12-13 10:00:05.123  1000  1100 E ActivityManager: ANR in com.example.app (com.example.app/.MainActivity)
12-13 10:00:05.123  1000  1100 E ActivityManager: PID: 4321
12-13 10:00:05.123  1000  1100 E ActivityManager: Reason: Input dispatching timed out (a1b2 com.example.app/.MainActivity is not responding)
12-13 10:00:05.200  1000  1100 E WindowManager: ANR in not.this (not.this/.X)
12-13 10:00:09.000  1000  1100 E ActivityManager: ANR in com.example.other
12-13 10:00:09.000  1000  1100 E ActivityManager: PID: 4400
garbage line
";

const TRACE: &str = "\
----- pid 900 at 2026-12-13 10:00:05.200 -----
Cmd line: system_server

\"main\" prio=5 tid=1 Native
  at android.os.Looper.loop(Looper.java:300)

----- pid 4321 at 2026-12-13 10:00:05.300 -----
Cmd line: com.example.app

\"main\" prio=5 tid=1 Sleeping
  | group=\"main\" sCount=1 ucsCount=0
  at java.lang.Thread.sleep(Native method)
  at com.example.app.MainActivity.block(MainActivity.kt:42)
  at android.view.View.performClick(View.java:7000)

\"Binder:4321_1\" prio=5 tid=12 Native
  at libc.so
----- end 4321 -----
";

#[test]
fn an_anr_line_and_the_lines_after_it_make_one_anr() {
    let got = parse_log(LOG);
    assert_eq!(got.len(), 2, "WindowManager's line and other lines are not ANRs: {got:?}");
    assert_eq!(
        got[0],
        LogAnr {
            at: "12-13 10:00:05.123".into(),
            package: "com.example.app".into(),
            component: Some("com.example.app/.MainActivity".into()),
            pid: Some(4321),
            reason: Some("Input dispatching timed out (a1b2 com.example.app/.MainActivity is not responding)".into()),
        }
    );
    assert_eq!(
        (got[1].package.as_str(), got[1].component.as_deref(), got[1].pid, got[1].reason.as_deref()),
        ("com.example.other", None, Some(4400), None)
    );
}

#[test]
fn no_anr_in_the_log_is_none() {
    assert_eq!(parse_log(""), []);
    assert_eq!(parse_log("12-13 10:00:01.000   900   950 I ActivityManager: Start proc"), []);
}

#[test]
fn the_main_thread_of_the_named_process_is_its_stack() {
    let stack = main_thread_stack(TRACE, Some(4321)).expect("stack");
    assert!(stack.starts_with("\"main\" prio=5 tid=1 Sleeping\n"), "{stack}");
    assert!(stack.contains("MainActivity.block(MainActivity.kt:42)"), "{stack}");
    assert!(!stack.contains("Binder") && !stack.contains("Looper.loop"), "{stack}");
    // No pid, or one with no section, reads the first process's.
    assert!(main_thread_stack(TRACE, None).expect("first").contains("Looper.loop"));
    assert_eq!(main_thread_stack(TRACE, Some(7)), None, "another process's main thread isn't pid 7's");
    // A dump with no section headers is one process's.
    let bare = "\"main\" prio=5 tid=1 Blocked\n  at a.B.c(B.kt:1)\n";
    assert!(main_thread_stack(bare, Some(7)).expect("bare").contains("a.B.c"));
    assert_eq!(main_thread_stack("no threads here\n", Some(1)), None);
}
