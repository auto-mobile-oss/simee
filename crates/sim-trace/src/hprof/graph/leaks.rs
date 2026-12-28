//! Leaked Activities, Fragments, Views and ViewModels (#700): objects the platform is done with that
//! a GC root still reaches, each with its shortest path from that root and the field names along it.
//!
//! An object is leaked when its own fields say its lifecycle is over and something strong still
//! holds it (field names from the AOSP and androidx sources):
//!
//! - an `android.app.Activity` with `mDestroyed` true (set after `onDestroy`);
//! - an `androidx.fragment.app.Fragment` (or the platform's or the support library's) with a null
//!   `mFragmentManager`: removed from its activity, or never added;
//! - an `androidx.lifecycle.ViewModel` whose `impl.isCleared` (lifecycle 2.8 and later) or
//!   `mCleared` (earlier) is true;
//! - an `android.view.View` whose `mContext`, unwrapped through `ContextWrapper.mBase`, is a
//!   destroyed Activity.
//!
//! Objects aren't kept in memory to answer this: pass 1 records where each object's record sits in
//! the file, and [`Peek`] seeks back to read the few fields it needs. A leak whose shortest path runs
//! through another leak (the Views of a leaked Activity, a Fragment it hosts) is counted under that
//! one's `holds`, so the list names the causes.

use std::collections::HashMap;
use std::io::{BufRead, Seek, SeekFrom};

use super::super::{Reader, pretty, value_size};
use super::{Index, Kind, LeakPath, Node, Obj, PathStep, Trail, find};

/// What a leaked object is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LeakKind {
    Activity,
    Fragment,
    View,
    ViewModel,
}

impl LeakKind {
    /// The kind as the API writes it.
    pub fn name(self) -> &'static str {
        match self {
            LeakKind::Activity => "activity",
            LeakKind::Fragment => "fragment",
            LeakKind::View => "view",
            LeakKind::ViewModel => "view_model",
        }
    }

    /// The kind of a class named `name`, if it is one of the base classes.
    fn of_base(name: &str) -> Option<LeakKind> {
        Some(match name {
            "android.app.Activity" => LeakKind::Activity,
            "androidx.fragment.app.Fragment" | "android.app.Fragment" | "android.support.v4.app.Fragment" => LeakKind::Fragment,
            "android.view.View" => LeakKind::View,
            "androidx.lifecycle.ViewModel" => LeakKind::ViewModel,
            _ => return None,
        })
    }
}

/// One leaked object no other leak holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leak {
    pub kind: LeakKind,
    pub id: u64,
    pub class: String,
    /// Why it counts as leaked: the field that says the platform is done with it.
    pub reason: String,
    pub retained_bytes: u64,
    /// Other leaked objects whose shortest path runs through this one.
    pub holds: u64,
    /// Its shortest path from a GC root.
    pub path: LeakPath,
}

/// A leaked object before its path is known.
pub(super) struct Found {
    pub(super) node: Node,
    kind: LeakKind,
    reason: String,
}

/// Random access to the dump's objects after pass 1, by the offsets it recorded.
pub(super) struct Peek<'a, R> {
    input: &'a mut R,
    idx: &'a Index,
    ids: &'a [u64],
    id_size: u64,
    /// (class id, field name) → the field's (offset in an instance's data, type), superclasses searched.
    slots: HashMap<(u64, &'static str), Option<(u64, u8)>>,
    /// Dense class number → its leak kind, once worked out.
    kinds: Vec<Option<Option<LeakKind>>>,
}

/// How deep `mContext` → `mBase` is followed: wrappers nest a few deep, a cycle never ends.
const CONTEXT_DEPTH: usize = 16;

impl<'a, R: BufRead + Seek> Peek<'a, R> {
    pub(super) fn new(input: &'a mut R, idx: &'a Index, ids: &'a [u64], id_size: u64) -> Self {
        Peek { input, idx, ids, id_size, slots: HashMap::new(), kinds: vec![None; idx.keys.len()] }
    }

    fn obj(&self, v: Node) -> &'a Obj {
        &self.idx.objs[v as usize - 1]
    }

    fn class_name(&self, class: u64) -> Option<String> {
        self.idx.class_names.get(&class).and_then(|n| self.idx.strings.get(n)).map(|n| pretty(n))
    }

    /// `class` and its superclasses, most derived first.
    fn chain(&self, class: u64) -> Vec<u64> {
        let mut out = Vec::new();
        let mut at = class;
        while let Some(c) = self.idx.classes.get(&at) {
            out.push(at);
            if c.super_id == 0 || out.len() > 1024 {
                break;
            }
            at = c.super_id;
        }
        out
    }

    /// The leak kind of objects of dense class `dense`.
    fn kind(&mut self, dense: u32) -> Option<LeakKind> {
        if let Some(k) = self.kinds[dense as usize] {
            return k;
        }
        let key = self.idx.keys[dense as usize];
        let k = self.chain(key).into_iter().find_map(|c| self.class_name(c).and_then(|n| LeakKind::of_base(&n)));
        self.kinds[dense as usize] = Some(k);
        k
    }

    /// Where field `name` sits in the data of a `class` instance, and its type.
    fn slot(&mut self, class: u64, name: &'static str) -> Option<(u64, u8)> {
        if let Some(s) = self.slots.get(&(class, name)) {
            return *s;
        }
        let mut offset = 0u64;
        let mut found = None;
        'chain: for c in self.chain(class) {
            for &(field, ty) in &self.idx.classes[&c].fields {
                if self.idx.strings.get(&field).is_some_and(|f| f == name) {
                    found = Some((offset, ty));
                    break 'chain;
                }
                offset += value_size(ty, self.id_size).unwrap_or(0);
            }
        }
        self.slots.insert((class, name), found);
        found
    }

    /// A reader at byte `at` of the dump.
    fn at(&mut self, at: u64) -> Result<Reader<&mut R>, String> {
        self.input.seek(SeekFrom::Start(at)).map_err(|e| format!("reading the dump again: {e}"))?;
        Ok(Reader { inner: &mut *self.input, pos: at })
    }

    /// Where instance `v`'s field data starts: after its id, stack serial, class id and length.
    fn data_start(&self, v: Node) -> u64 {
        self.obj(v).at + 2 * self.id_size + 8
    }

    /// Field `name` of instance `v` as raw bits and type (an object field is its id, 0 for null), or
    /// `None` when `v` has no such field.
    fn field(&mut self, v: Node, name: &'static str) -> Result<Option<(u64, u8)>, String> {
        let o = self.obj(v);
        if o.kind != Kind::Instance {
            return Ok(None);
        }
        let Some((offset, ty)) = self.slot(self.idx.keys[o.class as usize], name) else { return Ok(None) };
        let width = value_size(ty, self.id_size).unwrap_or(0);
        let start = self.data_start(v) + offset;
        let mut r = self.at(start)?;
        let mut buf = [0u8; 8];
        r.read_into(&mut buf[8 - width as usize..])?;
        Ok(Some((u64::from_be_bytes(buf), ty)))
    }

    fn bool_field(&mut self, v: Node, name: &'static str) -> Result<Option<bool>, String> {
        Ok(self.field(v, name)?.filter(|(_, ty)| *ty == 4).map(|(b, _)| b != 0))
    }

    /// An object field: `Some(None)` when it is null or names no object in the dump.
    fn object_field(&mut self, v: Node, name: &'static str) -> Result<Option<Option<Node>>, String> {
        Ok(self.field(v, name)?.filter(|(_, ty)| *ty == 2).map(|(id, _)| find(self.ids, id)))
    }

    fn is_destroyed_activity(&mut self, v: Node) -> Result<bool, String> {
        Ok(self.obj(v).kind == Kind::Instance
            && self.kind(self.obj(v).class) == Some(LeakKind::Activity)
            && self.bool_field(v, "mDestroyed")? == Some(true))
    }

    /// Why object `v` of `kind` is leaked, or `None` when its fields say it is still in use.
    fn reason(&mut self, v: Node, kind: LeakKind) -> Result<Option<String>, String> {
        Ok(match kind {
            LeakKind::Activity => self.is_destroyed_activity(v)?.then(|| "mDestroyed is true".to_owned()),
            LeakKind::Fragment => (self.object_field(v, "mFragmentManager")? == Some(None)).then(|| "mFragmentManager is null".to_owned()),
            LeakKind::ViewModel => {
                if self.bool_field(v, "mCleared")? == Some(true) {
                    Some("mCleared is true".to_owned())
                } else if let Some(Some(imp)) = self.object_field(v, "impl")?
                    && self.bool_field(imp, "isCleared")? == Some(true)
                {
                    Some("impl.isCleared is true".to_owned())
                } else {
                    None
                }
            }
            LeakKind::View => {
                let mut context = self.object_field(v, "mContext")?.flatten();
                let mut found = None;
                for _ in 0..CONTEXT_DEPTH {
                    let Some(c) = context else { break };
                    if self.is_destroyed_activity(c)? {
                        found = Some(format!("mContext is a destroyed activity (0x{:x})", self.obj(c).id));
                        break;
                    }
                    context = self.object_field(c, "mBase")?.flatten();
                }
                found
            }
        })
    }

    /// One object as a path lists it.
    fn step(&self, v: Node) -> PathStep {
        let idx = self.idx;
        let o = self.obj(v);
        let name = idx.name_of(idx.keys[o.class as usize]);
        let class = if o.kind == Kind::Class { format!("class {}", idx.name_of(o.id)) } else { name };
        let heap = idx.heap_names.get(&u32::from(o.heap)).and_then(|n| idx.strings.get(n)).cloned().unwrap_or_else(|| "default".to_owned());
        PathStep { id: o.id, class, heap, shallow_bytes: u64::from(o.size), reference: None }
    }

    /// The reference in object `from` that holds `to`: a field name, `static <name>`, `[i]` or
    /// `superclass`. The same strong references pass 2 follows, so a `Reference`'s referent isn't one.
    fn reference(&mut self, from: Node, to: Node) -> Result<Option<String>, String> {
        let target = self.obj(to).id;
        let o = self.obj(from);
        let ids = self.id_size;
        let idx = self.idx;
        let name = |id: u64| idx.strings.get(&id).cloned().unwrap_or_else(|| format!("<field 0x{id:x}>"));
        match o.kind {
            Kind::Instance => {
                let chain = self.chain(idx.keys[o.class as usize]);
                let weak = chain.iter().any(|c| self.class_name(*c).is_some_and(|n| n == "java.lang.ref.Reference"));
                let mut r = self.at(o.at + ids + 4)?;
                r.skip(ids)?;
                let mut data = vec![0u8; r.u32()? as usize];
                r.read_into(&mut data)?;
                let mut offset = 0usize;
                for c in chain {
                    for &(field, ty) in &idx.classes[&c].fields {
                        let width = value_size(ty, ids).unwrap_or(0) as usize;
                        if ty == 2
                            && offset + width <= data.len()
                            && id_at(&data[offset..offset + width]) == target
                            && !(weak && idx.strings.get(&field).is_some_and(|f| f == "referent"))
                        {
                            return Ok(Some(name(field)));
                        }
                        offset += width;
                    }
                }
                Ok(None)
            }
            Kind::Array => {
                let mut r = self.at(o.at + ids + 4)?;
                let n = r.u32()?;
                r.skip(ids)?;
                let mut data = vec![0u8; n as usize * ids as usize];
                r.read_into(&mut data)?;
                Ok(data.chunks_exact(ids as usize).position(|c| id_at(c) == target).map(|i| format!("[{i}]")))
            }
            Kind::Class => {
                let mut r = self.at(o.at + ids + 4)?;
                if r.id(ids)? == target {
                    return Ok(Some("superclass".to_owned()));
                }
                r.skip(5 * ids + 4)?;
                for _ in 0..r.u16()? {
                    r.skip(2)?;
                    let ty = r.u8()?;
                    r.skip(value_size(ty, ids).unwrap_or(0))?;
                }
                for _ in 0..r.u16()? {
                    let field = r.id(ids)?;
                    let ty = r.u8()?;
                    if ty == 2 {
                        if r.id(ids)? == target {
                            return Ok(Some(format!("static {}", name(field))));
                        }
                    } else {
                        r.skip(value_size(ty, ids).unwrap_or(0))?;
                    }
                }
                Ok(None)
            }
        }
    }
}

/// A big-endian id of 4 or 8 bytes.
fn id_at(b: &[u8]) -> u64 {
    b.iter().fold(0u64, |v, x| v << 8 | u64::from(*x))
}

/// Every object whose fields say it is leaked, reachable or not.
pub(super) fn find_leaks<R: BufRead + Seek>(peek: &mut Peek<R>) -> Result<Vec<Found>, String> {
    let mut out = Vec::new();
    for i in 0..peek.idx.objs.len() {
        let o = &peek.idx.objs[i];
        if o.kind != Kind::Instance {
            continue;
        }
        let v = i as Node + 1;
        if let Some(kind) = peek.kind(o.class)
            && let Some(reason) = peek.reason(v, kind)?
        {
            out.push(Found { node: v, kind, reason });
        }
    }
    Ok(out)
}

/// What a GC root's sub-record tag says it is.
fn root_name(tag: u8) -> &'static str {
    match tag {
        0x01 => "JNI global",
        0x02 => "JNI local",
        0x03 => "Java frame",
        0x04 => "native stack",
        0x05 => "sticky class",
        0x06 => "thread block",
        0x07 => "monitor used",
        0x08 => "thread object",
        0x89 => "interned string",
        0x8A => "finalizing",
        0x8B => "debugger",
        0x8D => "VM internal",
        0x8E => "JNI monitor",
        _ => "unknown",
    }
}

/// `trail`, a path from a GC root (empty when none reaches `target`), as a [`LeakPath`]: each step
/// with the reference that holds it.
pub(super) fn describe_path<R: BufRead + Seek>(
    peek: &mut Peek<R>,
    root_kind: &HashMap<Node, u8>,
    target: u64,
    trail: &Trail,
) -> Result<LeakPath, String> {
    let nodes = &trail.nodes;
    let mut steps = Vec::with_capacity(nodes.len());
    for (i, &v) in nodes.iter().enumerate() {
        let mut step = peek.step(v);
        let before = if i == trail.cut { Some(trail.before_cut) } else { i.checked_sub(1).map(|j| nodes[j]) };
        if let Some(b) = before.filter(|b| *b != super::NONE) {
            step.reference = peek.reference(b, v)?;
        }
        steps.push(step);
    }
    Ok(LeakPath {
        target,
        found: true,
        reachable: trail.hops > 0,
        root: nodes.first().and_then(|v| root_kind.get(v)).map(|t| root_name(*t).to_owned()),
        hops: trail.hops as u64,
        steps,
        elided: (trail.hops - nodes.len()) as u64,
    })
}

/// The leaks no other leak holds, most retained first, `top` of them, with their paths; `found` are
/// the reachable leaks with their trails.
pub(super) fn report<R: BufRead + Seek>(
    peek: &mut Peek<R>,
    root_kind: &HashMap<Node, u8>,
    found: Vec<(Found, Trail)>,
    retained: &[u64],
    top: usize,
) -> Result<Vec<Leak>, String> {
    let at: HashMap<Node, usize> = found.iter().enumerate().map(|(i, (f, _))| (f.node, i)).collect();
    // The leak nearest the root on a leak's path is what holds it.
    let mut holds = vec![0u64; found.len()];
    for (_, t) in &found {
        if let Some(j) = t.held_by.and_then(|h| at.get(&h)) {
            holds[*j] += 1;
        }
    }
    let mut free: Vec<usize> = (0..found.len()).filter(|&i| found[i].1.held_by.is_none()).collect();
    let id = |i: usize| peek.obj(found[i].0.node).id;
    free.sort_by(|&a, &b| retained[found[b].0.node as usize].cmp(&retained[found[a].0.node as usize]).then(id(a).cmp(&id(b))));
    free.truncate(top);
    let mut out = Vec::with_capacity(free.len());
    for i in free {
        let (f, trail) = &found[i];
        let o = peek.obj(f.node);
        out.push(Leak {
            kind: f.kind,
            id: o.id,
            class: peek.step(f.node).class,
            reason: f.reason.clone(),
            retained_bytes: retained[f.node as usize],
            holds: holds[i],
            path: describe_path(peek, root_kind, o.id, trail)?,
        });
    }
    Ok(out)
}
