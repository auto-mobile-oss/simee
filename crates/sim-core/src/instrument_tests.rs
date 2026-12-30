#![allow(clippy::unwrap_used)]

use super::*;

fn status(class: &str, test: &str, code: i32, stack: Option<&str>) -> String {
    let stack = stack.map(|s| format!("INSTRUMENTATION_STATUS: stack={s}\n")).unwrap_or_default();
    format!(
        "INSTRUMENTATION_STATUS: class={class}\nINSTRUMENTATION_STATUS: current=1\nINSTRUMENTATION_STATUS: numtests=3\n\
         {stack}INSTRUMENTATION_STATUS: stream=\n{class}:\nINSTRUMENTATION_STATUS: test={test}\nINSTRUMENTATION_STATUS_CODE: {code}\n"
    )
}

fn ran(class: &str, test: &str, code: i32, stack: Option<&str>) -> String {
    status(class, test, 1, None) + &status(class, test, code, stack)
}

const DONE: &str = "INSTRUMENTATION_RESULT: stream=\n\nTime: 0.01\n\nOK (1 test)\n\n\nINSTRUMENTATION_CODE: -1\n";
const CRASH: &str = "INSTRUMENTATION_RESULT: shortMsg=Process crashed.\nINSTRUMENTATION_CODE: 0\n";

fn read(text: &str) -> Output {
    let mut r = Reader::default();
    for (i, line) in text.lines().enumerate() {
        r.line(line, i as u64 * 10);
    }
    r.finish()
}

fn names(all: &[(&str, &str)]) -> Vec<Name> {
    all.iter().map(|(c, t)| Name::new(c, t)).collect()
}

fn short(tests: &[Test]) -> Vec<(String, &'static str)> {
    tests.iter().map(|t| (format!("{}#{}", t.class, t.test), t.status.name())).collect()
}

#[test]
fn a_run_reads_into_its_tests() {
    let stack = "java.lang.AssertionError: expected:<4>\n\tat a.B.wrong(B.kt:3)\n";
    let out = read(
        &(ran("a.B", "right", 0, None)
            + &ran("a.B", "wrong", -2, Some(stack))
            + &ran("a.B", "throws", -2, Some("java.lang.IllegalStateException: no\n\tat a.B.throws(B.kt:9)"))
            + &ran("a.B", "skipped", -3, None)
            + &ran("a.B", "assumed", -4, Some("org.junit.AssumptionViolatedException: got: <1>"))
            + DONE),
    );
    assert!(out.done, "{out:?}");
    let got: Vec<_> = out.tests.iter().map(|t| (t.test.as_str(), t.status)).collect();
    let want = [
        ("right", Status::Ok),
        ("wrong", Status::Failure),
        ("throws", Status::Error),
        ("skipped", Status::Ignored),
        ("assumed", Status::AssumptionFailure),
    ];
    assert_eq!(got, want);
    assert_eq!(out.tests[1].stack.as_deref(), Some(stack.trim_end()), "a value of several lines is whole");
    assert!(out.tests[0].duration_ms > 0);
    // A device's shell ends its lines with a carriage return when it has a terminal.
    assert_eq!(read(&ran("a.B", "right", 0, None).replace('\n', "\r\n")).tests[0].test, "right");
}

#[test]
fn a_run_that_died_says_what_it_was_in_and_is_not_done() {
    let out = read(&(ran("a.B", "one", 0, None) + &status("a.B", "two", 1, None) + CRASH));
    assert!(!out.done);
    assert_eq!(out.unfinished, Some(Name::new("a.B", "two")));
    assert_eq!(out.reason.as_deref(), Some("Process crashed."));
    // Killed with no last word, or cut off in the middle of a line.
    let cut = read(&(status("a.B", "two", 1, None) + "INSTRUMENTATION_STATUS: cla"));
    assert!(!cut.done && cut.unfinished.is_some());
    assert!(!read("").done);
    let missing = "INSTRUMENTATION_STATUS: Error=Unable to find instrumentation info for: ComponentInfo{a/b}\n\
                   INSTRUMENTATION_STATUS_CODE: -1\nINSTRUMENTATION_FAILED: a/b\n";
    assert!(read(missing).reason.unwrap().contains("Unable to find"));
}

/// A suite of three classes: one crashes in its second test, one hangs in its first.
fn play(devices: usize) -> Vec<Test> {
    let all = names(&[("A", "a1"), ("A", "crash"), ("A", "a3"), ("B", "hang"), ("B", "b2"), ("C", "c1"), ("C", "c2")]);
    let mut q = Queue::new(&all);
    let mut busy: VecDeque<Item> = VecDeque::new();
    while !q.idle() {
        while busy.len() < devices {
            let Some(item) = q.take() else { break };
            busy.push_back(item);
        }
        let item = busy.pop_front().unwrap();
        let mut text = String::new();
        let mut end = End::Exited;
        for t in &item.tests {
            if t == "crash" || t == "hang" {
                text += &status(&item.class, t, 1, None);
                if t == "hang" {
                    end = End::TimedOut { secs: 5 };
                } else {
                    text += CRASH;
                }
                break;
            }
            text += &ran(&item.class, t, 0, None);
        }
        if !text.contains("crashed") && end == End::Exited {
            text += DONE;
        }
        q.done(item, read(&text), &end, Some("FATAL EXCEPTION: main"));
    }
    q.finish("no device was left")
}

#[test]
fn a_crash_and_a_hang_cost_one_test_each_on_any_number_of_devices() {
    let one = play(1);
    let want = [("A#a1", "ok"), ("A#a3", "ok"), ("A#crash", "error"), ("B#b2", "ok"), ("B#hang", "error"), ("C#c1", "ok"), ("C#c2", "ok")];
    assert_eq!(short(&one), want.map(|(n, s)| (n.to_owned(), s)));
    let stack = |i: usize| one[i].stack.clone().unwrap();
    assert!(stack(2).contains("Process crashed.") && stack(2).contains("FATAL EXCEPTION"), "{}", stack(2));
    assert!(stack(4).contains("after 5 s"), "{}", stack(4));
    for devices in [2, 3, 9] {
        assert_eq!(short(&play(devices)), short(&one), "{devices} devices");
    }
}

#[test]
fn what_is_left_of_a_class_is_asked_for_by_name() {
    let mut q = Queue::new(&names(&[("A", "a1"), ("A", "a2"), ("A", "a3")]));
    let item = q.take().unwrap();
    assert_eq!(item.argument(), "A");
    assert!(q.take().is_none() && !q.idle(), "the item on a device may come back");
    q.done(item, read(&(status("A", "a1", 1, None) + CRASH)), &End::Exited, None);
    assert_eq!(q.take().unwrap().argument(), "A#a2,A#a3");
}

#[test]
fn a_lost_device_gives_its_tests_to_another() {
    let mut q = Queue::new(&names(&[("A", "a1"), ("A", "a2"), ("B", "b1")]));
    let item = q.take().unwrap();
    q.done(item, read(&(ran("A", "a1", 0, None) + &status("A", "a2", 1, None))), &End::DeviceLost, None);
    assert_eq!(q.take().unwrap().argument(), "A#a2", "the test it was in runs again");
    let item = q.take().unwrap();
    q.done(item, read(""), &End::DeviceLost, None);
    let item = q.take().unwrap();
    assert_eq!(item.argument(), "B", "a class nothing ran of is still whole");
    // The last device goes too.
    q.done(item, read(""), &End::DeviceLost, None);
    let tests = q.finish("no device was left");
    assert_eq!(short(&tests), [("A#a1".to_owned(), "ok"), ("B#b1".to_owned(), "error")]);
}

#[test]
fn a_test_nobody_reported_is_an_error_and_ends_the_run() {
    // The process dies before any test: running it again would end the same way.
    let mut q = Queue::new(&names(&[("A", "a1"), ("A", "a2")]));
    let item = q.take().unwrap();
    q.done(item, read(CRASH), &End::Exited, Some("the log"));
    assert!(q.idle());
    let tests = q.finish("");
    assert_eq!(short(&tests), [("A#a1".to_owned(), "error"), ("A#a2".to_owned(), "error")]);
    assert!(tests[0].stack.as_deref().unwrap().contains("the log"));
    // A run that says it is done and left one out.
    let mut q = Queue::new(&names(&[("A", "a1"), ("A", "a2")]));
    let item = q.take().unwrap();
    q.done(item, read(&(ran("A", "a1", 0, None) + DONE)), &End::Exited, None);
    assert_eq!(short(&q.finish(""))[1], ("A#a2".to_owned(), "error"));
    // Two tests of one name need two results.
    let mut q = Queue::new(&names(&[("A", "p"), ("A", "p")]));
    let item = q.take().unwrap();
    q.done(item, read(&(ran("A", "p", 0, None) + DONE)), &End::Exited, None);
    assert_eq!(short(&q.finish("")).iter().filter(|t| t.1 == "error").count(), 1);
}

#[test]
fn a_filter_keeps_a_class_in_part() {
    let mut q = Queue::of(&names(&[("A", "a1"), ("A", "a2"), ("B", "b1"), ("C", "c1")]), |n| n.test == "a2" || n.class == "C");
    assert_eq!(q.take().unwrap().argument(), "A#a2");
    assert_eq!(q.take().unwrap().argument(), "C");
    assert!(q.take().is_none());
}

#[test]
fn a_test_apks_manifest_names_its_runner() {
    use crate::axml::testing::{Value, document};
    let of = |name: &str| {
        Declared::of(&document(&[
            ("manifest", &[("package", Value::Text("a.b.test"))]),
            ("instrumentation", &[("android:name", Value::Text(name)), ("android:targetPackage", Value::Text("a.b"))]),
        ]))
    };
    let got = of("androidx.test.runner.AndroidJUnitRunner").unwrap();
    assert_eq!((got.component().as_str(), got.target.as_str()), ("a.b.test/androidx.test.runner.AndroidJUnitRunner", "a.b"));
    assert_eq!(of(".Runner").unwrap().runner, "a.b.test.Runner");
    let app = document(&[("manifest", &[("package", Value::Text("a.b"))])]);
    assert!(Declared::of(&app).unwrap_err().contains("isn't a test APK"));
}
