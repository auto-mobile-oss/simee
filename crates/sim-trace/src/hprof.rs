//! A class histogram of an hprof heap dump (what `am dumpheap` writes on Android, and a JVM's
//! `jcmd GC.heap_dump`): the instances and bytes of every class, read in one streaming pass with
//! no object graph, so a dump of any size is read in memory proportional to its classes and
//! strings. Retained sizes and dominators need the graph and are in [`analyze`] (`graph.rs`).
//!
//! The layout (ART's `art/runtime/hprof/hprof.cc`, the JVM's `HPROF` spec): a null-terminated
//! `JAVA PROFILE 1.0.x`, a `u4` identifier size, a `u8` time; then records `u1 tag, u4 time, u4
//! length, body`. `STRING` (0x01) names things, `LOAD_CLASS` (0x02) ties a class object to its
//! name, and `HEAP_DUMP_SEGMENT` (0x1C, or 0x0C) holds sub-records: `CLASS_DUMP` (0x20, with the
//! class's instance size), `INSTANCE_DUMP` (0x21), `OBJECT_ARRAY_DUMP` (0x22),
//! `PRIMITIVE_ARRAY_DUMP` (0x23), roots, and Android's `HEAP_DUMP_INFO` (0xFE) that switches the
//! `app`, `zygote` and `image` heaps.
//!
//! An instance counts as its class's instance size (object header included) when the dump has the
//! class; an array counts as its elements' bytes (header not included, the dump gives no size). ART's
//! stand-in for a class's static overhead, a byte array whose id is the class's with the low bit set, is
//! the class's bytes, not an array. A dump must end with `HEAP_DUMP_END`, which ART writes last: a file
//! that doesn't is truncated, or still being written.

use std::collections::HashMap;
use std::io::{self, BufRead, Read};

mod graph;
pub use graph::{Dominator, Leak, LeakKind, LeakPath, Options, PATH_STEPS, PathStep, Retained, RetainedClass, analyze};

/// What the file's first bytes say.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Header {
    /// `JAVA PROFILE 1.0.3` (ART) or `1.0.2` (the JVM).
    pub version: String,
    /// The size of an object id: 4 on ART, 8 on a 64-bit JVM.
    pub id_size: u32,
    /// When the dump was taken, milliseconds since the epoch.
    pub timestamp_ms: u64,
}

/// One class's row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClassRow {
    pub class: String,
    pub count: u64,
    pub bytes: u64,
}

/// One heap of the dump (`app`, `zygote`, `image`; `default` for a dump with no heap info).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeapRow {
    pub heap: String,
    pub nodes: u64,
    pub bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Histogram {
    pub header: Header,
    /// Most instances first, then most bytes, then name.
    pub classes: Vec<ClassRow>,
    pub nodes: u64,
    pub bytes: u64,
    pub heaps: Vec<HeapRow>,
}

/// The identifier size and the types a dump may hold: `(type, size)` for a field or element.
fn value_size(ty: u8, id_size: u64) -> Option<u64> {
    Some(match ty {
        2 => id_size,
        4 | 8 => 1,
        5 | 9 => 2,
        6 | 10 => 4,
        7 | 11 => 8,
        _ => return None,
    })
}

/// The name of a primitive array's type, as ART names its class.
fn primitive_array(ty: u8) -> &'static str {
    match ty {
        4 => "boolean[]",
        5 => "char[]",
        6 => "float[]",
        7 => "double[]",
        8 => "byte[]",
        9 => "short[]",
        10 => "int[]",
        _ => "long[]",
    }
}

/// A class name as people write it: ART's are already (`java.lang.String`, `byte[]`); a JVM's are
/// `java/lang/String`, `[B` and `[Ljava/lang/Object;`.
fn pretty(name: &str) -> String {
    let dims = name.chars().take_while(|c| *c == '[').count();
    if dims == 0 {
        return name.replace('/', ".");
    }
    let element = match &name[dims..] {
        "B" => "byte".to_owned(),
        "C" => "char".to_owned(),
        "D" => "double".to_owned(),
        "F" => "float".to_owned(),
        "I" => "int".to_owned(),
        "J" => "long".to_owned(),
        "S" => "short".to_owned(),
        "Z" => "boolean".to_owned(),
        other => other.strip_prefix('L').and_then(|c| c.strip_suffix(';')).unwrap_or(other).replace('/', "."),
    };
    format!("{element}{}", "[]".repeat(dims))
}

/// A reader that knows how far it has read, so a record's end is a position.
struct Reader<R> {
    inner: R,
    pos: u64,
}

impl<R: BufRead> Reader<R> {
    fn bytes<const N: usize>(&mut self) -> Result<[u8; N], String> {
        let mut buf = [0u8; N];
        self.inner.read_exact(&mut buf).map_err(|e| self.fail(e))?;
        self.pos += N as u64;
        Ok(buf)
    }

    fn fail(&self, e: io::Error) -> String {
        match e.kind() {
            io::ErrorKind::UnexpectedEof => format!("the dump ends at byte {}, inside a record (an incomplete dump?)", self.pos),
            _ => format!("reading the dump: {e}"),
        }
    }

    fn u8(&mut self) -> Result<u8, String> {
        Ok(self.bytes::<1>()?[0])
    }

    /// The next byte, or `None` at the end of the input (where a whole dump may end).
    fn next_u8(&mut self) -> Result<Option<u8>, String> {
        let mut b = [0u8; 1];
        loop {
            match self.inner.read(&mut b) {
                Ok(0) => return Ok(None),
                Ok(_) => {
                    self.pos += 1;
                    return Ok(Some(b[0]));
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(self.fail(e)),
            }
        }
    }

    fn u16(&mut self) -> Result<u16, String> {
        Ok(u16::from_be_bytes(self.bytes()?))
    }

    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.bytes()?))
    }

    fn id(&mut self, size: u64) -> Result<u64, String> {
        if size == 4 { Ok(u64::from(self.u32()?)) } else { Ok(u64::from_be_bytes(self.bytes()?)) }
    }

    fn read_into(&mut self, buf: &mut [u8]) -> Result<(), String> {
        self.inner.read_exact(buf).map_err(|e| self.fail(e))?;
        self.pos += buf.len() as u64;
        Ok(())
    }

    fn skip(&mut self, n: u64) -> Result<(), String> {
        // Past the bytes in the reader's own buffer, with no copy: a dump has millions of objects, and
        // most of each is skipped.
        let mut left = n;
        while left > 0 {
            let ready = match self.inner.fill_buf() {
                Ok(buf) => buf.len() as u64,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(self.fail(e)),
            };
            if ready == 0 {
                return Err(self.fail(io::ErrorKind::UnexpectedEof.into()));
            }
            let step = ready.min(left);
            self.inner.consume(step as usize);
            self.pos += step;
            left -= step;
        }
        Ok(())
    }

    fn text(&mut self, n: u64) -> Result<String, String> {
        let mut buf = vec![0u8; usize::try_from(n).map_err(|_| "a string longer than memory")?];
        self.inner.read_exact(&mut buf).map_err(|e| self.fail(e))?;
        self.pos += n;
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

/// The longest string kept: class and heap names are short, and a longer one is skipped.
const MAX_STRING: u64 = 1 << 16;

fn read_header<R: BufRead>(r: &mut Reader<R>) -> Result<Header, String> {
    let mut version = Vec::new();
    loop {
        let b = r.u8().map_err(|_| "not an hprof file (it ends before a header does)".to_owned())?;
        if b == 0 {
            break;
        }
        version.push(b);
        if version.len() > 32 {
            return Err("not an hprof file (no `JAVA PROFILE` header)".into());
        }
    }
    let version = String::from_utf8_lossy(&version).into_owned();
    if !version.starts_with("JAVA PROFILE 1.0.") {
        return Err(format!("not an hprof file (it starts `{}`, not `JAVA PROFILE 1.0.x`)", version.chars().take(24).collect::<String>()));
    }
    let id_size = r.u32()?;
    if id_size != 4 && id_size != 8 {
        return Err(format!("an identifier size of {id_size} (4 and 8 are the only ones hprof has)"));
    }
    let timestamp_ms = u64::from_be_bytes(r.bytes()?);
    Ok(Header { version, id_size, timestamp_ms })
}

/// Just the header of an hprof file.
pub fn header<R: BufRead>(r: R) -> Result<Header, String> {
    read_header(&mut Reader { inner: r, pos: 0 })
}

/// What a tally counts.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Kind {
    Instance,
    ObjectArray,
    PrimitiveArray,
}

/// Whether a dump ends with its `HEAP_DUMP_END` record (tag 0x2C, no time, length 0), which ART and
/// the JVM write last: a file that doesn't is truncated or still being written.
pub fn ends_complete<R: Read + std::io::Seek>(mut r: R) -> io::Result<bool> {
    let len = r.seek(io::SeekFrom::End(0))?;
    if len < 9 {
        return Ok(false);
    }
    r.seek(io::SeekFrom::End(-9))?;
    let mut tail = [0u8; 9];
    r.read_exact(&mut tail)?;
    Ok(tail[0] == 0x2C && tail[5..] == [0; 4])
}

/// What one heap holds, by class.
#[derive(Default)]
struct Tally {
    count: u64,
    /// Bytes the dump states: an instance's field data, an array's elements.
    data: u64,
    /// A class's static overhead, which ART writes as a byte array of its own (see the `0x23` arm).
    extra: u64,
}

/// The class histogram of the dump in `input`.
pub fn histogram<R: BufRead>(input: R) -> Result<Histogram, String> {
    let mut r = Reader { inner: input, pos: 0 };
    let header = read_header(&mut r)?;
    let ids = u64::from(header.id_size);
    let mut strings: HashMap<u64, String> = HashMap::new();
    let mut class_names: HashMap<u64, u64> = HashMap::new();
    let mut instance_sizes: HashMap<u64, u64> = HashMap::new();
    // (heap type, class id or a primitive array's element type, what it is) → what it holds.
    let mut tallies: HashMap<(u32, u64, Kind), Tally> = HashMap::new();
    let mut heap_names: HashMap<u32, u64> = HashMap::new();
    let mut heap = u32::MAX;
    let mut ended = false;
    // The input ends between records in a whole dump.
    while let Some(tag) = r.next_u8()? {
        r.u32()?;
        let len = u64::from(r.u32()?);
        let end = r.pos + len;
        match tag {
            0x01 if len >= ids && len - ids <= MAX_STRING => {
                let id = r.id(ids)?;
                strings.insert(id, r.text(len - ids)?);
            }
            0x02 if len >= 8 + 2 * ids => {
                r.skip(4)?;
                let class = r.id(ids)?;
                r.skip(4)?;
                class_names.insert(class, r.id(ids)?);
            }
            0x2C => ended = true,
            0x0C | 0x1C => {
                while r.pos < end {
                    let sub = r.u8()?;
                    match sub {
                        0xFF | 0x05 | 0x07 | 0x89 | 0x8A | 0x8B | 0x8D | 0x90 => r.skip(ids)?,
                        0x01 => r.skip(2 * ids)?,
                        0x02 | 0x03 | 0x08 | 0x8E => r.skip(ids + 8)?,
                        0x04 | 0x06 => r.skip(ids + 4)?,
                        0xFE => {
                            heap = r.u32()?;
                            heap_names.insert(heap, r.id(ids)?);
                        }
                        0x20 => {
                            let class = r.id(ids)?;
                            // stack serial; super, loader, signers, protection domain and two reserved ids
                            r.skip(4 + 6 * ids)?;
                            let size = u64::from(r.u32()?);
                            instance_sizes.insert(class, size);
                            for _ in 0..r.u16()? {
                                r.skip(2)?;
                                let ty = r.u8()?;
                                r.skip(
                                    value_size(ty, ids).ok_or_else(|| format!("unknown value type {ty} in a class at byte {}", r.pos))?,
                                )?;
                            }
                            for _ in 0..r.u16()? {
                                r.skip(ids)?;
                                let ty = r.u8()?;
                                r.skip(
                                    value_size(ty, ids).ok_or_else(|| format!("unknown value type {ty} in a class at byte {}", r.pos))?,
                                )?;
                            }
                            let fields = r.u16()?;
                            r.skip(u64::from(fields) * (ids + 1))?;
                        }
                        0x21 => {
                            r.skip(ids + 4)?;
                            let class = r.id(ids)?;
                            let n = u64::from(r.u32()?);
                            r.skip(n)?;
                            let t = tallies.entry((heap, class, Kind::Instance)).or_default();
                            t.count += 1;
                            t.data += n;
                        }
                        0x22 => {
                            r.skip(ids + 4)?;
                            let n = u64::from(r.u32()?);
                            let class = r.id(ids)?;
                            r.skip(n * ids)?;
                            let t = tallies.entry((heap, class, Kind::ObjectArray)).or_default();
                            t.count += 1;
                            t.data += n * ids;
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
                            if ty == 8 && id & 1 == 1 {
                                // ART's stand-in for a class's static overhead: a byte array whose id is
                                // the class's with the low bit set (object ids are 8-aligned), not an
                                // object of the app. Its bytes are the class's.
                                tallies.entry((heap, id & !1, Kind::Instance)).or_default().extra += n * size;
                            } else {
                                let t = tallies.entry((heap, u64::from(ty), Kind::PrimitiveArray)).or_default();
                                t.count += 1;
                                t.data += n * size;
                            }
                        }
                        other => return Err(format!("unknown heap sub-record 0x{other:02x} at byte {}", r.pos - 1)),
                    }
                }
            }
            _ => r.skip(len)?,
        }
        // A record's own length is the truth about where the next begins.
        if r.pos < end {
            r.skip(end - r.pos)?;
        }
    }
    if !ended {
        return Err("the dump has no HEAP DUMP END record, which ART writes last: it is truncated, or still being written".into());
    }
    // Primitive arrays have no class object: their key is the element type, and `primitive_array`
    // names them. Object arrays and instances look their class up.
    let mut classes: HashMap<String, (u64, u64)> = HashMap::new();
    let mut heaps: HashMap<u32, (u64, u64)> = HashMap::new();
    for ((heap, class, kind), t) in &tallies {
        let known = class_names.get(class).and_then(|n| strings.get(n));
        let name = match (kind, known) {
            (Kind::PrimitiveArray, _) => primitive_array(u8::try_from(*class).unwrap_or(11)).to_owned(),
            (_, Some(n)) => pretty(n),
            (_, None) => format!("<class 0x{class:x}>"),
        };
        let bytes = match instance_sizes.get(class) {
            Some(size) if *kind == Kind::Instance && *size > 0 => size * t.count,
            _ => t.data,
        } + t.extra;
        let row = classes.entry(name).or_default();
        row.0 += t.count;
        row.1 += bytes;
        let h = heaps.entry(*heap).or_default();
        h.0 += t.count;
        h.1 += bytes;
    }
    let mut classes: Vec<ClassRow> = classes.into_iter().map(|(class, (count, bytes))| ClassRow { class, count, bytes }).collect();
    classes.sort_by(|a, b| b.count.cmp(&a.count).then(b.bytes.cmp(&a.bytes)).then_with(|| a.class.cmp(&b.class)));
    let mut heaps: Vec<(u32, (u64, u64))> = heaps.into_iter().collect();
    heaps.sort_by_key(|(h, _)| *h);
    let heaps = heaps
        .into_iter()
        .map(|(h, (nodes, bytes))| {
            let heap = heap_names.get(&h).and_then(|n| strings.get(n)).cloned().unwrap_or_else(|| "default".to_owned());
            HeapRow { heap, nodes, bytes }
        })
        .collect();
    Ok(Histogram { nodes: classes.iter().map(|c| c.count).sum(), bytes: classes.iter().map(|c| c.bytes).sum(), header, classes, heaps })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a dump in the layout `hprof.cc` writes (or the JVM's, with `ids` 8).
    pub(super) struct Dump {
        pub(super) ids: usize,
        pub(super) out: Vec<u8>,
        pub(super) heap: Vec<u8>,
    }

    impl Dump {
        pub(super) fn new(version: &str, ids: usize) -> Dump {
            let mut out = version.as_bytes().to_vec();
            out.push(0);
            out.extend((ids as u32).to_be_bytes());
            out.extend(1_700_000_000_000u64.to_be_bytes());
            Dump { ids, out, heap: Vec::new() }
        }

        pub(super) fn id(&self, v: u64) -> Vec<u8> {
            if self.ids == 4 { (v as u32).to_be_bytes().to_vec() } else { v.to_be_bytes().to_vec() }
        }

        pub(super) fn record(&mut self, tag: u8, body: &[u8]) {
            self.out.push(tag);
            self.out.extend(0u32.to_be_bytes());
            self.out.extend((body.len() as u32).to_be_bytes());
            self.out.extend(body);
        }

        pub(super) fn string(&mut self, id: u64, s: &str) {
            let mut b = self.id(id);
            b.extend(s.as_bytes());
            self.record(0x01, &b);
        }

        pub(super) fn load_class(&mut self, class: u64, name: u64) {
            let mut b = 1u32.to_be_bytes().to_vec();
            b.extend(self.id(class));
            b.extend(0u32.to_be_bytes());
            b.extend(self.id(name));
            self.record(0x02, &b);
        }

        pub(super) fn sub(&mut self, tag: u8, body: Vec<u8>) {
            self.heap.push(tag);
            self.heap.extend(body);
        }

        pub(super) fn heap_info(&mut self, heap: u32, name: u64) {
            let mut b = heap.to_be_bytes().to_vec();
            b.extend(self.id(name));
            self.sub(0xFE, b);
        }

        /// A class with an instance size, one static `int` and two instance fields.
        pub(super) fn class(&mut self, class: u64, size: u32) {
            let mut b = self.id(class);
            b.extend(0u32.to_be_bytes());
            for _ in 0..6 {
                b.extend(self.id(0));
            }
            b.extend(size.to_be_bytes());
            b.extend(0u16.to_be_bytes());
            b.extend(1u16.to_be_bytes());
            b.extend(self.id(0));
            b.push(10);
            b.extend(7u32.to_be_bytes());
            b.extend(2u16.to_be_bytes());
            for ty in [2u8, 10] {
                b.extend(self.id(0));
                b.push(ty);
            }
            self.sub(0x20, b);
        }

        pub(super) fn instance(&mut self, class: u64, data: usize) {
            let mut b = self.id(0xAAAA);
            b.extend(0u32.to_be_bytes());
            b.extend(self.id(class));
            b.extend((data as u32).to_be_bytes());
            b.extend(vec![0u8; data]);
            self.sub(0x21, b);
        }

        pub(super) fn object_array(&mut self, class: u64, n: usize) {
            let mut b = self.id(0xBBBB);
            b.extend(0u32.to_be_bytes());
            b.extend((n as u32).to_be_bytes());
            b.extend(self.id(class));
            b.extend(vec![0u8; n * self.ids]);
            self.sub(0x22, b);
        }

        pub(super) fn primitive_array(&mut self, ty: u8, n: usize, size: usize) {
            self.primitive_array_id(0xCCCC, ty, n, size);
        }

        pub(super) fn primitive_array_id(&mut self, id: u64, ty: u8, n: usize, size: usize) {
            let mut b = self.id(id);
            b.extend(0u32.to_be_bytes());
            b.extend((n as u32).to_be_bytes());
            b.push(ty);
            b.extend(vec![0u8; n * size]);
            self.sub(0x23, b);
        }

        pub(super) fn root(&mut self) {
            let b = self.id(1);
            self.sub(0x05, b);
        }

        pub(super) fn finish(mut self) -> Vec<u8> {
            let heap = std::mem::take(&mut self.heap);
            self.record(0x1C, &heap);
            self.record(0x2C, &[]);
            self.out
        }
    }

    /// An ART-shaped dump: ids of 4, names as ART writes them, three heaps.
    fn art() -> Vec<u8> {
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        for (id, s) in
            [(1, "java.lang.String"), (2, "com.example.Leaky"), (3, "java.lang.Object[]"), (4, "app"), (5, "zygote"), (6, "image")]
        {
            d.string(id, s);
        }
        d.load_class(101, 1);
        d.load_class(102, 2);
        d.load_class(103, 3);
        d.heap_info(b'I'.into(), 6);
        d.class(101, 24);
        d.instance(101, 12);
        d.heap_info(b'Z'.into(), 5);
        d.instance(101, 12);
        d.heap_info(b'A'.into(), 4);
        d.class(102, 40);
        for _ in 0..3 {
            d.instance(102, 32);
        }
        d.instance(101, 12);
        d.object_array(103, 5);
        d.primitive_array(8, 100, 1);
        d.primitive_array(8, 28, 1);
        d.primitive_array(10, 4, 4);
        d.root();
        d.finish()
    }

    fn row<'a>(h: &'a Histogram, class: &str) -> &'a ClassRow {
        h.classes.iter().find(|c| c.class == class).unwrap_or_else(|| panic!("{class} in {:?}", h.classes))
    }

    #[test]
    fn an_art_dump_counts_instances_and_sizes_by_class() {
        let h = histogram(art().as_slice()).expect("histogram");
        assert_eq!(h.header, Header { version: "JAVA PROFILE 1.0.3".into(), id_size: 4, timestamp_ms: 1_700_000_000_000 });
        // An instance is its class's instance size, whatever its field data length.
        assert_eq!((row(&h, "java.lang.String").count, row(&h, "java.lang.String").bytes), (3, 3 * 24));
        assert_eq!((row(&h, "com.example.Leaky").count, row(&h, "com.example.Leaky").bytes), (3, 3 * 40));
        // An array is its elements: ids for objects, the type's width for primitives; classes of one name merge.
        assert_eq!((row(&h, "java.lang.Object[]").count, row(&h, "java.lang.Object[]").bytes), (1, 5 * 4));
        assert_eq!((row(&h, "byte[]").count, row(&h, "byte[]").bytes), (2, 128));
        assert_eq!((row(&h, "int[]").count, row(&h, "int[]").bytes), (1, 16));
        assert_eq!(h.nodes, 10);
        assert_eq!(h.bytes, 72 + 120 + 20 + 128 + 16);
        // Most instances first; ties by bytes.
        let counts: Vec<u64> = h.classes.iter().map(|c| c.count).collect();
        assert!(counts.windows(2).all(|w| w[0] >= w[1]), "{counts:?}");
        assert_eq!(h.classes[0].class, "com.example.Leaky", "3 and 3 instances, more bytes first");
    }

    #[test]
    fn the_heaps_are_counted_apart() {
        let h = histogram(art().as_slice()).expect("histogram");
        let heap = |n: &str| h.heaps.iter().find(|r| r.heap == n).unwrap_or_else(|| panic!("{n}"));
        assert_eq!((heap("image").nodes, heap("image").bytes), (1, 24));
        assert_eq!((heap("zygote").nodes, heap("zygote").bytes), (1, 24));
        assert_eq!(heap("app").nodes, 8);
        assert_eq!(h.heaps.len(), 3);
        assert_eq!(h.heaps.iter().map(|r| r.nodes).sum::<u64>(), h.nodes);
    }

    #[test]
    fn a_jvm_dump_has_wider_ids_and_slash_names() {
        let mut d = Dump::new("JAVA PROFILE 1.0.2", 8);
        d.string(1, "java/lang/String");
        d.string(2, "[B");
        d.string(3, "[[Ljava/util/Map;");
        d.load_class(10, 1);
        d.load_class(11, 2);
        d.load_class(12, 3);
        d.class(10, 16);
        d.instance(10, 4);
        d.instance(10, 4);
        d.primitive_array(8, 10, 1);
        d.object_array(12, 2);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!(h.header.id_size, 8);
        assert_eq!((row(&h, "java.lang.String").count, row(&h, "java.lang.String").bytes), (2, 32));
        assert_eq!(row(&h, "byte[]").count, 1);
        assert_eq!((row(&h, "java.util.Map[][]").count, row(&h, "java.util.Map[][]").bytes), (1, 16));
        assert_eq!(h.heaps.iter().map(|r| r.heap.as_str()).collect::<Vec<_>>(), ["default"]);
    }

    #[test]
    fn a_class_the_dump_never_loaded_is_named_by_its_id_and_an_instance_without_a_class_dump_is_its_data() {
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.instance(0x77, 20);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!((h.classes[0].class.as_str(), h.classes[0].count, h.classes[0].bytes), ("<class 0x77>", 1, 20));
    }

    #[test]
    fn a_class_dump_after_its_instances_still_sizes_them() {
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.string(1, "com.example.Late");
        d.load_class(5, 1);
        d.instance(5, 8);
        d.instance(5, 8);
        d.class(5, 48);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!((h.classes[0].count, h.classes[0].bytes), (2, 96));
    }

    #[test]
    fn headers_are_read_and_checked() {
        let h = header(art().as_slice()).expect("header");
        assert_eq!((h.version.as_str(), h.id_size), ("JAVA PROFILE 1.0.3", 4));
        assert!(header(&b""[..]).is_err_and(|e| e.contains("not an hprof")));
        assert!(header(&b"<html>not a dump at all</html>\0\0\0\0\0\0\0\0\0\0\0\0"[..]).is_err_and(|e| e.contains("not an hprof")));
        assert!(header(&b"\x7fELF"[..]).is_err());
        let mut bad = Dump::new("JAVA PROFILE 1.0.3", 4).out;
        bad[19..23].copy_from_slice(&3u32.to_be_bytes());
        assert!(header(bad.as_slice()).is_err_and(|e| e.contains("identifier size of 3")));
    }

    #[test]
    fn an_incomplete_dump_is_refused_even_when_it_ends_between_records() {
        let whole = art();
        for cut in [30, whole.len() / 2, whole.len() - 20] {
            let e = histogram(&whole[..cut]).expect_err("cut dump");
            assert!(e.contains("ends at byte") || e.contains("not an hprof"), "{cut}: {e}");
        }
        // Without its HEAP_DUMP_END record (nine bytes), a file that stops between records is still short:
        // it is what a dump looks like while `am dumpheap` of Android 9 and older is writing it.
        let e = histogram(&whole[..whole.len() - 9]).expect_err("no end record");
        assert!(e.contains("HEAP DUMP END"), "{e}");
        let header_only = Dump::new("JAVA PROFILE 1.0.3", 4).out;
        assert!(histogram(header_only.as_slice()).is_err_and(|e| e.contains("HEAP DUMP END")));
        assert!(histogram(whole.as_slice()).is_ok());
    }

    #[test]
    fn a_dump_is_complete_when_it_ends_with_the_end_record() {
        let whole = art();
        assert!(ends_complete(std::io::Cursor::new(&whole)).expect("read"));
        assert!(!ends_complete(std::io::Cursor::new(&whole[..whole.len() - 1])).expect("read"));
        assert!(!ends_complete(std::io::Cursor::new(&whole[..whole.len() - 9])).expect("read"));
        assert!(!ends_complete(std::io::Cursor::new(&whole[..5])).expect("read"));
        assert!(!ends_complete(std::io::Cursor::new(Vec::new())).expect("read"));
    }

    #[test]
    fn arts_class_overhead_arrays_are_the_classes_bytes_not_byte_arrays() {
        // ART writes, for each class with static overhead, a byte array whose id is the class's with the
        // low bit set; those aren't objects of the app.
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.string(1, "com.example.Big");
        d.load_class(0x1F00, 1);
        d.class(0x1F00, 16);
        d.instance(0x1F00, 8);
        d.primitive_array_id(0x1F01, 8, 300, 1);
        d.primitive_array_id(0x2000, 8, 10, 1);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!((row(&h, "com.example.Big").count, row(&h, "com.example.Big").bytes), (1, 16 + 300));
        assert_eq!((row(&h, "byte[]").count, row(&h, "byte[]").bytes), (1, 10), "only the real array");
        assert_eq!((h.nodes, h.bytes), (2, 326));
        // A class whose only record is its overhead is listed with no instances.
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.string(1, "com.example.Static");
        d.load_class(0x3000, 1);
        d.primitive_array_id(0x3001, 8, 64, 1);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!((h.classes[0].class.as_str(), h.classes[0].count, h.classes[0].bytes, h.nodes), ("com.example.Static", 0, 64, 0));
    }

    #[test]
    fn an_unknown_sub_record_is_an_error_with_its_place() {
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.sub(0x55, vec![0; 4]);
        let e = histogram(d.finish().as_slice()).expect_err("unknown");
        assert!(e.contains("0x55"), "{e}");
    }

    #[test]
    fn unknown_records_and_long_strings_are_skipped() {
        let mut d = Dump::new("JAVA PROFILE 1.0.3", 4);
        d.record(0x05, &[0; 24]);
        d.record(0x0A, &[1, 2, 3]);
        d.string(9, &"x".repeat(100_000));
        d.string(1, "ok.Name");
        d.load_class(5, 1);
        d.instance(5, 4);
        let h = histogram(d.finish().as_slice()).expect("histogram");
        assert_eq!(h.classes[0].class, "ok.Name");
    }

    #[test]
    fn jvm_descriptors_read_as_pretty_names() {
        for (raw, want) in [
            ("java/lang/String", "java.lang.String"),
            ("java.lang.String", "java.lang.String"),
            ("[B", "byte[]"),
            ("[[I", "int[][]"),
            ("[Ljava/lang/Object;", "java.lang.Object[]"),
            ("[Z", "boolean[]"),
            ("byte[]", "byte[]"),
        ] {
            assert_eq!(pretty(raw), want, "{raw}");
        }
    }
}
