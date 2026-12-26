//! Retained sizes, dominators and leaks of an hprof heap dump (#700): what each object keeps alive,
//! by class and for the biggest single objects, why an object is alive (its shortest path from a GC
//! root) and which Activities, Fragments, Views and ViewModels are leaked (`leaks.rs`).
//!
//! Two streaming passes over a seekable dump, with compact state:
//!
//! 1. Names, class layouts, GC roots and an index of every object (id, shallow size, class, heap).
//!    The index is sorted by id, so an object's number is its position and an id is resolved by
//!    binary search: no hash map of the heap.
//! 2. The references: each instance's object fields (decoded through its class's layout and its
//!    superclasses'), each object array's elements and each class's statics and superclass become
//!    edges between `u32` numbers, then a compressed-row graph (offsets and targets, 4 bytes per
//!    edge).
//!
//! Node 0 is a virtual root with an edge to every GC root, so a heap with many roots has one
//! dominator tree. Dominators are Cooper, Harvey and Kennedy's iterative algorithm ("A Simple, Fast
//! Dominance Algorithm", 2001) over reverse postorder: near linear on heap graphs, which are shallow
//! and nearly acyclic, and the worst case is quadratic only for contrived graphs (Lengauer-Tarjan's
//! guarantee costs a bigger constant and more arrays here). Retained size is then a sum up the
//! dominator tree: an object's shallow size plus its dominator-tree children's retained sizes.
//!
//! What counts as a reference follows what a leak hunter wants: `java.lang.ref.Reference.referent`
//! is weak, so it isn't followed (a `WeakReference` doesn't keep its target alive); an instance
//! doesn't reference its class object (ART marks classes as roots itself). Objects no root reaches
//! are counted apart and keep nothing alive. Memory is estimated before the graph is built and a dump
//! that wouldn't fit [`Options::max_bytes`] is refused saying so, rather than swapping the host.

use std::collections::{BinaryHeap, HashMap};
use std::io::{BufRead, Seek, SeekFrom};

use super::{Header, MAX_STRING, Reader, pretty, primitive_array, read_header, value_size};

/// A node number; 0 is the virtual root.
type Node = u32;
const NONE: Node = Node::MAX;
/// The key of the class bucket class objects count under.
const CLASS_OBJECT: u64 = u64::MAX;
/// Primitive arrays have no class object; their key is `PRIMITIVE_KEY - type`.
const PRIMITIVE_KEY: u64 = u64::MAX - 1;

/// What an analysis may use and report.
#[derive(Clone, Copy, Debug)]
pub struct Options {
    /// The most memory the graph may need (an estimate); a bigger dump is refused.
    pub max_bytes: u64,
    /// How many of the biggest dominators to list.
    pub top: usize,
    /// An object id to find the shortest path to from a GC root.
    pub path_to: Option<u64>,
}

impl Default for Options {
    fn default() -> Self {
        Options { max_bytes: 2 << 30, top: 20, path_to: None }
    }
}

pub use leaks::{Leak, LeakKind};

/// One class's row: what its instances hold and keep alive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedClass {
    pub class: String,
    /// Reachable objects of the class.
    pub count: u64,
    pub shallow_bytes: u64,
    /// What the class's objects keep alive together, each byte counted once: an object under another
    /// of the same class adds nothing, as it is already in its dominator's.
    pub retained_bytes: u64,
}

/// One object that dominates others.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dominator {
    /// The object's id in the dump.
    pub id: u64,
    /// Its class (`class com.example.Foo` for a class object).
    pub class: String,
    pub heap: String,
    pub shallow_bytes: u64,
    pub retained_bytes: u64,
    /// Objects that go with it, itself included.
    pub dominated: u64,
}

/// The most objects a path lists: a linked list a million deep is one path.
pub const PATH_STEPS: usize = 200;

/// One object on a path from a GC root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathStep {
    pub id: u64,
    pub class: String,
    pub heap: String,
    pub shallow_bytes: u64,
    /// The reference in the step before that holds this object: a field (`mContext`, or `static
    /// sInstance` in a class), an array slot (`[3]`) or `superclass`; `None` on the root.
    pub reference: Option<String>,
}

/// What `Options::path_to` found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LeakPath {
    pub target: u64,
    /// The dump has an object with this id.
    pub found: bool,
    /// Some GC root reaches it (through strong references).
    pub reachable: bool,
    /// What kind of GC root starts the path (`sticky class`, `thread object`, `JNI global`, ...).
    pub root: Option<String>,
    /// Objects on the whole path, root and target included; 0 unless reachable.
    pub hops: u64,
    /// The shortest path, the GC root first and the target last, empty unless reachable. A path of
    /// more than [`PATH_STEPS`] objects keeps its first and last half and `elided` counts the middle.
    pub steps: Vec<PathStep>,
    pub elided: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Retained {
    pub header: Header,
    /// Objects in the dump, the reachable and the rest.
    pub objects: u64,
    pub reachable: u64,
    pub reachable_bytes: u64,
    pub unreachable: u64,
    pub unreachable_bytes: u64,
    pub edges: u64,
    /// Most retained bytes first.
    pub classes: Vec<RetainedClass>,
    /// Most retained bytes first, `top` of them.
    pub dominators: Vec<Dominator>,
    /// The shortest GC-root path to `Options::path_to`.
    pub path: Option<LeakPath>,
    /// Leaked objects of every kind, those held by another leak included.
    pub leak_count: u64,
    /// The leaked objects no other leak holds, most retained first, `top` of them (see `leaks.rs`).
    pub leaks: Vec<Leak>,
    /// What the graph needed at its biggest (an estimate).
    pub peak_bytes: u64,
}

/// What pass 1 learns about a class.
#[derive(Default)]
struct Class {
    super_id: u64,
    /// Instance fields as `(name id, type)`, this class's own, in order.
    fields: Vec<(u64, u8)>,
    size: u32,
    /// Where its class dump's body starts in the file.
    at: u64,
    /// ART's static overhead bytes.
    extra: u64,
    defined: bool,
}

/// One object of the dump.
#[derive(Clone, Copy)]
struct Obj {
    id: u64,
    /// The data length in pass 1; the shallow size once classes are known.
    size: u32,
    /// Dense class number (see `Index::keys`).
    class: u32,
    heap: u8,
    kind: Kind,
    /// Where its sub-record's body starts in the file, so it can be read again (`leaks.rs`).
    at: u64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Instance,
    Class,
    Array,
}

/// Where a reference sits in an instance's data.
struct Layout {
    refs: Vec<u32>,
}

#[derive(Default)]
struct Index {
    strings: HashMap<u64, String>,
    class_names: HashMap<u64, u64>,
    classes: HashMap<u64, Class>,
    heap_names: HashMap<u32, u64>,
    /// Class key → dense class number, and back.
    dense: HashMap<u64, u32>,
    keys: Vec<u64>,
    objs: Vec<Obj>,
    /// GC roots as (object id, root sub-record tag).
    roots: Vec<(u64, u8)>,
}

impl Index {
    fn dense(&mut self, key: u64) -> u32 {
        if let Some(d) = self.dense.get(&key) {
            return *d;
        }
        let d = self.keys.len() as u32;
        self.dense.insert(key, d);
        self.keys.push(key);
        d
    }

    fn name_of(&self, key: u64) -> String {
        match key {
            CLASS_OBJECT => "java.lang.Class".to_owned(),
            k if k > u64::MAX - 16 => primitive_array(u8::try_from(PRIMITIVE_KEY - k).unwrap_or(11)).to_owned(),
            k => match self.class_names.get(&k).and_then(|n| self.strings.get(n)) {
                Some(n) => pretty(n),
                None => format!("<class 0x{k:x}>"),
            },
        }
    }
}

/// Which pass a walk is.
#[derive(PartialEq, Eq, Clone, Copy)]
enum Pass {
    Index,
    Edges,
}

/// The edges pass 2 collects, and the budget it keeps.
struct Edges {
    list: Vec<(Node, Node)>,
    nodes: u64,
    max_bytes: u64,
}

/// What the graph needs at its biggest: the object index (with each object's file offset) and ids,
/// the edges as pairs, then the compressed rows and the per-node arrays of the dominator pass.
fn estimate(nodes: u64, edges: u64) -> u64 {
    nodes.saturating_mul(88).saturating_add(edges.saturating_mul(12))
}

impl Edges {
    fn push(&mut self, from: Node, to: Node) -> Result<(), String> {
        self.list.push((from, to));
        if self.list.len() & 0xF_FFFF == 0 {
            self.check()?;
        }
        Ok(())
    }

    fn check(&self) -> Result<(), String> {
        let need = estimate(self.nodes, self.list.len() as u64);
        if need > self.max_bytes {
            return Err(format!(
                "the heap graph needs more than the {} bytes allowed ({} objects and over {} references); take a dump of a smaller heap",
                self.max_bytes,
                self.nodes,
                self.list.len()
            ));
        }
        Ok(())
    }
}

/// Retained sizes and dominators of the dump in `input`.
pub fn analyze<R: BufRead + Seek>(mut input: R, opts: &Options) -> Result<Retained, String> {
    let mut idx = Index::default();
    let header = walk(&mut input, Pass::Index, &mut idx, None, None)?;
    // Class objects: one per class dump, added to the objects here so ids are sorted together.
    let defined: Vec<(u64, u64, u64)> = idx.classes.iter().filter(|(_, c)| c.defined).map(|(id, c)| (*id, c.extra, c.at)).collect();
    let class_key = idx.dense(CLASS_OBJECT);
    for (id, extra, at) in defined {
        let size = u32::try_from(extra).unwrap_or(u32::MAX);
        idx.objs.push(Obj { id, size, class: class_key, heap: u8::MAX, kind: Kind::Class, at });
    }
    // Shallow sizes: an instance is its class's size when the dump has it, else its data.
    for o in idx.objs.iter_mut().filter(|o| o.kind == Kind::Instance) {
        let key = idx.keys[o.class as usize];
        if let Some(c) = idx.classes.get(&key)
            && c.size > 0
        {
            o.size = c.size;
        }
    }
    idx.objs.sort_unstable_by_key(|o| o.id);
    idx.objs.dedup_by_key(|o| o.id);
    let n = idx.objs.len();
    if n >= (NONE - 1) as usize {
        return Err(format!("the dump has {n} objects, more than the graph's numbering holds"));
    }
    let nodes = n as u64 + 1;
    if estimate(nodes, 0) > opts.max_bytes {
        return Err(format!(
            "the heap graph needs about {} bytes for {n} objects before its references, more than the {} allowed; take a dump of a smaller heap",
            estimate(nodes, 0),
            opts.max_bytes
        ));
    }
    let ids: Vec<u64> = idx.objs.iter().map(|o| o.id).collect();
    let mut edges = Edges { list: Vec::new(), nodes, max_bytes: opts.max_bytes };
    input.seek(SeekFrom::Start(0)).map_err(|e| format!("reading the dump again: {e}"))?;
    walk(&mut input, Pass::Edges, &mut idx, Some(&ids), Some(&mut edges))?;
    // The first root record naming an object says what kind of root it is.
    let mut root_kind: HashMap<Node, u8> = HashMap::new();
    for (root, tag) in std::mem::take(&mut idx.roots) {
        if let Some(to) = find(&ids, root) {
            edges.push(0, to)?;
            root_kind.entry(to).or_insert(tag);
        }
    }
    edges.check()?;
    let edge_count = edges.list.len() as u64;
    if edge_count >= u64::from(u32::MAX) {
        return Err(format!("the heap graph has {edge_count} references, more than it can number"));
    }
    let peak_bytes = estimate(nodes, edge_count);
    let succ = Csr::build(nodes as usize, &edges.list, false);
    let pred = Csr::build(nodes as usize, &edges.list, true);
    drop(edges);

    // Leaked objects by the platform's own fields, then one breadth-first search for every path asked
    // for: `path_to`'s and each leak's.
    let mut peek = leaks::Peek::new(&mut input, &idx, &ids, u64::from(header.id_size));
    let found_leaks = leaks::find_leaks(&mut peek)?;
    let (path_nodes, leak_nodes) = if opts.path_to.is_some() || !found_leaks.is_empty() {
        let parent = bfs_parents(&succ);
        let leaked: std::collections::HashSet<Node> = found_leaks.iter().map(|f| f.node).collect();
        let leak_nodes: Vec<(leaks::Found, Trail)> = found_leaks
            .into_iter()
            .filter_map(|f| {
                let t = trail(&parent, f.node, &leaked);
                (t.hops > 0).then_some((f, t))
            })
            .collect();
        (opts.path_to.map(|id| (id, find(&ids, id).map(|t| trail(&parent, t, &leaked)))), leak_nodes)
    } else {
        (None, Vec::new())
    };
    let order = postorder(&succ);
    let idom = dominators(&pred, &order);
    let nodes_n = nodes as usize;

    // Retained sizes and subtree counts, children before their dominators (postorder).
    let shallow = |v: usize| -> u64 { if v == 0 { 0 } else { u64::from(idx.objs[v - 1].size) } };
    let mut retained: Vec<u64> = (0..nodes_n).map(shallow).collect();
    let mut subtree: Vec<u32> = vec![1; nodes_n];
    for &v in &order {
        let d = idom[v as usize];
        if v != 0 && d != NONE {
            retained[d as usize] += retained[v as usize];
            subtree[d as usize] += subtree[v as usize];
        }
    }

    // Per-class rows. A class's retained size counts an object only when no dominator of it is of the
    // same class: a walk down the dominator tree with a depth per class.
    let class_of = |v: usize| -> u32 { idx.objs[v - 1].class };
    let mut dense_names: Vec<usize> = Vec::with_capacity(idx.keys.len());
    let mut names: Vec<String> = Vec::new();
    let mut by_name: HashMap<String, usize> = HashMap::new();
    for &k in &idx.keys {
        let name = idx.name_of(k);
        let at = *by_name.entry(name.clone()).or_insert_with(|| {
            names.push(name);
            names.len() - 1
        });
        dense_names.push(at);
    }
    let mut rows: Vec<(u64, u64, u64)> = vec![(0, 0, 0); names.len()];
    let mut active: Vec<u32> = vec![0; names.len()];
    let children = Csr::children(&idom);
    let mut reachable = 0u64;
    let mut reachable_bytes = 0u64;
    // (node, next child) frames of an iterative walk.
    let mut stack: Vec<(Node, u32)> = vec![(0, 0)];
    while let Some(frame) = stack.last_mut() {
        let (v, next) = *frame;
        let kids = children.row(v as usize);
        if v != 0 && next == 0 {
            let name = dense_names[class_of(v as usize) as usize];
            let row = &mut rows[name];
            row.0 += 1;
            row.1 += shallow(v as usize);
            if active[name] == 0 {
                row.2 += retained[v as usize];
            }
            active[name] += 1;
            reachable += 1;
            reachable_bytes += shallow(v as usize);
        }
        if let Some(&kid) = kids.get(next as usize) {
            frame.1 += 1;
            stack.push((kid, 0));
        } else {
            if v != 0 {
                active[dense_names[class_of(v as usize) as usize]] -= 1;
            }
            stack.pop();
        }
    }
    let mut classes: Vec<RetainedClass> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| r.0 > 0)
        .map(|(i, r)| RetainedClass { class: names[i].clone(), count: r.0, shallow_bytes: r.1, retained_bytes: r.2 })
        .collect();
    classes.sort_by(|a, b| {
        b.retained_bytes.cmp(&a.retained_bytes).then(b.shallow_bytes.cmp(&a.shallow_bytes)).then_with(|| a.class.cmp(&b.class))
    });

    // The biggest dominators: a bounded heap over every reachable object.
    let mut top: BinaryHeap<std::cmp::Reverse<(u64, std::cmp::Reverse<Node>)>> = BinaryHeap::new();
    if opts.top > 0 {
        for v in 1..nodes_n {
            if idom[v] == NONE {
                continue;
            }
            top.push(std::cmp::Reverse((retained[v], std::cmp::Reverse(v as Node))));
            if top.len() > opts.top {
                top.pop();
            }
        }
    }
    let mut picked: Vec<(u64, Node)> = top.into_iter().map(|std::cmp::Reverse((r, std::cmp::Reverse(v)))| (r, v)).collect();
    picked.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    let dominators = picked
        .into_iter()
        .map(|(r, v)| {
            let o = &idx.objs[v as usize - 1];
            let name = idx.name_of(idx.keys[o.class as usize]);
            let class = if o.kind == Kind::Class { format!("class {}", idx.name_of(o.id)) } else { name };
            let heap =
                idx.heap_names.get(&u32::from(o.heap)).and_then(|n| idx.strings.get(n)).cloned().unwrap_or_else(|| "default".to_owned());
            Dominator {
                id: o.id,
                class,
                heap,
                shallow_bytes: shallow(v as usize),
                retained_bytes: r,
                dominated: u64::from(subtree[v as usize]),
            }
        })
        .collect();

    let path = match path_nodes {
        Some((target, found)) => {
            let found_it = found.is_some();
            let t = found.unwrap_or_default();
            Some(LeakPath { found: found_it, ..leaks::describe_path(&mut peek, &root_kind, target, &t)? })
        }
        None => None,
    };
    let leak_count = leak_nodes.len() as u64;
    let leaks = leaks::report(&mut peek, &root_kind, leak_nodes, &retained, opts.top)?;

    let total_bytes: u64 = idx.objs.iter().map(|o| u64::from(o.size)).sum();
    Ok(Retained {
        header,
        objects: n as u64,
        reachable,
        reachable_bytes,
        unreachable: n as u64 - reachable,
        unreachable_bytes: total_bytes - reachable_bytes,
        edges: edge_count,
        classes,
        dominators,
        path,
        leak_count,
        leaks,
        peak_bytes,
    })
}

/// The object numbered for `id`, if the dump has it.
fn find(ids: &[u64], id: u64) -> Option<Node> {
    if id == 0 {
        return None;
    }
    ids.binary_search(&id).ok().map(|i| i as Node + 1)
}

/// A graph in compressed rows: node `v`'s neighbors are `to[at[v]..at[v + 1]]`.
struct Csr {
    at: Vec<u32>,
    to: Vec<Node>,
}

impl Csr {
    /// The graph of `edges` over `n` nodes, or its reverse.
    fn build(n: usize, edges: &[(Node, Node)], reverse: bool) -> Csr {
        let pick = |e: &(Node, Node)| if reverse { (e.1, e.0) } else { (e.0, e.1) };
        let mut at = vec![0u32; n + 1];
        for e in edges {
            at[pick(e).0 as usize + 1] += 1;
        }
        for i in 0..n {
            at[i + 1] += at[i];
        }
        let mut fill = at.clone();
        let mut to = vec![0; edges.len()];
        for e in edges {
            let (s, t) = pick(e);
            to[fill[s as usize] as usize] = t;
            fill[s as usize] += 1;
        }
        Csr { at, to }
    }

    /// The dominator tree as rows: each node's children.
    fn children(idom: &[Node]) -> Csr {
        let edges: Vec<(Node, Node)> =
            idom.iter().enumerate().filter(|(v, d)| *v != 0 && **d != NONE).map(|(v, d)| (*d, v as Node)).collect();
        Csr::build(idom.len(), &edges, false)
    }

    fn row(&self, v: usize) -> &[Node] {
        &self.to[self.at[v] as usize..self.at[v + 1] as usize]
    }
}

/// Each node's parent on a fewest-references path from the virtual root (`NONE` when no root
/// reaches it): a breadth-first search with a parent per node and a queue, at most 8 bytes per
/// object, freed before the dominators' arrays exist.
fn bfs_parents(g: &Csr) -> Vec<Node> {
    let n = g.at.len() - 1;
    let mut parent = vec![NONE; n];
    parent[0] = 0;
    let mut queue = std::collections::VecDeque::from([0 as Node]);
    while let Some(v) = queue.pop_front() {
        for &w in g.row(v as usize) {
            if parent[w as usize] == NONE {
                parent[w as usize] = v;
                queue.push_back(w);
            }
        }
    }
    parent
}

/// A fewest-references path from a GC root, kept to what is listed: a path of a million objects
/// costs [`PATH_STEPS`] nodes, however many leaks it leads to.
#[derive(Default)]
pub(super) struct Trail {
    /// Objects on the whole path, 0 when no root reaches the target.
    pub(super) hops: usize,
    /// The root's end then the target's, root first: all of it unless `hops` is over `PATH_STEPS`.
    pub(super) nodes: Vec<Node>,
    /// Where the elided middle was cut out of `nodes`, and the elided object just before the cut
    /// (it holds `nodes[cut]`); `NONE` when nothing is elided.
    pub(super) cut: usize,
    pub(super) before_cut: Node,
    /// The leak in `leaked` nearest the root on the way, the target itself left out.
    pub(super) held_by: Option<Node>,
}

/// The path from a GC root to `target` through `parent`, in one walk up from the target that keeps
/// its last `PATH_STEPS / 2` objects, the one before them and a ring of the latest `PATH_STEPS / 2`.
fn trail(parent: &[Node], target: Node, leaked: &std::collections::HashSet<Node>) -> Trail {
    if parent[target as usize] == NONE {
        return Trail { before_cut: NONE, ..Trail::default() };
    }
    let half = PATH_STEPS / 2;
    // The target's end in walk order, with one more: the elided object that holds the first of them.
    let mut near: Vec<Node> = Vec::with_capacity(half + 1);
    let mut far: std::collections::VecDeque<Node> = std::collections::VecDeque::with_capacity(half);
    let mut hops = 0;
    let mut held_by = None;
    let mut v = target;
    while v != 0 {
        if v != target && leaked.contains(&v) {
            held_by = Some(v);
        }
        if near.len() <= half {
            near.push(v);
        } else {
            if far.len() == half {
                far.pop_front();
            }
            far.push_back(v);
        }
        hops += 1;
        v = parent[v as usize];
    }
    let (nodes, cut, before_cut) = if hops > PATH_STEPS {
        let before = near.pop().unwrap_or(NONE);
        let nodes: Vec<Node> = far.iter().rev().chain(near.iter().rev()).copied().collect();
        (nodes, half, before)
    } else {
        let mut all: Vec<Node> = near.into_iter().chain(far).collect();
        all.reverse();
        let n = all.len();
        (all, n, NONE)
    };
    Trail { hops, nodes, cut, before_cut, held_by }
}

/// The nodes reachable from node 0 in depth-first postorder (iterative: a linked list of a million
/// objects is a million deep).
fn postorder(g: &Csr) -> Vec<Node> {
    let n = g.at.len() - 1;
    let mut seen = vec![false; n];
    let mut cursor = vec![0u32; n];
    let mut out = Vec::new();
    let mut stack: Vec<Node> = vec![0];
    seen[0] = true;
    while let Some(&v) = stack.last() {
        let row = g.row(v as usize);
        let c = cursor[v as usize] as usize;
        if let Some(&w) = row.get(c) {
            cursor[v as usize] += 1;
            if !seen[w as usize] {
                seen[w as usize] = true;
                stack.push(w);
            }
        } else {
            out.push(v);
            stack.pop();
        }
    }
    out
}

/// Immediate dominators by Cooper, Harvey and Kennedy: `idom[v]` for each node reachable from 0
/// (`idom[0]` is 0), `NONE` for the rest. `order` is the graph's postorder.
fn dominators(pred: &Csr, order: &[Node]) -> Vec<Node> {
    let n = pred.at.len() - 1;
    let mut number = vec![NONE; n];
    for (i, &v) in order.iter().enumerate() {
        number[v as usize] = i as Node;
    }
    let mut idom = vec![NONE; n];
    idom[0] = 0;
    let mut changed = true;
    while changed {
        changed = false;
        // Reverse postorder, the root excluded.
        for &v in order.iter().rev().skip(1) {
            let mut new = NONE;
            for &p in pred.row(v as usize) {
                if idom[p as usize] == NONE {
                    continue;
                }
                new = if new == NONE { p } else { intersect(&idom, &number, p, new) };
            }
            if new != idom[v as usize] {
                idom[v as usize] = new;
                changed = true;
            }
        }
    }
    idom
}

fn intersect(idom: &[Node], number: &[Node], mut a: Node, mut b: Node) -> Node {
    while a != b {
        while number[a as usize] < number[b as usize] {
            a = idom[a as usize];
        }
        while number[b as usize] < number[a as usize] {
            b = idom[b as usize];
        }
    }
    a
}

/// The reference slots of an instance of `class`: where its object fields sit in its data, those
/// of its superclasses after its own, `referent` left out in a `java.lang.ref.Reference`.
fn layout_of(idx: &Index, class: u64, ids: u64) -> Layout {
    let mut chain = Vec::new();
    let mut at = class;
    let mut weak = false;
    while let Some(c) = idx.classes.get(&at) {
        chain.push(c);
        if idx.class_names.get(&at).and_then(|n| idx.strings.get(n)).is_some_and(|n| n == "java.lang.ref.Reference") {
            weak = true;
        }
        if c.super_id == 0 || chain.len() > 1024 {
            break;
        }
        at = c.super_id;
    }
    let referent = idx.strings.iter().find(|(_, s)| s.as_str() == "referent").map(|(id, _)| *id);
    let mut refs = Vec::new();
    let mut offset = 0u64;
    for c in chain {
        for &(name, ty) in &c.fields {
            if ty == 2 && !(weak && Some(name) == referent) {
                refs.push(u32::try_from(offset).unwrap_or(u32::MAX));
            }
            offset += value_size(ty, ids).unwrap_or(0);
        }
    }
    Layout { refs }
}

fn unknown_type(ty: u8, pos: u64) -> String {
    format!("unknown value type {ty} in a class at byte {pos}")
}

/// One walk over the dump's records: pass 1 fills `idx`; pass 2 emits edges.
fn walk<R: BufRead>(
    input: &mut R,
    pass: Pass,
    idx: &mut Index,
    ids_sorted: Option<&[u64]>,
    mut edges: Option<&mut Edges>,
) -> Result<Header, String> {
    let mut r = Reader { inner: input, pos: 0 };
    let header = read_header(&mut r)?;
    let ids = u64::from(header.id_size);
    let mut layouts: HashMap<u64, Layout> = HashMap::new();
    let mut heap = u32::MAX;
    let mut ended = false;
    let mut buf: Vec<u8> = Vec::new();
    let node = |id: u64| ids_sorted.and_then(|s| find(s, id));
    while let Some(tag) = r.next_u8()? {
        r.u32()?;
        let len = u64::from(r.u32()?);
        let end = r.pos + len;
        match tag {
            0x01 if pass == Pass::Index && len >= ids && len - ids <= MAX_STRING => {
                let id = r.id(ids)?;
                idx.strings.insert(id, r.text(len - ids)?);
            }
            0x02 if pass == Pass::Index && len >= 8 + 2 * ids => {
                r.skip(4)?;
                let class = r.id(ids)?;
                r.skip(4)?;
                idx.class_names.insert(class, r.id(ids)?);
            }
            0x2C => ended = true,
            0x0C | 0x1C => {
                while r.pos < end {
                    let sub = r.u8()?;
                    match sub {
                        // Roots with one id: unknown, sticky class, monitor used, interned string, finalizing,
                        // debugger, VM internal. (0x90, unreachable, is not a root.)
                        0xFF | 0x05 | 0x07 | 0x89 | 0x8A | 0x8B | 0x8D => {
                            let id = r.id(ids)?;
                            if pass == Pass::Index {
                                idx.roots.push((id, sub));
                            }
                        }
                        0x90 => r.skip(ids)?,
                        // JNI global: object and the global ref.
                        0x01 => {
                            let id = r.id(ids)?;
                            r.skip(ids)?;
                            if pass == Pass::Index {
                                idx.roots.push((id, sub));
                            }
                        }
                        // JNI local, java frame, thread object, JNI monitor: object, thread, frame or depth.
                        0x02 | 0x03 | 0x08 | 0x8E => {
                            let id = r.id(ids)?;
                            r.skip(8)?;
                            if pass == Pass::Index {
                                idx.roots.push((id, sub));
                            }
                        }
                        // Native stack, thread block: object and thread.
                        0x04 | 0x06 => {
                            let id = r.id(ids)?;
                            r.skip(4)?;
                            if pass == Pass::Index {
                                idx.roots.push((id, sub));
                            }
                        }
                        0xFE => {
                            heap = r.u32()?;
                            let name = r.id(ids)?;
                            if pass == Pass::Index {
                                idx.heap_names.insert(heap, name);
                            }
                        }
                        0x20 => {
                            let at = r.pos;
                            let class = r.id(ids)?;
                            r.skip(4)?;
                            let super_id = r.id(ids)?;
                            // loader, signers, protection domain, two reserved ids
                            r.skip(5 * ids)?;
                            let size = r.u32()?;
                            let from = node(class);
                            let to_super = node(super_id);
                            if let (Some(e), Some(f), Some(t)) = (edges.as_deref_mut(), from, to_super) {
                                e.push(f, t)?;
                            }
                            for _ in 0..r.u16()? {
                                r.skip(2)?;
                                let ty = r.u8()?;
                                r.skip(value_size(ty, ids).ok_or_else(|| unknown_type(ty, r.pos))?)?;
                            }
                            let statics = r.u16()?;
                            for _ in 0..statics {
                                r.skip(ids)?;
                                let ty = r.u8()?;
                                let width = value_size(ty, ids).ok_or_else(|| unknown_type(ty, r.pos))?;
                                if ty == 2 && pass == Pass::Edges {
                                    let target = r.id(ids)?;
                                    if let (Some(e), Some(f), Some(t)) = (edges.as_deref_mut(), from, node(target)) {
                                        e.push(f, t)?;
                                    }
                                } else {
                                    r.skip(width)?;
                                }
                            }
                            let count = r.u16()?;
                            let mut fields = Vec::with_capacity(usize::from(count));
                            for _ in 0..count {
                                let name = r.id(ids)?;
                                fields.push((name, r.u8()?));
                            }
                            if pass == Pass::Index {
                                let c = idx.classes.entry(class).or_default();
                                c.super_id = super_id;
                                c.fields = fields;
                                c.size = size;
                                c.at = at;
                                c.defined = true;
                            }
                        }
                        0x21 => {
                            let at = r.pos;
                            let id = r.id(ids)?;
                            r.skip(4)?;
                            let class = r.id(ids)?;
                            let n = u64::from(r.u32()?);
                            if pass == Pass::Index {
                                r.skip(n)?;
                                let dense = idx.dense(class);
                                idx.objs.push(Obj {
                                    id,
                                    size: u32::try_from(n).unwrap_or(u32::MAX),
                                    class: dense,
                                    heap: heap as u8,
                                    kind: Kind::Instance,
                                    at,
                                });
                            } else if let (Some(e), Some(from)) = (edges.as_deref_mut(), node(id)) {
                                layouts.entry(class).or_insert_with(|| layout_of(idx, class, ids));
                                buf.resize(n as usize, 0);
                                r.read_into(&mut buf)?;
                                for &off in &layouts[&class].refs {
                                    let off = off as usize;
                                    if off + ids as usize > buf.len() {
                                        break;
                                    }
                                    let target = if ids == 4 {
                                        u64::from(u32::from_be_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]))
                                    } else {
                                        u64::from_be_bytes(buf[off..off + 8].try_into().unwrap_or([0; 8]))
                                    };
                                    if let Some(to) = node(target) {
                                        e.push(from, to)?;
                                    }
                                }
                            } else {
                                r.skip(n)?;
                            }
                        }
                        0x22 => {
                            let at = r.pos;
                            let id = r.id(ids)?;
                            r.skip(4)?;
                            let n = u64::from(r.u32()?);
                            let class = r.id(ids)?;
                            if pass == Pass::Index {
                                r.skip(n * ids)?;
                                let dense = idx.dense(class);
                                let size = u32::try_from(n * ids).unwrap_or(u32::MAX);
                                idx.objs.push(Obj { id, size, class: dense, heap: heap as u8, kind: Kind::Array, at });
                            } else if let (Some(e), Some(from)) = (edges.as_deref_mut(), node(id)) {
                                buf.resize((n * ids) as usize, 0);
                                r.read_into(&mut buf)?;
                                for chunk in buf.chunks_exact(ids as usize) {
                                    let target = if ids == 4 {
                                        u64::from(u32::from_be_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]))
                                    } else {
                                        u64::from_be_bytes(chunk.try_into().unwrap_or([0; 8]))
                                    };
                                    if let Some(to) = node(target) {
                                        e.push(from, to)?;
                                    }
                                }
                            } else {
                                r.skip(n * ids)?;
                            }
                        }
                        0x23 => {
                            let id = r.id(ids)?;
                            r.skip(4)?;
                            let n = u64::from(r.u32()?);
                            let ty = r.u8()?;
                            let size = value_size(ty, ids)
                                .filter(|_| ty != 2)
                                .ok_or_else(|| format!("unknown array type {ty} at byte {}", r.pos))?;
                            r.skip(n * size)?;
                            if pass == Pass::Index {
                                if ty == 8 && id & 1 == 1 {
                                    // ART's stand-in for a class's static overhead: the class's bytes.
                                    idx.classes.entry(id & !1).or_default().extra += n * size;
                                } else {
                                    let dense = idx.dense(PRIMITIVE_KEY - u64::from(ty));
                                    let bytes = u32::try_from(n * size).unwrap_or(u32::MAX);
                                    idx.objs.push(Obj { id, size: bytes, class: dense, heap: heap as u8, kind: Kind::Array, at: 0 });
                                }
                            }
                        }
                        other => return Err(format!("unknown heap sub-record 0x{other:02x} at byte {}", r.pos - 1)),
                    }
                }
            }
            _ => r.skip(len)?,
        }
        if r.pos < end {
            r.skip(end - r.pos)?;
        }
    }
    if !ended {
        return Err("the dump has no HEAP DUMP END record, which ART writes last: it is truncated, or still being written".into());
    }
    Ok(header)
}

mod leaks;
#[cfg(test)]
mod tests;
