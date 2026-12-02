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
    analyze(Cursor::new(d.finish()), &Options { max_bytes: 1 << 30, top: 10, path_to: None }).expect("analysis")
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
    let r = analyze(Cursor::new(d.finish()), &Options { max_bytes: 1 << 30, top: 2, path_to: None }).expect("analysis");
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
    let e = analyze(Cursor::new(d.finish()), &Options { max_bytes: 100, top: 1, path_to: None }).expect_err("too big");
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
/// of an app's heap), timed. A smoke bench: the numbers are for this machine only.
#[test]
#[ignore = "a bench: run it by name"]
fn scale() {
    let objects: u64 = std::env::var("OBJECTS").ok().and_then(|v| v.parse().ok()).unwrap_or(2_000_000);
    let mut d = dump();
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
        node(&mut d, at(i), 10, &[a, b]);
    }
    root(&mut d, at(0));
    let dump = d.finish();
    let start = std::time::Instant::now();
    let r = analyze(Cursor::new(&dump), &Options::default()).expect("analysis");
    let took = start.elapsed();
    eprintln!(
        "{} objects, {} references, {:.0} MB dump: {:.2} s, estimated peak {:.0} MB, {} reachable",
        r.objects,
        r.edges,
        dump.len() as f64 / 1e6,
        took.as_secs_f64(),
        r.peak_bytes as f64 / 1e6,
        r.reachable
    );
    assert!(r.reachable > 0);
}

fn path_of(d: Dump, to: u64) -> LeakPath {
    let opts = Options { max_bytes: 1 << 30, top: 10, path_to: Some(to) };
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
