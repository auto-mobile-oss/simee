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
//! - field 2, a snapshot of a subgraph: `6` each of its nodes (`1` the node, `2` {`1` its type}).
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
//! Type names carry no module, so two types with one name (the app's `RootView` and SwiftUI's
//! own) are one row.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};

/// The largest record read. A subgraph snapshot of a large app was 40 KB; a length beyond this is
/// not a trace.
const MAX_RECORD: u64 = 64 << 20;

const BEGIN_SUBGRAPH_UPDATE: u64 = 3;
const END_SUBGRAPH_UPDATE: u64 = 4;
const BEGIN_NODE_UPDATE: u64 = 7;
const END_NODE_UPDATE: u64 = 8;
const NODE_ADDED: u64 = 39;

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
    /// What set the updates off, most frequent first, where the source reports it (an Instruments
    /// export does; a trace file does not).
    pub causes: Vec<String>,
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
    /// Most updates first, then by name.
    pub views: Vec<View>,
    /// One entry per pass, in order.
    pub timeline: Vec<Pass>,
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
    a5: u64,
}

fn event(payload: &[u8]) -> Event {
    let mut e = Event::default();
    for (number, field) in fields(payload) {
        match (number, field) {
            (1, Field::Varint(v)) => e.kind = v,
            (2, Field::Double(v)) => e.t_s = Some(v),
            (3, Field::Varint(v)) => e.a3 = v,
            (5, Field::Varint(v)) => e.a5 = v,
            _ => {}
        }
    }
    e
}

/// Calls `each(node, type)` for every node in a subgraph snapshot.
fn snapshot(payload: &[u8], mut each: impl FnMut(u64, u64)) {
    for (number, field) in fields(payload) {
        let (6, Field::Bytes(entry)) = (number, field) else { continue };
        let (mut node, mut kind) = (None, None);
        for (number, field) in fields(entry) {
            match (number, field) {
                (1, Field::Varint(v)) => node = Some(v),
                (2, Field::Bytes(detail)) => {
                    kind = fields(detail).find_map(|(n, f)| if let (1, Field::Varint(v)) = (n, f) { Some(v) } else { None });
                }
                _ => {}
            }
        }
        if let (Some(node), Some(kind)) = (node, kind) {
            each(node, kind);
        }
    }
}

/// What the first pass over a trace learns.
struct Names {
    /// The ids of the node types that are view or modifier bodies, with the view's name.
    bodies: HashMap<u64, String>,
    /// The type of each node made before the trace began: from the first snapshot that holds it,
    /// unless the trace added a node of that id first (ids are reused; that snapshot then
    /// describes the newer node).
    earlier: HashMap<u64, u64>,
}

fn names<R: Read>(reader: R) -> io::Result<Names> {
    let mut records = Records::new(reader);
    let mut bodies = HashMap::new();
    let mut earlier = HashMap::new();
    let mut added = HashSet::new();
    while let Some(number) = records.next()? {
        if number == 1 {
            let e = event(&records.payload);
            if e.kind == NODE_ADDED {
                added.insert(e.a3);
            }
            continue;
        }
        if number == 2 {
            snapshot(&records.payload, |node, kind| {
                if !added.contains(&node) {
                    earlier.entry(node).or_insert(kind);
                }
            });
            continue;
        }
        let (mut id, mut name) = (None, None);
        for (number, field) in fields(&records.payload) {
            match (number, field) {
                (1, Field::Varint(v)) => id = Some(v),
                (2, Field::Bytes(b)) if name.is_none() => name = std::str::from_utf8(b).ok(),
                _ => {}
            }
        }
        if let (Some(id), Some(view)) = (id, name.and_then(body_of)) {
            bodies.insert(id, view.to_owned());
        }
    }
    Ok(Names { bodies, earlier })
}

/// A node update that has begun.
struct Open {
    node: u64,
    began_s: f64,
    /// The body type, when the node is a body.
    body: Option<u64>,
    /// The update began inside the window.
    counted: bool,
}

#[derive(Default)]
struct Totals {
    updates: u64,
    seconds: f64,
    nodes: HashSet<u64>,
}

/// Reads a trace and sums the body evaluations that began inside `window` (`[from, to]` on the
/// trace's clock, seconds; `None`: the whole file). The file may still be growing: reading stops
/// at its last complete record.
pub fn summarize<R: Read + Seek>(mut reader: R, window: Option<(f64, f64)>) -> io::Result<Summary> {
    let Names { bodies, earlier } = names(&mut reader)?;
    reader.seek(SeekFrom::Start(0))?;
    let inside = |t: f64| window.is_none_or(|(from, to)| t >= from && t <= to);

    let mut records = Records::new(reader);
    let mut summary = Summary::default();
    let mut node_type: HashMap<u64, u64> = HashMap::new();
    let mut open: Vec<Open> = Vec::new();
    let mut open_bodies = 0usize;
    let mut subgraph_depth = 0usize;
    let mut pass: Option<Pass> = None;
    let mut by_type: HashMap<u64, Totals> = HashMap::new();
    let mut clock = 0f64;

    while let Some(number) = records.next()? {
        if number != 1 {
            continue;
        }
        let e = event(&records.payload);
        summary.events += 1;
        if let Some(t) = e.t_s {
            summary.first_s.get_or_insert(t);
            summary.last_s = Some(t);
            clock = t;
        }
        match e.kind {
            NODE_ADDED => {
                node_type.insert(e.a3, e.a5);
            }
            BEGIN_SUBGRAPH_UPDATE => {
                if subgraph_depth == 0 {
                    pass = Some(Pass { t_s: clock, updates: 0, update_ms: 0.0 });
                }
                subgraph_depth += 1;
            }
            END_SUBGRAPH_UPDATE => {
                subgraph_depth = subgraph_depth.saturating_sub(1);
                if subgraph_depth == 0
                    && let Some(done) = pass.take().filter(|p| p.updates > 0)
                {
                    summary.timeline.push(done);
                }
            }
            BEGIN_NODE_UPDATE => {
                let body = node_type.get(&e.a3).or_else(|| earlier.get(&e.a3)).copied().filter(|t| bodies.contains_key(t));
                open_bodies += usize::from(body.is_some());
                open.push(Open { node: e.a3, began_s: clock, body, counted: body.is_some() && inside(clock) });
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
                let seconds = (clock - done.began_s).max(0.0);
                let totals = by_type.entry(body).or_default();
                totals.updates += 1;
                totals.seconds += seconds;
                totals.nodes.insert(done.node);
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
                }
            }
            _ => {}
        }
    }
    summary.truncated = records.truncated;
    summary.passes = u32::try_from(summary.timeline.len()).unwrap_or(u32::MAX);

    // `StaticBody` and `DynamicBody` nodes of one view are one row.
    let mut by_name: HashMap<&str, View> = HashMap::new();
    for (id, totals) in &by_type {
        let Some(name) = bodies.get(id) else { continue };
        let view =
            by_name.entry(name).or_insert_with(|| View { name: name.clone(), updates: 0, total_ms: 0.0, instances: 0, causes: Vec::new() });
        view.updates += totals.updates;
        view.total_ms += totals.seconds * 1000.0;
        view.instances += u32::try_from(totals.nodes.len()).unwrap_or(u32::MAX);
    }
    summary.views = by_name.into_values().collect();
    summary.views.sort_by(|a, b| b.updates.cmp(&a.updates).then_with(|| a.name.cmp(&b.name)));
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
