//! AttributeGraph trace files (`trace-0001.ag-trace`): what SwiftUI's dependency graph writes when
//! an app is launched with `AG_TRACE=1` in its environment, read here into per-view body
//! evaluation counts and times. No Xcode tool is involved: the app writes the file itself, into its
//! `TMPDIR`, in blocks of about 64 KB.
//!
//! The format is private and was read from files an iOS 27.2 simulator wrote
//! (docs/research/swiftui-updates.md): a stream of protobuf fields with no header.
//!
//! - field 1, an event: `1` its kind, `2` a timestamp (a double, seconds on the host's uptime
//!   clock, on the kinds that carry one), `3`…`6` its arguments, `8` stack frames (`AG_TRACE=7`).
//! - field 2, a snapshot of a subgraph: `6` each of its nodes: `1` the node, and `2` {`1` its type, `3`
//!   each of its inputs {`1` the node}} or, for an indirect attribute, `3` {`1` the node it reads}.
//!   One is written when a subgraph is torn down, and every subgraph's when the trace is stopped
//!   (`AGGraphStopTracing`): how a node made before the trace began gets its type.
//! - field 3, a node type: `1` its id, `2` the type that computes the node, `3` its value type.
//!   A type is written after the first events that name it, so names are resolved in a first pass.
//!
//! The kinds read here: `3`/`4` begin and end a subgraph update (a view graph's update pass),
//! `7`/`8` begin and end one node's update (`3` the node), and `39` adds a node (`3` the node, `5`
//! its type). A view's body is a node whose type is `StaticBody<ViewBodyAccessor<V>, …>` or
//! `DynamicBody<ViewBodyAccessor<V>, …>`; a `ViewModifier`'s is `…<ModifierBodyAccessor<M>, …>`.
//! One update of such a node is one evaluation of `V.body`: on the sample app the counts equal the
//! app's own, view by view (the research note has the table).
//!
//! Traced at level 3 (`AG_TRACE=3`, [`LEVEL_DETAIL`]) the file also has what a body's inputs did,
//! read as the owner's defaults say (docs/research/swiftui-updates.md): `44` adds an indirect
//! attribute (`5` the node it reads), which just before a `39` is the child's link to its parent;
//! `49` writes a node's input (`3` the node, `4` the input, `5` is 1 when the value changed) and
//! `41` invalidates a node by observation (`4` is 1). A **skip** is a parent evaluation that wrote
//! no new input for a child that already existed: SwiftUI keeps no count of its own. A child made
//! before the trace began, as every view of a running app was, has its link from the snapshot: its
//! parent is the first body one of its inputs reads (#3283). A **cause**
//! is a class, read from the type of the input written (#735): a **dynamic property** when the
//! input is an `_External` node (a `@State`, `@StateObject` or `@ObservedObject`: the three are
//! written alike, so the trace can't say which), `@self` when it is any other input (one a parent
//! passes, named when the write is inside the parent's evaluation; a `TimelineView` writes its
//! child's from outside any body), and **observation** for a `41`. Both are `None` or empty at
//! level 1, which has no such events. A `43` comes right before a dynamic property's write and an
//! observation's invalidation, naming the attribute, and before no other write: in an app that was
//! running before the trace began it is what tells a dynamic property's input, whose type the trace
//! may never say (#4733). The `_External`
//! node's value type is `()`, so no property name can be read for it: naming the property needs
//! the app's code or Instruments. Each update's own cause, the classes it had joined by `+`, is
//! counted in [`View::by_cause`].
//!
//! Type names carry no module. The tracer in the app (`crates/sim-api-engine/native/uitrace.c`) lists, at
//! `stop`, the nominal types its own images declare with their modules (read from each image's
//! `__swift5_types`), and the SwiftUI types that share a name with one of them: [`Modules`]. With
//! that list a view is the app's (its module named) or a framework's, and two types of one name
//! (the app's `RootView` and SwiftUI's own) are two rows: of the body node types that name it, the
//! app's are those whose value type (what the body returns) names another of the app's types. The
//! node type record has no module, image or metadata field to do better (#737). Without the list,
//! or where that rule can't tell them apart, they are one row as before.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

/// The largest record read. A subgraph snapshot of a large app was 40 KB; a length beyond this is
/// not a trace.
const MAX_RECORD: u64 = 64 << 20;

const BEGIN_SUBGRAPH_UPDATE: u64 = 3;
const END_SUBGRAPH_UPDATE: u64 = 4;
const BEGIN_NODE_UPDATE: u64 = 7;
const END_NODE_UPDATE: u64 = 8;
const OBSERVATION_INVALIDATED: u64 = 41;
const VALUE_CHANGED: u64 = 43;
const INDIRECT_ADDED: u64 = 44;
const INPUT_WRITTEN: u64 = 49;
const NODE_ADDED: u64 = 39;

/// The `AGGraphStartTracing` level (and `AG_TRACE` value) the skip and cause events need.
pub const LEVEL_DETAIL: u32 = 3;
/// The causes of one view that are listed.
const MAX_CAUSES: usize = 8;
/// Nodes with a cause pending (a body that never ran again): past this, the oldest are dropped.
const MAX_PENDING: usize = 1 << 16;

/// One view (or view modifier) type's body evaluations.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// The type as SwiftUI names it, generics included and the module left out (`CounterLabel`,
    /// `Button<Text>`).
    pub name: String,
    pub updates: u64,
    /// Time inside those evaluations, including what they pulled.
    pub total_ms: f64,
    /// How many graph nodes (instances of the view) the updates were spread over (0: not known).
    pub instances: u32,
    /// Parent evaluations that left an instance's input unchanged (`None`: the trace has no level
    /// 3 events).
    pub skips: Option<u64>,
    /// What set the updates off, most frequent first, where the source reports it: an Instruments
    /// export names them; a level 3 trace gives their class (`@self (parent V)`, `@self`, `dynamic
    /// property #id`, `observation`, `initial evaluation`), never the property, which it doesn't
    /// hold.
    pub causes: Vec<String>,
    /// Each update's cause, counted (`None`: not a level 3 trace): the classes it had, sorted and
    /// joined by `+` (`parent`, `dynamic_property`, `observation`, `dynamic_property+parent`), or
    /// `initial` (its first evaluation, nothing before it) or `unknown` (nothing seen: a node made
    /// before the trace began, or a write the trace lost). The counts add up to `updates`.
    pub by_cause: Option<std::collections::BTreeMap<String, u64>>,
    /// The module that declares the type, for the app's own types (`None`: a framework's view, or
    /// the app's modules are not known).
    pub module: Option<String>,
    /// Whether the type is the app's own (`None`: the app's modules are not known).
    pub app: Option<bool>,
}

/// One update pass that evaluated a body: an outermost subgraph update, about one a frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pass {
    /// When it began, on the trace's clock (seconds).
    pub t_s: f64,
    pub updates: u32,
    /// Time in the body evaluations of this pass (outermost ones, so nothing is counted twice).
    pub update_ms: f64,
}

/// What a trace file holds, over a window of its clock.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Summary {
    /// Events read, in the window or not.
    pub events: u64,
    /// The file ended inside a record (the app was mid-write, or the copy was cut).
    pub truncated: bool,
    /// The first and last timestamps in the file.
    pub first_s: Option<f64>,
    pub last_s: Option<f64>,
    /// Passes that evaluated a body in the window.
    pub passes: u32,
    /// Body evaluations in the window.
    pub updates: u64,
    /// Time in outermost body evaluations in the window.
    pub update_ms: f64,
    /// Time in SwiftUI's graph in the window: the outermost subgraph update passes that began in
    /// it (body evaluations, layout and display lists, whether or not a body ran) and outermost
    /// body evaluations outside any pass. Wall time: the trace has no thread ids. What the rest of
    /// the window was (UIKit, Core Animation, the app's own code, idle) the trace doesn't say.
    pub graph_ms: f64,
    /// Skips in the window over every view (`None`: not traced at level 3).
    pub skips: Option<u64>,
    /// Most updates first, then by name.
    pub views: Vec<View>,
    /// One entry per pass, in order.
    pub timeline: Vec<Pass>,
    /// The views were classed by the app's [`Modules`].
    pub modules: bool,
}

/// The format version on a module list's first line.
pub const MODULES_VERSION: &str = "1";

/// The module Swift gives the types the Clang importer makes.
const CLANG_IMPORTED: &str = "__C";

/// The nominal types an app's own images declare, by name, with their modules: what the tracer
/// writes at `stop` (`<pid>.modules`). One line a type after the version line, fields split by a
/// tab: `app`, the module and the name (`Outer.Inner` for a nested type, generics left out), or
/// `framework`, the module that declares it and a name SwiftUI also declares that one of the app's
/// types has. That module is the one the type's own metadata records: often `SwiftUICore` (where many
/// of SwiftUI's own types live), or `SwiftUI` for a type recorded as SwiftUI's.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Modules {
    app: HashMap<String, String>,
    /// How many `app` lines name each type: two or more are two types of one name.
    app_lines: HashMap<String, usize>,
    framework: HashMap<String, String>,
}

impl Modules {
    /// Reads a module list; `None` for another version, or something that isn't one.
    pub fn parse(text: &str) -> Option<Self> {
        let mut lines = text.lines();
        if lines.next()?.trim() != MODULES_VERSION {
            return None;
        }
        let mut modules = Self::default();
        for line in lines {
            let mut parts = line.split('\t');
            let (Some(class), Some(module), Some(name), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            // `__C` is the Clang importer's: an imported C or Objective-C type the app's binary
            // lists (the sample's `JSONSerialization.WritingOptions`), the SDK's, not the app's.
            if module.is_empty() || name.is_empty() || module == CLANG_IMPORTED {
                continue;
            }
            let into = match class {
                "app" => &mut modules.app,
                "framework" => &mut modules.framework,
                _ => continue,
            };
            if class == "app" {
                *modules.app_lines.entry(name.to_owned()).or_default() += 1;
            }
            into.entry(name.to_owned()).or_insert_with(|| module.to_owned());
        }
        Some(modules)
    }

    /// The module of the app's type `name` (`Row` for `Row<Text>`).
    pub fn app_module(&self, name: &str) -> Option<&str> {
        self.app.get(head(name)).map(String::as_str)
    }

    /// Whether a framework declares a type of that name too.
    fn shared(&self, name: &str) -> bool {
        self.framework.contains_key(head(name))
    }

    /// Whether `value_type` names a type only the app declares, other than `except`: a name
    /// SwiftUI declares too is no evidence of whose body it is.
    fn names_an_app_type(&self, value_type: &str, except: &str) -> bool {
        value_type
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .any(|token| !token.is_empty() && token != except && self.app.contains_key(token) && !self.framework.contains_key(token))
    }
}

/// A type's name without its generic arguments.
fn head(name: &str) -> &str {
    name.split('<').next().unwrap_or(name).trim()
}

/// Whose a body node type is: (module, the app's own).
type Origin = (Option<String>, Option<bool>);

/// Classes every body node type by `modules`.
fn origins(bodies: &HashMap<u64, String>, values: &HashMap<u64, String>, modules: &Modules) -> HashMap<u64, Origin> {
    // The body types of each of the app's names: by name without generics where a framework
    // declares it too, by the whole name otherwise. The tracer lists a framework's type only where
    // its full name is one of the app's, but the trace names a nested type by its own name alone:
    // SwiftUI's `RootView`s are all nested (`TabItem.RootView`, `MainMenuItemHost.RootView`, checked
    // on iOS 27.2) and unlisted, yet print as `RootView`. Two body types of one whole name with
    // different value types are two types (a type's static and dynamic bodies return one value), so
    // the rule below tells them apart unlisted too, the framework's with no module.
    let mut shared: HashMap<&str, Vec<u64>> = HashMap::new();
    for (id, name) in bodies {
        // A name the app declares twice (two private types) is two app types, never a framework's:
        // the rule can't tell them apart, so they stay one app row.
        if modules.app_module(name).is_some() && modules.app_lines.get(head(name)).copied().unwrap_or(1) < 2 {
            shared.entry(if modules.shared(name) { head(name) } else { name.as_str() }).or_default().push(*id);
        }
    }
    // The ones whose body returns another type only the app declares are the app's; where all or none do,
    // the rule can't tell, and all are taken for the app's (one row, as without the list).
    let mut framework: HashSet<u64> = HashSet::new();
    for (name, ids) in &shared {
        let apps: Vec<bool> = ids.iter().map(|id| values.get(id).is_some_and(|v| modules.names_an_app_type(v, head(name)))).collect();
        if apps.iter().any(|a| *a) && !apps.iter().all(|a| *a) {
            framework.extend(ids.iter().zip(&apps).filter(|(_, a)| !**a).map(|(id, _)| *id));
        }
    }
    bodies
        .iter()
        .map(|(id, name)| {
            let origin = match modules.app_module(name) {
                Some(module) if !framework.contains(id) => (Some(module.to_owned()), Some(true)),
                // The framework's own module: `SwiftUI` or `SwiftUICore`, whichever declares it.
                Some(_) => (modules.framework.get(head(name)).cloned(), Some(false)),
                None => (None, Some(false)),
            };
            (*id, origin)
        })
        .collect()
}

/// The view or modifier type whose body a node type evaluates: `CounterLabel` from
/// `StaticBody<ViewBodyAccessor<CounterLabel>, MainThreadFlags>`. `None` for every other node type
/// (layout, display lists, environment, a style's body).
pub fn body_of(node_type: &str) -> Option<&str> {
    let rest = node_type.strip_prefix("StaticBody<").or_else(|| node_type.strip_prefix("DynamicBody<"))?;
    let rest = rest.strip_prefix("ViewBodyAccessor<").or_else(|| rest.strip_prefix("ModifierBodyAccessor<"))?;
    let mut depth = 1usize;
    for (i, c) in rest.char_indices() {
        match c {
            '<' => depth += 1,
            '>' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..i]).filter(|name| !name.is_empty());
                }
            }
            _ => {}
        }
    }
    None
}

/// Reads a protobuf varint from `buf` at `*at`.
fn varint(buf: &[u8], at: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *buf.get(*at)?;
        *at += 1;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// One field of a message: its number and value.
enum Field<'a> {
    Varint(u64),
    Double(f64),
    Bytes(&'a [u8]),
    Other,
}

/// The fields of a message, until its end or the first thing that isn't a field.
fn fields(buf: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        if at >= buf.len() {
            return None;
        }
        let key = varint(buf, &mut at)?;
        let field = match key & 7 {
            0 => Field::Varint(varint(buf, &mut at)?),
            1 => {
                let bytes: [u8; 8] = buf.get(at..at + 8)?.try_into().ok()?;
                at += 8;
                Field::Double(f64::from_le_bytes(bytes))
            }
            2 => {
                let len = usize::try_from(varint(buf, &mut at)?).ok()?;
                let bytes = buf.get(at..at.checked_add(len)?)?;
                at += len;
                Field::Bytes(bytes)
            }
            5 => {
                buf.get(at..at + 4)?;
                at += 4;
                Field::Other
            }
            _ => return None,
        };
        Some((key >> 3, field))
    })
}

/// Reads the stream's records one at a time.
struct Records<R> {
    reader: BufReader<R>,
    payload: Vec<u8>,
    truncated: bool,
}

impl<R: Read> Records<R> {
    fn new(reader: R) -> Self {
        Self { reader: BufReader::with_capacity(1 << 16, reader), payload: Vec::new(), truncated: false }
    }

    /// A varint from the stream: `Ok(None)` at a clean end before its first byte.
    fn stream_varint(&mut self) -> io::Result<Option<u64>> {
        let mut value = 0u64;
        for shift in (0..64).step_by(7) {
            let Some(&byte) = self.reader.fill_buf()?.first() else {
                self.truncated = shift != 0;
                return Ok(None);
            };
            self.reader.consume(1);
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(Some(value));
            }
        }
        Err(io::Error::new(io::ErrorKind::InvalidData, "not an AttributeGraph trace: a varint runs past 10 bytes"))
    }

    /// The next record's field number, with its payload in `self.payload`. `None` at the end, or
    /// where the file stops inside a record (`truncated`).
    fn next(&mut self) -> io::Result<Option<u64>> {
        let Some(key) = self.stream_varint()? else { return Ok(None) };
        if key & 7 != 2 || !(1..=3).contains(&(key >> 3)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("not an AttributeGraph trace: a record starts with tag {key:#x} (fields 1 to 3, length-delimited, are known)"),
            ));
        }
        let Some(len) = self.stream_varint()? else {
            self.truncated = true;
            return Ok(None);
        };
        if len > MAX_RECORD {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("not an AttributeGraph trace: a {len}-byte record")));
        }
        self.payload.clear();
        let read = (&mut self.reader).take(len).read_to_end(&mut self.payload)?;
        if (read as u64) < len {
            self.truncated = true;
            return Ok(None);
        }
        Ok(Some(key >> 3))
    }
}

/// An event's kind, timestamp and first arguments.
#[derive(Default)]
struct Event {
    kind: u64,
    t_s: Option<f64>,
    a3: u64,
    a4: u64,
    a5: u64,
}

fn event(payload: &[u8]) -> Event {
    let mut e = Event::default();
    for (number, field) in fields(payload) {
        match (number, field) {
            (1, Field::Varint(v)) => e.kind = v,
            (2, Field::Double(v)) => e.t_s = Some(v),
            (3, Field::Varint(v)) => e.a3 = v,
            (4, Field::Varint(v)) => e.a4 = v,
            (5, Field::Varint(v)) => e.a5 = v,
            _ => {}
        }
    }
    e
}

/// One node of a subgraph snapshot.
#[derive(Default)]
struct Node {
    id: u64,
    /// Its type; `None` for an indirect attribute.
    kind: Option<u64>,
    inputs: Vec<u64>,
    /// The node an indirect attribute reads.
    reads: Option<u64>,
}

/// Calls `each` for every node in a subgraph snapshot.
fn snapshot(payload: &[u8], mut each: impl FnMut(Node)) {
    let first = |buf: &[u8]| fields(buf).find_map(|(n, f)| if let (1, Field::Varint(v)) = (n, f) { Some(v) } else { None });
    for (number, field) in fields(payload) {
        let (6, Field::Bytes(entry)) = (number, field) else { continue };
        let mut node = Node::default();
        for (number, field) in fields(entry) {
            match (number, field) {
                (1, Field::Varint(v)) => node.id = v,
                (2, Field::Bytes(detail)) => {
                    for (number, field) in fields(detail) {
                        match (number, field) {
                            (1, Field::Varint(v)) => node.kind = node.kind.or(Some(v)),
                            (3, Field::Bytes(input)) => node.inputs.extend(first(input)),
                            _ => {}
                        }
                    }
                }
                (3, Field::Bytes(indirect)) => node.reads = first(indirect),
                _ => {}
            }
        }
        if node.id != 0 {
            each(node);
        }
    }
}

/// What the first pass over a trace learns.
struct Names {
    /// The ids of the node types that are view or modifier bodies, with the view's name.
    bodies: HashMap<u64, String>,
    /// Their value types: what the body returns.
    values: HashMap<u64, String>,
    /// The ids of the `_External` node type: a dynamic property's input.
    externals: HashSet<u64>,
    /// The type of each node made before the trace began: from the first snapshot that holds it,
    /// unless the trace added a node of that id first (ids are reused; that snapshot then
    /// describes the newer node).
    earlier: HashMap<u64, u64>,
    /// The parent of each body node made before the trace began: (child, parent).
    links: Vec<(u64, u64)>,
}

/// How many indirect attributes may lead from a child's input to its parent.
const MAX_INDIRECT: usize = 8;

fn names<R: Read>(reader: R) -> io::Result<Names> {
    let mut records = Records::new(reader);
    let mut bodies = HashMap::new();
    let mut values = HashMap::new();
    let mut earlier = HashMap::new();
    let mut externals = HashSet::new();
    let mut added = HashSet::new();
    let mut inputs: Vec<(u64, Vec<u64>)> = Vec::new();
    let mut reads: HashMap<u64, u64> = HashMap::new();
    while let Some(number) = records.next()? {
        if number == 1 {
            let e = event(&records.payload);
            if e.kind == NODE_ADDED {
                added.insert(e.a3);
            }
            continue;
        }
        if number == 2 {
            snapshot(&records.payload, |node| {
                if let Some(source) = node.reads {
                    reads.entry(node.id).or_insert(source);
                }
                if let Some(kind) = node.kind
                    && !added.contains(&node.id)
                    && !earlier.contains_key(&node.id)
                {
                    earlier.insert(node.id, kind);
                    inputs.push((node.id, node.inputs));
                }
            });
            continue;
        }
        let (mut id, mut name, mut value) = (None, None, None);
        for (number, field) in fields(&records.payload) {
            match (number, field) {
                (1, Field::Varint(v)) => id = Some(v),
                (2, Field::Bytes(b)) if name.is_none() => name = std::str::from_utf8(b).ok(),
                (3, Field::Bytes(b)) if value.is_none() => value = std::str::from_utf8(b).ok(),
                _ => {}
            }
        }
        if let (Some(id), Some("_External")) = (id, name) {
            externals.insert(id);
        }
        if let (Some(id), Some(view)) = (id, name.and_then(body_of)) {
            bodies.insert(id, view.to_owned());
            if let Some(value) = value {
                values.insert(id, value.to_owned());
            }
        }
    }
    let is_body = |node: &u64| earlier.get(node).is_some_and(|t| bodies.contains_key(t));
    let parent = |child: u64, input: u64| {
        std::iter::successors(Some(input), |n| reads.get(n).copied()).take(MAX_INDIRECT).find(|n| *n != child && is_body(n))
    };
    let links = inputs
        .iter()
        .filter(|(child, _)| is_body(child))
        .filter_map(|(child, inputs)| Some((*child, inputs.iter().find_map(|i| parent(*child, *i))?)))
        .collect();
    Ok(Names { bodies, values, externals, earlier, links })
}

/// A node update that has begun.
struct Open {
    node: u64,
    began_s: f64,
    /// The body type, when the node is a body.
    body: Option<u64>,
    /// The update began inside the window.
    counted: bool,
    /// Event number at its start: a child added after it is the evaluation's own.
    seq: u64,
    /// Nodes this evaluation wrote a new input for.
    written: HashSet<u64>,
    /// The update's cause (level 3, a body): `View::by_cause`'s key.
    cause: Option<String>,
}

/// What set a body node off.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Cause {
    /// An input that is no dynamic property was written (`@self`): the body type of the parent
    /// whose evaluation wrote it (`None`: written outside any body, as a `TimelineView` does).
    Parent(Option<u64>),
    /// An `_External` input was written (`@State`, `@StateObject` or `@ObservedObject`): the
    /// attribute.
    DynamicProperty(u64),
    Observation,
    /// Its first evaluation, with nothing before it.
    Initial,
}

impl Cause {
    /// The class `View::by_cause` counts.
    fn class(&self) -> &'static str {
        match self {
            Self::Parent(_) => "parent",
            Self::DynamicProperty(_) => "dynamic_property",
            Self::Observation => "observation",
            Self::Initial => "initial",
        }
    }
}

/// One update's `View::by_cause` key: its causes' classes, sorted and joined by `+`.
fn cause_key(causes: &[Cause]) -> String {
    let mut classes: Vec<&str> = causes.iter().map(Cause::class).collect();
    classes.sort_unstable();
    classes.dedup();
    if classes.is_empty() { "unknown".to_owned() } else { classes.join("+") }
}

#[derive(Default)]
struct Totals {
    updates: u64,
    seconds: f64,
    nodes: HashSet<u64>,
    skips: u64,
    causes: HashMap<Cause, u64>,
    by_cause: HashMap<String, u64>,
}

/// Reads a trace and sums the body evaluations that began inside `window` (`[from, to]` on the
/// trace's clock, seconds; `None`: the whole file). The file may still be growing: reading stops
/// at its last complete record.
pub fn summarize<R: Read + Seek>(reader: R, window: Option<(f64, f64)>) -> io::Result<Summary> {
    summarize_at(reader, window, 1)
}

/// [`summarize`] for a trace taken at `level`: from [`LEVEL_DETAIL`] on, skips and causes are
/// answered (0 and none for a window in which nothing happened), by the level asked for and not by
/// the events seen, so an idle window isn't taken for a trace that couldn't tell.
pub fn summarize_at<R: Read + Seek>(reader: R, window: Option<(f64, f64)>, level: u32) -> io::Result<Summary> {
    summarize_with(reader, window, level, None)
}

/// The total length of the spans in milliseconds, each stretch of time counted once.
fn union_ms(spans: &mut [(f64, f64)]) -> f64 {
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut total = 0.0;
    let mut reach = f64::NEG_INFINITY;
    for &(from, to) in spans.iter() {
        let from = from.max(reach);
        if to > from {
            total += to - from;
        }
        reach = reach.max(to);
    }
    total * 1000.0
}

/// [`summarize_at`] with the app's [`Modules`]: each row says its module and whether it is the
/// app's, and a name the app and SwiftUI both declare is a row for each where the rule tells them
/// apart. `None`: one row a name, with no module, as before.
pub fn summarize_with<R: Read + Seek>(
    mut reader: R,
    window: Option<(f64, f64)>,
    level: u32,
    modules: Option<&Modules>,
) -> io::Result<Summary> {
    let Names { bodies, values, externals, earlier, links } = names(&mut reader)?;
    let origin_of = modules.map(|m| origins(&bodies, &values, m)).unwrap_or_default();
    reader.seek(SeekFrom::Start(0))?;
    let inside = |t: f64| window.is_none_or(|(from, to)| t >= from && t <= to);

    let mut records = Records::new(reader);
    let mut summary = Summary::default();
    let mut node_type: HashMap<u64, u64> = HashMap::new();
    let mut open: Vec<Open> = Vec::new();
    let mut open_bodies = 0usize;
    let mut subgraph_depth = 0usize;
    let mut pass: Option<Pass> = None;
    // When the outermost subgraph update began, if it began inside the window.
    let mut graph_began: Option<f64> = None;
    // Every stretch the graph ran, merged at the end so overlapping stretches count once.
    let mut graph_spans: Vec<(f64, f64)> = Vec::new();
    let mut by_type: HashMap<u64, Totals> = HashMap::new();
    let mut clock = 0f64;
    // Level 3: links, writes and causes.
    let detailed = level >= LEVEL_DETAIL;
    let mut seq = 0u64;
    let mut previous: (u64, u64, u64) = (0, 0, 0);
    // Inputs with no type in the trace that a `43` named right before their write.
    let mut marked: HashSet<u64> = HashSet::new();
    let mut born: HashMap<u64, u64> = HashMap::new();
    let mut parent_of: HashMap<u64, u64> = HashMap::new();
    let mut children_of: HashMap<u64, Vec<u64>> = HashMap::new();
    for (child, parent) in links {
        parent_of.insert(child, parent);
        children_of.entry(parent).or_default().push(child);
    }
    let mut pending: HashMap<u64, Vec<Cause>> = HashMap::new();
    let mut evaluated: HashSet<u64> = HashSet::new();
    let body_of_node =
        |types: &HashMap<u64, u64>, node: u64| types.get(&node).or_else(|| earlier.get(&node)).copied().filter(|t| bodies.contains_key(t));

    while let Some(number) = records.next()? {
        if number == 2 {
            // A subgraph torn down: its views are gone, and no parent skips them any more.
            snapshot(&records.payload, |node| {
                if let Some(parent) = parent_of.remove(&node.id)
                    && let Some(siblings) = children_of.get_mut(&parent)
                {
                    siblings.retain(|c| *c != node.id);
                }
            });
        }
        if number != 1 {
            continue;
        }
        let e = event(&records.payload);
        summary.events += 1;
        seq += 1;
        let before = std::mem::replace(&mut previous, (e.kind, e.a5, e.a3));
        if let Some(t) = e.t_s {
            summary.first_s.get_or_insert(t);
            summary.last_s = Some(t);
            clock = t;
        }
        match e.kind {
            NODE_ADDED => {
                node_type.insert(e.a3, e.a5);
                // An id is reused: the old node's links and pending causes are gone with it.
                if let Some(old) = parent_of.remove(&e.a3)
                    && let Some(siblings) = children_of.get_mut(&old)
                {
                    siblings.retain(|c| *c != e.a3);
                }
                for child in children_of.remove(&e.a3).into_iter().flatten() {
                    parent_of.remove(&child);
                }
                pending.remove(&e.a3);
                evaluated.remove(&e.a3);
                born.insert(e.a3, seq);
                // A child's parent is the node of the indirect attribute made just before it.
                if before.0 == INDIRECT_ADDED && bodies.contains_key(&e.a5) {
                    parent_of.insert(e.a3, before.1);
                    children_of.entry(before.1).or_default().push(e.a3);
                }
            }
            INPUT_WRITTEN if e.a5 == 1 => {
                let Some(body) = body_of_node(&node_type, e.a3) else {
                    if let Some(parent) = open.iter_mut().rev().find(|o| o.body.is_some() && o.node != e.a3) {
                        parent.written.insert(e.a3);
                    }
                    continue;
                };
                let parent = open.iter_mut().rev().find(|o| o.body.is_some() && o.node != e.a3);
                let parent_body = parent.map(|parent| {
                    parent.written.insert(e.a3);
                    parent.body.unwrap_or(body)
                });
                // The input's type says the class, not where the write happened (#735).
                let input_type = node_type.get(&e.a4).or_else(|| earlier.get(&e.a4));
                if input_type.is_none() && before.0 == VALUE_CHANGED && before.2 == e.a4 {
                    marked.insert(e.a4);
                }
                let dynamic = input_type.map_or_else(|| marked.contains(&e.a4), |t| externals.contains(t));
                let cause = if dynamic { Cause::DynamicProperty(e.a4) } else { Cause::Parent(parent_body) };
                if pending.len() >= MAX_PENDING {
                    pending.clear();
                }
                pending.entry(e.a3).or_default().push(cause);
            }
            OBSERVATION_INVALIDATED if e.a4 == 1 => {
                if body_of_node(&node_type, e.a3).is_some() {
                    pending.entry(e.a3).or_default().push(Cause::Observation);
                }
            }
            BEGIN_SUBGRAPH_UPDATE => {
                if subgraph_depth == 0 {
                    pass = Some(Pass { t_s: clock, updates: 0, update_ms: 0.0 });
                    graph_began = inside(clock).then_some(clock);
                }
                subgraph_depth += 1;
            }
            END_SUBGRAPH_UPDATE => {
                // An end with no begin (the trace started inside a pass) is not a pass.
                let Some(depth) = subgraph_depth.checked_sub(1) else { continue };
                subgraph_depth = depth;
                if subgraph_depth == 0 {
                    if let Some(began) = graph_began.take() {
                        graph_spans.push((began, clock.max(began)));
                    }
                    if let Some(done) = pass.take().filter(|p| p.updates > 0) {
                        summary.timeline.push(done);
                    }
                }
            }
            BEGIN_NODE_UPDATE => {
                let body = body_of_node(&node_type, e.a3);
                open_bodies += usize::from(body.is_some());
                let counted = body.is_some() && inside(clock);
                let mut cause = None;
                if let Some(body) = body {
                    let mut causes = pending.remove(&e.a3).unwrap_or_default();
                    if causes.is_empty() && born.contains_key(&e.a3) && !evaluated.contains(&e.a3) {
                        causes.push(Cause::Initial);
                    }
                    evaluated.insert(e.a3);
                    if counted && detailed {
                        cause = Some(cause_key(&causes));
                    }
                    if counted {
                        causes.sort_by_key(|c| format!("{c:?}"));
                        causes.dedup();
                        let totals = by_type.entry(body).or_default();
                        for cause in causes {
                            *totals.causes.entry(cause).or_default() += 1;
                        }
                    }
                }
                open.push(Open { node: e.a3, began_s: clock, body, counted, seq, written: HashSet::new(), cause });
            }
            END_NODE_UPDATE => {
                // Updates end in the order they began on one thread; a search from the top keeps
                // the pairing right when a second thread's updates interleave.
                let Some(at) = open.iter().rposition(|o| o.node == e.a3) else { continue };
                let done = open.remove(at);
                let Some(body) = done.body else { continue };
                open_bodies -= 1;
                if !done.counted {
                    continue;
                }
                // Children that were there when it began and got no new input were skipped.
                for child in children_of.get(&done.node).into_iter().flatten() {
                    if born.get(child).is_none_or(|b| *b < done.seq)
                        && !done.written.contains(child)
                        && let Some(kind) = body_of_node(&node_type, *child)
                    {
                        by_type.entry(kind).or_default().skips += 1;
                    }
                }
                let seconds = (clock - done.began_s).max(0.0);
                let totals = by_type.entry(body).or_default();
                totals.updates += 1;
                totals.seconds += seconds;
                totals.nodes.insert(done.node);
                if let Some(cause) = done.cause {
                    *totals.by_cause.entry(cause).or_default() += 1;
                }
                summary.updates += 1;
                let outermost = open_bodies == 0;
                if outermost {
                    summary.update_ms += seconds * 1000.0;
                }
                if let Some(p) = pass.as_mut() {
                    p.updates += 1;
                    if outermost {
                        p.update_ms += seconds * 1000.0;
                    }
                } else {
                    // A body evaluated outside any subgraph update is a pass of its own.
                    summary.timeline.push(Pass { t_s: done.began_s, updates: 1, update_ms: seconds * 1000.0 });
                    if outermost {
                        graph_spans.push((done.began_s, done.began_s + seconds));
                    }
                }
            }
            _ => {}
        }
    }
    summary.graph_ms = union_ms(&mut graph_spans);
    summary.truncated = records.truncated;
    summary.passes = u32::try_from(summary.timeline.len()).unwrap_or(u32::MAX);
    summary.modules = modules.is_some();

    // `StaticBody` and `DynamicBody` nodes of one view are one row; with the app's modules, one
    // row a (name, module, whose).
    let no_origin: Origin = (None, None);
    let mut by_name: HashMap<(&str, &Origin), View> = HashMap::new();
    let mut causes: HashMap<(&str, &Origin), HashMap<String, u64>> = HashMap::new();
    for (id, totals) in &by_type {
        let Some(name) = bodies.get(id) else { continue };
        let origin = origin_of.get(id).unwrap_or(&no_origin);
        let key = (name.as_str(), origin);
        let view = by_name.entry(key).or_insert_with(|| View {
            name: name.clone(),
            updates: 0,
            total_ms: 0.0,
            instances: 0,
            skips: detailed.then_some(0),
            causes: Vec::new(),
            by_cause: detailed.then(Default::default),
            module: origin.0.clone(),
            app: origin.1,
        });
        view.updates += totals.updates;
        view.total_ms += totals.seconds * 1000.0;
        view.instances += u32::try_from(totals.nodes.len()).unwrap_or(u32::MAX);
        if let Some(skips) = view.skips.as_mut() {
            *skips += totals.skips;
        }
        if let Some(by_cause) = view.by_cause.as_mut() {
            for (cause, n) in &totals.by_cause {
                *by_cause.entry(cause.clone()).or_default() += n;
            }
        }
        for (cause, n) in totals.causes.iter().filter(|_| detailed) {
            let label = match cause {
                Cause::Parent(Some(parent)) => format!("@self (parent {})", bodies.get(parent).map_or("?", String::as_str)),
                Cause::Parent(None) => "@self".to_owned(),
                Cause::DynamicProperty(input) => format!("dynamic property #{input}"),
                Cause::Observation => "observation".to_owned(),
                Cause::Initial => "initial evaluation".to_owned(),
            };
            *causes.entry(key).or_default().entry(label).or_default() += n;
        }
    }
    summary.skips = detailed.then(|| by_name.values().filter_map(|v| v.skips).sum());
    for (key, view) in &mut by_name {
        let mut list: Vec<(String, u64)> = causes.remove(key).into_iter().flatten().collect();
        list.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        view.causes = list.into_iter().take(MAX_CAUSES).map(|(c, _)| c).collect();
    }
    // A view that only had its evaluations skipped has a row too.
    summary.views = by_name.into_values().filter(|v| v.updates > 0 || v.skips.unwrap_or(0) > 0).collect();
    summary.views.sort_by(|a, b| b.updates.cmp(&a.updates).then_with(|| a.name.cmp(&b.name)).then_with(|| a.module.cmp(&b.module)));
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    /// A trace of the research note's sample app on an iOS 27.2 simulator (Xcode 27.2), from launch
    /// to 2.05 s, reduced by docs/research/swiftui-updates/reduce.py to every node type, the
    /// subgraph updates and the events of body nodes, bytes unchanged (61 KB of 693 KB).
    const SAMPLE: &[u8] = include_bytes!("../testdata/agtrace-updates-sample-ios27.2.ag-trace");

    fn put_varint(out: &mut Vec<u8>, mut v: u64) {
        loop {
            let byte = (v & 0x7f) as u8;
            v >>= 7;
            if v == 0 {
                out.push(byte);
                return;
            }
            out.push(byte | 0x80);
        }
    }

    fn record(out: &mut Vec<u8>, field: u64, payload: &[u8]) {
        put_varint(out, field << 3 | 2);
        put_varint(out, payload.len() as u64);
        out.extend_from_slice(payload);
    }

    fn ev(out: &mut Vec<u8>, kind: u64, t: Option<f64>, args: &[(u64, u64)]) {
        let mut p = Vec::new();
        put_varint(&mut p, 1 << 3);
        put_varint(&mut p, kind);
        if let Some(t) = t {
            put_varint(&mut p, 2 << 3 | 1);
            p.extend_from_slice(&t.to_le_bytes());
        }
        for (field, value) in args {
            put_varint(&mut p, field << 3);
            put_varint(&mut p, *value);
        }
        record(out, 1, &p);
    }

    fn ty(out: &mut Vec<u8>, id: u64, name: &str) {
        let mut p = Vec::new();
        put_varint(&mut p, 1 << 3);
        put_varint(&mut p, id);
        put_varint(&mut p, 2 << 3 | 2);
        put_varint(&mut p, name.len() as u64);
        p.extend_from_slice(name.as_bytes());
        record(out, 3, &p);
    }

    /// Two passes: the first evaluates `Outer` (which pulls `Inner`, then a layout node), the
    /// second `Inner` alone. Types come after the events that name them, as in a real file.
    fn small() -> Vec<u8> {
        let mut t = Vec::new();
        ev(&mut t, 1, Some(10.0), &[]);
        for (node, kind) in [(100, 1), (200, 2), (300, 3)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (4, 1), (5, kind)]);
        }
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(10.000), &[(3, 5), (4, 1)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(10.001), &[(3, 100)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(10.002), &[(3, 200)]);
        ev(&mut t, END_NODE_UPDATE, Some(10.003), &[(3, 200), (4, 1)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(10.003), &[(3, 300)]);
        ev(&mut t, END_NODE_UPDATE, Some(10.004), &[(3, 300)]);
        ev(&mut t, END_NODE_UPDATE, Some(10.005), &[(3, 100), (4, 1)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(10.006), &[(3, 5)]);
        // A pass with no body in it is not a pass.
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(10.010), &[(3, 5), (4, 1)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(10.010), &[(3, 300)]);
        ev(&mut t, END_NODE_UPDATE, Some(10.011), &[(3, 300)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(10.011), &[(3, 5)]);
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(10.020), &[(3, 5), (4, 1)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(10.020), &[(3, 200)]);
        ev(&mut t, END_NODE_UPDATE, Some(10.0205), &[(3, 200)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(10.021), &[(3, 5)]);
        ty(&mut t, 1, "DynamicBody<ViewBodyAccessor<Outer>, MainThreadFlags>");
        ty(&mut t, 2, "StaticBody<ViewBodyAccessor<Inner<Text>>, MainThreadFlags>");
        ty(&mut t, 3, "LayoutComputer");
        t
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-6
    }

    #[test]
    fn names_the_view_behind_a_body_node() {
        assert_eq!(body_of("StaticBody<ViewBodyAccessor<CounterLabel>, MainThreadFlags>"), Some("CounterLabel"));
        assert_eq!(body_of("DynamicBody<ViewBodyAccessor<Button<Text>>, MainThreadFlags>"), Some("Button<Text>"));
        assert_eq!(
            body_of("DynamicBody<ViewBodyAccessor<List<Never, ForEach<Range<Int>, Int, IDView<Row, Int>>>>, MainThreadFlags>"),
            Some("List<Never, ForEach<Range<Int>, Int, IDView<Row, Int>>>")
        );
        assert_eq!(body_of("DynamicBody<ModifierBodyAccessor<ModalModifier>, MainThreadFlags>"), Some("ModalModifier"));
        // A style's body, layout and plain values are not view bodies.
        assert_eq!(body_of("StaticBody<StyleBodyAccessor<ResolvedButtonStyle, DefaultButtonStyle>, MainThreadFlags>"), None);
        assert_eq!(body_of("LayoutComputer"), None);
        assert_eq!(body_of("StaticBody<ViewBodyAccessor<Broken"), None);
        assert_eq!(body_of("StaticBody<ViewBodyAccessor<>, X>"), None);
    }

    #[test]
    fn counts_bodies_passes_and_time() {
        let s = summarize(Cursor::new(small()), None).expect("summary");
        assert_eq!((s.events, s.truncated), (20, false));
        assert_eq!((s.first_s, s.last_s), (Some(10.0), Some(10.021)));
        assert_eq!((s.updates, s.passes), (3, 2));
        let names: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.updates, v.instances)).collect();
        assert_eq!(names, [("Inner<Text>", 2, 1), ("Outer", 1, 1)]);
        // Inner: 1 ms nested + 0.5 ms; Outer: 4 ms inclusive. Outermost time: 4 + 0.5.
        assert!(approx(s.views[0].total_ms, 1.5) && approx(s.views[1].total_ms, 4.0), "{:?}", s.views);
        assert!(approx(s.update_ms, 4.5), "{}", s.update_ms);
        assert_eq!(s.timeline.len(), 2);
        assert!(approx(s.timeline[0].t_s, 10.0) && s.timeline[0].updates == 2 && approx(s.timeline[0].update_ms, 4.0));
        assert!(approx(s.timeline[1].t_s, 10.02) && s.timeline[1].updates == 1 && approx(s.timeline[1].update_ms, 0.5));
        // The graph's time is every outermost pass's, the one that evaluated no body included:
        // 6 + 1 + 1 ms.
        assert!(approx(s.graph_ms, 8.0), "{}", s.graph_ms);
    }

    /// The graph's time counts the passes that began in the window, a body evaluated outside any
    /// pass, and nothing for an end whose begin came before the trace.
    #[test]
    fn graph_time_is_the_outermost_passes_that_began_in_the_window() {
        let late = summarize(Cursor::new(small()), Some((10.008, 11.0))).expect("summary");
        assert!(approx(late.graph_ms, 2.0), "{}", late.graph_ms);
        assert_eq!(summarize(Cursor::new(small()), Some((20.0, 21.0))).expect("summary").graph_ms, 0.0);

        let mut t = Vec::new();
        ev(&mut t, NODE_ADDED, None, &[(3, 1), (5, 1)]);
        // The trace began inside a pass: its end is not a pass, nor a nesting level.
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(1.0), &[(3, 5)]);
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(1.1), &[(3, 5), (4, 1)]);
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(1.101), &[(3, 6), (4, 1)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(1.102), &[(3, 6)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(1.104), &[(3, 5)]);
        // A body outside any pass: 2 ms of the graph's own.
        ev(&mut t, BEGIN_NODE_UPDATE, Some(2.0), &[(3, 1)]);
        ev(&mut t, END_NODE_UPDATE, Some(2.002), &[(3, 1)]);
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<V>, MainThreadFlags>");
        let s = summarize(Cursor::new(t), None).expect("summary");
        assert!(approx(s.graph_ms, 6.0), "{}", s.graph_ms);
    }

    /// A pass inside a body that ran outside any pass is one stretch of graph time, not two.
    #[test]
    fn graph_time_counts_overlapping_stretches_once() {
        let mut t = Vec::new();
        ev(&mut t, NODE_ADDED, None, &[(3, 1), (5, 1)]);
        // A 10 ms body with a 4 ms pass inside it.
        ev(&mut t, BEGIN_NODE_UPDATE, Some(1.0), &[(3, 1)]);
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, Some(1.002), &[(3, 5), (4, 1)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(1.006), &[(3, 5)]);
        ev(&mut t, END_NODE_UPDATE, Some(1.010), &[(3, 1)]);
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<V>, MainThreadFlags>");
        let s = summarize(Cursor::new(t), None).expect("summary");
        assert!(approx(s.graph_ms, 10.0), "{}", s.graph_ms);
    }

    /// A level 3 trace: `Root` (node 100) evaluates four times and owns `Child` (200). The first
    /// evaluation makes the child and writes its input; the second writes it again; the third and
    /// fourth leave it alone, and an observation re-runs it between them. Roots are re-run by an
    /// external input written outside any body.
    fn detailed() -> Vec<u8> {
        let mut t = Vec::new();
        let (node, input) = (|n| (3, n), |n| (4, n));
        let changed = (5, 1);
        ev(&mut t, 1, Some(10.0), &[]);
        ev(&mut t, NODE_ADDED, None, &[node(100), (5, 1)]);
        // Root's `@State` input.
        ev(&mut t, NODE_ADDED, None, &[node(9112), (5, 56)]);
        let mut at = 10.0;
        let mut tick = |t: &mut Vec<u8>, writes_child: bool, observed: bool, trigger: bool| {
            if trigger {
                ev(t, INPUT_WRITTEN, None, &[node(100), input(9112), changed]);
            }
            ev(t, BEGIN_SUBGRAPH_UPDATE, Some(at), &[(3, 5), (4, 1)]);
            ev(t, BEGIN_NODE_UPDATE, Some(at + 0.001), &[node(100)]);
            if !trigger {
                // The first evaluation makes the child.
                ev(t, INDIRECT_ADDED, None, &[node(300), (5, 100)]);
                ev(t, NODE_ADDED, None, &[node(200), (5, 2)]);
            }
            if writes_child {
                ev(t, INPUT_WRITTEN, None, &[node(200), input(7), changed]);
            }
            // A write that changed nothing is no write.
            ev(t, INPUT_WRITTEN, None, &[node(200), input(8), (5, 0)]);
            ev(t, END_NODE_UPDATE, Some(at + 0.002), &[node(100), input(1)]);
            if writes_child || observed {
                ev(t, BEGIN_NODE_UPDATE, Some(at + 0.002), &[node(200)]);
                ev(t, END_NODE_UPDATE, Some(at + 0.003), &[node(200)]);
            }
            ev(t, END_SUBGRAPH_UPDATE, Some(at + 0.004), &[(3, 5)]);
            at += 0.1;
        };
        tick(&mut t, true, false, false);
        tick(&mut t, true, false, true);
        tick(&mut t, false, false, true);
        ev(&mut t, OBSERVATION_INVALIDATED, None, &[node(200), input(1)]);
        tick(&mut t, false, true, true);
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<Root>, MainThreadFlags>");
        ty(&mut t, 2, "StaticBody<ViewBodyAccessor<Child>, MainThreadFlags>");
        ty(&mut t, 56, "_External");
        t
    }

    /// #4733: the app was running before the trace, so nothing describes its inputs. The one a `43`
    /// names right before its write is a dynamic property, from then on; any other is `@self`.
    #[test]
    fn an_input_made_before_the_trace_is_a_dynamic_property_when_a_change_names_it() {
        let mut t = Vec::new();
        ev(&mut t, 1, Some(10.0), &[]);
        let update = |t: &mut Vec<u8>, node: u64, at: f64| {
            ev(t, BEGIN_NODE_UPDATE, Some(at), &[(3, node)]);
            ev(t, END_NODE_UPDATE, Some(at + 0.001), &[(3, node), (4, 1)]);
        };
        let written = |t: &mut Vec<u8>, node: u64, input: u64| ev(t, INPUT_WRITTEN, None, &[(3, node), (4, input), (5, 1)]);
        // The `@State` of `Root` (100), written twice; the change of another attribute (9) comes
        // before a write of `Child`'s (200) input, which is a parent's.
        ev(&mut t, VALUE_CHANGED, None, &[(3, 9056)]);
        written(&mut t, 100, 9056);
        update(&mut t, 100, 10.1);
        ev(&mut t, VALUE_CHANGED, None, &[(3, 9)]);
        written(&mut t, 200, 7);
        update(&mut t, 200, 10.2);
        written(&mut t, 100, 9056);
        update(&mut t, 100, 10.3);
        snap(&mut t, &[(100, 1), (200, 2)]);
        ty(&mut t, 1, "DynamicBody<ViewBodyAccessor<Root>, MainThreadFlags>");
        ty(&mut t, 2, "StaticBody<ViewBodyAccessor<Child>, MainThreadFlags>");
        let s = summarize_at(Cursor::new(t), None, 3).expect("summary");
        let counts = |name: &str| s.views.iter().find(|v| v.name == name).and_then(|v| v.by_cause.clone()).unwrap_or_default();
        assert_eq!(counts("Root").into_iter().collect::<Vec<_>>(), [("dynamic_property".to_owned(), 2)]);
        assert_eq!(counts("Child").into_iter().collect::<Vec<_>>(), [("parent".to_owned(), 1)]);
    }

    #[test]
    fn a_level_3_trace_counts_skips_and_names_causes() {
        let s = summarize_at(Cursor::new(detailed()), None, 3).expect("summary");
        let view = |name: &str| s.views.iter().find(|v| v.name == name).unwrap_or_else(|| panic!("{name}: {:?}", s.views));
        let (root, child) = (view("Root"), view("Child"));
        assert_eq!((root.updates, root.skips), (4, Some(0)));
        // The first evaluation made the child, so it can't have skipped it; the third and fourth
        // left it alone.
        assert_eq!((child.updates, child.skips), (3, Some(2)));
        assert_eq!(s.skips, Some(2));
        assert_eq!(child.causes, ["@self (parent Root)", "observation"]);
        assert_eq!(root.causes, ["dynamic property #9112", "initial evaluation"]);
        let counts = |v: &View| v.by_cause.clone().unwrap_or_default().into_iter().collect::<Vec<_>>();
        assert_eq!(counts(root), [("dynamic_property".to_owned(), 3), ("initial".to_owned(), 1)]);
        assert_eq!(counts(child), [("observation".to_owned(), 1), ("parent".to_owned(), 2)]);
        // A window leaves out the parent evaluations that began before it.
        let late = summarize_at(Cursor::new(detailed()), Some((10.25, 11.0)), 3).expect("summary");
        assert_eq!((late.skips, late.views.iter().find(|v| v.name == "Child").map(|v| v.skips)), (Some(1), Some(Some(1))));
    }

    /// The research note's sample app as the #735 host check saw it at level 3, rebuilt event by
    /// event (synthetic; [`CAUSES`] is the device's). `RootView` (100) is re-run by a dynamic
    /// property (`_External` attribute 9112, on the device its `@StateObject` `_model`; `__tick` is
    /// 9056 and written alike) and passes `CounterLabel` (130) its input inside its own evaluation;
    /// `PublishedLabel` (110) is re-run by its `@ObservedObject` (22752); `ObservedLabel` (120) by
    /// Observation. A `43` precedes each dynamic property's write and invalidation, as in the
    /// device's trace. One such write lands while a layout node (900) is updating, which is no
    /// body; one `RootView` update has a dynamic property and a parent cause at once.
    fn sample_causes() -> Vec<u8> {
        const NAMED: u64 = 43;
        let mut t = Vec::new();
        let mut at = 1.0;
        let mut stamp = || {
            at += 0.001;
            Some(at)
        };
        // RootView's `@State` box and PublishedLabel's model are `_External` nodes (type 56).
        for (node, kind) in [(50, 5), (100, 1), (110, 2), (120, 3), (900, 9), (9112, 56), (22752, 56)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (5, kind)]);
        }
        ev(&mut t, INDIRECT_ADDED, None, &[(3, 301), (5, 100)]);
        ev(&mut t, NODE_ADDED, None, &[(3, 130), (5, 4)]);
        let body = |t: &mut Vec<u8>, stamp: &mut dyn FnMut() -> Option<f64>, node: u64, inside: &dyn Fn(&mut Vec<u8>)| {
            ev(t, BEGIN_NODE_UPDATE, stamp(), &[(3, node)]);
            inside(t);
            ev(t, END_NODE_UPDATE, stamp(), &[(3, node)]);
        };
        let nothing = |_: &mut Vec<u8>| {};
        let writes_counter = |t: &mut Vec<u8>| ev(t, INPUT_WRITTEN, None, &[(3, 130), (4, 5), (5, 1)]);
        // First evaluations.
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        for node in [100, 130, 110, 120] {
            body(&mut t, &mut stamp, node, &nothing);
        }
        ev(&mut t, END_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        // Ticks.
        for _ in 0..3 {
            ev(&mut t, NAMED, None, &[(3, 9112)]);
            ev(&mut t, INPUT_WRITTEN, None, &[(3, 100), (4, 9112), (5, 1)]);
            ev(&mut t, BEGIN_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
            body(&mut t, &mut stamp, 100, &writes_counter);
            body(&mut t, &mut stamp, 130, &nothing);
            ev(&mut t, END_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        }
        // The model's publisher, then Observation, twice each.
        for _ in 0..2 {
            ev(&mut t, NAMED, None, &[(3, 22752)]);
            ev(&mut t, INPUT_WRITTEN, None, &[(3, 110), (4, 22752), (5, 1)]);
            ev(&mut t, NAMED, None, &[(3, 120)]);
            ev(&mut t, OBSERVATION_INVALIDATED, None, &[(3, 120), (4, 1)]);
            // An invalidation that isn't Observation's is no cause.
            ev(&mut t, OBSERVATION_INVALIDATED, None, &[(3, 110), (4, 0)]);
            ev(&mut t, BEGIN_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
            body(&mut t, &mut stamp, 110, &nothing);
            body(&mut t, &mut stamp, 120, &nothing);
            ev(&mut t, END_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        }
        // An external write while layout runs is still outside any body.
        body(&mut t, &mut stamp, 900, &|t: &mut Vec<u8>| {
            ev(t, NAMED, None, &[(3, 9112)]);
            ev(t, INPUT_WRITTEN, None, &[(3, 100), (4, 9112), (5, 1)]);
        });
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        body(&mut t, &mut stamp, 100, &nothing);
        ev(&mut t, END_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        // External and parent at once: the state changed, and the app's body passed a new input.
        ev(&mut t, INPUT_WRITTEN, None, &[(3, 100), (4, 9112), (5, 1)]);
        ev(&mut t, BEGIN_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        body(&mut t, &mut stamp, 50, &|t: &mut Vec<u8>| ev(t, INPUT_WRITTEN, None, &[(3, 100), (4, 3), (5, 1)]));
        body(&mut t, &mut stamp, 100, &nothing);
        ev(&mut t, END_SUBGRAPH_UPDATE, stamp(), &[(3, 5)]);
        for (id, name) in [(1, "RootView"), (2, "PublishedLabel"), (3, "ObservedLabel"), (4, "CounterLabel"), (5, "AppRoot")] {
            ty(&mut t, id, &format!("StaticBody<ViewBodyAccessor<{name}>, MainThreadFlags>"));
        }
        ty(&mut t, 9, "LayoutComputer");
        ty(&mut t, 56, "_External");
        t
    }

    #[test]
    fn a_level_3_trace_classes_each_sample_views_cause_as_the_research_found() {
        let s = summarize_at(Cursor::new(sample_causes()), None, 3).expect("summary");
        let view = |name: &str| s.views.iter().find(|v| v.name == name).unwrap_or_else(|| panic!("{name}: {:?}", s.views));
        let causes = |name: &str| view(name).causes.clone();
        // RootView: 3 ticks, the write during layout and the mixed update are external (5); the
        // mixed one names its parent too; the first evaluation had nothing before it.
        assert_eq!(view("RootView").updates, 6);
        assert_eq!(causes("RootView"), ["dynamic property #9112", "@self (parent AppRoot)", "initial evaluation"]);
        assert_eq!(causes("PublishedLabel"), ["dynamic property #22752", "initial evaluation"]);
        // One cause per update; the mixed one is counted once, under both classes.
        let root = view("RootView").by_cause.clone().unwrap_or_default();
        assert_eq!(root.values().sum::<u64>(), view("RootView").updates);
        assert_eq!(
            root.into_iter().collect::<Vec<_>>(),
            [("dynamic_property".to_owned(), 4), ("dynamic_property+parent".to_owned(), 1), ("initial".to_owned(), 1)]
        );
        assert_eq!(causes("ObservedLabel"), ["observation", "initial evaluation"]);
        assert_eq!(causes("CounterLabel"), ["@self (parent RootView)", "initial evaluation"]);
        // Three of RootView's six evaluations left CounterLabel's input alone.
        assert_eq!(view("CounterLabel").skips, Some(3));
        // A window after the first pass has no initial evaluations but AppRoot's, whose first is
        // in it.
        let late = summarize_at(Cursor::new(sample_causes()), Some((1.0095, 2.0)), 3).expect("summary");
        let initial: Vec<_> =
            late.views.iter().filter(|v| v.causes.iter().any(|c| c == "initial evaluation")).map(|v| v.name.as_str()).collect();
        assert_eq!(initial, ["AppRoot"]);
        assert_eq!(late.views.iter().find(|v| v.name == "ObservedLabel").map(|v| v.causes.clone()), Some(vec!["observation".to_owned()]));
        // The same file read at level 1 names no causes.
        let plain = summarize_at(Cursor::new(sample_causes()), None, 1).expect("summary");
        assert!(plain.views.iter().all(|v| v.causes.is_empty() && v.by_cause.is_none()));
    }

    /// The sample app's first 6 s on an iPhone 17 simulator, iOS 27.2 (24B8117), Xcode 27.2,
    /// `AG_TRACE=3 -autodrive 1 -printChanges 1 -rows 200` (#735), reduced by
    /// docs/research/swiftui-updates/reduce.py `--causes` to the body nodes' events, their input
    /// writes and invalidations, and the `_External` nodes, bytes unchanged.
    const CAUSES: &[u8] = include_bytes!("../testdata/agtrace-causes-sample-ios27.2.ag-trace");

    #[test]
    fn a_device_trace_classes_each_input_write_by_its_inputs_type() {
        let s = summarize_at(Cursor::new(CAUSES), None, 3).expect("summary");
        let view = |name: &str| s.views.iter().find(|v| v.name == name).unwrap_or_else(|| panic!("{name}: {:?}", s.views));
        let causes = |name: &str| view(name).causes.clone();
        // RootView's `@State` and `@StateObject` inputs are `_External` nodes: dynamic properties,
        // the trace can't say which (9112 is `_model`, 9056 `__tick`).
        let root = causes("RootView");
        assert!(root.iter().any(|c| c.starts_with("dynamic property #")), "{root:?}");
        assert!(root.iter().all(|c| !c.starts_with("external")), "{root:?}");
        // PublishedLabel's `@ObservedObject` is one too; ObservedLabel is invalidated by Observation.
        assert_eq!(causes("PublishedLabel")[0], "dynamic property #22752");
        assert_eq!(causes("ObservedLabel")[0], "observation");
        // A parent-passed input is `@self`, as `_printChanges` says.
        for name in ["CounterLabel", "EighthLabel", "Rows"] {
            assert_eq!(causes(name)[0], "@self (parent RootView)", "{name}");
        }
        // PulseDot: its TimelineView writes its input outside any body; that input is no
        // `_External` node, so it is `@self` too, never a dynamic property (`_printChanges`:
        // `PulseDot: @self changed.`).
        assert_eq!(causes("PulseDot"), ["@self", "initial evaluation"]);
        // Each update has one cause, and they add up to the updates.
        let counts = |name: &str| view(name).by_cause.clone().unwrap_or_default();
        for v in &s.views {
            assert_eq!(v.by_cause.as_ref().map(|c| c.values().sum::<u64>()), Some(v.updates), "{}", v.name);
        }
        let pulse = counts("PulseDot");
        assert_eq!(pulse.keys().map(String::as_str).collect::<Vec<_>>(), ["initial", "parent"]);
        assert_eq!(counts("ObservedLabel").get("dynamic_property"), None);
        assert!(counts("PublishedLabel").get("dynamic_property").is_some_and(|n| *n >= 10));
    }

    /// Two seconds of the sample app, traced once it had run for 4 s (iPhone simulator, iOS 27.2,
    /// `AG_TRACE=3 -autodrive 1`), reduced by reduce.py `--causes`, whose snapshots keep the views
    /// and not their inputs, so nothing says what those are (#4733).
    const RUNNING_CAUSES: &[u8] = include_bytes!("../testdata/agtrace-causes-running-ios27.2.ag-trace");

    #[test]
    fn a_running_apps_state_is_a_dynamic_property_though_nothing_describes_it() {
        let s = summarize_at(Cursor::new(RUNNING_CAUSES), None, 3).expect("summary");
        let counts = |name: &str| {
            let v = s.views.iter().find(|v| v.name == name).unwrap_or_else(|| panic!("{name}: {:?}", s.views));
            (v.by_cause.clone().unwrap_or_default().into_iter().collect::<Vec<_>>(), v.updates)
        };
        // As in the whole trace, whose last snapshots do describe the inputs, and `_printChanges`.
        for (name, cause) in [
            ("RootView", "dynamic_property"),
            ("PublishedLabel", "dynamic_property"),
            ("ObservedLabel", "observation"),
            ("CounterLabel", "parent"),
            ("Rows", "parent"),
            ("PulseDot", "parent"),
        ] {
            let (causes, updates) = counts(name);
            assert_eq!(causes, [(cause.to_owned(), updates)], "{name}");
        }
        assert_eq!(counts("RootView").1, 8);
    }

    #[test]
    fn an_idle_level_3_window_has_zero_skips_not_none() {
        let s = summarize_at(Cursor::new(small()), None, 3).expect("summary");
        assert_eq!(s.skips, Some(0));
        assert!(s.views.iter().all(|v| v.skips == Some(0)));
        let none = summarize_at(Cursor::new(small()), Some((20.0, 21.0)), 3).expect("summary");
        assert_eq!((none.skips, none.views.len()), (Some(0), 0));
        assert_eq!(summarize_at(Cursor::new(small()), None, 1).expect("summary").skips, None);
        assert_eq!(summarize(Cursor::new(Vec::new()), None).expect("empty"), Summary::default());
    }

    #[test]
    fn a_view_that_was_only_skipped_has_a_row_and_a_level_1_trace_has_no_skips() {
        let mut t = Vec::new();
        ev(&mut t, NODE_ADDED, None, &[(3, 100), (5, 1)]);
        ev(&mut t, INDIRECT_ADDED, None, &[(3, 9), (5, 100)]);
        ev(&mut t, NODE_ADDED, None, &[(3, 200), (5, 2)]);
        for at in [1.0, 2.0] {
            ev(&mut t, BEGIN_NODE_UPDATE, Some(at), &[(3, 100)]);
            ev(&mut t, END_NODE_UPDATE, Some(at + 0.001), &[(3, 100)]);
        }
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<Root>, MainThreadFlags>");
        ty(&mut t, 2, "StaticBody<ViewBodyAccessor<Quiet>, MainThreadFlags>");
        let level1 = summarize(Cursor::new(t.clone()), None).expect("summary");
        assert_eq!((level1.skips, level1.views.len(), level1.views[0].skips), (None, 1, None));
        assert!(level1.views[0].causes.is_empty());
        // The same evaluations traced at level 3 (a write nobody read, to make it so).
        let mut t3 = Vec::new();
        ev(&mut t3, INPUT_WRITTEN, None, &[(3, 7), (4, 1), (5, 1)]);
        t3.extend_from_slice(&t);
        let s = summarize_at(Cursor::new(t3), None, 3).expect("summary");
        let quiet = s.views.iter().find(|v| v.name == "Quiet").expect("a row for what was skipped");
        assert_eq!((quiet.updates, quiet.skips, quiet.instances), (0, Some(2), 0));
        assert_eq!(s.skips, Some(2));
    }

    /// #3283: a running app's views were all made before the trace, so only the snapshots link them.
    #[test]
    fn skips_of_views_made_before_the_trace_are_read_from_its_snapshots() {
        let field = |out: &mut Vec<u8>, number: u64, bytes: &[u8]| {
            put_varint(out, number << 3 | 2);
            put_varint(out, bytes.len() as u64);
            out.extend_from_slice(bytes);
        };
        let one = |v: u64| {
            let mut out = Vec::new();
            put_varint(&mut out, 1 << 3);
            put_varint(&mut out, v);
            out
        };
        let node = |id: u64, kind: u64, inputs: &[u64]| {
            let (mut entry, mut detail) = (one(id), one(kind));
            inputs.iter().for_each(|i| field(&mut detail, 3, &one(*i)));
            field(&mut entry, 2, &detail);
            entry
        };
        let indirect = |id: u64, source: u64| {
            let mut entry = one(id);
            field(&mut entry, 3, &one(source));
            entry
        };
        let subgraph = |out: &mut Vec<u8>, nodes: &[Vec<u8>]| {
            let mut snap = one(9);
            nodes.iter().for_each(|n| field(&mut snap, 6, n));
            field(out, 2, &snap);
        };
        let root = |t: &mut Vec<u8>, at: f64, writes: &[u64]| {
            ev(t, BEGIN_NODE_UPDATE, Some(at), &[(3, 100)]);
            writes.iter().for_each(|child| ev(t, INPUT_WRITTEN, None, &[(3, *child), (4, 7), (5, 1)]));
            ev(t, END_NODE_UPDATE, Some(at + 0.001), &[(3, 100)]);
        };
        let mut t = Vec::new();
        root(&mut t, 1.0, &[300]);
        root(&mut t, 2.0, &[]);
        // `Gone` is torn down: the later evaluations don't skip it.
        subgraph(&mut t, &[node(400, 4, &[401]), indirect(401, 100)]);
        root(&mut t, 3.0, &[300]);
        // `Quiet` reads `Root` through two indirect attributes, `Label` by its second input.
        subgraph(
            &mut t,
            &[
                node(100, 1, &[55]),
                node(200, 2, &[201]),
                indirect(201, 203),
                indirect(203, 100),
                node(300, 3, &[55, 301]),
                indirect(301, 100),
                node(55, 9, &[]),
            ],
        );
        for (id, name) in [(1, "Root"), (2, "Quiet"), (3, "Label"), (4, "Gone")] {
            ty(&mut t, id, &format!("StaticBody<ViewBodyAccessor<{name}>, MainThreadFlags>"));
        }
        ty(&mut t, 9, "Other");
        let s = summarize_at(Cursor::new(t), None, 3).expect("summary");
        let skips = |name: &str| s.views.iter().find(|v| v.name == name).map(|v| v.skips.unwrap_or_default());
        assert_eq!([skips("Root"), skips("Quiet"), skips("Label"), skips("Gone")], [Some(0), Some(3), Some(1), Some(2)]);
    }

    #[test]
    fn a_window_keeps_the_updates_that_began_inside_it() {
        let s = summarize(Cursor::new(small()), Some((10.015, 11.0))).expect("summary");
        assert_eq!((s.updates, s.passes), (1, 1));
        assert_eq!(s.views.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["Inner<Text>"]);
        // The file's own span is reported whatever the window.
        assert_eq!((s.first_s, s.last_s), (Some(10.0), Some(10.021)));
        let none = summarize(Cursor::new(small()), Some((20.0, 21.0))).expect("summary");
        assert_eq!((none.updates, none.passes, none.views.len()), (0, 0, 0));
    }

    #[test]
    fn a_file_cut_inside_a_record_is_read_to_its_last_whole_record() {
        let whole = small();
        for cut in [whole.len() - 1, whole.len() - 30, 5, 1] {
            let s = summarize(Cursor::new(&whole[..cut]), None).expect("summary");
            assert!(s.truncated, "cut at {cut}");
        }
        // Cut before the types: the events are read, nothing is named.
        let types_at = whole.len() - 3 * 60;
        let s = summarize(Cursor::new(&whole[..types_at]), None).expect("summary");
        assert!(s.events > 0 && s.updates <= 3);
        let empty = summarize(Cursor::new(Vec::new()), None).expect("empty");
        assert_eq!(empty, Summary::default());
    }

    #[test]
    fn something_else_is_refused() {
        for bytes in [&b"<?xml version=\"1.0\"?>"[..], &[0x08, 0x01][..], &[0x0a, 0xff, 0xff, 0xff, 0xff, 0x7f][..]] {
            let e = summarize(Cursor::new(bytes), None).expect_err("not a trace");
            assert_eq!(e.kind(), io::ErrorKind::InvalidData);
            assert!(e.to_string().contains("not an AttributeGraph trace"), "{e}");
        }
    }

    #[test]
    fn an_end_without_its_begin_and_interleaved_updates_are_tolerated() {
        let mut t = Vec::new();
        ev(&mut t, NODE_ADDED, None, &[(3, 1), (5, 1)]);
        ev(&mut t, NODE_ADDED, None, &[(3, 2), (5, 1)]);
        ev(&mut t, END_NODE_UPDATE, Some(1.0), &[(3, 1)]);
        ev(&mut t, END_SUBGRAPH_UPDATE, Some(1.0), &[(3, 5)]);
        // Two threads: 1 begins, 2 begins, 1 ends, 2 ends.
        ev(&mut t, BEGIN_NODE_UPDATE, Some(2.0), &[(3, 1)]);
        ev(&mut t, BEGIN_NODE_UPDATE, Some(2.001), &[(3, 2)]);
        ev(&mut t, END_NODE_UPDATE, Some(2.002), &[(3, 1)]);
        ev(&mut t, END_NODE_UPDATE, Some(2.004), &[(3, 2)]);
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<V>, MainThreadFlags>");
        let s = summarize(Cursor::new(t), None).expect("summary");
        assert_eq!((s.updates, s.passes), (2, 2));
        assert_eq!((s.views[0].name.as_str(), s.views[0].updates, s.views[0].instances), ("V", 2, 2));
        assert!(approx(s.views[0].total_ms, 5.0), "{}", s.views[0].total_ms);
    }

    #[test]
    fn the_sample_apps_trace_matches_the_apps_own_counts() {
        let s = summarize(Cursor::new(SAMPLE), None).expect("summary");
        assert!(!s.truncated);
        let count = |name: &str| s.views.iter().find(|v| v.name == name).map(|v| v.updates);
        for (name, updates) in SAMPLE_COUNTS {
            assert_eq!(count(name), Some(*updates), "{name}");
        }
        assert_eq!(s.updates, s.views.iter().map(|v| v.updates).sum::<u64>());
        assert_eq!(s.passes as usize, s.timeline.len());
        assert!(s.update_ms > 0.0 && s.update_ms <= s.views.iter().map(|v| v.total_ms).sum::<f64>() + 1e-6);
        // Framework views are rows too, by their generic names.
        assert!(count("Button<Text>").is_some(), "{:?}", s.views.iter().map(|v| &v.name).collect::<Vec<_>>());
    }

    /// A trace the tracing helper started and stopped in the running sample app (3 s; the same
    /// simulator), reduced the same way: its snapshots keep only their body nodes (58 KB of 564 KB).
    const WINDOW: &[u8] = include_bytes!("../testdata/agtrace-updates-sample-window-ios27.2.ag-trace");

    /// Two of the app's own reports inside that trace, on the trace's clock, and what the app
    /// counted between them.
    const WINDOW_SPAN: (f64, f64) = (715_265.470_924_083, 715_267.470_989_083);
    const WINDOW_COUNTS: &[(&str, u64)] = &[
        ("CounterLabel", 8),
        ("EighthLabel", 1),
        ("ObservedLabel", 2),
        ("PublishedLabel", 4),
        ("PulseDot", 120),
        ("RootView", 8),
        ("Row", 8),
        ("Rows", 2),
    ];

    #[test]
    fn a_trace_started_in_a_running_app_names_the_views_made_before_it() {
        let s = summarize(Cursor::new(WINDOW), Some(WINDOW_SPAN)).expect("summary");
        let count = |name: &str| s.views.iter().find(|v| v.name == name).map(|v| v.updates);
        for (name, updates) in WINDOW_COUNTS {
            assert_eq!(count(name), Some(*updates), "{name}");
        }
        // Views that didn't re-evaluate in the window have no row.
        assert_eq!((count("Spinner"), count("StaticHeader")), (None, None));
        // The animated dot's pass every frame (60 Hz, 2 s), and the list's cells, which are view
        // graphs of their own with their own passes.
        assert_eq!(s.passes, 152);
        assert_eq!(s.timeline.iter().map(|p| u64::from(p.updates)).sum::<u64>(), s.updates);
        let whole = summarize(Cursor::new(WINDOW), None).expect("summary");
        assert!(whole.updates > s.updates && whole.first_s < Some(WINDOW_SPAN.0) && whole.last_s > Some(WINDOW_SPAN.1));
        // The graph's passes hold the bodies' outermost time: 20.0 ms of passes, 4.2 ms of it in
        // bodies, 1 % of the 2 s, in an app that is all SwiftUI (so a small share is not UIKit).
        assert!(
            (s.graph_ms - 20.002).abs() < 0.01 && (s.update_ms - 4.226).abs() < 0.01,
            "graph {} ms, bodies {} ms",
            s.graph_ms,
            s.update_ms
        );
        assert!((whole.graph_ms - 31.759).abs() < 0.01, "{}", whole.graph_ms);
    }

    fn snap(out: &mut Vec<u8>, nodes: &[(u64, u64)]) {
        let mut snap = Vec::new();
        put_varint(&mut snap, 1 << 3);
        put_varint(&mut snap, 9);
        for (node, kind) in nodes {
            let mut detail = Vec::new();
            // The type is not always the detail's first field.
            put_varint(&mut detail, 9 << 3);
            put_varint(&mut detail, 1);
            put_varint(&mut detail, 1 << 3);
            put_varint(&mut detail, *kind);
            let mut entry = Vec::new();
            put_varint(&mut entry, 1 << 3);
            put_varint(&mut entry, *node);
            put_varint(&mut entry, 2 << 3 | 2);
            put_varint(&mut entry, detail.len() as u64);
            entry.extend_from_slice(&detail);
            put_varint(&mut snap, 6 << 3 | 2);
            put_varint(&mut snap, entry.len() as u64);
            snap.extend_from_slice(&entry);
        }
        record(out, 2, &snap);
    }

    #[test]
    fn a_later_snapshot_names_a_node_made_before_the_trace() {
        let mut t = Vec::new();
        ty(&mut t, 1, "StaticBody<ViewBodyAccessor<Old>, MainThreadFlags>");
        ty(&mut t, 2, "StaticBody<ViewBodyAccessor<New>, MainThreadFlags>");
        ty(&mut t, 3, "LayoutComputer");
        // 100 and 300 were made before the trace; 100 is torn down (a snapshot), then its id is
        // reused by a node the trace sees added; 400's id was reused with no snapshot in between.
        for node in [100, 300, 400] {
            ev(&mut t, BEGIN_NODE_UPDATE, Some(5.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(5.001), &[(3, node)]);
        }
        snap(&mut t, &[(100, 1)]);
        ev(&mut t, NODE_ADDED, None, &[(3, 100), (5, 2)]);
        ev(&mut t, NODE_ADDED, None, &[(3, 400), (5, 2)]);
        for node in [100, 400] {
            ev(&mut t, BEGIN_NODE_UPDATE, Some(6.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(6.001), &[(3, node)]);
        }
        // The snapshot at the trace's end: 100 and 400 are the new nodes by now.
        snap(&mut t, &[(100, 2), (300, 3), (400, 2)]);
        let s = summarize(Cursor::new(t), None).expect("summary");
        // Old: 100's first update. New: 100's and 400's second. 400's first is of a node the
        // trace can't name, and is left out rather than counted as New.
        assert_eq!(s.views.iter().map(|v| (v.name.as_str(), v.updates)).collect::<Vec<_>>(), [("New", 2), ("Old", 1)]);
    }

    /// The module list the tracer wrote for the sample app (debug build) on an iOS 27.2 simulator,
    /// at the `stop` of a `ui_updates` window (2026-12-05). It has no `framework` line: SwiftUI's
    /// `RootView`s are nested types (`TabItem.RootView` and others), so none has the app's full
    /// name. And it lists `__C WritingOptions`, the imported `JSONSerialization.WritingOptions`.
    const SAMPLE_MODULES: &str = include_str!("../testdata/agtrace-updates-sample-ios27.2.modules");

    #[test]
    fn the_apps_modules_split_its_root_view_from_swiftuis() {
        let modules = Modules::parse(SAMPLE_MODULES).expect("a module list");
        let s = summarize_with(Cursor::new(SAMPLE), None, 1, Some(&modules)).expect("summary");
        assert!(s.modules);
        let rows =
            |name: &str| s.views.iter().filter(|v| v.name == name).map(|v| (v.module.as_deref(), v.app, v.updates)).collect::<Vec<_>>();
        // The app counted 8; SwiftUI's own `RootView` is the ninth, a row of its own now. The list
        // names no framework type of that name (SwiftUI's is nested), so its module is unknown.
        assert_eq!(rows("RootView"), [(Some("UpdatesSample"), Some(true), 8), (None, Some(false), 1)]);
        // The Clang importer's types are not the app's.
        assert_eq!((modules.app_module("WritingOptions"), modules.app_module("Probe")), (None, Some("UpdatesSample")));
        for (name, updates) in SAMPLE_COUNTS.iter().filter(|(n, _)| *n != "RootView") {
            assert_eq!(rows(name), [(Some("UpdatesSample"), Some(true), *updates)], "{name}");
        }
        // SwiftUI's views are the framework's, with no module of the app's.
        assert_eq!(rows("Button<Text>").first().map(|r| (r.0, r.1)), Some((None, Some(false))));
        assert!(s.views.iter().all(|v| v.app.is_some()));
        // The totals don't change with the rows.
        let plain = summarize(Cursor::new(SAMPLE), None).expect("summary");
        assert_eq!((plain.updates, plain.passes, plain.modules), (s.updates, s.passes, false));
        assert!(plain.views.iter().all(|v| v.module.is_none() && v.app.is_none()));
        assert_eq!(s.views.len(), plain.views.len() + 1);
    }

    #[test]
    fn a_name_both_declare_is_no_evidence_so_the_rows_dont_swap() {
        let mut t = Vec::new();
        for (node, kind) in [(1, 1), (2, 2)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (5, kind)]);
            ev(&mut t, BEGIN_NODE_UPDATE, Some(1.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(1.001), &[(3, node)]);
        }
        let typed = |out: &mut Vec<u8>, id: u64, name: &str, value: &str| {
            let mut p = Vec::new();
            for (field, text) in [(2u64, name), (3, value)] {
                put_varint(&mut p, field << 3 | 2);
                put_varint(&mut p, text.len() as u64);
                p.extend_from_slice(text.as_bytes());
            }
            put_varint(&mut p, 1 << 3);
            put_varint(&mut p, id);
            record(out, 3, &p);
        };
        // The app and SwiftUI both declare `Row` and `Label`. SwiftUI's `Label` body mentions
        // `Row`; the app's returns only SwiftUI types. `Row` is declared by both, so it says
        // nothing: one row, the app's, not two rows with the owners swapped.
        typed(&mut t, 1, "StaticBody<ViewBodyAccessor<Label>, MainThreadFlags>", "ModifiedContent<Row, Padding>");
        typed(&mut t, 2, "StaticBody<ViewBodyAccessor<Label>, MainThreadFlags>", "Text");
        let m = Modules::parse("1\napp\tApp\tRow\napp\tApp\tLabel\nframework\tSwiftUI\tRow\nframework\tSwiftUI\tLabel\n").expect("list");
        let s = summarize_with(Cursor::new(t), None, 1, Some(&m)).expect("summary");
        let rows: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.module.as_deref(), v.app, v.updates)).collect();
        assert_eq!(rows, [("Label", Some("App"), Some(true), 2)]);
    }

    #[test]
    fn an_unlisted_framework_type_of_the_apps_name_splits_only_by_its_whole_name() {
        let mut t = Vec::new();
        for (node, kind) in [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (5, kind)]);
            ev(&mut t, BEGIN_NODE_UPDATE, Some(1.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(1.001), &[(3, node)]);
        }
        let typed = |out: &mut Vec<u8>, id: u64, name: &str, value: &str| {
            let mut p = Vec::new();
            for (field, text) in [(2u64, name), (3, value)] {
                put_varint(&mut p, field << 3 | 2);
                put_varint(&mut p, text.len() as u64);
                p.extend_from_slice(text.as_bytes());
            }
            put_varint(&mut p, 1 << 3);
            put_varint(&mut p, id);
            record(out, 3, &p);
        };
        // `Root`: the app's body returns its `Header`; a framework's nested `Root`, which the list
        // doesn't name, returns its own types: two rows. `Card<…>`: one generic type of the app's,
        // two instances returning different values (one with the app's `Header`): one type, so it
        // isn't split even though one value names an app type and the other doesn't.
        typed(&mut t, 1, "StaticBody<ViewBodyAccessor<Root>, MainThreadFlags>", "VStack<Header>");
        typed(&mut t, 2, "StaticBody<ViewBodyAccessor<Root>, MainThreadFlags>", "ModifiedContent<Content, Padding>");
        typed(&mut t, 3, "StaticBody<ViewBodyAccessor<Card<Header>>, MainThreadFlags>", "VStack<Header>");
        typed(&mut t, 4, "StaticBody<ViewBodyAccessor<Card<Text>>, MainThreadFlags>", "VStack<Text>");
        typed(&mut t, 5, "StaticBody<ViewBodyAccessor<Header>, MainThreadFlags>", "Text");
        let m = Modules::parse("1\napp\tApp\tRoot\napp\tApp\tCard\napp\tApp\tHeader\n").expect("list");
        let s = summarize_with(Cursor::new(t), None, 1, Some(&m)).expect("summary");
        let mut rows: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.module.as_deref(), v.app, v.updates)).collect();
        rows.sort_unstable();
        assert_eq!(
            rows,
            [
                ("Card<Header>", Some("App"), Some(true), 1),
                ("Card<Text>", Some("App"), Some(true), 1),
                ("Header", Some("App"), Some(true), 1),
                ("Root", None, Some(false), 1),
                ("Root", Some("App"), Some(true), 1),
            ]
        );
    }

    #[test]
    fn reads_a_module_list_and_refuses_another_version() {
        let m = Modules::parse(
            "1\napp\tA\tRow\napp\tA\tOuter.Inner\nframework\tSwiftUI\tRow\nbogus line\napp\t\tX\nother\tB\tY\napp\t__C\tZ\n",
        )
        .expect("version 1");
        assert_eq!(
            (m.app_module("Row<Text>"), m.app_module("Outer.Inner"), m.app_module("X"), m.app_module("Y"), m.app_module("Z")),
            (Some("A"), Some("A"), None, None, None)
        );
        assert!(m.shared("Row") && !m.shared("Outer.Inner"));
        assert_eq!((Modules::parse("2\napp\tA\tRow\n"), Modules::parse("")), (None, None));
        assert_eq!(Modules::parse("1\n"), Some(Modules::default()));
    }

    #[test]
    fn a_name_the_rule_cant_tell_apart_stays_one_row_and_static_and_dynamic_bodies_of_one_view_are_one() {
        let mut t = Vec::new();
        for (node, kind) in [(1, 1), (2, 2), (3, 3), (4, 4)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (5, kind)]);
            ev(&mut t, BEGIN_NODE_UPDATE, Some(1.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(1.001), &[(3, node)]);
        }
        let typed = |out: &mut Vec<u8>, id: u64, name: &str, value: &str| {
            let mut p = Vec::new();
            for (field, text) in [(2u64, name), (3, value)] {
                put_varint(&mut p, field << 3 | 2);
                put_varint(&mut p, text.len() as u64);
                p.extend_from_slice(text.as_bytes());
            }
            put_varint(&mut p, 1 << 3);
            put_varint(&mut p, id);
            record(out, 3, &p);
        };
        // `Card`: the app's, a static and a dynamic body, one row. `Shared`: the app and SwiftUI
        // both declare it, and neither body names an app type: one row, the app's.
        typed(&mut t, 1, "StaticBody<ViewBodyAccessor<Card>, MainThreadFlags>", "Text");
        typed(&mut t, 2, "DynamicBody<ViewBodyAccessor<Card>, MainThreadFlags>", "Text");
        typed(&mut t, 3, "StaticBody<ViewBodyAccessor<Shared>, MainThreadFlags>", "Text");
        typed(&mut t, 4, "StaticBody<ViewBodyAccessor<Shared>, MainThreadFlags>", "EmptyView");
        let m = Modules::parse("1\napp\tApp\tCard\napp\tApp\tShared\nframework\tSwiftUI\tShared\n").expect("list");
        let s = summarize_with(Cursor::new(t), None, 1, Some(&m)).expect("summary");
        let rows: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.module.as_deref(), v.app, v.updates, v.instances)).collect();
        assert_eq!(rows, [("Card", Some("App"), Some(true), 2, 2), ("Shared", Some("App"), Some(true), 2, 2)]);
    }

    #[test]
    fn two_app_types_of_one_name_are_not_split() {
        let mut t = Vec::new();
        for (node, kind) in [(1, 1), (2, 2), (3, 3)] {
            ev(&mut t, NODE_ADDED, None, &[(3, node), (5, kind)]);
            ev(&mut t, BEGIN_NODE_UPDATE, Some(1.0), &[(3, node)]);
            ev(&mut t, END_NODE_UPDATE, Some(1.001), &[(3, node)]);
        }
        let typed = |out: &mut Vec<u8>, id: u64, name: &str, value: &str| {
            let mut p = Vec::new();
            for (field, text) in [(2u64, name), (3, value)] {
                put_varint(&mut p, field << 3 | 2);
                put_varint(&mut p, text.len() as u64);
                p.extend_from_slice(text.as_bytes());
            }
            put_varint(&mut p, 1 << 3);
            put_varint(&mut p, id);
            record(out, 3, &p);
        };
        // `private struct Badge` in two files: one returns the app's `Icon`, one a `Text`.
        typed(&mut t, 1, "StaticBody<ViewBodyAccessor<Badge>, MainThreadFlags>", "HStack<Icon>");
        typed(&mut t, 2, "StaticBody<ViewBodyAccessor<Badge>, MainThreadFlags>", "Text");
        typed(&mut t, 3, "StaticBody<ViewBodyAccessor<Icon>, MainThreadFlags>", "Image");
        let m = Modules::parse("1\napp\tApp\tBadge\napp\tApp\tBadge\napp\tApp\tIcon\n").expect("list");
        let s = summarize_with(Cursor::new(t), None, 1, Some(&m)).expect("summary");
        let rows: Vec<_> = s.views.iter().map(|v| (v.name.as_str(), v.module.as_deref(), v.app, v.updates)).collect();
        assert_eq!(rows, [("Badge", Some("App"), Some(true), 2), ("Icon", Some("App"), Some(true), 1)]);
    }

    /// (view, body evaluations) the app counted itself up to the fixture's cut, 2.05 s after launch
    /// with `-autodrive 1 -rows 30`. `RootView` is one more than the app's 8: SwiftUI has a view of
    /// that name too, and type names carry no module.
    const SAMPLE_COUNTS: &[(&str, u64)] = &[
        ("CounterLabel", 8),
        ("EighthLabel", 1),
        ("ObservedLabel", 2),
        ("PublishedLabel", 4),
        ("PulseDot", 126),
        ("RootView", 9),
        ("Row", 40),
        ("Rows", 2),
        ("Spinner", 3),
        ("StaticHeader", 1),
    ];
}
