use super::*;
use crate::perfetto::testing::{bytes, int, message, prints, trace};
use crate::perfetto::{read, testing};

const MS: u64 = 1_000_000;
const NONE: Window = Window { from: None, to: None };

/// A trace of ftrace prints `(ms, tid, line)`: the main thread is 7 (its pid).
fn slices_of(events: &[(u64, u32, &str)]) -> Trace {
    let events: Vec<(u64, u32, &str)> = events.iter().map(|&(t, tid, l)| (t * MS, tid, l)).collect();
    read(&trace(&[prints(&events)])).expect("trace")
}

fn names(stack: &[Arc<str>]) -> Vec<&str> {
    stack.iter().map(|s| &**s).collect()
}

/// A 16 ms frame with 11 ms inside `inflate`, a 30 ms frame with an 8 ms `Recomposer`, a 14 ms frame.
fn frames_trace() -> Trace {
    slices_of(&[
        (0, 7, "B|7|Choreographer#doFrame 1"),
        (2, 7, "B|7|inflate"),
        (13, 7, "E|7"),
        (16, 7, "E|7"),
        (20, 7, "B|7|Choreographer#doFrame 2"),
        (22, 7, "B|7|Recomposer:recompose"),
        (30, 7, "E|7"),
        (50, 7, "E|7"),
        (60, 7, "B|7|Choreographer#doFrame 3"),
        (74, 7, "E|7"),
    ])
}

#[test]
fn the_slowest_function_is_the_slice_with_the_most_own_time() {
    let p = Profile::from_perfetto(&frames_trace(), DEFAULT_HANG_MS);
    let t = top(&p, NONE, 3);
    assert_eq!((t.unit, t.basis), (Unit::Nanos, "slices"));
    let first = &t.functions[0];
    // Frame 2's own time is 30 - 8 = 22 ms, frame 1's 5 and frame 3's 14: 41 ms of doFrame's own.
    assert_eq!(first.function, "Choreographer#doFrame 2");
    assert_eq!(first.self_ms, Some(22.0));
    assert_eq!(first.total_weight, 30 * MS);
    assert_eq!(t.total_weight, (16 + 30 + 14) * MS);
    assert_eq!(t.functions.len(), 3);
    assert_eq!(t.omitted, 2);
    assert_eq!(first.self_pct, 36.67);
}

#[test]
fn a_function_in_its_own_stack_counts_once_in_its_total() {
    let p = Profile {
        source: "perfetto",
        basis: "cpu samples",
        unit: Unit::Samples,
        samples: vec![sample(0, 1, &["f", "g", "f"]), sample(1, 1, &["f"])],
        intervals: vec![],
        span_ns: 2,
        truncated: 0,
    };
    let t = top(&p, NONE, 10);
    let f = t.functions.iter().find(|f| f.function == "f").expect("f");
    assert_eq!((f.self_weight, f.total_weight, f.total_pct), (2, 2, 100.0));
    assert_eq!(f.self_ms, None, "samples have no time");
}

fn sample(ts: u64, weight: u64, stack: &[&str]) -> Sample {
    Sample { ts, weight, tid: 1, stack: stack.iter().map(|s| Arc::<str>::from(*s)).collect::<Vec<_>>().into() }
}

fn profile(samples: Vec<Sample>, intervals: Vec<Interval>) -> Profile {
    let span_ns = samples.last().map_or(0, |s| s.ts + s.weight);
    Profile { source: "perfetto", basis: "cpu samples", unit: Unit::Samples, samples, intervals, span_ns, truncated: 0 }
}

#[test]
fn a_call_tree_merges_stacks_from_the_root_heaviest_first_and_is_bounded() {
    let p = profile(
        vec![
            sample(0, 1, &["main", "a", "x"]),
            sample(1, 1, &["main", "a", "x"]),
            sample(2, 1, &["main", "a", "y"]),
            sample(3, 1, &["main", "b"]),
        ],
        vec![],
    );
    let t = tree(&p, NONE, 8);
    assert_eq!(t.total_weight, 4);
    let main = &t.roots[0];
    assert_eq!((main.function.as_str(), main.weight, main.pct), ("main", 4, 100.0));
    let a = &main.children[0];
    assert_eq!((a.function.as_str(), a.weight), ("a", 3));
    assert_eq!(a.children.iter().map(|c| (c.function.as_str(), c.weight)).collect::<Vec<_>>(), [("x", 2), ("y", 1)]);
    assert_eq!(main.children[1].self_weight, 1);
    // One level deep keeps main and says its children were left out.
    let shallow = tree(&p, NONE, 1);
    assert!(shallow.roots[0].children.is_empty());
    assert_eq!(shallow.roots[0].omitted, 2);
    // A node lists at most MAX_CHILDREN children.
    let wide: Vec<Sample> = (0..40).map(|i| sample(i, 1, &["root", &format!("leaf{i:02}")])).collect();
    let t = tree(&profile(wide, vec![]), NONE, 4);
    assert_eq!((t.roots[0].children.len(), t.roots[0].omitted), (MAX_CHILDREN, 20));
    // The depth is clamped.
    assert!(tree(&p, NONE, 1000).roots[0].children[0].children.len() == 2);
}

#[test]
fn a_window_keeps_the_samples_inside_it() {
    let p = profile(vec![sample(0, 1, &["early"]), sample(5 * MS, 1, &["mid"]), sample(9 * MS, 1, &["late"])], vec![]);
    let w = Window::from_ms(Some(4.0), Some(8.0)).expect("window");
    let one = window(&p, w, 5);
    assert_eq!((one.samples, one.total_weight, one.from_ms, one.to_ms), (1, 1, 4.0, 8.0));
    assert_eq!(one.top[0].function, "mid");
    assert_eq!(top(&p, NONE, 5).samples, 3);
    // Half open: a sample at `to` is outside.
    assert_eq!(top(&p, Window::from_ms(None, Some(5.0)).expect("ok"), 5).samples, 1);
    assert!(Window::from_ms(Some(-1.0), None).is_err());
    assert!(Window::from_ms(Some(5.0), Some(5.0)).is_err());
    assert!(Window::from_ms(Some(f64::NAN), None).is_err());
}

#[test]
fn a_hang_is_a_long_main_thread_slice_with_its_heaviest_chain() {
    let t = slices_of(&[
        (0, 7, "B|7|Choreographer#doFrame 9"),
        (1, 7, "B|7|measure"),
        (11, 7, "E|7"),
        (11, 7, "B|7|Binder:transact"),
        (161, 7, "B|7|read-db"),
        (241, 7, "E|7"),
        (251, 7, "E|7"),
        (260, 7, "E|7"),
        // A long slice on a worker thread is no hang.
        (0, 9, "B|7|worker"),
        (400, 9, "E|7"),
        // Nor a short one on the main thread.
        (300, 7, "B|7|tiny"),
        (310, 7, "E|7"),
    ]);
    let p = Profile::from_perfetto(&t, 100);
    let h = hangs(&p, NONE, 5);
    assert_eq!(h.hangs.len(), 1, "{h:?}");
    let hang = &h.hangs[0];
    assert_eq!((hang.start_ms, hang.duration_ms, hang.stack_from), (0.0, 260.0, "slices"));
    assert_eq!(hang.stack, ["Choreographer#doFrame 9", "Binder:transact", "read-db"]);
    // Lowering the threshold finds the 10 ms one as well, longest first; a window drops them.
    let all = hangs(&Profile::from_perfetto(&t, 5), NONE, 5);
    assert_eq!(all.hangs.iter().map(|h| h.duration_ms).collect::<Vec<_>>(), [260.0, 10.0]);
    assert_eq!(hangs(&Profile::from_perfetto(&t, 5), Window::from_ms(Some(290.0), None).expect("ok"), 5).hangs.len(), 1);
    assert_eq!(hangs(&Profile::from_perfetto(&t, 5), NONE, 1).omitted, 1);
}

#[test]
fn a_hang_takes_its_stack_from_the_samples_inside_it() {
    let hang = Interval { start: 10, end: 20, label: "Hang".into(), stack: vec![] };
    let p = profile(
        vec![sample(5, 1, &["outside"]), sample(11, 1, &["run", "a"]), sample(12, 1, &["run", "b"]), sample(14, 1, &["run", "b"])],
        vec![hang],
    );
    let h = hangs(&p, NONE, 5);
    assert_eq!((h.hangs[0].stack_from, h.hangs[0].samples), ("samples", 3));
    assert_eq!(h.hangs[0].stack, ["run", "b"]);
}

#[test]
fn no_hang_to_list_says_why() {
    let h = hangs(&profile(vec![sample(0, 1, &["f"])], vec![]), NONE, 5);
    assert!(h.hangs.is_empty());
    assert!(h.unavailable.expect("why").contains("main-thread slice"));
}

#[test]
fn a_comparison_names_the_function_that_moved() {
    // `a` spends a fifth of its time in `decode`; `b` a half, and `draw` shrinks to match.
    let a = profile((0..10).map(|i| sample(i, 1, &["main", if i < 2 { "decode" } else { "draw" }])).collect(), vec![]);
    let b = profile((0..10).map(|i| sample(i, 1, &["main", if i < 5 { "decode" } else { "draw" }])).collect(), vec![]);
    let c = compare(&a, &b, NONE, 5);
    assert_eq!(c.changes.len(), 2, "main's own share didn't move: {c:?}");
    assert_eq!(
        (c.changes[0].function.as_str(), c.changes[0].a_pct, c.changes[0].b_pct, c.changes[0].delta_pct),
        ("decode", 20.0, 50.0, 30.0)
    );
    assert_eq!((c.changes[1].function.as_str(), c.changes[1].delta_pct), ("draw", -30.0));
    assert_eq!((c.a.samples, c.b.samples), (10, 10));
    // A trace against itself differs in nothing.
    assert!(compare(&a, &a, NONE, 5).changes.is_empty());
    // A function only one has appears with 0 on the other side.
    let only = compare(&a, &profile(vec![sample(0, 1, &["new"])], vec![]), NONE, 1);
    assert_eq!((only.changes[0].function.as_str(), only.omitted), ("new", 2));
}

#[test]
fn two_perfetto_slice_traces_compare_in_milliseconds() {
    let fast = slices_of(&[(0, 7, "B|7|work"), (10, 7, "E|7")]);
    let slow = slices_of(&[(0, 7, "B|7|work"), (10, 7, "B|7|sort"), (40, 7, "E|7"), (50, 7, "E|7")]);
    let c = compare(&Profile::from_perfetto(&fast, 100), &Profile::from_perfetto(&slow, 100), NONE, 5);
    let sort = c.changes.iter().find(|c| c.function == "work/sort" || c.function == "sort").expect("sort");
    assert_eq!((sort.a_ms, sort.b_ms), (Some(0.0), Some(30.0)));
    assert_eq!(c.changes[0].function, "sort");
}

#[test]
fn late_frames_say_what_took_their_time() {
    let f = android_frames(&frames_trace(), 60.0, 5);
    assert_eq!((f.frames, f.late), (3, 1));
    assert_eq!(f.budget_ms, 16.667);
    let causes: Vec<(&str, usize)> = f.late_reasons.iter().map(|r| (r.reason.as_str(), r.frames)).collect();
    // Frames 1 (16 ms) and 3 (14 ms) are within the 16.7 ms budget; frame 2 (30 ms) spent 22 ms in doFrame's own work, which
    // is bigger than the 8 ms Recomposer: the cause is the slice with the most own time below it.
    assert_eq!(causes, [("Recomposer:recompose", 1)]);
    assert_eq!(f.worst.len(), 1);
    assert_eq!((f.worst[0].duration_ms, f.worst[0].cause_ms), (30.0, 8.0));
    assert!(matches!(f.frame_timeline, Maybe::Unavailable { ref unavailable } if unavailable.contains("FrameTimeline")));
}

#[test]
fn garbage_collection_is_the_cause_when_it_overlaps_a_quarter_of_the_frame() {
    let t = slices_of(&[
        (0, 7, "B|7|Choreographer#doFrame 1"),
        (30, 7, "E|7"),
        (100, 7, "B|7|Choreographer#doFrame 2"),
        (140, 7, "E|7"),
        // The collector's own thread: 12 ms inside frame 1 (and 12 after it), 2 ms inside frame 2 (and 4 after it).
        (18, 40, "B|7|Background concurrent copying GC"),
        (42, 40, "E|7"),
        (138, 40, "B|7|Concurrent mark compact GC"),
        (144, 40, "E|7"),
    ]);
    let f = android_frames(&t, 60.0, 5);
    assert_eq!(f.late, 2);
    let first = f.worst.iter().find(|l| l.start_ms == 0.0).expect("frame 1");
    assert_eq!((first.cause.as_str(), first.gc_ms), ("garbage collection", 12.0));
    let second = f.worst.iter().find(|l| l.start_ms == 100.0).expect("frame 2");
    assert_ne!(second.cause, "garbage collection");
    assert_eq!(second.gc_ms, 2.0);
    let Maybe::Value(gc) = f.gc else { panic!("the trace has slices") };
    assert_eq!((gc.collections, gc.total_ms, gc.in_late_frames_ms), (2, 30.0, 14.0));
    // 30 ms of collection over the 144 ms the slices span.
    assert_eq!(gc.share_pct, 20.83);
}

#[test]
fn frame_timeline_counts_only_the_apps_own_frames() {
    let event = |pid: u64, jank: u64| {
        let surface = message(&[(4, pid), (9, jank)], &[]);
        message(&[(8, 1_000)], &[(76, &message(&[], &[(4, &surface)]))])
    };
    let frames = prints(&[(0, 7, "B|7|Choreographer#doFrame 1"), (5 * MS, 7, "E|7")]);
    let t = read(&trace(&[frames, event(7, 0x40), event(99, 0x40), event(99, 0x80)])).expect("trace");
    let Maybe::Value(j) = android_frames(&t, 60.0, 5).frame_timeline else { panic!("recorded") };
    assert_eq!((j.frames, j.janky), (1, 1), "pid 99's frames aren't the app's");
}

#[test]
fn a_trace_with_no_slices_says_the_gc_share_is_unavailable() {
    let empty = read(&trace(&[message(&[(10, 1)], &[])])).expect("trace");
    let f = android_frames(&empty, 60.0, 5);
    assert_eq!((f.frames, f.late), (0, 0));
    assert!(matches!(f.gc, Maybe::Unavailable { ref unavailable } if unavailable.contains("no slices")));
}

#[test]
fn frame_timeline_events_give_the_jank_masks_surface_flinger_recorded() {
    let event = |jank: u64| {
        let surface = message(&[(4, 7), (9, jank)], &[]);
        let timeline = message(&[], &[(4, &surface)]);
        message(&[(8, 1_000)], &[(76, &timeline)])
    };
    let t = read(&trace(&[event(1), event(0x40), event(0x40), event(0xc0)])).expect("trace");
    assert_eq!(t.frame_timeline.len(), 4);
    assert_eq!(t.frame_timeline[0].pid, Some(7));
    let Maybe::Value(j) = android_frames(&t, 60.0, 5).frame_timeline else { panic!("recorded") };
    assert_eq!((j.frames, j.janky), (4, 3));
    let masks: Vec<(u32, usize)> = j.jank_types.iter().map(|c| (c.jank_type, c.frames)).collect();
    assert_eq!(masks, [(0x40, 2), (1, 1), (0xc0, 1)]);
}

#[test]
fn work_on_a_huge_trace_is_bounded_by_the_caps() {
    assert_eq!(clamp_limit(None), DEFAULT_LIMIT);
    assert_eq!(clamp_limit(Some(0)), 1);
    assert_eq!(clamp_limit(Some(u64::MAX)), MAX_LIMIT);
    let many: Vec<Sample> = (0..5_000).map(|i| sample(i, 1, &[&format!("f{i}")])).collect();
    let t = top(&profile(many, vec![]), NONE, 1_000_000_usize.min(MAX_LIMIT));
    assert_eq!((t.functions.len(), t.omitted), (MAX_LIMIT, 4_900));
}

#[test]
fn an_unclosed_slice_is_left_out() {
    let t = slices_of(&[(0, 7, "B|7|open"), (5, 7, "B|7|inner"), (9, 7, "E|7")]);
    let p = Profile::from_perfetto(&t, 1);
    assert_eq!(p.samples.len(), 1);
    assert_eq!(names(&p.samples[0].stack), ["open", "inner"]);
}

#[test]
fn perf_samples_make_a_profile_of_their_stacks() {
    // A sample packet: interned function names, frames, a callstack, then the sample.
    let interned = {
        let name = |iid: u64, s: &str| message(&[(1, iid)], &[(2, s.as_bytes())]);
        let frame = |iid: u64, f: u64| message(&[(1, iid), (2, f)], &[]);
        let stack = message(&[(1, 1), (2, 1), (2, 2)], &[]);
        message(&[], &[(5, &name(1, "main")), (5, &name(2, "hot")), (6, &frame(1, 1)), (6, &frame(2, 2)), (7, &stack)])
    };
    let mut first = message(&[(10, 1), (13, 1)], &[(12, &interned)]);
    int(&mut first, 8, 1_000);
    let sample = |ts: u64| {
        let s = message(&[(1, 0), (2, 5), (3, 5), (4, 1)], &[]);
        let mut p = message(&[(10, 1)], &[(66, &s)]);
        int(&mut p, 8, ts);
        p
    };
    let t = read(&trace(&[first, sample(2_000), sample(3_000), sample(4_000)])).expect("trace");
    assert_eq!(t.perf_samples.len(), 3);
    let p = Profile::from_perfetto(&t, 100);
    assert_eq!((p.unit, p.basis), (Unit::Samples, "cpu samples"));
    let top = top(&p, NONE, 5);
    assert_eq!((top.functions[0].function.as_str(), top.functions[0].self_weight, top.functions[0].self_pct), ("hot", 3, 100.0));
    assert_eq!(top.functions[1].function, "main");
    assert_eq!(top.functions[1].total_pct, 100.0);
    let _ = (bytes, testing::varint);
}

#[test]
fn an_instruments_time_profile_has_stacks_and_hangs() {
    let xml = include_str!("../../testdata/xctrace-time-profile-synthetic.xml");
    let p = Profile::from_xctrace(xp::time_profile(xml).expect("ok"), vec![], xp::potential_hangs(xml).expect("ok"));
    assert_eq!((p.source, p.basis, p.unit), ("xctrace", "time profile", Unit::Nanos));
    let t = top(&p, NONE, 10);
    // 1 + 2 ms in parse, 1 in draw, 1 in the other thread's wait: parse has 3 of 5 ms.
    assert_eq!((t.functions[0].function.as_str(), t.functions[0].self_ms, t.functions[0].self_pct), ("-[Parser parse]", Some(3.0), 60.0));
    assert_eq!(t.functions.iter().find(|f| f.function == "start").map(|f| f.total_pct), Some(80.0));
    // The 400 ms hang from 1 ms: the samples inside it are the parser's and the first thread's.
    let h = hangs(&p, NONE, 5);
    assert_eq!((h.hangs[0].label.as_str(), h.hangs[0].duration_ms, h.hangs[0].stack_from), ("Hang", 400.0, "samples"));
    assert_eq!(h.hangs[0].stack.last().map(String::as_str), Some("-[Parser parse]"));
    // Only the draw sample at 4 ms, in a window after the parser's.
    let w = Window::from_ms(Some(3.0), Some(5.0)).expect("ok");
    assert_eq!(top(&p, w, 5).functions[0].function, "-[Renderer draw]");
}

#[test]
fn a_swiftui_recording_ranks_its_view_bodies_by_time() {
    let xml = include_str!("../../testdata/xctrace-swiftui-updates-xcode27.2.xml");
    let table = crate::xctrace::table(xml, "swiftui-updates").expect("table");
    let updates = xp::swiftui_updates(&table);
    assert!(!updates.is_empty());
    let busiest = updates.iter().fold(HashMap::<&str, u64>::new(), |mut m, u| {
        *m.entry(&u.name).or_default() += u.duration;
        m
    });
    let (name, ns) = busiest.iter().max_by_key(|(n, d)| (**d, std::cmp::Reverse(**n))).expect("one");
    let p = Profile::from_xctrace(vec![], updates.clone(), vec![]);
    assert_eq!(p.basis, "swiftui view bodies");
    let t = top(&p, NONE, 1);
    assert_eq!((t.functions[0].function.as_str(), t.functions[0].self_weight), (*name, *ns));
    // Windowing to the first update's start and a hair after keeps only what began there.
    let first = updates.iter().map(|u| u.start).min().expect("min");
    let w = Window { from: Some(first), to: Some(first + 1) };
    assert!(top(&p, w, 5).samples >= 1 && top(&p, w, 5).samples < updates.len());
}

#[test]
fn a_captured_android_trace_answers_every_query() {
    let bytes = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/testdata/compose-trace/sections-release-compose-1.13-api36.pftrace"))
        .expect("fixture");
    let trace = read(&bytes).expect("trace");
    let p = Profile::from_perfetto(&trace, 5);
    assert_eq!((p.source, p.samples.len()), ("perfetto", 302));
    let t = top(&p, NONE, 5);
    // The one question of the issue: the slowest function, from one call.
    assert_eq!(
        (t.functions[0].function.as_str(), t.functions[0].self_ms, t.functions[0].self_pct),
        ("Vulkan finish frame", Some(14.726), 52.57)
    );
    assert_eq!((t.functions.len(), t.omitted, t.total_weight), (5, 78, 28_011_585));
    let tr = tree(&p, NONE, 6);
    assert_eq!(tr.total_weight, t.total_weight);
    // Comparing a trace with itself differs in nothing; its first half and second half do.
    assert!(compare(&p, &p, NONE, 5).changes.is_empty());
    let mid = ms(p.span_ns / 2);
    let early = Window::from_ms(None, Some(mid)).expect("ok");
    assert!(window(&p, early, 3).total_weight <= t.total_weight);
    let f = android_frames(&trace, 60.0, 3);
    assert_eq!((f.frames, f.late), (18, 0));
    assert!(matches!(f.frame_timeline, Maybe::Unavailable { .. }), "the emulator's traces record no FrameTimeline");
    assert!(matches!(f.gc, Maybe::Value(Gc { collections: 0, .. })), "slices, none of them a collection");
    // Nothing on this trace's main thread lasts 100 ms.
    assert!(hangs(&p, NONE, 3).hangs.is_empty());
}
