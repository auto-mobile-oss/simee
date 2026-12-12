use super::*;
use crate::perfetto::read;
use crate::perfetto::testing::{bytes, message, prints, trace};

const PID: u32 = 700;

/// One frame at `t` (ms) that recomposes `compositions` compositions: the nesting a real frame has.
fn frame(t: u64, vsync: u32, compositions: u32) -> Vec<(u64, u32, String)> {
    let at = |us: u64| t * 1_000_000 + us * 1000;
    let mut lines = vec![(at(0), PID, format!("B|{PID}|Choreographer#doFrame {vsync}")), (at(10), PID, format!("B|{PID}|animation"))];
    if compositions > 0 {
        lines.push((at(20), PID, format!("B|{PID}|{PASS}")));
        for c in 0..u64::from(compositions) {
            lines.push((at(30 + c * 100), PID, format!("B|{PID}|{COMPOSE}")));
            lines.push((at(90 + c * 100), PID, format!("E|{PID}")));
        }
        lines.push((at(700), PID, format!("B|{PID}|{APPLY}")));
        lines.push((at(800), PID, format!("E|{PID}")));
        lines.push((at(900), PID, format!("E|{PID}")));
    }
    lines.push((at(1000), PID, format!("E|{PID}")));
    lines.push((at(1100), PID, format!("B|{PID}|Record View#draw()")));
    lines.push((at(1200), PID, format!("E|{PID}")));
    lines.push((at(3000), PID, format!("E|{PID}")));
    lines
}

fn system(lines: &[(u64, u32, String)]) -> Trace {
    let events: Vec<(u64, u32, &str)> = lines.iter().map(|(ts, tid, text)| (*ts, *tid, text.as_str())).collect();
    read(&trace(&[prints(&events)])).expect("trace")
}

#[test]
fn passes_frames_and_update_time_come_from_the_default_sections() {
    let mut lines = frame(100, 1, 1);
    lines.extend(frame(116, 2, 0));
    lines.extend(frame(133, 3, 2));
    // Another process's sections, and a counter, are not this app's.
    lines.push((101_000_000, 9, format!("B|9|{PASS}")));
    lines.push((101_500_000, 9, "E|9".into()));
    lines.push((102_000_000, PID, format!("C|{PID}|heap|5")));
    lines.sort();
    let s = summarize(&system(&lines), None, PID, 1000, 50);
    assert_eq!((s.frames, s.passes, s.updates, s.named), (3, 2, 3, false));
    // Each pass is 880 us of Recomposer:recompose; the nested sections don't count twice.
    assert!((s.update_ms - 1.76).abs() < 1e-9, "{}", s.update_ms);
    assert_eq!(
        s.per_frame,
        [Frame { t_ms: 0.0, updates: 1, update_ms: 0.88 }, Frame { t_ms: 33.0, updates: 2, update_ms: 0.88 }],
        "the frame that recomposed nothing is left out"
    );
    assert!(s.exact && s.nodes.is_empty() && s.truncated == 0);
    assert_eq!(s.limits, ["a skipped composable writes no trace section: skips aren't counted"]);
    // Two passes, three compositions and two applies.
    assert_eq!(s.compose_sections, 7);
    assert_eq!(s.duration_ms, 1000);
    // A shorter window ends before the third frame.
    let s = summarize(&system(&lines), None, PID, 20, 50);
    assert_eq!((s.frames, s.passes, s.updates, s.duration_ms), (2, 1, 1, 20));
}

#[test]
fn a_composition_outside_a_recomposer_pass_counts_its_own_time() {
    // A lazy list composes a new item during measure: Compose:recompose with no Recomposer pass.
    let lines = vec![
        (1_000_000, PID, format!("B|{PID}|Choreographer#doFrame 5")),
        (1_100_000, PID, format!("B|{PID}|AndroidOwner:measureAndLayout")),
        (1_200_000, PID, format!("B|{PID}|{COMPOSE}")),
        (1_500_000, PID, format!("E|{PID}")),
        (1_600_000, PID, format!("B|{PID}|{APPLY}")),
        (1_700_000, PID, format!("E|{PID}")),
        (1_800_000, PID, format!("E|{PID}")),
        (1_850_000, PID, format!("B|{PID}|Record View#draw()")),
        (1_900_000, PID, format!("E|{PID}")),
        (2_000_000, PID, format!("E|{PID}")),
    ];
    let s = summarize(&system(&lines), None, PID, 1000, 50);
    assert_eq!((s.frames, s.passes, s.updates), (1, 0, 1));
    assert!((s.update_ms - 0.4).abs() < 1e-9);
    assert_eq!(s.per_frame, [Frame { t_ms: 0.0, updates: 1, update_ms: 0.4 }]);
}

#[test]
fn bare_ends_other_threads_and_unfinished_sections() {
    let lines = vec![
        // Open when the trace began: its end has no begin.
        (500_000, PID, "E".to_owned()),
        // A worker thread composes too (tid 701), with the bare `E` older releases write.
        (1_000_000, 701, format!("B|{PID}|{COMPOSE}")),
        (1_250_000, 701, "E".to_owned()),
        // The resync note is not a frame.
        (2_000_000, PID, format!("B|{PID}|Choreographer#doFrame - resynced to 9 in 20.1ms")),
        (2_000_100, PID, format!("E|{PID}")),
        // A frame on a thread that isn't the main one isn't the app's frame.
        (2_500_000, 701, format!("B|{PID}|Choreographer#doFrame 8")),
        (2_600_000, 701, format!("E|{PID}")),
        // Still open when the trace ended.
        (3_000_000, PID, format!("B|{PID}|{PASS}")),
    ];
    let s = summarize(&system(&lines), None, PID, 1000, 50);
    assert_eq!((s.frames, s.passes, s.updates), (0, 0, 1));
    assert!((s.update_ms - 0.25).abs() < 1e-9);
    assert!(s.per_frame.is_empty());
}

/// A track-event packet on thread `tid` of `PID`: `kind` 1 begin, 2 end, 3 instant.
fn track_event(ts: u64, tid: u32, kind: u64, name: &str, stack: &[(&str, &str, u64)]) -> Vec<u8> {
    let mut event = message(&[(9, kind), (11, u64::from(tid))], &[(22, b"androidx.compose")]);
    if !name.is_empty() {
        bytes(&mut event, 23, name.as_bytes());
    }
    if !stack.is_empty() {
        let mut frames = Vec::new();
        for (function, file, line) in stack {
            bytes(&mut frames, 1, &message(&[(3, *line)], &[(1, function.as_bytes()), (2, file.as_bytes())]));
        }
        bytes(&mut event, 55, &frames);
    }
    message(&[(8, ts), (10, 1)], &[(11, &event)])
}

fn thread(tid: u32) -> Vec<u8> {
    let owner = message(&[(1, u64::from(PID)), (2, u64::from(tid))], &[]);
    message(&[(10, 1)], &[(60, &message(&[(1, u64::from(tid))], &[(4, &owner)]))])
}

#[test]
fn composables_are_counted_by_name_with_their_inclusive_time() {
    let ms = 1_000_000;
    let mut packets = vec![thread(PID)];
    for pass in 0..3u64 {
        let t = 100 * ms + pass * 16 * ms;
        packets.push(track_event(t, PID, 1, "app.Screen (Main.kt:58)", &[]));
        packets.push(track_event(t + ms, PID, 1, "app.CounterText (Main.kt:82)", &[]));
        packets.push(track_event(t + 2 * ms, PID, 1, "androidx.compose.material3.Text (Text.kt:122)", &[]));
        packets.push(track_event(t + 3 * ms, PID, 2, "", &[]));
        packets.push(track_event(t + 4 * ms, PID, 2, "", &[]));
        packets.push(track_event(t + 5 * ms, PID, 2, "", &[]));
        // Not a composable: the tracer's own slice.
        packets.push(track_event(t + 6 * ms, PID, 1, "flush", &[]));
        packets.push(track_event(t + 7 * ms, PID, 2, "", &[]));
    }
    // A fourth pass of Screen alone, after the capture's window: the app's trace runs longer.
    packets.push(track_event(900 * ms, PID, 1, "app.Screen (Main.kt:58)", &[]));
    packets.push(track_event(901 * ms, PID, 2, "", &[]));
    let in_process = read(&trace(&packets)).expect("trace");
    let mut lines = Vec::new();
    for pass in 0..3u64 {
        lines.extend(frame(100 + pass * 16, pass as u32, 1));
    }
    lines.push((200 * ms, PID, format!("C|{PID}|x|1")));
    let s = summarize(&system(&lines), Some(&in_process), PID, 500, 2);
    assert!(s.named);
    assert_eq!((s.passes, s.frames, s.updates, s.truncated), (3, 3, 9, 1));
    let rows: Vec<(&str, &str, u32, u64, f64)> =
        s.nodes.iter().map(|n| (n.name.as_str(), n.file.as_str(), n.line, n.updates, n.total_ms)).collect();
    assert_eq!(rows, [("app.Screen", "Main.kt", 58, 3, 15.0), ("app.CounterText", "Main.kt", 82, 3, 9.0)]);
    assert_eq!(s.per_frame.iter().map(|f| f.updates).collect::<Vec<_>>(), [3, 3, 3], "three composables ran in each frame");
    assert!(s.limits.iter().any(|l| l.contains("include the tracer's own time")), "{:?}", s.limits);
}

#[test]
fn a_node_takes_as_cause_the_written_state_it_read() {
    let write_stack = [
        ("androidx.compose.runtime.SnapshotMutableIntStateImpl.setIntValue", "SnapshotIntState.kt", 150),
        ("app.MainKt$Screen$1$1.invokeSuspend", "Main.kt", 66),
        ("kotlin.coroutines.jvm.internal.BaseContinuationImpl.resumeWith", "ContinuationImpl.kt", 33),
    ];
    let packets = vec![
        thread(PID),
        track_event(10, PID, 3, "State write of MutableIntState(value=2)@4049", &write_stack),
        track_event(20, PID, 1, "Recompose group", &[]),
        track_event(30, PID, 1, "app.Screen (Main.kt:58)", &[]),
        track_event(40, PID, 3, "State read of MutableIntState(value=2)@4049", &[]),
        track_event(41, PID, 3, "State read of MutableIntState(value=2)@4049", &[]),
        track_event(50, PID, 1, "app.CounterText (Main.kt:82)", &[]),
        // Read, never written: not a cause.
        track_event(60, PID, 3, "State read of MutableState(value=TextStyle(color=Color(0.0, 0.0), x=@1))@1477", &[]),
        track_event(70, PID, 2, "", &[]),
        track_event(80, PID, 2, "", &[]),
        track_event(90, PID, 2, "", &[]),
    ];
    let in_process = read(&trace(&packets)).expect("trace");
    let lines = vec![(5, PID, format!("C|{PID}|x|1")), (100, PID, format!("C|{PID}|x|2"))];
    let s = summarize(&system(&lines), Some(&in_process), PID, 1000, 50);
    let causes: Vec<(&str, &[String])> = s.nodes.iter().map(|n| (n.name.as_str(), n.causes.as_slice())).collect();
    assert_eq!(
        causes,
        [
            ("app.Screen", &["MutableIntState written at app.MainKt$Screen$1$1.invokeSuspend (Main.kt:66)".to_owned()][..]),
            ("app.CounterText", &[][..])
        ]
    );
}

#[test]
fn a_write_with_no_app_frame_still_names_the_state() {
    assert_eq!(written_at("MutableState", &[]), "MutableState written");
    let frame =
        |function: &str, file: Option<&str>, line: Option<u32>| StackFrame { function: function.into(), file: file.map(Into::into), line };
    assert_eq!(written_at("S", &[frame("kotlin.x", None, None), frame("a.b", None, Some(0))]), "S written at a.b");
    assert_eq!(written_at("S", &[frame("a.b.c", Some("D8$$SyntheticClass"), Some(0))]), "S written at a.b.c");
    // A minified app: R8 renamed the libraries' classes too, so no frame can be called the app's.
    let minified = [
        frame("bi0.a", Some("r8-map-id-5b411dbcaec8520b"), Some(3)),
        frame("android.os.Handler.dispatchMessage", Some("Handler.java"), Some(99)),
    ];
    assert_eq!(written_at("S", &minified), "S written");
    assert_eq!(r8_map_id(&minified).as_deref(), Some("5b411dbcaec8520b"));
}

#[test]
fn lost_events_make_the_counts_inexact() {
    let mut bundle = Vec::new();
    crate::perfetto::testing::int(&mut bundle, 3, 1);
    let lossy = read(&trace(&[message(&[], &[(1, &bundle)])])).expect("trace");
    let s = summarize(&lossy, None, PID, 1000, 50);
    assert!(!s.exact);
    assert!(s.limits[0].contains("lost events"), "{:?}", s.limits);
    assert_eq!((s.frames, s.compose_sections), (0, 0));
}

#[test]
fn composable_names_split_into_function_file_and_line() {
    assert_eq!(
        node_name("dev.simee.composesample.CounterText (MainActivity.kt:82)"),
        Some(("dev.simee.composesample.CounterText", "MainActivity.kt", 82))
    );
    assert_eq!(
        node_name("androidx.compose.runtime.<get-currentCompositeKeyHashCode> (Composables.kt:268)"),
        Some(("androidx.compose.runtime.<get-currentCompositeKeyHashCode>", "Composables.kt", 268))
    );
    for other in ["Recompose group", "flush", "x ()", "x (File.kt)", "x (File.kt:line)", " (File.kt:1)", "Choreographer#doFrame 12"] {
        assert_eq!(node_name(other), None, "{other}");
    }
}

#[test]
fn the_config_names_the_app_and_adds_track_events_only_when_asked() {
    let plain = config("com.example.app", 5000, false);
    assert!(plain.contains("atrace_apps: \"com.example.app\"") && plain.contains("atrace_categories: \"view\""));
    assert!(plain.contains("duration_ms: 5000") && plain.contains("size_kb: 8192"));
    assert!(!plain.contains("track_event"));
    let named = config("com.example.app", 300_000, true);
    assert!(named.contains("name: \"track_event\"") && named.contains("producer_name_filter: \"com.example.app\""));
    assert!(named.contains("enabled_categories: \"rendering\"") && named.contains("size_kb: 131072"));
}

#[test]
fn broadcast_answers_parse() {
    assert_eq!(
        parse_broadcast("Broadcasting: Intent { act=x }\nBroadcast completed: result=0\n"),
        Some(Broadcast { result: 0, data: None })
    );
    assert_eq!(
        parse_broadcast("Broadcast completed: result=2, data=\"/storage/emulated/0/Android/media/app/perfetto_traces\"\n"),
        Some(Broadcast { result: 2, data: Some("/storage/emulated/0/Android/media/app/perfetto_traces".into()) })
    );
    assert_eq!(parse_broadcast("Broadcast completed: result=-2"), Some(Broadcast { result: -2, data: None }));
    assert_eq!(parse_broadcast("Error: Unknown package"), None);
}

#[test]
fn the_sdk_handshake_reads_its_exit_code() {
    let answer = |data: &str| format!("Broadcasting: Intent {{ }}\nBroadcast completed: result=1, data=\"{data}\"\n");
    assert_eq!(sdk_handshake(&answer("{\"exitCode\":1,\"requiredVersion\":\"1.0.1\"}")), SdkHandshake::Enabled);
    assert_eq!(sdk_handshake(&answer("{\"exitCode\":2,\"requiredVersion\":\"1.0.1\"}")), SdkHandshake::Enabled);
    assert_eq!(
        sdk_handshake(&answer(
            "{\"exitCode\":11,\"requiredVersion\":\"1.0.1\",\"message\":\"java.lang.UnsatisfiedLinkError: dlopen failed\"}"
        )),
        SdkHandshake::BinaryMissing { version: "1.0.1".into() }
    );
    assert_eq!(
        sdk_handshake(&answer("{\"exitCode\":99,\"requiredVersion\":\"1.0.1\",\"message\":\"boom\"}")),
        SdkHandshake::Failed("exit code 99: boom".into())
    );
    assert_eq!(sdk_handshake("Broadcast completed: result=0\n"), SdkHandshake::NotBundled);
    assert_eq!(sdk_handshake("Error: no such thing\n"), SdkHandshake::Failed("Error: no such thing".into()));
    assert_eq!(sdk_handshake(&answer("garbage")), SdkHandshake::Failed("garbage".into()));
}

/// The captures in `testdata/compose-trace`: the sample app of docs/research/compose-trace (a
/// counter that changes 8 times, 50 ms apart), release builds minified by R8, on an API 36
/// google_apis guest, cut down by the fixture tool there. The app counted 8 recompositions itself.
fn fixture(name: &str) -> Trace {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/compose-trace").join(name);
    read(&std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).expect("a trace")
}

#[test]
fn a_real_release_app_without_runtime_tracing() {
    let trace = fixture("sections-release-compose-1.13-api36.pftrace");
    assert!(trace.start.is_some() && !trace.lost && !trace.compressed && trace.track_events.is_empty());
    let s = summarize(&trace, None, 14293, 4000, 50);
    assert_eq!((s.frames, s.passes, s.updates, s.named, s.exact), (8, 8, 8, false, true));
    assert_eq!(s.per_frame.len(), 8);
    assert!(s.per_frame.iter().all(|f| f.updates == 1 && f.update_ms > 0.0 && f.t_ms > 0.0 && f.t_ms < 4000.0), "{:?}", s.per_frame);
    let in_frames: f64 = s.per_frame.iter().map(|f| f.update_ms).sum();
    assert!((in_frames - s.update_ms).abs() < 1e-6 && s.update_ms > 1.0 && s.update_ms < 100.0, "{}", s.update_ms);
    assert!(s.compose_sections > 16 && s.nodes.is_empty());
    // Another process's pid finds none of it.
    let other = summarize(&trace, None, 1, 4000, 50);
    assert_eq!((other.frames, other.passes, other.updates, other.compose_sections), (0, 0, 0, 0));
}

#[test]
fn a_real_app_with_the_perfetto_sdk_tracer_names_its_composables() {
    let trace = fixture("sdk-names-release-compose-1.12-api36.pftrace");
    let s = summarize(&trace, None, 14347, 4000, 50);
    assert_eq!((s.passes, s.named, s.truncated), (8, true, 0));
    let node = |name: &str| s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", s.nodes));
    // Minified, and the names are whole: the compiler put them in the app as strings.
    let counter = node("dev.simee.composesample.CounterText");
    assert_eq!((counter.file.as_str(), counter.line, counter.updates), ("MainActivity.kt", 94, 8));
    assert_eq!(node("androidx.compose.material3.Text").updates, 8);
    assert!(counter.total_ms > node("androidx.compose.material3.Text").total_ms, "a caller's time includes its callee's");
    assert_eq!(s.updates, s.nodes.iter().map(|n| n.updates).sum::<u64>());
    assert_eq!(s.per_frame.iter().map(|f| u64::from(f.updates)).sum::<u64>(), s.updates, "every run was in a frame");
    assert!(s.nodes.iter().all(|n| n.causes.is_empty()));
    assert!(s.nodes.windows(2).all(|w| w[0].updates >= w[1].updates));
}

#[test]
fn a_real_app_with_its_own_tracer_names_composables_and_what_they_read() {
    let system = fixture("sections-own-tail-release-compose-1.13-api36.pftrace");
    let own = fixture("in-process-tail-release-compose-1.13-api36.perfetto-trace");
    assert!(own.start.is_none() && own.prints.is_empty() && !own.lost);
    // It is the tail of the app's trace file, the second window of one process (the first 67
    // bytes were read by the window before): the tracer describes its threads again at each start.
    let composables: Vec<_> = own.track_events.iter().filter(|e| node_name(&e.name).is_some()).collect();
    assert!(composables.len() == 96 && composables.iter().all(|e| e.pid == Some(4473)));
    let s = summarize(&system, Some(&own), 4473, 4000, 50);
    assert_eq!((s.passes, s.named, s.frames), (8, true, 8));
    let node = |name: &str| s.nodes.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name} in {:?}", s.nodes));
    assert_eq!(node("dev.simee.composesample.CounterText").updates, 8);
    // Screen reads the counter it then hands to CounterText: the read is Screen's.
    assert_eq!(node("dev.simee.composesample.Screen").causes, ["MutableIntState written"]);
    assert!(node("dev.simee.composesample.CounterText").causes.is_empty());
    assert!(s.limits.iter().any(|l| l.contains("minified") && l.contains("R8 map id 5b411dbcaec8")), "{:?}", s.limits);
    // Without the app's trace the same capture has passes and no names.
    let s = summarize(&system, None, 4473, 4000, 50);
    assert_eq!((s.passes, s.updates, s.named), (8, 8, false));
}

#[test]
fn the_apps_own_trace_needs_no_track_descriptor_and_the_captures_does() {
    // The tail of a trace file can begin after the packet that described its tracks.
    let run = [track_event(30, PID, 1, "app.Screen (Main.kt:58)", &[]), track_event(40, PID, 2, "", &[])];
    let undescribed = read(&trace(&run)).expect("trace");
    assert!(undescribed.track_events.iter().all(|e| e.pid.is_none()));
    let lines = vec![(5, PID, format!("C|{PID}|x|1"))];
    let s = summarize(&system(&lines), Some(&undescribed), PID, 1000, 50);
    assert_eq!((s.named, s.updates), (true, 1), "every event of the app's own trace is the app's");
    // In the capture, an event that names no process could be anyone's.
    let mut packets = vec![prints(&[(5, PID, "C|1|x|1")])];
    packets.extend(run);
    let capture = read(&trace(&packets)).expect("trace");
    let s = summarize(&capture, None, PID, 1000, 50);
    assert_eq!((s.named, s.updates), (false, 0));
    // And its own trace's events of another process (a stale file) aren't this app's.
    let other = message(&[(1, 9), (2, 9)], &[]);
    let stale = read(&trace(&[
        message(&[(10, 1)], &[(60, &message(&[(1, u64::from(PID))], &[(4, &other)]))]),
        track_event(30, PID, 1, "app.Screen (Main.kt:58)", &[]),
        track_event(40, PID, 2, "", &[]),
    ]))
    .expect("trace");
    assert!(!summarize(&system(&lines), Some(&stale), PID, 1000, 50).named);
}

#[test]
fn a_frame_callback_that_draws_nothing_is_not_a_frame() {
    // An idle Compose app whose coroutine wakes: the callback runs and nothing is drawn. A
    // callback that recomposes and then draws nothing still reports its update work.
    let lines = vec![
        (1_000_000, PID, format!("B|{PID}|Choreographer#doFrame 1")),
        (1_005_000, PID, format!("E|{PID}")),
        (2_000_000, PID, format!("B|{PID}|Choreographer#doFrame 2")),
        (2_100_000, PID, format!("B|{PID}|{PASS}")),
        (2_300_000, PID, format!("E|{PID}")),
        (2_400_000, PID, format!("E|{PID}")),
        // A draw another thread recorded is not the main thread's frame.
        (2_500_000, PID, format!("B|{PID}|Choreographer#doFrame 3")),
        (2_510_000, 701, format!("B|{PID}|Record View#draw()")),
        (2_520_000, 701, format!("E|{PID}")),
        (2_600_000, PID, format!("E|{PID}")),
    ];
    let s = summarize(&system(&lines), None, PID, 1000, 50);
    assert_eq!((s.frames, s.passes), (0, 1));
    assert_eq!(s.per_frame, [Frame { t_ms: 1.0, updates: 0, update_ms: 0.2 }]);
}

#[test]
fn a_real_views_app_draws_frames_and_writes_no_compose_section() {
    // The launcher, swiped: the first 70 ms of its sections in a 2 s capture.
    let s = summarize(&fixture("no-compose-sections-launcher-api36.pftrace"), None, 1048, 2000, 50);
    assert_eq!((s.frames, s.passes, s.updates, s.compose_sections), (3, 0, 0, 0));
    assert!(s.per_frame.is_empty() && s.update_ms == 0.0);
}
