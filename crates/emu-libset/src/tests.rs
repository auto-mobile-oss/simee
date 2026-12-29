#![allow(clippy::unwrap_used)]

use super::*;

const T: ThreadId = ThreadId(1);
const U: ThreadId = ThreadId(2);
const APP: LoaderId = LoaderId(1);
const OTHER: LoaderId = LoaderId(2);

/// A file system of libraries that says yes to everything, unless told not to.
#[derive(Default)]
struct World {
    libs: Libraries,
    files: Vec<(&'static str, Facts)>,
    next: u64,
    log: Vec<String>,
}

fn facts(ino: u64, soname: &str, needed: &[&str]) -> Facts {
    Facts {
        file: FileId { dev: 1, ino, offset: 0 },
        soname: Some(soname.to_owned()),
        needed: needed.iter().map(|n| (*n).to_owned()).collect(),
        global: false,
        symbolic: false,
    }
}

impl World {
    fn new(files: &[(&'static str, &[&str])]) -> Self {
        let files = files.iter().zip(1..).map(|(&(name, needed), i)| (name, facts(i, name, needed))).collect();
        World { files, next: 0x1000, ..Self::default() }
    }

    /// The file a name or a path means.
    fn file(&self, name: &str) -> Option<Facts> {
        let last = name.rsplit('/').next();
        self.files.iter().find(|f| Some(f.0) == last).map(|f| f.1.clone())
    }

    fn name(&self, lib: LibId) -> String {
        self.libs.linker().each().find(|l| l.0 == lib).map_or_else(|| format!("{lib:?}"), |l| l.1.to_owned())
    }

    fn step(&mut self, t: ThreadId, step: &Step) -> Result<Step, Failed> {
        match step {
            Step::Read { name, .. } => {
                self.log.push(format!("read {name}"));
                let f = self.file(name);
                self.libs.read(t, f)
            }
            Step::Map(_) => {
                self.next += 0x1000;
                self.libs.mapped(t, Some(Placed { segments: vec![(self.next, self.next + 0x100), (self.next + 0x200, self.next + 0x300)] }))
            }
            Step::Link(_) => self.libs.linked(t, true),
            Step::Init(l) => {
                let n = self.name(*l);
                self.log.push(format!("init {n}"));
                self.libs.initialized(t)
            }
            Step::Open(_) => unreachable!(),
        }
    }

    /// Goes on until a step of this kind, or the end.
    fn until(&mut self, t: ThreadId, mut step: Step, stop: impl Fn(&Step) -> bool) -> Result<Step, Failed> {
        while !matches!(step, Step::Open(_)) && !stop(&step) {
            step = self.step(t, &step)?;
        }
        Ok(step)
    }

    fn open(&mut self, t: ThreadId, path: &str, loader: LoaderId) -> Result<LibId, Failed> {
        let first = self.libs.open(t, path, loader)?;
        match self.until(t, first, |_| false)? {
            Step::Open(l) => Ok(l),
            _ => unreachable!(),
        }
    }

    fn load(&mut self, t: ThreadId, path: &str, loader: LoaderId) -> LibId {
        assert_eq!(self.libs.request(t, path, loader), Answer::Open);
        let lib = self.open(t, path, loader).unwrap();
        assert_eq!(self.libs.opened(t, path, loader, lib), OnLoad::Run);
        self.libs.finished(t, path, Some(0x0001_0006)).unwrap();
        lib
    }
}

#[test]
fn needed_libraries_are_read_breadth_first_and_initialized_before_what_needs_them() {
    let mut w = World::new(&[("a", &["b", "c"]), ("b", &["d"]), ("c", &["d", "libc.so"]), ("d", &[])]);
    w.libs.provide("libc.so");
    let a = w.load(T, "/a", APP);
    assert_eq!(w.log, ["read /a", "read b", "read c", "read d", "init d", "init b", "init c", "init /a"]);
    let scope: Vec<String> = w.libs.linker().handle_scope(a).into_iter().map(|l| w.name(l)).collect();
    assert_eq!(scope, ["/a", "b", "c", "d", "LibId(0)"]);
    assert_eq!(w.libs.linker().adds(), 4);
}

#[test]
fn a_cycle_ends_and_each_is_initialized_once() {
    let mut w = World::new(&[("a", &["b"]), ("b", &["c", "a"]), ("c", &["a", "c"])]);
    w.load(T, "/a", APP);
    // `a` has a path for its name and `a` for its soname, by which `b` finds it.
    assert_eq!(w.log, ["read /a", "read b", "read c", "init c", "init b", "init /a"]);
}

#[test]
fn symbols_come_from_global_libraries_then_breadth_first_from_the_one_that_was_opened() {
    let mut w = World::new(&[("g", &[]), ("a", &["b", "c"]), ("b", &["d"]), ("c", &[]), ("d", &[])]);
    w.files[0].1.global = true;
    w.files[4].1.symbolic = true;
    let g = w.load(T, "/g", APP);
    let first = w.libs.open(T, "/a", APP).unwrap();
    let (a, b, c, d) = (LibId(1), LibId(2), LibId(3), LibId(4));
    let mut step = w.until(T, first, |s| matches!(s, Step::Link(_))).unwrap();
    for lib in [a, b, c, d] {
        assert_eq!(step, Step::Link(lib));
        // `d` is DT_SYMBOLIC. The others, `b` too, look in `a` before themselves.
        let own: &[LibId] = if lib == d { &[d] } else { &[] };
        assert_eq!(w.libs.linker().scope(lib).collect::<Vec<_>>(), [own, &[g, a, b, c, d]].concat());
        step = w.step(T, &step).unwrap();
    }
    assert_eq!(w.until(T, step, |_| false), Ok(Step::Open(a)));
    assert_eq!(w.libs.linker().scope(a).count(), 0, "a scope is for linking");
}

#[test]
fn a_missing_library_takes_everything_back_and_the_load_can_be_tried_again() {
    let mut w = World::new(&[("a", &["b", "gone"]), ("b", &[])]);
    let failed = w.open(T, "/a", APP).unwrap_err();
    assert_eq!(failed.why, Why::NotFound { name: "gone".into(), needed_by: Some("/a".into()) });
    assert_eq!(failed.unmap, []);
    assert_eq!(w.libs.linker().each().count(), 0);
    w.files.push(("gone", facts(9, "gone", &[])));
    w.load(T, "/a", APP);
    assert_eq!(w.libs.linker().each().count(), 3);
}

#[test]
fn a_load_that_fails_while_it_maps_or_links_gives_back_what_it_mapped_and_no_more() {
    let mut w = World::new(&[("a", &["b", "c"]), ("b", &[]), ("c", &[])]);
    let b = w.load(T, "/b", APP);
    let first = w.libs.open(T, "/a", APP).unwrap();
    let step = w.until(T, first, |s| matches!(s, Step::Map(_))).unwrap();
    let step = w.step(T, &step).unwrap();
    assert_eq!(step, Step::Map(LibId(2)));
    assert_eq!(w.libs.linker().owner(w.next), None, "it isn't linked yet");
    let failed = w.libs.mapped(T, None).unwrap_err();
    assert_eq!((failed.why, failed.unmap.len()), (Why::NotMapped("c".into()), 1));

    let first = w.libs.open(T, "/a", APP).unwrap();
    let step = w.until(T, first, |s| matches!(s, Step::Link(_))).unwrap();
    w.step(T, &step).unwrap();
    let failed = w.libs.linked(T, false).unwrap_err();
    assert_eq!((failed.why, failed.unmap.len()), (Why::NotLinked("c".into()), 2));
    assert_eq!(w.libs.linker().each().map(|l| l.0).collect::<Vec<_>>(), [b]);
    assert_eq!(w.libs.linker().owner(w.next), None);
    assert_eq!(w.libs.linker().adds(), 1);
}

#[test]
fn a_mapping_over_another_or_an_empty_one_is_refused() {
    let mut w = World::new(&[("a", &[]), ("b", &["c"]), ("c", &[])]);
    w.load(T, "/a", APP);
    let taken = w.next;
    for bad in [(taken, taken + 1), (taken - 1, taken + 1), (taken + 0xff, taken + 0x180), (1, 1), (9, 5), (0, u64::MAX)] {
        w.libs.open(T, "/b", APP).unwrap();
        w.libs.read(T, Some(facts(2, "b", &["c"]))).unwrap();
        w.libs.read(T, Some(facts(3, "c", &[]))).unwrap();
        w.libs.mapped(T, Some(Placed { segments: vec![(0x10, 0x20)] })).unwrap();
        assert!(w.libs.mapped(T, Some(Placed { segments: vec![bad] })).is_err(), "{bad:x?}");
    }
    // Between two segments of `a`, and over the library that is mapped but not linked.
    for (at, good) in [(taken + 0x100, true), (0x18, false)] {
        w.libs.open(T, "/b", APP).unwrap();
        w.libs.read(T, Some(facts(2, "b", &["c"]))).unwrap();
        w.libs.read(T, Some(facts(3, "c", &[]))).unwrap();
        w.libs.mapped(T, Some(Placed { segments: vec![(0x10, 0x20)] })).unwrap();
        let it = w.libs.mapped(T, Some(Placed { segments: vec![(at, at + 0x100)] }));
        assert_eq!(it.is_ok(), good);
        if good {
            w.libs.linked(T, false).unwrap_err();
        }
    }
}

#[test]
fn an_address_is_owned_by_the_library_whose_segment_it_is_in() {
    let mut w = World::new(&[("a", &["b"]), ("b", &[])]);
    let a = w.load(T, "/a", APP);
    let (at, b) = (0x2000, LibId(1));
    let l = w.libs.linker();
    let owners = [at - 1, at, at + 0xff, at + 0x100, at + 0x200, at + 0x2ff, at + 0x300, at + 0x1000, 0, u64::MAX].map(|x| l.owner(x));
    assert_eq!(owners, [None, Some(a), Some(a), None, Some(a), Some(a), None, Some(b), None, None]);
}

#[test]
fn one_file_is_one_library_under_every_name() {
    let mut w = World::new(&[("a", &[])]);
    let a = w.load(T, "/a", APP);
    // Another path: an entry and a JNI_OnLoad of its own, as in ART, and the same library.
    assert_eq!(w.load(T, "/link/a", APP), a);
    assert_eq!(w.libs.linker().each().count(), 1);
    assert_eq!(w.libs.for_natives(APP).collect::<Vec<_>>(), [a, a]);
    // An APK's libraries are one file with an offset each.
    let mut inside = facts(1, "x", &[]);
    inside.file.offset = 0x4000;
    w.files.push(("x", inside));
    assert_ne!(w.load(T, "/x", APP), a);
}

#[test]
fn a_library_belongs_to_one_class_loader() {
    let mut w = World::new(&[("a", &["b"]), ("b", &[])]);
    w.load(T, "/a", APP);
    assert_eq!(w.libs.request(T, "/a", APP), Answer::Loaded);
    assert_eq!(w.libs.request(T, "/a", OTHER), Answer::OtherLoader(APP));
    // One that was only needed has no entry, and the other loader gets a copy of its own.
    let b = w.load(T, "/b", OTHER);
    assert_eq!(b, LibId(2));
    assert_eq!((w.libs.linker().loader(LibId(1)), w.libs.linker().loader(b)), (Some(APP), Some(OTHER)));
    assert_eq!(w.libs.for_natives(OTHER).collect::<Vec<_>>(), [b]);
}

#[test]
fn a_failed_on_load_is_remembered_and_the_library_stays() {
    for bad in [-1, 0, 0x0001_0001, 0x0001_0008, 0x0015_0000] {
        let mut w = World::new(&[("a", &[])]);
        let a = w.open(T, "/a", APP).unwrap();
        assert_eq!(w.libs.opened(T, "/a", APP, a), OnLoad::Run);
        assert_eq!(w.libs.finished(T, "/a", Some(bad)), Err(Why::BadVersion("/a".into())));
        assert_eq!(w.libs.request(U, "/a", APP), Answer::FailedBefore);
        assert_eq!(w.libs.linker().each().count(), 1);
    }
    let mut w = World::new(&[("a", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    w.libs.opened(T, "/a", APP, a);
    assert_eq!(w.libs.finished(T, "/a", None), Ok(()), "it has no JNI_OnLoad");
}

#[test]
fn others_wait_for_on_load_and_its_own_thread_does_not() {
    let mut w = World::new(&[("a", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    w.libs.opened(T, "/a", APP, a);
    assert_eq!(w.libs.request(T, "/a", APP), Answer::Loaded);
    assert_eq!(w.libs.request(U, "/a", APP), Answer::Wait(T));
    w.libs.finished(T, "/a", Some(0x0001_0002)).unwrap();
    assert_eq!(w.libs.request(U, "/a", APP), Answer::Loaded);
}

#[test]
fn who_waited_for_an_on_load_gets_its_failure_too() {
    let mut w = World::new(&[("a", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    w.libs.opened(T, "/a", APP, a);
    assert_eq!(w.libs.request(U, "/a", APP), Answer::Wait(T));
    w.libs.finished(T, "/a", Some(-1)).unwrap_err();
    assert_eq!(w.libs.request(U, "/a", APP), Answer::FailedBefore);
}

#[test]
fn an_on_load_may_wait_for_a_thread_that_loads_another_library() {
    let mut w = World::new(&[("a", &[]), ("b", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    assert_eq!(w.libs.opened(T, "/a", APP, a), OnLoad::Run);
    // It starts U and joins it.
    w.load(U, "/b", APP);
    w.libs.finished(T, "/a", None).unwrap();
}

#[test]
fn an_initializer_may_load_its_own_library_and_on_load_runs_once() {
    let mut w = World::new(&[("a", &["b"]), ("b", &[])]);
    let first = w.libs.open(T, "/a", APP).unwrap();
    let step = w.until(T, first, |s| matches!(s, Step::Init(_))).unwrap();
    // `b`'s initializer loads `/a`, which is linked and has not been initialized.
    assert_eq!(w.libs.request(T, "/a", APP), Answer::Open);
    let inner = w.open(T, "/a", APP).unwrap();
    assert_eq!(w.log, ["read /a", "read b", "read /a"], "the same file is no new library, and nothing ran");
    assert_eq!(w.libs.opened(T, "/a", APP, inner), OnLoad::Run);
    w.libs.finished(T, "/a", None).unwrap();
    let step = w.step(T, &step).unwrap();
    assert_eq!(w.until(T, step, |_| false), Ok(Step::Open(inner)));
    assert_eq!(w.libs.opened(T, "/a", APP, inner), OnLoad::Not(Answer::Loaded));
}

#[test]
fn a_nested_load_that_fails_leaves_the_outer_one_alone() {
    let mut w = World::new(&[("a", &[]), ("b", &["gone"])]);
    let first = w.libs.open(T, "/a", APP).unwrap();
    let step = w.until(T, first, |s| matches!(s, Step::Init(_))).unwrap();
    assert!(w.open(T, "/b", APP).is_err());
    assert!(matches!(w.libs.open(U, "/b", APP), Err(Failed { why: Why::Busy(Answer::Wait(T)), .. })));
    assert_eq!(w.step(T, &step), Ok(Step::Open(LibId(0))));
    assert!(w.libs.open(U, "/b", APP).is_ok(), "the linker is free");
}

#[test]
fn two_threads_that_would_wait_for_each_other_are_told() {
    let mut w = World::new(&[("a", &[]), ("b", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    w.libs.opened(T, "/a", APP, a);
    // U holds the linker; T's JNI_OnLoad wants it; U's initializer wants T's library.
    w.libs.open(U, "/b", APP).unwrap();
    let busy = w.libs.open(T, "/b", APP).unwrap_err();
    assert_eq!(busy.why, Why::Busy(Answer::Wait(U)));
    assert_eq!(w.libs.request(U, "/a", APP), Answer::Deadlock(T));
    w.libs.gave_up(T);
    assert_eq!(w.libs.request(U, "/a", APP), Answer::Wait(T));
}

#[test]
fn the_class_loader_is_the_threads_own() {
    let mut w = World::new(&[("a", &[]), ("b", &[]), ("c", &[])]);
    let a = w.open(T, "/a", APP).unwrap();
    w.libs.opened(T, "/a", APP, a);
    let b = w.open(U, "/b", OTHER).unwrap();
    w.libs.opened(U, "/b", OTHER, b);
    assert_eq!(w.libs.class_loader(T, Asked::WhileLoading), Some(APP));
    assert_eq!(w.libs.class_loader(U, Asked::WhileLoading), Some(OTHER));
    assert_eq!(w.libs.class_loader(T, Asked::By(OTHER)), Some(OTHER));
    // A JNI_OnLoad inside another, and back.
    let c = w.open(T, "/c", OTHER).unwrap();
    w.libs.opened(T, "/c", OTHER, c);
    assert_eq!(w.libs.class_loader(T, Asked::WhileLoading), Some(OTHER));
    assert_eq!(w.libs.finished(T, "/a", None), Err(Why::OutOfStep), "the inner one is first");
    w.libs.finished(T, "/c", None).unwrap();
    assert_eq!(w.libs.class_loader(T, Asked::WhileLoading), Some(APP));
    w.libs.finished(T, "/a", None).unwrap();
    assert_eq!(w.libs.class_loader(T, Asked::WhileLoading), None);
}

#[test]
fn calls_out_of_step_change_nothing() {
    let mut w = World::new(&[("a", &[])]);
    let out = Err(Failed { why: Why::OutOfStep, unmap: vec![] });
    assert_eq!(w.libs.read(T, None), out);
    w.libs.open(T, "/a", APP).unwrap();
    assert_eq!(w.libs.open(T, "/a", APP), out);
    assert_eq!(w.libs.read(U, None), out);
    assert_eq!(w.libs.mapped(T, None), out);
    assert_eq!(w.libs.linked(T, false), out);
    assert_eq!(w.libs.initialized(T), out);
    assert_eq!(w.libs.finished(T, "/a", None), Err(Why::OutOfStep));
    assert!(w.libs.read(T, Some(facts(1, "a", &[]))).is_ok());
}

fn end(t: &mut Thread, k: &Keys) -> Vec<u64> {
    let mut out = Vec::new();
    loop {
        match t.end(k) {
            ThreadEnd::Call(_, a) => out.push(a),
            ThreadEnd::FreeBlock => out.push(0),
            ThreadEnd::Gone => return out,
        }
    }
}

const F: Destructor = Destructor(0x100);

#[test]
fn a_thread_ends_in_androids_order_and_its_block_goes_last() {
    let (mut k, mut t) = (Keys::default(), Thread::default());
    assert_eq!((t.touch(), t.touch()), (Block::Make, Block::There));
    let [a, b, none] = [Some(F), Some(F), None].map(|d| k.create(d).unwrap());
    for (key, v) in [(b, 2), (a, 1), (none, 9)] {
        assert!(t.set(&k, key, v));
    }
    t.cleanup_push(F, 5);
    t.cleanup_push(F, 6);
    t.cleanup_push(F, 7);
    assert_eq!(t.cleanup_pop(), Some((F, 7)));
    t.at_exit(F, 3);
    t.at_exit(F, 4);
    assert_eq!(end(&mut t, &k), [4, 3, 6, 5, 1, 2, 0]);
    assert_eq!(t.touch(), Block::Make, "a destructor of the system's own came later");
    assert_eq!(end(&mut t, &k), [0]);
    assert_eq!(end(&mut Thread::default(), &k), [], "no Android code ran in it");
}

#[test]
fn a_destructor_that_sets_its_key_again_is_called_four_times() {
    let (mut k, mut t) = (Keys::default(), Thread::default());
    t.touch();
    let a = k.create(Some(F)).unwrap();
    t.set(&k, a, 1);
    let mut calls = 0;
    while let ThreadEnd::Call(_, v) = t.end(&k) {
        assert_eq!((v, t.get(&k, a), t.touch()), (1, 0, Block::There));
        t.set(&k, a, 1);
        calls += 1;
    }
    assert_eq!((calls, t.end(&k)), (4, ThreadEnd::Gone));
}

#[test]
fn what_a_key_destructor_registers_too_late_goes_with_the_block() {
    let (mut k, mut t) = (Keys::default(), Thread::default());
    t.touch();
    let a = k.create(Some(F)).unwrap();
    t.set(&k, a, 1);
    assert_eq!(t.end(&k), ThreadEnd::Call(F, 1));
    t.at_exit(F, 2);
    t.cleanup_push(F, 3);
    assert_eq!(end(&mut t, &k), [0]);
    assert_eq!((t.touch(), end(&mut t, &k)), (Block::Make, vec![0]));
}

#[test]
fn a_new_key_in_an_old_ones_slot_has_no_value() {
    let (mut k, mut t) = (Keys::default(), Thread::default());
    let a = k.create(Some(F)).unwrap();
    t.set(&k, a, 1);
    assert!(k.delete(a) && !k.delete(a) && !k.delete(Key(4000)));
    assert_eq!((t.get(&k, a), t.set(&k, a, 2), t.set(&k, Key(4000), 2)), (0, false, false));
    assert_eq!(k.create(Some(F)), Some(a));
    assert_eq!((t.get(&k, a), end(&mut t, &k)), (0, vec![]));
    assert_eq!(std::iter::from_fn(|| k.create(None)).count(), 127);
}
