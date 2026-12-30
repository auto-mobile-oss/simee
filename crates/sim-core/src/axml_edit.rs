//! A whole binary XML document (an APK's `AndroidManifest.xml`) read into nodes, changed, and written
//! back: what `apk_stamp` rewrites the template app's manifest with (#4050). [`crate::axml`] only reads
//! start elements and is what the checks use.
//!
//! What is written follows what the platform's reader needs: the names of attributes that have a
//! resource id come first in the string pool, in the order of the resource map, and an element's
//! attributes are sorted by that id.
//!
//! The document comes from an APK, so every offset and length in it is checked, and the strings it may
//! unpack to are bounded.

use std::collections::HashMap;
use std::rc::Rc;

use crate::axml::{RES_STRING_POOL, RES_XML, RES_XML_START_ELEMENT, TYPE_STRING, string, u16_at, u32_at};

const START_NAMESPACE: u16 = 0x0100;
const END_NAMESPACE: u16 = 0x0101;
const END_ELEMENT: u16 = 0x0103;
const RESOURCE_MAP: u16 = 0x0180;
/// No string, no comment.
const NONE: u32 = u32::MAX;

/// The largest document read. The template's manifest is 8 KB.
pub const MAX_DOCUMENT: usize = 1 << 20;
/// The most its strings may take together once read: pool entries can overlap, so a small document can
/// name one long string many times.
const MAX_STRINGS: usize = 8 << 20;
/// The longest string read, in bytes or UTF-16 units.
const MAX_TEXT: usize = 64 << 10;

/// The namespace of `android:` attributes.
pub const ANDROID: &str = "http://schemas.android.com/apk/res/android";

/// An attribute's typed value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Value {
    Text(Rc<str>),
    /// `Res_value`'s type and data: a number, a boolean, a color, a reference.
    Typed {
        kind: u8,
        data: u32,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attr {
    pub namespace: Option<Rc<str>>,
    pub name: Rc<str>,
    /// The attribute's resource id (`android:name` is 0x01010003), which the platform finds it by.
    pub id: Option<u32>,
    /// The source text, where the document keeps it.
    pub raw: Option<Rc<str>>,
    pub value: Value,
}

impl Attr {
    /// `android:<name>="<text>"`.
    pub fn android(name: &str, id: u32, text: &str) -> Attr {
        let text: Rc<str> = text.into();
        Attr { namespace: Some(ANDROID.into()), name: name.into(), id: Some(id), raw: Some(text.clone()), value: Value::Text(text) }
    }

    pub fn text(&self) -> Option<&str> {
        match &self.value {
            Value::Text(t) => Some(t),
            Value::Typed { .. } => None,
        }
    }

    pub fn set_text(&mut self, text: &str) {
        let text: Rc<str> = text.into();
        (self.raw, self.value) = (Some(text.clone()), Value::Text(text));
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Node {
    /// `start` false: the namespace's end.
    Namespace {
        start: bool,
        line: u32,
        prefix: Option<Rc<str>>,
        uri: Rc<str>,
    },
    Start {
        line: u32,
        namespace: Option<Rc<str>>,
        name: Rc<str>,
        attrs: Vec<Attr>,
    },
    End {
        line: u32,
        namespace: Option<Rc<str>>,
        name: Rc<str>,
    },
}

impl Node {
    /// The start element `name`'s attributes.
    pub fn start(&mut self, element: &str) -> Option<&mut Vec<Attr>> {
        match self {
            Node::Start { name, attrs, .. } if &**name == element => Some(attrs),
            _ => None,
        }
    }
}

/// The attribute `android:<name>`, or `name` in no namespace.
pub fn attr<'a>(attrs: &'a mut [Attr], android: bool, name: &str) -> Option<&'a mut Attr> {
    attrs.iter_mut().find(|a| a.namespace.is_some() == android && &*a.name == name)
}

/// The document's strings, each read once.
struct Strings<'a> {
    pool: &'a [u8],
    read: HashMap<u32, Rc<str>>,
    left: usize,
}

impl Strings<'_> {
    fn get(&mut self, index: u32) -> Option<Rc<str>> {
        if let Some(s) = self.read.get(&index) {
            return Some(s.clone());
        }
        let s: Rc<str> = string(self.pool, index, MAX_TEXT)?.into();
        self.left = self.left.checked_sub(s.len())?;
        self.read.insert(index, s.clone());
        Some(s)
    }

    /// `None` inside: the document says there is no string.
    fn optional(&mut self, index: u32) -> Option<Option<Rc<str>>> {
        if index == NONE { Some(None) } else { self.get(index).map(Some) }
    }
}

/// Reads the document `xml`.
pub fn read(xml: &[u8]) -> Result<Vec<Node>, String> {
    if xml.len() > MAX_DOCUMENT {
        return Err(format!("the binary XML is {} bytes; at most {MAX_DOCUMENT} are read", xml.len()));
    }
    if u16_at(xml, 0) != Some(RES_XML) {
        return Err("not binary XML".into());
    }
    let mut at = usize::from(u16_at(xml, 2).unwrap_or(0));
    let (mut strings, mut ids) = (Strings { pool: &[], read: HashMap::new(), left: MAX_STRINGS }, Vec::new());
    let (mut nodes, mut open) = (Vec::new(), Vec::new());
    while at < xml.len() {
        let damaged = || format!("damaged binary XML at byte {at}");
        let (kind, header) = u16_at(xml, at).zip(u16_at(xml, at + 2)).ok_or_else(damaged)?;
        let size = u32_at(xml, at + 4).and_then(|n| usize::try_from(n).ok()).filter(|n| *n >= 8).ok_or_else(damaged)?;
        let chunk = at.checked_add(size).and_then(|end| xml.get(at..end)).ok_or_else(damaged)?;
        match kind {
            RES_STRING_POOL if strings.pool.is_empty() => strings.pool = chunk,
            RESOURCE_MAP if ids.is_empty() => {
                ids = chunk
                    .get(usize::from(header)..)
                    .ok_or_else(damaged)?
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| u32::from_le_bytes(*c))
                    .collect();
            }
            START_NAMESPACE | END_NAMESPACE | RES_XML_START_ELEMENT | END_ELEMENT => {
                let node = read_node(kind, usize::from(header), chunk, &mut strings, &ids).ok_or_else(damaged)?;
                match &node {
                    Node::Start { name, .. } => open.push(name.clone()),
                    Node::End { name, .. } if open.pop().as_ref() != Some(name) => return Err(damaged()),
                    _ => {}
                }
                nodes.push(node);
            }
            // Text and anything newer would be lost, so it is refused.
            other => return Err(format!("binary XML with a chunk of type {other:#06x} at byte {at} can't be rewritten")),
        }
        at += size;
    }
    if !open.is_empty() {
        return Err("damaged binary XML: an element isn't closed".into());
    }
    Ok(nodes)
}

fn read_node(kind: u16, header: usize, chunk: &[u8], strings: &mut Strings<'_>, ids: &[u32]) -> Option<Node> {
    let line = u32_at(chunk, 8)?;
    let (a, b) = (u32_at(chunk, header)?, u32_at(chunk, header.checked_add(4)?)?);
    Some(match kind {
        START_NAMESPACE | END_NAMESPACE => {
            Node::Namespace { start: kind == START_NAMESPACE, line, prefix: strings.optional(a)?, uri: strings.get(b)? }
        }
        END_ELEMENT => Node::End { line, namespace: strings.optional(a)?, name: strings.get(b)? },
        _ => {
            let (first, size) = (usize::from(u16_at(chunk, header + 8)?), usize::from(u16_at(chunk, header + 10)?));
            let count = usize::from(u16_at(chunk, header + 12)?);
            if count > 0 && size < 20 {
                return None;
            }
            let attrs = (0..count)
                .map(|i| {
                    let at = header + first + i * size;
                    let key = u32_at(chunk, at + 4)?;
                    let (kind, data) = (*chunk.get(at + 15)?, u32_at(chunk, at + 16)?);
                    Some(Attr {
                        namespace: strings.optional(u32_at(chunk, at)?)?,
                        name: strings.get(key)?,
                        id: usize::try_from(key).ok().and_then(|k| ids.get(k)).copied().filter(|id| *id != 0),
                        raw: strings.optional(u32_at(chunk, at + 8)?)?,
                        value: if kind == TYPE_STRING { Value::Text(strings.get(data)?) } else { Value::Typed { kind, data } },
                    })
                })
                .collect::<Option<Vec<_>>>()?;
            Node::Start { line, namespace: strings.optional(a)?, name: strings.get(b)?, attrs }
        }
    })
}

/// The string pool being written: names with a resource id first.
#[derive(Default)]
struct Pool {
    strings: Vec<Rc<str>>,
    ids: Vec<u32>,
    names: HashMap<(Rc<str>, u32), u32>,
    plain: HashMap<Rc<str>, u32>,
}

impl Pool {
    fn index(&mut self, s: &Rc<str>) -> u32 {
        *self.plain.entry(s.clone()).or_insert_with(|| {
            self.strings.push(s.clone());
            self.strings.len() as u32 - 1
        })
    }

    fn optional(&mut self, s: Option<&Rc<str>>) -> u32 {
        s.map_or(NONE, |s| self.index(s))
    }

    fn name(&mut self, attr: &Attr) -> u32 {
        let known = attr.id.and_then(|id| self.names.get(&(attr.name.clone(), id)).copied());
        known.unwrap_or_else(|| self.index(&attr.name))
    }
}

fn words(out: &mut Vec<u8>, words: &[u32]) {
    words.iter().for_each(|w| out.extend(w.to_le_bytes()));
}

fn chunk(kind: u16, header: u16, body: &[u8]) -> Vec<u8> {
    let mut out = [kind.to_le_bytes(), header.to_le_bytes()].concat();
    words(&mut out, &[8 + body.len() as u32]);
    out.extend(body);
    out
}

/// Writes `nodes` as a document.
pub fn write(nodes: &[Node]) -> Vec<u8> {
    let mut pool = Pool::default();
    let mut named: Vec<(u32, &Rc<str>)> = nodes
        .iter()
        .filter_map(|n| if let Node::Start { attrs, .. } = n { Some(attrs) } else { None })
        .flatten()
        .filter_map(|a| Some((a.id?, &a.name)))
        .collect();
    named.sort();
    named.dedup();
    for (id, name) in named {
        pool.names.insert((name.clone(), id), pool.strings.len() as u32);
        pool.strings.push(name.clone());
        pool.ids.push(id);
    }
    let mut body = Vec::new();
    for node in nodes {
        let mut out = Vec::new();
        let kind = match node {
            Node::Namespace { start, line, prefix, uri } => {
                let (prefix, uri) = (pool.optional(prefix.as_ref()), pool.index(uri));
                words(&mut out, &[*line, NONE, prefix, uri]);
                if *start { START_NAMESPACE } else { END_NAMESPACE }
            }
            Node::End { line, namespace, name } => {
                let (namespace, name) = (pool.optional(namespace.as_ref()), pool.index(name));
                words(&mut out, &[*line, NONE, namespace, name]);
                END_ELEMENT
            }
            Node::Start { line, namespace, name, attrs } => {
                let (namespace, name) = (pool.optional(namespace.as_ref()), pool.index(name));
                words(&mut out, &[*line, NONE, namespace, name]);
                let mut sorted: Vec<&Attr> = attrs.iter().collect();
                // The platform walks an element's attributes in id order; the ones without an id come last.
                sorted.sort_by_key(|a| a.id.unwrap_or(u32::MAX));
                let place = |name: &str| sorted.iter().position(|a| a.namespace.is_none() && &*a.name == name).map_or(0, |i| i as u16 + 1);
                for h in [20, 20, attrs.len() as u16, place("id"), place("class"), place("style")] {
                    out.extend(h.to_le_bytes());
                }
                for a in sorted {
                    let (kind, data) = match &a.value {
                        Value::Text(t) => (TYPE_STRING, pool.index(t)),
                        Value::Typed { kind, data } => (*kind, *data),
                    };
                    let (namespace, name, raw) = (pool.optional(a.namespace.as_ref()), pool.name(a), pool.optional(a.raw.as_ref()));
                    words(&mut out, &[namespace, name, raw]);
                    out.extend([8, 0, 0, kind]);
                    words(&mut out, &[data]);
                }
                RES_XML_START_ELEMENT
            }
        };
        body.extend(chunk(kind, 16, &out));
    }
    let (mut data, mut offsets) = (Vec::new(), Vec::new());
    for s in &pool.strings {
        words(&mut offsets, &[data.len() as u32]);
        let units: Vec<u16> = s.encode_utf16().collect();
        if units.len() > 0x7fff {
            data.extend((0x8000 | (units.len() >> 16) as u16).to_le_bytes());
        }
        data.extend((units.len() as u16).to_le_bytes());
        units.iter().for_each(|u| data.extend(u.to_le_bytes()));
        data.extend([0, 0]);
    }
    data.resize(data.len().next_multiple_of(4), 0);
    let mut strings = Vec::new();
    words(&mut strings, &[pool.strings.len() as u32, 0, 0, 28 + offsets.len() as u32, 0]);
    strings.extend(offsets);
    strings.extend(data);
    let mut ids = Vec::new();
    words(&mut ids, &pool.ids);
    chunk(RES_XML, 8, &[chunk(RES_STRING_POOL, 28, &strings), chunk(RESOURCE_MAP, 8, &ids), body].concat())
}

/// The document as text, one element a line, for golden files: `aapt2 dump xmltree`'s facts without its
/// line numbers.
pub fn describe(nodes: &[Node]) -> String {
    let (mut out, mut depth) = (String::new(), 0usize);
    for node in nodes {
        match node {
            Node::Start { name, attrs, .. } => {
                out.push_str(&format!("{}{name}", "  ".repeat(depth)));
                for a in attrs {
                    let prefix = if a.namespace.is_some() { "android:" } else { "" };
                    let value = match &a.value {
                        Value::Text(t) => format!("{t:?}"),
                        Value::Typed { kind: 0x01, data } => format!("@{data:#010x}"),
                        Value::Typed { kind: 0x10, data } => data.to_string(),
                        Value::Typed { kind: 0x12, data } => (*data != 0).to_string(),
                        Value::Typed { data, .. } => format!("{data:#x}"),
                    };
                    out.push_str(&format!(" {prefix}{}={value}", a.name));
                }
                out.push('\n');
                depth += 1;
            }
            Node::End { .. } => depth = depth.saturating_sub(1),
            Node::Namespace { .. } => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::apk_stamp::testing::template_manifest;

    #[test]
    fn a_document_written_back_says_the_same() {
        let nodes = read(&template_manifest()).unwrap();
        let written = write(&nodes);
        assert_eq!(read(&written).unwrap(), nodes);
        assert_eq!(write(&nodes), written);
        // The reader the checks use sees it too.
        let provider = crate::axml::elements(&written).unwrap().map(Result::unwrap).find(|e| e.is("provider")).unwrap();
        assert!(provider.attr(true, "authorities").and_then(|a| a.text()).unwrap().ends_with(".prototype.share"));
    }

    #[test]
    fn names_with_an_id_lead_the_pool_and_attributes_are_in_id_order() {
        let mut nodes = read(&template_manifest()).unwrap();
        // Out of order on purpose: `value` (0x01010024) before `name` (0x01010003).
        let at = nodes.iter().position(|n| matches!(n, Node::Start { name, .. } if &**name == "meta-data")).unwrap();
        nodes[at].start("meta-data").unwrap().reverse();
        let Node::Start { attrs, .. } = &read(&write(&nodes)).unwrap()[at] else { panic!("an element") };
        assert_eq!(attrs.iter().map(|a| a.id.unwrap()).collect::<Vec<_>>(), [0x0101_0003, 0x0101_0024]);
    }

    #[test]
    fn a_long_string_and_every_script_survive() {
        let long = "x".repeat(40_000);
        let label = "Новости 新闻 \u{1f4f0}";
        let attrs = vec![Attr::android("label", 0x0101_0001, label), Attr::android("name", 0x0101_0003, &long)];
        let nodes = vec![
            Node::Start { line: 1, namespace: None, name: "a".into(), attrs },
            Node::End { line: 1, namespace: None, name: "a".into() },
        ];
        assert_eq!(read(&write(&nodes)).unwrap(), nodes);
    }

    #[test]
    fn a_damaged_document_is_an_error_and_never_a_panic() {
        let good = template_manifest();
        assert!(read(b"<manifest/>").unwrap_err().contains("not binary XML"));
        for cut in 0..good.len() {
            let _ = read(&good[..cut]);
        }
        assert!(read(&good[..good.len() - 40]).is_err(), "cut inside the last elements");
        // Every byte, on several threads: one took 24 s of this crate's 25 s on CI's build machine.
        let (good, threads) = (&good, 8);
        std::thread::scope(|scope| {
            for first in 0..threads {
                scope.spawn(move || {
                    for at in (first..good.len()).step_by(threads) {
                        for byte in [0x00, 0x7f, 0xff] {
                            let mut bad = good.clone();
                            bad[at] = byte;
                            if let Ok(nodes) = read(&bad) {
                                write(&nodes);
                            }
                        }
                    }
                });
            }
        });
    }

    #[test]
    fn overlapping_strings_cannot_unpack_without_bound() {
        // 1,000 pool entries that all name one 60,000 byte string, each used by an element.
        let (count, len) = (1000u32, 60_000u32);
        let mut pool = Vec::new();
        words(&mut pool, &[count, 0, 1 << 8, 28 + 4 * count, 0]);
        (0..count).for_each(|_| words(&mut pool, &[0]));
        // UTF-8: the lengths, two bytes each. 0x7fff is the most they say, so 32,767 bytes each.
        let len = len.min(0x7fff);
        pool.extend([0x80 | (len >> 8) as u8, len as u8, 0x80 | (len >> 8) as u8, len as u8]);
        pool.resize(pool.len() + len as usize + 1, b'x');
        pool.resize(pool.len().next_multiple_of(4), 0);
        let mut body = chunk(RES_STRING_POOL, 28, &pool);
        for i in 0..count {
            for kind in [RES_XML_START_ELEMENT, END_ELEMENT] {
                let mut out = Vec::new();
                words(&mut out, &[1, NONE, NONE, i]);
                out.extend([0; 12]);
                body.extend(chunk(kind, 16, &out));
            }
        }
        assert!(read(&chunk(RES_XML, 8, &body)).unwrap_err().contains("damaged"));
    }
}
