//! Dominator trees of small hand-built dumps, and the dominator pass against a brute-force one.

use std::io::Cursor;

use super::super::tests::Dump;
use super::*;

const NEXT: u64 = 100;
const OTHER: u64 = 101;

fn names(d: &mut Dump) {
    for (id, s) in [(1, "com.example.Node"), (2, "java.lang.ref.Reference"), (3, "com.example.Weak"), (4, "com.example.K")] {
        d.string(id, s);
    }
    d.string(NEXT, "next");
    d.string(OTHER, "other");
    d.string(102, "referent");
    d.string(103, "x");
    d.string(110, "app");
    for (class, name) in [(10, 1), (11, 2), (12, 3), (13, 4)] {
        d.load_class(class, name);
    }
}

/// A class of `size` bytes with instance `fields` (name id, type) and object `statics`.
fn class(d: &mut Dump, id: u64, super_id: u64, size: u32, fields: &[(u64, u8)], statics: &[u64]) {
    let mut b = d.id(id);
    b.extend(0u32.to_be_bytes());
    b.extend(d.id(super_id));
    for _ in 0..5 {
        b.extend(d.id(0));
    }
    b.extend(size.to_be_bytes());
    b.extend(0u16.to_be_bytes());
    b.extend((statics.len() as u16).to_be_bytes());
    for s in statics {
        b.extend(d.id(NEXT));
        b.push(2);
        b.extend(d.id(*s));
    }
    b.extend((fields.len() as u16).to_be_bytes());
    for (name, ty) in fields {
        b.extend(d.id(*name));
        b.push(*ty);
    }
    d.sub(0x20, b);
}

/// An instance whose data is the object ids `refs`.
fn node(d: &mut Dump, id: u64, class: u64, refs: &[u64]) {
    let mut b = d.id(id);
    b.extend(0u32.to_be_bytes());
    b.extend(d.id(class));
    b.extend(((refs.len() * d.ids) as u32).to_be_bytes());
    for r in refs {
        b.extend(d.id(*r));
    }
    d.sub(0x21, b);
}

fn array(d: &mut Dump, id: u64, elements: &[u64]) {
    let mut b = d.id(id);
    b.extend(0u32.to_be_bytes());
    b.extend((elements.len() as u32).to_be_bytes());
    b.extend(d.id(10));
    for e in elements {
        b.extend(d.id(*e));
    }
    d.sub(0x22, b);
}

fn root(d: &mut Dump, id: u64) {
    let b = d.id(id);
    d.sub(0x05, b);
}

/// A dump with `Node` (size 10, fields next and other), ready for objects.
fn dump() -> Dump {
    let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
    names(&mut d);
    d.heap_info(b'A'.into(), 110);
    class(&mut d, 10, 0, 10, &[(NEXT, 2), (OTHER, 2)], &[]);
    root(&mut d, 10);
    d
}

fn run(d: Dump) -> Retained {
    analyze(Cursor::new(d.finish()), &Options { max_bytes: 1 << 30, top: 10, path_to: None, leaks: 10 }).expect("analysis")
}

fn retained_of(r: &Retained, id: u64) -> u64 {
    r.dominators.iter().find(|d| d.id == id).unwrap_or_else(|| panic!("{id:#x} in {:?}", r.dominators)).retained_bytes
}

fn class_row<'a>(r: &'a Retained, name: &str) -> &'a RetainedClass {
    r.classes.iter().find(|c| c.class == name).unwrap_or_else(|| panic!("{name} in {:?}", r.classes))
}

#[test]
fn a_tree_retains_its_subtrees() {
    // a → b, c;  b → d
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0x1010]);
    node(&mut d, 0x1008, 10, &[0x1018, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    node(&mut d, 0x1018, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    assert_eq!((r.objects, r.reachable, r.unreachable), (5, 5, 0), "four nodes and the class");
    let order: Vec<(u64, u64, u64)> = r.dominators.iter().map(|x| (x.id, x.retained_bytes, x.dominated)).collect();
    assert_eq!(&order[..4], &[(0x1000, 40, 4), (0x1008, 20, 2), (0x1010, 10, 1), (0x1018, 10, 1)]);
    assert_eq!(r.dominators[0].class, "com.example.Node");
    assert_eq!(r.dominators[0].heap, "app");
    let row = class_row(&r, "com.example.Node");
    assert_eq!((row.count, row.shallow_bytes), (4, 40));
}

#[test]
fn a_shared_object_belongs_to_the_nearest_common_dominator() {
    // r → x, y;  x → z;  y → z: only r keeps z alive.
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0x1010]);
    node(&mut d, 0x1008, 10, &[0x1018, 0]);
    node(&mut d, 0x1010, 10, &[0x1018, 0]);
    node(&mut d, 0x1018, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    assert_eq!((retained_of(&r, 0x1000), retained_of(&r, 0x1008), retained_of(&r, 0x1010), retained_of(&r, 0x1018)), (40, 10, 10, 10));
    // a → c, d;  d → c: c is a's, not d's.
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0x1010]);
    node(&mut d, 0x1008, 10, &[0, 0]);
    node(&mut d, 0x1010, 10, &[0x1008, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    assert_eq!((retained_of(&r, 0x1000), retained_of(&r, 0x1010)), (30, 10));
}

#[test]
fn cycles_are_followed_once_and_unreachable_objects_keep_nothing() {
    // a ⇄ b from a root; u → a, but no root reaches u.
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0]);
    node(&mut d, 0x1008, 10, &[0x1000, 0]);
    node(&mut d, 0x1010, 10, &[0x1000, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    assert_eq!((r.reachable, r.unreachable, r.unreachable_bytes), (3, 1, 10), "a, b and the class; u");
    assert_eq!((retained_of(&r, 0x1000), retained_of(&r, 0x1008)), (20, 10));
    assert!(r.dominators.iter().all(|x| x.id != 0x1010));
}

#[test]
fn objects_under_two_roots_are_nobodys_but_the_heaps() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1010, 0]);
    node(&mut d, 0x1008, 10, &[0x1010, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    root(&mut d, 0x1000);
    root(&mut d, 0x1008);
    let r = run(d);
    assert_eq!((retained_of(&r, 0x1000), retained_of(&r, 0x1008), retained_of(&r, 0x1010)), (10, 10, 10));
    assert_eq!(r.reachable_bytes, 30);
}

#[test]
fn a_weak_reference_does_not_keep_its_referent_alive() {
    let mut d = dump();
    // Reference { referent }, Weak extends Reference { x }: the data is Weak's fields, then Reference's.
    class(&mut d, 11, 0, 16, &[(102, 2)], &[]);
    class(&mut d, 12, 11, 24, &[(103, 2)], &[]);
    root(&mut d, 11);
    root(&mut d, 12);
    node(&mut d, 0x1000, 12, &[0x1008, 0x1010]);
    node(&mut d, 0x1008, 10, &[0, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    assert_eq!(retained_of(&r, 0x1000), 24 + 10, "its own x, not the referent");
    assert!(r.dominators.iter().all(|x| x.id != 0x1010), "the referent is reachable by nothing else");
    assert_eq!(r.unreachable, 1);
}

#[test]
fn a_class_counts_each_byte_once_however_its_objects_nest() {
    // a → b → c, all Nodes: the class retains 30, not 60; a Weak at the side is its own class.
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0]);
    node(&mut d, 0x1008, 10, &[0x1010, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let r = run(d);
    let row = class_row(&r, "com.example.Node");
    assert_eq!((row.count, row.shallow_bytes, row.retained_bytes), (3, 30, 30));
    // Most retained first.
    assert_eq!(r.classes[0].class, "com.example.Node");
}

#[test]
fn arrays_statics_and_class_overhead_are_edges_and_sizes() {
    let mut d = dump();
    // K (id 0x2000) has a static pointing at s, and ART's 50 bytes of static overhead.
    d.load_class(0x2000, 4);
    class(&mut d, 0x2000, 0, 8, &[], &[0x1020]);
    node(&mut d, 0x1020, 10, &[0, 0]);
    // arr → p, q; p holds a byte array of 100.
    array(&mut d, 0x1000, &[0x1008, 0x1010, 0]);
    node(&mut d, 0x1008, 10, &[0x1018, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    d.primitive_array_id(0x1018, 8, 100, 1);
    d.primitive_array_id(0x2001, 8, 50, 1);
    root(&mut d, 0x1000);
    root(&mut d, 0x2000);
    let r = run(d);
    assert_eq!(retained_of(&r, 0x1000), 3 * 4 + 10 + 100 + 10, "the array's slots and what it reaches");
    assert_eq!(retained_of(&r, 0x1008), 110);
    let k = r.dominators.iter().find(|x| x.id == 0x2000).expect("the class object");
    assert_eq!((k.class.as_str(), k.shallow_bytes, k.retained_bytes), ("class com.example.K", 50, 60));
    assert_eq!(class_row(&r, "byte[]").retained_bytes, 100);
    assert_eq!(class_row(&r, "java.lang.Class").count, 2, "Node and K");
}

#[test]
fn only_the_biggest_dominators_are_listed() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0x1010]);
    node(&mut d, 0x1008, 10, &[0, 0]);
    node(&mut d, 0x1010, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let r = analyze(Cursor::new(d.finish()), &Options { max_bytes: 1 << 30, top: 2, path_to: None, leaks: 10 }).expect("analysis");
    assert_eq!(r.dominators.iter().map(|x| x.id).collect::<Vec<_>>(), [0x1000, 0x1008], "ties by id");
}

#[test]
fn a_wide_id_dump_gives_the_same_answer() {
    let mut d = Dump::new("JAVA PROFILE 1.0.2", 8);
    names(&mut d);
    class(&mut d, 10, 0, 10, &[(NEXT, 2), (OTHER, 2)], &[]);
    node(&mut d, 0x1_0000_0000, 10, &[0x1_0000_0008, 0]);
    node(&mut d, 0x1_0000_0008, 10, &[0, 0]);
    root(&mut d, 0x1_0000_0000);
    let r = run(d);
    assert_eq!(retained_of(&r, 0x1_0000_0000), 20);
}

#[test]
fn a_heap_over_the_budget_is_refused_with_the_size() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0, 0]);
    root(&mut d, 0x1000);
    let e = analyze(Cursor::new(d.finish()), &Options { max_bytes: 100, top: 1, path_to: None, leaks: 10 }).expect_err("too big");
    assert!(e.contains("100 allowed") && e.contains("smaller heap"), "{e}");
}

#[test]
fn a_truncated_dump_is_an_error_in_both_passes() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0, 0]);
    let whole = d.finish();
    let e = analyze(Cursor::new(&whole[..whole.len() - 9]), &Options::default()).expect_err("no end");
    assert!(e.contains("HEAP DUMP END"), "{e}");
}

/// Whether `target` is reachable from 0 in `edges` without passing through `skip`.
fn reaches(n: usize, edges: &[(Node, Node)], skip: usize, target: usize) -> bool {
    if skip == 0 {
        return false;
    }
    let mut seen = vec![false; n];
    let mut stack = vec![0usize];
    seen[0] = true;
    while let Some(v) = stack.pop() {
        for &(a, b) in edges {
            if a as usize == v && b as usize != skip && !seen[b as usize] {
                seen[b as usize] = true;
                stack.push(b as usize);
            }
        }
    }
    seen[target]
}

#[test]
fn dominators_match_the_definition_on_random_graphs() {
    // d dominates v when v is reachable and removing d cuts it off.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move |m: u64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state % m
    };
    for round in 0..300 {
        let n = 2 + next(12) as usize;
        let m = n + next(3 * n as u64) as usize;
        let edges: Vec<(Node, Node)> = (0..m).map(|_| (next(n as u64) as Node, next(n as u64) as Node)).collect();
        let succ = Csr::build(n, &edges, false);
        let pred = Csr::build(n, &edges, true);
        let order = postorder(&succ);
        let idom = dominators(&pred, &order);
        for (v, &dom) in idom.iter().enumerate() {
            let reachable = reaches(n, &edges, usize::MAX, v);
            assert_eq!(dom != NONE, reachable, "round {round}, node {v}: {edges:?}");
            if !reachable || v == 0 {
                continue;
            }
            // Strict dominators of v, and the immediate one: the strict dominator every other dominates.
            let strict: Vec<usize> = (0..n).filter(|&d| d != v && reachable && !reaches(n, &edges, d, v)).collect();
            let want = strict
                .iter()
                .copied()
                .find(|&c| strict.iter().all(|&o| o == c || !reaches(n, &edges, o, c)))
                .expect("the root dominates everything reachable");
            assert_eq!(dom as usize, want, "round {round}, node {v}: {edges:?}");
        }
    }
}

#[test]
fn a_long_chain_does_not_overflow_the_stack() {
    let n = 200_000usize;
    let edges: Vec<(Node, Node)> = (0..n - 1).map(|i| (i as Node, i as Node + 1)).collect();
    let succ = Csr::build(n, &edges, false);
    let pred = Csr::build(n, &edges, true);
    let order = postorder(&succ);
    assert_eq!(order.len(), n);
    let idom = dominators(&pred, &order);
    assert_eq!((idom[1], idom[n - 1]), (0, n as Node - 2));
}

/// `cargo test -p simee-core --release --lib hprof::graph::tests::scale -- --ignored --nocapture`:
/// a synthetic heap of `OBJECTS` nodes (a tree of lists with cross links and shared tails, the shape
/// of an app's heap), one in `ACTIVITY_EVERY` a destroyed `MainActivity` (0: none), analyzed with
/// `LEAKS` leaks listed, timed. With `HPROF=<file>` the dump is written there when missing (and the
/// run ends), else read from it, so the peak resident size (`VmHWM`, reset before the analysis) is
/// the analysis's alone. A smoke bench: the numbers are for this machine only.
#[test]
#[ignore = "a bench: run it by name"]
fn scale() {
    let env = |k: &str, default: u64| std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(default);
    let (objects, every, leaks) = (env("OBJECTS", 2_000_000), env("ACTIVITY_EVERY", 0), env("LEAKS", 20) as usize);
    let file = std::env::var("HPROF").ok().map(std::path::PathBuf::from);
    let dump = match &file {
        Some(f) if f.exists() => None,
        _ => {
            let mut d = app(4, &[]);
            let mut state = 0x9E37_79B9_7F4A_7C15u64;
            let mut next = move |m: u64| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                state % m
            };
            let at = |i: u64| 0x10_0000 + i * 16;
            for i in 0..objects {
                // One link to a parent-ish object (a tree), one to anywhere (cross links, shared objects).
                let a = if i * 2 + 1 < objects { at(i * 2 + 1) } else { 0 };
                let b = if next(4) == 0 {
                    at(next(objects))
                } else if i * 2 + 2 < objects {
                    at(i * 2 + 2)
                } else {
                    0
                };
                if every > 0 && i % every == every - 1 {
                    object(&mut d, at(i), MAIN, &[V::R(a), V::B(true), V::R(b)]);
                } else {
                    node(&mut d, at(i), 10, &[a, b]);
                }
            }
            root(&mut d, at(0));
            Some(d.finish())
        }
    };
    if let (Some(f), Some(bytes)) = (&file, &dump) {
        std::fs::write(f, bytes).expect("write the dump");
        eprintln!("wrote {} ({:.0} MB)", f.display(), bytes.len() as f64 / 1e6);
        return;
    }
    let size = dump.as_ref().map_or_else(|| std::fs::metadata(file.as_ref().expect("file")).expect("dump").len(), |d| d.len() as u64);
    std::fs::write("/proc/self/clear_refs", "5").ok();
    let opts = Options { leaks, ..Options::default() };
    let start = std::time::Instant::now();
    let r = match &dump {
        Some(bytes) => analyze(Cursor::new(bytes), &opts),
        None => analyze(std::io::BufReader::new(std::fs::File::open(file.expect("file")).expect("open")), &opts),
    }
    .expect("analysis");
    let took = start.elapsed();
    let hwm = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("VmHWM:")).map(|l| l.split_whitespace().nth(1).unwrap_or("?").to_owned()))
        .unwrap_or_else(|| "?".into());
    eprintln!(
        "{} objects, {} references, {:.0} MB dump: {:.2} s, estimated peak {:.0} MB, VmHWM {hwm} kB, {} reachable, {} leaks ({} listed)",
        r.objects,
        r.edges,
        size as f64 / 1e6,
        took.as_secs_f64(),
        r.peak_bytes as f64 / 1e6,
        r.reachable,
        r.leak_count,
        r.leaks.len()
    );
    assert!(r.reachable > 0);
}

fn path_of(d: Dump, to: u64) -> LeakPath {
    let opts = Options { max_bytes: 1 << 30, top: 10, path_to: Some(to), leaks: 10 };
    analyze(Cursor::new(d.finish()), &opts).expect("analysis").path.expect("path asked for")
}

#[test]
fn the_shortest_path_from_a_root_is_found() {
    // r → x → y → t is 3 hops, r → u → t is 2: the shorter is taken.
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0x1020]);
    node(&mut d, 0x1008, 10, &[0x1010, 0]);
    node(&mut d, 0x1010, 10, &[0x1018, 0]);
    node(&mut d, 0x1018, 10, &[0, 0]);
    node(&mut d, 0x1020, 10, &[0x1018, 0]);
    root(&mut d, 0x1000);
    let p = path_of(d, 0x1018);
    assert!(p.found && p.reachable);
    let ids: Vec<u64> = p.steps.iter().map(|s| s.id).collect();
    assert_eq!(ids, [0x1000, 0x1020, 0x1018]);
    let refs: Vec<Option<&str>> = p.steps.iter().map(|s| s.reference.as_deref()).collect();
    assert_eq!(refs, [Some("other"), Some("next"), None], "the fields the path goes through");
    assert_eq!(p.root.as_deref(), Some("sticky class"));
    assert_eq!((p.steps[0].class.as_str(), p.steps[0].heap.as_str(), p.steps[0].shallow_bytes), ("com.example.Node", "app", 10));
}

#[test]
fn a_root_is_its_own_path_and_unreachable_or_unknown_objects_say_so() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0, 0]);
    node(&mut d, 0x1008, 10, &[0x1000, 0]);
    root(&mut d, 0x1000);
    let p = path_of(d, 0x1000);
    assert_eq!(p.steps.iter().map(|s| s.id).collect::<Vec<_>>(), [0x1000]);
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0, 0]);
    node(&mut d, 0x1008, 10, &[0x1000, 0]);
    root(&mut d, 0x1000);
    let p = path_of(d, 0x1008);
    assert_eq!((p.found, p.reachable, p.steps.len()), (true, false, 0), "nothing roots it");
    let p = path_of(dump(), 0x9999);
    assert_eq!((p.found, p.reachable), (false, false));
}

#[test]
fn a_very_long_path_lists_its_two_ends_and_counts_the_middle() {
    let n = 1000u64;
    let mut d = dump();
    for i in 0..n {
        let next = if i + 1 < n { 0x1000 + (i + 1) * 8 } else { 0 };
        node(&mut d, 0x1000 + i * 8, 10, &[next, 0]);
    }
    root(&mut d, 0x1000);
    let p = path_of(d, 0x1000 + (n - 1) * 8);
    assert_eq!((p.hops, p.steps.len() as u64, p.elided), (n, PATH_STEPS as u64, n - PATH_STEPS as u64));
    assert_eq!((p.steps[0].id, p.steps[PATH_STEPS / 2 - 1].id), (0x1000, 0x1000 + (PATH_STEPS as u64 / 2 - 1) * 8));
    assert_eq!(p.steps[PATH_STEPS - 1].id, 0x1000 + (n - 1) * 8, "the target ends it");
    assert_eq!(p.steps[0].reference.as_deref(), Some("next"));
    assert_eq!(p.steps[PATH_STEPS / 2 - 1].reference, None, "the next step listed isn't what it references");
    assert_eq!(p.steps[PATH_STEPS / 2].reference.as_deref(), Some("next"));
    let p = path_of(
        {
            let mut d = dump();
            node(&mut d, 0x1000, 10, &[0, 0]);
            root(&mut d, 0x1000);
            d
        },
        0x1000,
    );
    assert_eq!((p.hops, p.elided), (1, 0));
}

#[test]
fn a_cycle_does_not_loop_the_search() {
    let mut d = dump();
    node(&mut d, 0x1000, 10, &[0x1008, 0]);
    node(&mut d, 0x1008, 10, &[0x1000, 0]);
    root(&mut d, 0x1000);
    let p = path_of(d, 0x1008);
    assert_eq!(p.steps.iter().map(|s| s.id).collect::<Vec<_>>(), [0x1000, 0x1008]);
}

// Leaks: the framework's classes as an app's dump has them, with hand-computed answers.

const WRAPPER: u64 = 0x20;
const ACTIVITY: u64 = 0x21;
const MAIN: u64 = 0x22;
const VIEW: u64 = 0x23;
const FRAGMENT: u64 = 0x24;
const HOME: u64 = 0x25;
const VIEW_MODEL: u64 = 0x26;
const VM_IMPL: u64 = 0x27;
const HOME_VM: u64 = 0x28;
const LEAKY: u64 = 0x29;

/// A field's value in [`object`]'s data.
enum V {
    R(u64),
    B(bool),
}

/// An instance whose data is `values`, in layout order: its class's fields, then its superclasses'.
fn object(d: &mut Dump, id: u64, class: u64, values: &[V]) {
    let mut data = Vec::new();
    for v in values {
        match v {
            V::R(r) => data.extend(d.id(*r)),
            V::B(b) => data.push(u8::from(*b)),
        }
    }
    let mut b = d.id(id);
    b.extend(0u32.to_be_bytes());
    b.extend(d.id(class));
    b.extend((data.len() as u32).to_be_bytes());
    b.extend(data);
    d.sub(0x21, b);
}

/// A class like [`class`] whose object statics have names: `(name id, target)`.
fn class_with_statics(d: &mut Dump, id: u64, super_id: u64, size: u32, fields: &[(u64, u8)], statics: &[(u64, u64)]) {
    let mut b = d.id(id);
    b.extend(0u32.to_be_bytes());
    b.extend(d.id(super_id));
    for _ in 0..5 {
        b.extend(d.id(0));
    }
    b.extend(size.to_be_bytes());
    b.extend(0u16.to_be_bytes());
    b.extend((statics.len() as u16).to_be_bytes());
    for (name, target) in statics {
        b.extend(d.id(*name));
        b.push(2);
        b.extend(d.id(*target));
    }
    b.extend((fields.len() as u16).to_be_bytes());
    for (name, ty) in fields {
        b.extend(d.id(*name));
        b.push(*ty);
    }
    d.sub(0x20, b);
}

/// A thread object root: the object, the thread's serial and the stack's.
fn thread_root(d: &mut Dump, id: u64) {
    let mut b = d.id(id);
    b.extend([0; 8]);
    d.sub(0x08, b);
}

/// [`dump`] with the framework's context, activity, view, fragment and ViewModel classes, and
/// `com.example.Leaky` whose object statics are `statics` (`(name, target)`), rooted as a class.
fn app(ids: usize, statics: &[(u64, u64)]) -> Dump {
    let mut d = Dump::new("JAVA PROFILE 1.0.3", ids);
    names(&mut d);
    for (id, s) in [
        (200, "android.content.ContextWrapper"),
        (201, "android.app.Activity"),
        (202, "com.example.MainActivity"),
        (203, "android.view.View"),
        (204, "androidx.fragment.app.Fragment"),
        (205, "com.example.HomeFragment"),
        (206, "androidx.lifecycle.ViewModel"),
        (207, "androidx.lifecycle.viewmodel.internal.ViewModelImpl"),
        (208, "com.example.HomeViewModel"),
        (209, "com.example.Leaky"),
        (300, "mBase"),
        (301, "mDestroyed"),
        (302, "mContext"),
        (303, "mFragmentManager"),
        (304, "impl"),
        (305, "isCleared"),
        (306, "mCleared"),
        (307, "sHolder"),
        (308, "sOther"),
        (309, "mBitmap"),
    ] {
        d.string(id, s);
    }
    for (class, name) in [
        (WRAPPER, 200),
        (ACTIVITY, 201),
        (MAIN, 202),
        (VIEW, 203),
        (FRAGMENT, 204),
        (HOME, 205),
        (VIEW_MODEL, 206),
        (VM_IMPL, 207),
        (HOME_VM, 208),
        (LEAKY, 209),
    ] {
        d.load_class(class, name);
    }
    d.heap_info(b'A'.into(), 110);
    class(&mut d, 10, 0, 10, &[(NEXT, 2), (OTHER, 2)], &[]);
    class(&mut d, WRAPPER, 0, 12, &[(300, 2)], &[]);
    class(&mut d, ACTIVITY, WRAPPER, 20, &[(301, 4)], &[]);
    // MainActivity { mBitmap } extends Activity { mDestroyed } extends ContextWrapper { mBase }.
    class(&mut d, MAIN, ACTIVITY, 30, &[(309, 2)], &[]);
    class(&mut d, VIEW, 0, 20, &[(302, 2)], &[]);
    class(&mut d, FRAGMENT, 0, 40, &[(303, 2)], &[]);
    class(&mut d, HOME, FRAGMENT, 40, &[], &[]);
    // The old ViewModel has `mCleared`; the new one `impl`: one class with both, as each reads only its own.
    class(&mut d, VIEW_MODEL, 0, 50, &[(304, 2), (306, 4)], &[]);
    class(&mut d, VM_IMPL, 0, 16, &[(305, 4)], &[]);
    class(&mut d, HOME_VM, VIEW_MODEL, 50, &[], &[]);
    class_with_statics(&mut d, LEAKY, 0, 8, &[], statics);
    root(&mut d, LEAKY);
    d
}

fn leaks_of(d: Dump) -> Retained {
    analyze(Cursor::new(d.finish()), &Options { max_bytes: 1 << 30, top: 10, path_to: None, leaks: 10 }).expect("analysis")
}

fn steps(p: &LeakPath) -> Vec<(u64, Option<&str>)> {
    p.steps.iter().map(|s| (s.id, s.reference.as_deref())).collect()
}

#[test]
fn a_destroyed_activity_a_static_holds_is_a_leak_with_its_path_named() {
    for ids in [4, 8] {
        // Leaky.sHolder → a (destroyed) → its 100-byte bitmap; b is alive, held by a thread.
        let mut d = app(ids, &[(307, 0x1000)]);
        object(&mut d, 0x1000, MAIN, &[V::R(0x1100), V::B(true), V::R(0)]);
        d.primitive_array_id(0x1100, 8, 100, 1);
        object(&mut d, 0x1008, MAIN, &[V::R(0), V::B(false), V::R(0)]);
        thread_root(&mut d, 0x1008);
        let r = leaks_of(d);
        assert_eq!(r.leak_count, 1, "ids {ids}: {:?}", r.leaks);
        let leak = &r.leaks[0];
        assert_eq!(
            (leak.id, leak.class.as_str(), leak.kind.as_str(), leak.reason.as_str()),
            (0x1000, "com.example.MainActivity", "activity", "Activity.mDestroyed is true")
        );
        assert_eq!((leak.shallow_bytes, leak.retained_bytes, leak.also_leaking), (30, 130, 0));
        assert_eq!(steps(&leak.path), [(LEAKY, Some("static sHolder")), (0x1000, None)]);
        assert_eq!(leak.path.root.as_deref(), Some("sticky class"));
        assert_eq!(leak.path.steps[0].class, "class com.example.Leaky");
        assert!(leak.path.reachable && leak.path.found && leak.path.hops == 2);
    }
}

#[test]
fn a_view_on_a_destroyed_activity_explains_the_activity_behind_it() {
    // thread → array[0] → view → mContext wrapper → mBase activity (destroyed): the activity's path
    // runs through the view, so the view is the one leak and the activity is counted under it.
    let mut d = app(4, &[]);
    array(&mut d, 0x2000, &[0x2008]);
    object(&mut d, 0x2008, VIEW, &[V::R(0x2010)]);
    object(&mut d, 0x2010, WRAPPER, &[V::R(0x2018)]);
    object(&mut d, 0x2018, MAIN, &[V::R(0), V::B(true), V::R(0)]);
    thread_root(&mut d, 0x2000);
    let r = leaks_of(d);
    assert_eq!(r.leak_count, 1, "{:?}", r.leaks);
    let leak = &r.leaks[0];
    assert_eq!((leak.id, leak.kind.as_str(), leak.reason.as_str()), (0x2008, "view", "View.mContext is a destroyed Activity"));
    assert_eq!((leak.retained_bytes, leak.also_leaking), (20 + 12 + 30, 1));
    assert_eq!(steps(&leak.path), [(0x2000, Some("[0]")), (0x2008, None)]);
    assert_eq!(leak.path.root.as_deref(), Some("thread object"));
}

#[test]
fn removed_fragments_and_cleared_view_models_leak_and_live_ones_do_not() {
    // Leaky.sHolder → [removed fragment, attached fragment]; Leaky.sOther → [cleared VM, live VM, old cleared VM].
    let mut d = app(4, &[(307, 0x3000), (308, 0x3100)]);
    array(&mut d, 0x3000, &[0x3008, 0x3010]);
    object(&mut d, 0x3008, HOME, &[V::R(0)]);
    object(&mut d, 0x3010, HOME, &[V::R(0x3018)]);
    node(&mut d, 0x3018, 10, &[0, 0]);
    array(&mut d, 0x3100, &[0x3108, 0x3110, 0x3120]);
    object(&mut d, 0x3108, HOME_VM, &[V::R(0x3200), V::B(false)]);
    object(&mut d, 0x3200, VM_IMPL, &[V::B(true)]);
    object(&mut d, 0x3110, HOME_VM, &[V::R(0x3208), V::B(false)]);
    object(&mut d, 0x3208, VM_IMPL, &[V::B(false)]);
    object(&mut d, 0x3120, HOME_VM, &[V::R(0), V::B(true)]);
    let r = leaks_of(d);
    let found: Vec<(u64, &str, &str, u64)> =
        r.leaks.iter().map(|l| (l.id, l.class.as_str(), l.reason.as_str(), l.retained_bytes)).collect();
    assert_eq!(
        found,
        [
            (0x3108, "com.example.HomeViewModel", "ViewModel.impl.isCleared is true", 66),
            (0x3120, "com.example.HomeViewModel", "ViewModel.mCleared is true", 50),
            (0x3008, "com.example.HomeFragment", "Fragment.mFragmentManager is null: the fragment was removed", 40),
        ],
        "most retained first"
    );
    assert_eq!(steps(&r.leaks[2].path), [(LEAKY, Some("static sHolder")), (0x3000, Some("[0]")), (0x3008, None)]);
    assert_eq!(steps(&r.leaks[1].path), [(LEAKY, Some("static sOther")), (0x3100, Some("[2]")), (0x3120, None)]);
}

#[test]
fn a_destroyed_activity_no_strong_path_reaches_is_not_a_leak() {
    // A WeakReference's referent, and an activity nothing reaches: garbage, not leaks.
    let mut d = app(4, &[(307, 0x4000)]);
    class(&mut d, 11, 0, 16, &[(102, 2)], &[]);
    class(&mut d, 12, 11, 24, &[(103, 2)], &[]);
    node(&mut d, 0x4000, 12, &[0, 0x4008]);
    object(&mut d, 0x4008, MAIN, &[V::R(0), V::B(true), V::R(0)]);
    object(&mut d, 0x4010, MAIN, &[V::R(0), V::B(true), V::R(0)]);
    let r = leaks_of(d);
    assert_eq!((r.leak_count, r.leaks.len()), (0, 0), "{:?}", r.leaks);
}

#[test]
fn only_the_biggest_leaks_are_listed_and_none_are_looked_for_at_zero() {
    let build = || {
        let mut d = app(4, &[(307, 0x5000)]);
        array(&mut d, 0x5000, &[0x5008, 0x5010]);
        object(&mut d, 0x5008, MAIN, &[V::R(0), V::B(true), V::R(0)]);
        object(&mut d, 0x5010, MAIN, &[V::R(0x5100), V::B(true), V::R(0)]);
        d.primitive_array_id(0x5100, 8, 10, 1);
        d
    };
    let opts = |leaks| Options { max_bytes: 1 << 30, top: 10, path_to: None, leaks };
    let r = analyze(Cursor::new(build().finish()), &opts(1)).expect("analysis");
    assert_eq!((r.leak_count, r.leaks.iter().map(|l| l.id).collect::<Vec<_>>()), (2, vec![0x5010]));
    let r = analyze(Cursor::new(build().finish()), &opts(0)).expect("analysis");
    assert_eq!((r.leak_count, r.leaks.len()), (0, 0));
}
