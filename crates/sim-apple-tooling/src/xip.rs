//! An in-process `.xip` reader (#3662): the native "expand" for an Xcode download, with no
//! `/usr/bin/xip`. Std I/O only, no `unsafe`, builds on every host.
//!
//! The format, as Apple ships Xcode:
//! - A `.xip` is a xar archive: a 28-byte big-endian header, a zlib-compressed XML table of
//!   contents, then a heap the table's `offset`/`length` fields index. It holds `Metadata` and
//!   `Content`.
//! - `Content` is a pbzx stream: `pbzx`, a big-endian u64 (chunk size and flags), then chunks of
//!   `u64 uncompressed size, u64 stored length, bytes`. A chunk whose stored length equals its
//!   size is raw; any other is an xz stream.
//! - The chunks, concatenated, are an odc cpio archive (`070707` headers, `TRAILER!!!`). Chunk
//!   boundaries fall anywhere inside an entry, so the cpio reader is a streaming state machine.
//!
//! [`check`] compares the archive's own checksums (the table of contents', then `Content`'s) with what the
//! file holds and adds up the expanded size, before anything is written. The archive's signature covers
//! the table's checksum, so with `pkgutil`'s answer the two reach every byte that is expanded.
//!
//! [`expand`] reads the chunks in order, decodes them on worker threads (xz dominates the time)
//! and hands the results to the cpio writer in order, so files are created in archive order with a
//! bounded number of chunks in flight; a few more threads fill them. On APFS and HFS+ those compress what
//! they write, as `xip --expand` does (`emu_sparse::compress`). It checks neither the
//! checksums ([`check`]) nor the signature (`pkgutil`'s job): `xcode_install` does both first.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use emu_sparse::compress::{self, Fork, Packed};
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

const XAR_MAGIC: u32 = 0x7861_7221;
const XAR_HEADER_LEN: u64 = 28;
/// A table of contents past this size is not an Xcode xip (they are a few kilobytes).
const MAX_TOC: u64 = 64 << 20;
/// A pbzx chunk past this size is refused (Xcode's are 16 MiB).
const MAX_CHUNK: u64 = 64 << 20;
/// The most memory, in KiB, a chunk's xz stream may ask for: a dictionary as large as the largest chunk
/// and the decoder's own buffers.
const MAX_XZ_KIB: u32 = (MAX_CHUNK >> 10) as u32 + 1024;
const ODC_HEADER_LEN: usize = 76;
const ODC_MAGIC: &[u8] = b"070707";
const TRAILER: &str = "TRAILER!!!";
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFLNK: u32 = 0o120_000;

/// The longest symlink target taken: it is held in memory, and no system resolves a longer one.
const MAX_LINK: u64 = 4096;

/// What the filler under a later name of a file begins with; the rest of it is zeros.
const FILLER: &[u8] = b"NULLcanary";

/// Why an xip could not be read or expanded.
#[derive(Debug)]
pub enum XipError {
    Io(io::Error),
    /// Not a xar archive, a bad table of contents, or no `Content` member.
    NotXar(String),
    /// A pbzx stream that is cut short, mislabeled or fails to decode.
    Pbzx(String),
    /// A cpio stream that is cut short or malformed.
    Cpio(String),
    /// An entry whose path would leave the destination (`..`, absolute, or through a symlink).
    UnsafePath(String),
    /// The bytes don't have the checksum the archive states, or it states none.
    Checksum(String),
    /// Valid, but something this reader doesn't do (a member encoding, a file type, a platform).
    Unsupported(String),
    /// The caller said to stop.
    Canceled,
}

impl fmt::Display for XipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XipError::Io(e) => write!(f, "xip: {e}"),
            XipError::NotXar(m) => write!(f, "not an xip: {m}"),
            XipError::Pbzx(m) => write!(f, "xip content is damaged: {m}"),
            XipError::Cpio(m) => write!(f, "xip payload is damaged: {m}"),
            XipError::UnsafePath(p) => write!(f, "xip entry {p:?} would leave the destination"),
            XipError::Checksum(m) => write!(f, "xip checksum: {m}"),
            XipError::Unsupported(m) => write!(f, "xip: {m}"),
            XipError::Canceled => f.write_str("canceled"),
        }
    }
}

impl std::error::Error for XipError {}

impl From<io::Error> for XipError {
    fn from(e: io::Error) -> Self {
        XipError::Io(e)
    }
}

/// A checksum the archive states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stated {
    /// `sha1`, `sha256`, `sha512`: the element's `style`.
    pub style: String,
    /// Lower-case hex.
    pub hex: String,
}

/// Where the heap keeps the table of contents' checksum.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TocChecksum {
    pub style: String,
    /// Offset into the heap.
    pub offset: u64,
    pub size: u64,
}

/// One member of the archive's table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XarFile {
    /// Slash-joined from the table's `name` elements.
    pub path: String,
    /// Offset into the heap.
    pub offset: u64,
    /// Stored length in the heap.
    pub length: u64,
    /// Length once decoded.
    pub size: u64,
    /// The `encoding` style, `application/octet-stream` for stored bytes.
    pub encoding: String,
    /// The checksum of the stored bytes.
    pub archived: Option<Stated>,
}

/// A xar archive's table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xar {
    /// Where the heap starts in the file.
    pub heap_start: u64,
    pub files: Vec<XarFile>,
    /// Where the table's own checksum is; `None`: the table names none.
    pub checksum: Option<TocChecksum>,
    /// The table as stored (compressed), which that checksum is of.
    packed: Vec<u8>,
}

impl Xar {
    pub fn find(&self, path: &str) -> Option<&XarFile> {
        self.files.iter().find(|f| f.path == path)
    }

    /// `Content`, stored as is, and where it starts in the file.
    fn content(&self) -> Result<(&XarFile, u64), XipError> {
        let content = self.find("Content").ok_or_else(|| XipError::NotXar("no `Content` member".into()))?;
        if content.encoding != "application/octet-stream" && !content.encoding.is_empty() {
            return Err(XipError::Unsupported(format!("`Content` is encoded as {}", content.encoding)));
        }
        Ok((content, self.at(content.offset)?))
    }

    /// The place in the file of `offset` in the heap.
    fn at(&self, offset: u64) -> Result<u64, XipError> {
        self.heap_start.checked_add(offset).ok_or_else(|| XipError::NotXar("offset out of range".into()))
    }
}

/// Lets a long read stop and say how far it is. Both are called on the caller's thread.
pub struct Watch<'a> {
    pub canceled: &'a dyn Fn() -> bool,
    /// Told the bytes done so far.
    pub progress: &'a dyn Fn(u64),
}

impl Watch<'_> {
    /// Nobody watches.
    pub const NONE: Watch<'static> = Watch { canceled: &|| false, progress: &|_| {} };

    fn check(&self) -> Result<(), XipError> {
        if (self.canceled)() { Err(XipError::Canceled) } else { Ok(()) }
    }
}

/// A checksum in the styles xar uses.
enum Hasher {
    Sha1(Sha1),
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn new(style: &str) -> Result<Hasher, XipError> {
        match style {
            "sha1" => Ok(Hasher::Sha1(Sha1::new())),
            "sha256" => Ok(Hasher::Sha256(Sha256::new())),
            "sha512" => Ok(Hasher::Sha512(Sha512::new())),
            other => Err(XipError::Unsupported(format!("a checksum of style {other:?}"))),
        }
    }

    fn len(&self) -> usize {
        match self {
            Hasher::Sha1(_) => 20,
            Hasher::Sha256(_) => 32,
            Hasher::Sha512(_) => 64,
        }
    }

    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha1(h) => h.update(bytes),
            Hasher::Sha256(h) => h.update(bytes),
            Hasher::Sha512(h) => h.update(bytes),
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Hasher::Sha1(h) => h.finalize().to_vec(),
            Hasher::Sha256(h) => h.finalize().to_vec(),
            Hasher::Sha512(h) => h.finalize().to_vec(),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// What [`check`] read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checked {
    /// The stored size of `Content`.
    pub content: u64,
    /// The payload's size once decoded: the files' bytes and their headers.
    pub expanded: u64,
    pub chunks: u64,
}

/// Compares the table of contents and `Content` with the checksums the archive states, and reads each
/// chunk's header for the expanded size. Writes nothing, and holds one block of `Content` at a time.
/// `watch` is told the bytes of `Content` read.
pub fn check<R: Read + Seek>(r: &mut R, watch: &Watch<'_>) -> Result<Checked, XipError> {
    let xar = read_xar(r)?;
    let toc = xar.checksum.as_ref().ok_or_else(|| XipError::Checksum("the table of contents names none for itself".into()))?;
    let mut hash = Hasher::new(&toc.style)?;
    if toc.size != hash.len() as u64 {
        return Err(XipError::Checksum(format!("the table's is {} bytes, which {} isn't", toc.size, toc.style)));
    }
    let mut want = vec![0u8; hash.len()];
    r.seek(SeekFrom::Start(xar.at(toc.offset)?))?;
    r.read_exact(&mut want).map_err(|_| XipError::NotXar("the table's checksum is cut short".into()))?;
    hash.update(&xar.packed);
    let have = hash.finish();
    if have != want {
        return Err(XipError::Checksum(format!("the table of contents has {}, not the {} stated", hex(&have), hex(&want))));
    }

    let (content, start) = xar.content()?;
    let stated = content.archived.as_ref().ok_or_else(|| XipError::Checksum("the archive states none for `Content`".into()))?;
    let mut hash = Hasher::new(&stated.style)?;
    r.seek(SeekFrom::Start(start))?;
    let (mut left, mut buf) = (content.length, vec![0u8; 1 << 20]);
    while left > 0 {
        watch.check()?;
        let take = left.min(buf.len() as u64) as usize;
        r.read_exact(&mut buf[..take]).map_err(|e| match e.kind() {
            io::ErrorKind::UnexpectedEof => XipError::Pbzx("`Content` is cut short".into()),
            _ => XipError::Io(e),
        })?;
        hash.update(&buf[..take]);
        left -= take as u64;
        (watch.progress)(content.length - left);
    }
    let have = hex(&hash.finish());
    if have != stated.hex {
        return Err(XipError::Checksum(format!("`Content` has {have}, not the {} stated", stated.hex)));
    }

    r.seek(SeekFrom::Start(start))?;
    let mut pbzx = PbzxReader::new(&mut *r, content.length)?;
    let mut out = Checked { content: content.length, expanded: 0, chunks: 0 };
    while let Some((size, stored)) = pbzx.next_header()? {
        pbzx.r.seek_relative(stored as i64)?;
        pbzx.left -= stored;
        out.chunks += 1;
        out.expanded = out.expanded.checked_add(size).ok_or_else(|| XipError::Pbzx("an expanded size out of range".into()))?;
    }
    Ok(out)
}

/// Read the header and table of contents.
pub fn read_xar<R: Read + Seek>(r: &mut R) -> Result<Xar, XipError> {
    r.seek(SeekFrom::Start(0))?;
    let mut h = [0u8; XAR_HEADER_LEN as usize];
    r.read_exact(&mut h).map_err(|_| XipError::NotXar("shorter than a xar header".into()))?;
    if be_u32(&h[0..4]) != XAR_MAGIC {
        return Err(XipError::NotXar("no `xar!` magic".into()));
    }
    let header_len = u64::from(u16::from_be_bytes([h[4], h[5]]));
    let packed = be_u64(&h[8..16]);
    let unpacked = be_u64(&h[16..24]);
    if header_len < XAR_HEADER_LEN || packed > MAX_TOC || unpacked > MAX_TOC {
        return Err(XipError::NotXar("implausible header".into()));
    }
    r.seek(SeekFrom::Start(header_len))?;
    let mut compressed = vec![0u8; packed as usize];
    r.read_exact(&mut compressed).map_err(|_| XipError::NotXar("table of contents is cut short".into()))?;
    let mut xml = String::new();
    flate2::read::ZlibDecoder::new(&compressed[..])
        .take(MAX_TOC + 1)
        .read_to_string(&mut xml)
        .map_err(|e| XipError::NotXar(format!("table of contents: {e}")))?;
    if xml.len() as u64 > MAX_TOC {
        return Err(XipError::NotXar("table of contents is implausibly large".into()));
    }
    let (files, checksum) = parse_toc(&xml)?;
    let heap_start = header_len.checked_add(packed).ok_or_else(|| XipError::NotXar("offset out of range".into()))?;
    Ok(Xar { heap_start, files, checksum, packed: compressed })
}

/// The files of a xar table of contents, and where its own checksum is. A small tag scanner: the table is
/// machine-written and only `checksum`, `file`, `name`, `data`, `offset`, `length`, `size`, `encoding` and
/// `archived-checksum` matter.
fn parse_toc(xml: &str) -> Result<(Vec<XarFile>, Option<TocChecksum>), XipError> {
    struct Open {
        name: String,
        file: Option<XarFile>,
    }
    let bad = |m: &str| XipError::NotXar(format!("table of contents: {m}"));
    let mut stack: Vec<Open> = Vec::new();
    let mut files = Vec::new();
    let mut in_data = 0usize;
    // The table's own checksum, outside every file.
    let (mut checksum, mut in_checksum) = (None::<TocChecksum>, false);
    let mut rest = xml;
    while let Some(lt) = rest.find('<') {
        rest = &rest[lt + 1..];
        let gt = rest.find('>').ok_or_else(|| bad("unterminated tag"))?;
        let tag = &rest[..gt];
        rest = &rest[gt + 1..];
        if tag.starts_with('?') || tag.starts_with('!') {
            continue;
        }
        if let Some(close) = tag.strip_prefix('/') {
            match close.trim() {
                "file" => {
                    let open = stack.pop().ok_or_else(|| bad("stray </file>"))?;
                    if let Some(f) = open.file {
                        files.push(f);
                    }
                }
                "data" => in_data = in_data.saturating_sub(1),
                "checksum" => in_checksum = false,
                _ => {}
            }
            continue;
        }
        let self_closing = tag.ends_with('/');
        let tag = tag.trim_end_matches('/');
        let (elem, attrs) = tag.split_once(char::is_whitespace).unwrap_or((tag, ""));
        let text_end = rest.find('<').unwrap_or(rest.len());
        let text = unescape(rest[..text_end].trim());
        match elem {
            "file" if !self_closing => {
                let mut parent = String::new();
                for o in &stack {
                    parent.push_str(&o.name);
                    parent.push('/');
                }
                stack.push(Open {
                    name: String::new(),
                    file: Some(XarFile { path: parent, offset: 0, length: 0, size: 0, encoding: String::new(), archived: None }),
                });
            }
            "name" if !self_closing && in_data == 0 => {
                if let Some(open) = stack.last_mut() {
                    open.name = text;
                    if let Some(f) = &mut open.file {
                        f.path.push_str(&open.name);
                    }
                }
            }
            "data" if !self_closing => in_data += 1,
            "checksum" if !self_closing && stack.is_empty() => {
                if checksum.is_some() {
                    return Err(bad("two checksums of its own"));
                }
                checksum = Some(TocChecksum { style: attr(attrs, "style").unwrap_or_default().to_ascii_lowercase(), offset: 0, size: 0 });
                in_checksum = true;
            }
            "offset" | "size" if in_checksum => {
                let n: u64 = text.parse().map_err(|_| bad(&format!("the checksum's `{elem}` is not a number")))?;
                if let Some(c) = &mut checksum {
                    *(if elem == "offset" { &mut c.offset } else { &mut c.size }) = n;
                }
            }
            "archived-checksum" if in_data > 0 => {
                if let Some(f) = stack.last_mut().and_then(|o| o.file.as_mut()) {
                    let style = attr(attrs, "style").unwrap_or_default().to_ascii_lowercase();
                    f.archived = Some(Stated { style, hex: text.to_ascii_lowercase() });
                }
            }
            "offset" | "length" | "size" if in_data > 0 => {
                let n: u64 = text.parse().map_err(|_| bad(&format!("`{elem}` is not a number")))?;
                if let Some(f) = stack.last_mut().and_then(|o| o.file.as_mut()) {
                    match elem {
                        "offset" => f.offset = n,
                        "length" => f.length = n,
                        _ => f.size = n,
                    }
                }
            }
            "encoding" if in_data > 0 => {
                if let (Some(f), Some(style)) = (stack.last_mut().and_then(|o| o.file.as_mut()), attr(attrs, "style")) {
                    f.encoding = style;
                }
            }
            _ => {}
        }
    }
    if !stack.is_empty() {
        return Err(bad("unclosed <file>"));
    }
    Ok((files, checksum))
}

fn be_u32(b: &[u8]) -> u32 {
    b.iter().fold(0, |n, &x| n << 8 | u32::from(x))
}

fn be_u64(b: &[u8]) -> u64 {
    b.iter().fold(0, |n, &x| n << 8 | u64::from(x))
}

fn attr(attrs: &str, name: &str) -> Option<String> {
    let at = attrs.find(&format!("{name}=\""))? + name.len() + 2;
    let end = attrs[at..].find('"')?;
    Some(unescape(&attrs[at..at + end]))
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'").replace("&amp;", "&")
}

/// One pbzx chunk as stored.
struct Chunk {
    /// Decoded size.
    size: u64,
    /// Stored bytes: raw when `stored.len() == size`, else an xz stream.
    stored: Vec<u8>,
}

/// Reads the pbzx header, then chunks from `r`, which must end at the stream's end.
struct PbzxReader<R> {
    r: R,
    /// Bytes of the stream not yet read.
    left: u64,
}

impl<R: Read> PbzxReader<R> {
    fn new(mut r: R, len: u64) -> Result<Self, XipError> {
        let mut h = [0u8; 12];
        r.read_exact(&mut h).map_err(|_| XipError::Pbzx("shorter than a pbzx header".into()))?;
        if &h[..4] != b"pbzx" {
            return Err(XipError::Unsupported("`Content` has no `pbzx` magic".into()));
        }
        Ok(PbzxReader { r, left: len.saturating_sub(12) })
    }

    /// The next chunk's decoded size and stored length, or `None` at the stream's end. Its bytes follow in `r`.
    fn next_header(&mut self) -> Result<Option<(u64, u64)>, XipError> {
        if self.left == 0 {
            return Ok(None);
        }
        if self.left < 16 {
            return Err(XipError::Pbzx("a chunk header is cut short".into()));
        }
        let mut h = [0u8; 16];
        self.r.read_exact(&mut h).map_err(|_| XipError::Pbzx("a chunk header is cut short".into()))?;
        let size = be_u64(&h[0..8]);
        let stored_len = be_u64(&h[8..16]);
        self.left -= 16;
        if size > MAX_CHUNK || stored_len > MAX_CHUNK || stored_len > self.left {
            return Err(XipError::Pbzx(format!("a chunk of {size}/{stored_len} bytes")));
        }
        Ok(Some((size, stored_len)))
    }

    /// The next chunk, or `None` at a clean end.
    fn next_chunk(&mut self) -> Result<Option<Chunk>, XipError> {
        let Some((size, stored_len)) = self.next_header()? else { return Ok(None) };
        let mut stored = vec![0u8; stored_len as usize];
        self.r.read_exact(&mut stored).map_err(|_| XipError::Pbzx("a chunk is cut short".into()))?;
        self.left -= stored_len;
        Ok(Some(Chunk { size, stored }))
    }
}

fn decode_chunk(c: Chunk) -> Result<Vec<u8>, XipError> {
    if c.stored.len() as u64 == c.size {
        return Ok(c.stored);
    }
    let mut out = Vec::with_capacity(c.size as usize);
    // One byte more than declared is enough to tell, so a chunk that expands further is stopped, not
    // buffered.
    lzma_rust2::XzReader::new_mem_limit(&c.stored[..], false, MAX_XZ_KIB)
        .take(c.size + 1)
        .read_to_end(&mut out)
        .map_err(|e| XipError::Pbzx(format!("xz: {e}")))?;
    match out.len() as u64 {
        n if n > c.size => Err(XipError::Pbzx(format!("a chunk expands past its declared size of {} bytes", c.size))),
        n if n < c.size => Err(XipError::Pbzx(format!("a chunk decoded to {n} bytes, not {}", c.size))),
        _ => Ok(out),
    }
}

/// What an expansion did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ExpandStats {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub bytes: u64,
    pub chunks: u64,
}

/// Knobs for [`expand`].
#[derive(Clone, Copy, Debug)]
pub struct ExpandOptions {
    /// Decoder threads (at least 1).
    pub threads: usize,
    /// Decoded chunks held at once, bounding memory to about `window` chunks per direction.
    pub window: usize,
}

impl Default for ExpandOptions {
    fn default() -> Self {
        let threads = std::thread::available_parallelism().map_or(2, |n| n.get());
        ExpandOptions { threads, window: threads * 2 + 2 }
    }
}

/// Expand the xip in `r` into `dest` (created if missing). `watch` is told the decoded bytes so far;
/// canceled, what was written stays for the caller to remove, and no thread still writes.
pub fn expand<R: Read + Seek + Send>(r: &mut R, dest: &Path, opts: &ExpandOptions, watch: &Watch<'_>) -> Result<ExpandStats, XipError> {
    let xar = read_xar(r)?;
    let (content, start) = xar.content()?;
    r.seek(SeekFrom::Start(start))?;
    let pbzx = PbzxReader::new(r.take(content.length), content.length)?;
    fs::create_dir_all(dest)?;
    let mut cpio = CpioWriter::new(dest.to_path_buf());
    let mut done = 0;
    let chunks = decode_in_order(pbzx, opts, watch, |data| {
        cpio.feed(data)?;
        done += data.len() as u64;
        (watch.progress)(done);
        Ok(())
    })?;
    watch.check()?;
    let mut stats = cpio.finish()?;
    stats.chunks = chunks;
    Ok(stats)
}

/// Read chunks from `pbzx`, decode them on `opts.threads` threads and call `sink` with each decoded
/// chunk in stream order. Returns the chunk count. At most `opts.window` chunks are in flight.
fn decode_in_order<R: Read + Send>(
    mut pbzx: PbzxReader<R>,
    opts: &ExpandOptions,
    watch: &Watch<'_>,
    mut sink: impl FnMut(&[u8]) -> Result<(), XipError>,
) -> Result<u64, XipError> {
    let window = opts.window.max(1);
    let threads = opts.threads.max(1);
    std::thread::scope(|scope| {
        let (permit_tx, permit_rx) = mpsc::channel::<()>();
        for _ in 0..window {
            let _ = permit_tx.send(());
        }
        let (work_tx, work_rx) = mpsc::channel::<(u64, Chunk)>();
        let work_rx = Arc::new(Mutex::new(work_rx));
        let (done_tx, done_rx) = mpsc::channel::<(u64, Result<Vec<u8>, XipError>)>();
        // The producer stops when it can't get a permit, which happens when the consumer returns
        // and drops `permit_tx`; the workers stop when the producer drops `work_tx`.
        let producer = scope.spawn({
            let done_tx = done_tx.clone();
            move || {
                let mut index = 0u64;
                loop {
                    if permit_rx.recv().is_err() {
                        return;
                    }
                    match pbzx.next_chunk() {
                        Ok(Some(c)) => {
                            if work_tx.send((index, c)).is_err() {
                                return;
                            }
                            index += 1;
                        }
                        Ok(None) => return,
                        Err(e) => {
                            let _ = done_tx.send((index, Err(e)));
                            return;
                        }
                    }
                }
            }
        });
        for _ in 0..threads {
            let work_rx = Arc::clone(&work_rx);
            let done_tx = done_tx.clone();
            scope.spawn(move || {
                loop {
                    let job = work_rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                    let Ok((index, chunk)) = job else { return };
                    if done_tx.send((index, decode_chunk(chunk))).is_err() {
                        return;
                    }
                }
            });
        }
        drop(done_tx);

        let result = (|| {
            let mut pending: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
            let mut next = 0u64;
            // The producer ends the stream by dropping its senders, so the channel closing with
            // nothing pending is the clean end.
            loop {
                watch.check()?;
                let (index, decoded) = match done_rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(done) => done,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                };
                pending.insert(index, decoded?);
                while let Some(data) = pending.remove(&next) {
                    sink(&data)?;
                    next += 1;
                    let _ = permit_tx.send(());
                }
            }
            if !pending.is_empty() {
                return Err(XipError::Pbzx("a chunk is missing from the stream".into()));
            }
            Ok(next)
        })();
        drop(permit_tx);
        drop(done_rx);
        let _ = producer.join();
        result
    })
}

enum Phase {
    Header,
    Name { header: OdcHeader },
    Data { entry: Entry, left: u64 },
    Done,
}

#[derive(Clone, Copy)]
struct OdcHeader {
    dev: u64,
    ino: u64,
    mode: u32,
    nlink: u64,
    mtime: u64,
    name_len: usize,
    size: u64,
}

enum Sink {
    /// A file of at most [`SMALL`] bytes, collected here and written by a helper thread.
    Small(File, Vec<u8>),
    /// A larger one: the part being collected, and how many went to the helper threads.
    Large(Arc<Large>, Vec<u8>, u64),
    Link(Vec<u8>),
    /// The filler under a later name of a file, and how much of it came.
    Filler(u64),
    Skip,
}

struct Entry {
    path: PathBuf,
    mode: u32,
    mtime: u64,
    sink: Sink,
}

/// The largest file a helper thread writes as a whole, and the parts it writes a larger one in: a multiple of
/// `compress::PACK_BLOCK`. Xcode's 126,000 files are nearly all smaller, and most of the time one takes
/// uncompressed is system calls, not bytes.
const SMALL: u64 = 1 << 20;
/// Helper threads when they don't compress, and the files and parts that may wait for them (an open descriptor
/// and up to [`SMALL`] bytes each).
const HELPERS: usize = 4;
const WAITING: usize = 32;

/// A created, empty file and what goes in it.
struct Filling {
    file: File,
    data: Vec<u8>,
    mode: u32,
    mtime: u64,
}

impl Filling {
    fn write(mut self, compress: bool) -> io::Result<()> {
        if !(compress && compress::write(&self.file, &self.data)?) {
            self.file.write_all(&self.data)?;
        }
        seal(&self.file, self.mode, self.mtime)
    }
}

/// A created, empty file of more than [`SMALL`] bytes, whose parts come from several threads.
struct Large {
    path: PathBuf,
    file: File,
    size: u64,
    mode: u32,
    mtime: u64,
    parts: Mutex<Parts>,
}

/// What of a large file is written, and the parts that wait for one before them.
struct Parts {
    way: Way,
    next: u64,
    written: u64,
    waiting: BTreeMap<u64, (Vec<u8>, Option<Packed>)>,
}

/// How a large file is written.
enum Way {
    /// Its first part tells.
    Open,
    Plain,
    Packed(Fork),
}

impl Large {
    /// Writes part `index`, or keeps it until those before it are written.
    fn write(&self, index: u64, data: Vec<u8>) -> io::Result<()> {
        let done = self.add(index, data);
        if done.is_err() {
            // The part they wait for never comes.
            self.parts.lock().unwrap_or_else(|p| p.into_inner()).waiting.clear();
        }
        done
    }

    fn add(&self, index: u64, data: Vec<u8>) -> io::Result<()> {
        let lock = || self.parts.lock().unwrap_or_else(|p| p.into_inner());
        let plain = matches!(lock().way, Way::Plain);
        let packed = (!plain).then(|| compress::pack(&data));
        let mut parts = lock();
        let parts = &mut *parts;
        parts.waiting.insert(index, (data, packed));
        while let Some((data, packed)) = parts.waiting.remove(&parts.next) {
            if let Way::Open = parts.way {
                // A picture, a film or an archive in the archive: its first part hardly gets smaller.
                let gains = packed.as_ref().is_some_and(|p| p.len() <= data.len() / 16 * 15);
                parts.way = match gains.then(|| Fork::create(&self.path, self.size)) {
                    Some(Ok(fork)) => Way::Packed(fork),
                    _ => Way::Plain,
                };
            }
            match &mut parts.way {
                Way::Packed(fork) => fork.push(&packed.unwrap_or_else(|| compress::pack(&data)))?,
                Way::Open | Way::Plain => (&self.file).write_all(&data)?,
            }
            parts.next += 1;
            parts.written += data.len() as u64;
        }
        if parts.written < self.size {
            return Ok(());
        }
        if let Way::Packed(fork) = std::mem::replace(&mut parts.way, Way::Plain) {
            fork.finish(&self.file)?;
        }
        seal(&self.file, self.mode, self.mtime)
    }
}

/// What a helper thread does.
enum Job {
    Whole(Filling),
    Part(Arc<Large>, u64, Vec<u8>),
}

impl Job {
    fn run(self, compress: bool) -> io::Result<()> {
        match self {
            Job::Whole(filling) => filling.write(compress),
            Job::Part(large, index, data) => {
                let path = large.path.clone();
                large.write(index, data).map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", path.display())))
            }
        }
    }
}

/// Sets a written file's mode and time.
fn seal(file: &File, mode: u32, mtime: u64) -> io::Result<()> {
    set_file_mode(file, mode)?;
    let _ = file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime));
    Ok(())
}

/// Threads that fill files. The files are created in archive order before they get here, so
/// what exists at a path never depends on how far the helpers are.
struct Helpers {
    /// Whether the files are compressed: the volume can, and macOS's encoder is there.
    compress: bool,
    /// None once [`Helpers::finish`] ran.
    work: Option<mpsc::SyncSender<Job>>,
    /// A job failed: the jobs after it are dropped, and [`Helpers::fill`] says why.
    failed: Arc<AtomicBool>,
    /// The first failure, until it is told.
    error: Arc<Mutex<Option<io::Error>>>,
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl Helpers {
    fn new(compress: bool) -> Self {
        let (tx, rx) = mpsc::sync_channel::<Job>(WAITING);
        let rx = Arc::new(Mutex::new(rx));
        // Compressing takes processor time, about as much as decoding.
        let count = if compress { std::thread::available_parallelism().map_or(HELPERS, |n| n.get().max(HELPERS)) } else { HELPERS };
        let (failed, error) = (Arc::new(AtomicBool::new(false)), Arc::new(Mutex::new(None)));
        let threads = (0..count).map(|_| {
            let (rx, failed, error) = (Arc::clone(&rx), Arc::clone(&failed), Arc::clone(&error));
            std::thread::spawn(move || {
                loop {
                    let next = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                    let Ok(job) = next else { return };
                    // After an error the rest is taken and dropped, so the sender never waits for good.
                    if failed.load(Ordering::Acquire) {
                        continue;
                    }
                    if let Err(e) = job.run(compress) {
                        error.lock().unwrap_or_else(|p| p.into_inner()).get_or_insert(e);
                        failed.store(true, Ordering::Release);
                    }
                }
            })
        });
        let threads = threads.collect();
        Helpers { compress, work: Some(tx), failed, error, threads }
    }

    /// Hands `job` to a thread. Once one failed, waits for all to end and gives the first error instead.
    fn fill(&mut self, job: Job) -> io::Result<()> {
        self.check()?;
        match &self.work {
            Some(work) => work.send(job).map_err(|_| io::Error::other("the threads that write files are gone")),
            None => job.run(self.compress),
        }
    }

    /// The first error, as soon as a job failed; no thread still writes then.
    fn check(&mut self) -> io::Result<()> {
        if !self.failed.load(Ordering::Acquire) {
            return Ok(());
        }
        self.finish()?;
        Err(io::Error::other("a file could not be written"))
    }

    /// Waits until every file is written; the first error, if one failed.
    fn finish(&mut self) -> io::Result<()> {
        self.work = None;
        let mut panicked = false;
        for t in self.threads.drain(..) {
            panicked |= t.join().is_err();
        }
        match self.error.lock().unwrap_or_else(|p| p.into_inner()).take() {
            Some(e) => Err(e),
            None if panicked => Err(io::Error::other("a thread that writes files panicked")),
            None => Ok(()),
        }
    }
}

/// An expansion that failed leaves no thread writing into a directory its caller may remove.
impl Drop for Helpers {
    fn drop(&mut self) {
        let _ = self.finish();
    }
}

/// The streaming odc reader and writer.
struct CpioWriter {
    dest: PathBuf,
    phase: Phase,
    /// Bytes of a header or name split across feeds.
    buf: Vec<u8>,
    stats: ExpandStats,
    /// Files with several links, by (device, inode): where the first was written, and how many bytes.
    links: HashMap<(u64, u64), (PathBuf, u64)>,
    /// Every entry's name in lower case: an archive that names a path twice would expand differently on a
    /// volume that tells case apart than on one that doesn't.
    names: HashSet<String>,
    /// Directories whose mode is applied at the end (a read-only one would block its children).
    dir_modes: Vec<(PathBuf, u32)>,
    /// The last parent directory checked for symlinks.
    checked_parent: Option<PathBuf>,
    helpers: Helpers,
    /// The first header was read.
    started: bool,
}

impl CpioWriter {
    fn new(dest: PathBuf) -> Self {
        CpioWriter {
            helpers: Helpers::new(compress::supported(&dest)),
            dest,
            phase: Phase::Header,
            buf: Vec::new(),
            stats: ExpandStats::default(),
            links: HashMap::new(),
            names: HashSet::new(),
            dir_modes: Vec::new(),
            checked_parent: None,
            started: false,
        }
    }

    fn feed(&mut self, mut data: &[u8]) -> Result<(), XipError> {
        self.helpers.check()?;
        while !data.is_empty() {
            match &mut self.phase {
                Phase::Done => return Ok(()),
                Phase::Header => {
                    let take = (ODC_HEADER_LEN - self.buf.len()).min(data.len());
                    self.buf.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    if self.buf.len() == ODC_HEADER_LEN {
                        // Something else from the first byte on is another format, not damage.
                        if !self.started && &self.buf[..6] != ODC_MAGIC {
                            return Err(XipError::Unsupported("the payload isn't an odc cpio archive".into()));
                        }
                        self.started = true;
                        let header = parse_odc(&self.buf)?;
                        self.buf.clear();
                        self.phase = Phase::Name { header };
                    }
                }
                Phase::Name { header } => {
                    let header = *header;
                    let take = (header.name_len - self.buf.len()).min(data.len());
                    self.buf.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    if self.buf.len() == header.name_len {
                        let raw = std::mem::take(&mut self.buf);
                        self.begin_entry(header, &raw).map_err(|e| at_entry(e, &raw))?;
                    }
                }
                Phase::Data { entry, left } => {
                    let take = usize::try_from(*left).unwrap_or(usize::MAX).min(data.len());
                    match &mut entry.sink {
                        Sink::Large(large, part, sent) => {
                            let mut data = &data[..take];
                            while !data.is_empty() {
                                let (now, later) = data.split_at((SMALL as usize - part.len()).min(data.len()));
                                part.extend_from_slice(now);
                                data = later;
                                if part.len() == SMALL as usize {
                                    let full = std::mem::replace(part, Vec::with_capacity(SMALL as usize));
                                    self.helpers.fill(Job::Part(Arc::clone(large), *sent, full))?;
                                    *sent += 1;
                                }
                            }
                        }
                        Sink::Small(_, bytes) | Sink::Link(bytes) => bytes.extend_from_slice(&data[..take]),
                        Sink::Filler(at) => {
                            if !is_filler(*at, &data[..take]) {
                                let path = entry.path.display();
                                return Err(XipError::Unsupported(format!("{path}: another name of a file, with bytes of its own")));
                            }
                            *at += take as u64;
                        }
                        Sink::Skip => {}
                    }
                    *left -= take as u64;
                    data = &data[take..];
                    if *left == 0 {
                        let Phase::Data { entry, .. } = std::mem::replace(&mut self.phase, Phase::Header) else { unreachable!() };
                        self.end_entry(entry)?;
                    }
                }
            }
        }
        Ok(())
    }

    fn begin_entry(&mut self, h: OdcHeader, raw: &[u8]) -> Result<(), XipError> {
        let name = raw.strip_suffix(&[0]).ok_or_else(|| XipError::Cpio("a name has no terminator".into()))?;
        let name = std::str::from_utf8(name).map_err(|_| XipError::Cpio("a name is not UTF-8".into()))?;
        if name == TRAILER {
            self.phase = Phase::Done;
            return Ok(());
        }
        let kind = h.mode & S_IFMT;
        let path = match safe_join(&self.dest, name) {
            Some(p) => p,
            None if name == "." || name.is_empty() => {
                self.phase = if h.size == 0 {
                    Phase::Header
                } else {
                    Phase::Data { entry: Entry { path: self.dest.clone(), mode: h.mode, mtime: h.mtime, sink: Sink::Skip }, left: h.size }
                };
                return Ok(());
            }
            None => return Err(XipError::UnsafePath(name.to_string())),
        };
        // By its parts: `./a` and `a` are one path.
        let known = path.strip_prefix(&self.dest).unwrap_or(&path).to_string_lossy().to_lowercase();
        if !self.names.insert(known) {
            return Err(twice(name));
        }
        if let Some(parent) = path.parent() {
            self.ensure_parent(parent, name)?;
        }
        let sink = match kind {
            S_IFDIR => {
                match fs::symlink_metadata(&path) {
                    Ok(m) if m.is_dir() => {}
                    Ok(_) => return Err(XipError::UnsafePath(name.to_string())),
                    Err(_) => fs::create_dir(&path)?,
                }
                self.stats.dirs += 1;
                self.dir_modes.push((path.clone(), h.mode));
                Sink::Skip
            }
            S_IFLNK if h.size > MAX_LINK => {
                return Err(XipError::Cpio(format!("{name}: a symlink target of {} bytes", h.size)));
            }
            S_IFLNK => Sink::Link(Vec::new()),
            S_IFREG => {
                let key = (h.dev, h.ino);
                let first = if h.nlink > 1 { self.links.get(&key).cloned() } else { None };
                match first {
                    // A later name of a file already written: link it. Apple's archives have a file's bytes under
                    // its first name, and as many of filler (`NULLcanary`, then zeros) under each later one,
                    // so those are passed over; only a file whose first name came empty takes them here.
                    Some((first, written)) if written > 0 || h.size == 0 => {
                        if h.size != 0 && h.size != written {
                            return Err(XipError::Unsupported(format!("{name}: another name of a file, with another size")));
                        }
                        self.check_link_source(&first, name)?;
                        Self::unused(&path, name)?;
                        fs::hard_link(&first, &path)?;
                        self.stats.files += 1;
                        Sink::Filler(0)
                    }
                    Some((first, _)) => {
                        self.check_link_source(&first, name)?;
                        Self::unused(&path, name)?;
                        fs::hard_link(&first, &path)?;
                        self.stats.files += 1;
                        self.links.insert(key, (path.clone(), h.size));
                        filling(open_existing(&path)?, &path, h, self.helpers.compress)
                    }
                    None => {
                        Self::unused(&path, name)?;
                        if h.nlink > 1 {
                            self.links.insert(key, (path.clone(), h.size));
                        }
                        self.stats.files += 1;
                        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
                        filling(file, &path, h, self.helpers.compress)
                    }
                }
            }
            other => return Err(XipError::Unsupported(format!("file type {other:o} for {name}"))),
        };
        let entry = Entry { path, mode: h.mode, mtime: h.mtime, sink };
        if h.size == 0 {
            self.end_entry(entry)?;
            self.phase = Phase::Header;
        } else {
            self.phase = Phase::Data { entry, left: h.size };
        }
        Ok(())
    }

    fn end_entry(&mut self, entry: Entry) -> Result<(), XipError> {
        match entry.sink {
            // One with more names may be opened again under the next, for its bytes: it is sealed here, in order.
            Sink::Small(file, data) if data.is_empty() => seal(&file, entry.mode, entry.mtime)?,
            Sink::Small(file, data) => {
                self.stats.bytes += data.len() as u64;
                self.helpers.fill(Job::Whole(Filling { file, data, mode: entry.mode, mtime: entry.mtime }))?;
            }
            Sink::Large(large, part, sent) => {
                self.stats.bytes += large.size;
                if !part.is_empty() {
                    self.helpers.fill(Job::Part(large, sent, part))?;
                }
            }
            Sink::Link(target) => {
                let target = String::from_utf8(target).map_err(|_| XipError::Cpio("a symlink target is not UTF-8".into()))?;
                Self::unused(&entry.path, &target)?;
                make_symlink(&target, &entry.path)?;
                self.stats.symlinks += 1;
            }
            Sink::Filler(_) | Sink::Skip => {}
        }
        Ok(())
    }

    /// Refuses a `path` that is there already: the destination starts empty, so an entry put it there under a
    /// name this volume takes for the same.
    fn unused(path: &Path, name: &str) -> Result<(), XipError> {
        if fs::symlink_metadata(path).is_ok() { Err(twice(name)) } else { Ok(()) }
    }

    /// A hard link's source must still be a regular file with no symlink on its way.
    fn check_link_source(&mut self, first: &Path, name: &str) -> Result<(), XipError> {
        if let Some(parent) = first.parent() {
            self.ensure_parent(parent, name)?;
        }
        match fs::symlink_metadata(first) {
            Ok(m) if m.is_file() => Ok(()),
            _ => Err(XipError::UnsafePath(name.to_string())),
        }
    }

    /// Create `parent` if missing and refuse a path that runs through a symlink.
    fn ensure_parent(&mut self, parent: &Path, name: &str) -> Result<(), XipError> {
        if self.checked_parent.as_deref() == Some(parent) {
            return Ok(());
        }
        let rel = parent.strip_prefix(&self.dest).map_err(|_| XipError::UnsafePath(name.to_string()))?;
        let mut cur = self.dest.clone();
        for c in rel.components() {
            cur.push(c);
            match fs::symlink_metadata(&cur) {
                Ok(m) if m.is_dir() => {}
                Ok(_) => return Err(XipError::UnsafePath(name.to_string())),
                Err(_) => fs::create_dir(&cur)?,
            }
        }
        self.checked_parent = Some(parent.to_path_buf());
        Ok(())
    }

    fn finish(mut self) -> Result<ExpandStats, XipError> {
        match self.phase {
            Phase::Done => {}
            Phase::Header if self.buf.is_empty() => return Err(XipError::Cpio("no `TRAILER!!!` entry".into())),
            _ => return Err(XipError::Cpio("the archive ends inside an entry".into())),
        }
        self.helpers.finish()?;
        // Children before parents, so a read-only directory is sealed last.
        while let Some((path, mode)) = self.dir_modes.pop() {
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                set_dir_mode(&path, mode)?;
            }
        }
        Ok(self.stats)
    }
}

/// How the bytes of the new or emptied `file` at `path` are taken.
fn filling(file: File, path: &Path, h: OdcHeader, compress: bool) -> Sink {
    if h.size <= SMALL {
        return Sink::Small(file, Vec::with_capacity(h.size as usize));
    }
    let way = if compress { Way::Open } else { Way::Plain };
    let parts = Mutex::new(Parts { way, next: 0, written: 0, waiting: BTreeMap::new() });
    let large = Large { path: path.to_owned(), file, size: h.size, mode: h.mode, mtime: h.mtime, parts };
    Sink::Large(Arc::new(large), Vec::with_capacity(SMALL as usize), 0)
}

/// Open a file this expansion wrote for writing from the start, never following a symlink. It has its own mode
/// by now, often a read-only one: the caller seals it again.
fn open_existing(path: &Path) -> io::Result<File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    let mut o = fs::OpenOptions::new();
    o.write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)
}

/// Names the entry an I/O error is about.
fn at_entry(e: XipError, raw_name: &[u8]) -> XipError {
    let XipError::Io(e) = e else { return e };
    let name = String::from_utf8_lossy(raw_name);
    XipError::Io(io::Error::new(e.kind(), format!("{}: {e}", name.trim_end_matches('\0'))))
}

fn twice(name: &str) -> XipError {
    XipError::Cpio(format!("{name} is in the archive twice"))
}

/// Whether `data`, from byte `at` on, is what Apple's archives have under a file's later names.
fn is_filler(at: u64, data: &[u8]) -> bool {
    let mark = FILLER.get(usize::try_from(at).unwrap_or(usize::MAX)..).unwrap_or_default();
    let (head, rest) = data.split_at(mark.len().min(data.len()));
    (mark.starts_with(head) || head.iter().all(|b| *b == 0)) && rest.iter().all(|b| *b == 0)
}

/// `name` under `dest` when every component is a plain name; `None` for `.`, `..` or an absolute path.
fn safe_join(dest: &Path, name: &str) -> Option<PathBuf> {
    let mut out = dest.to_path_buf();
    let mut any = false;
    for c in Path::new(name).components() {
        match c {
            Component::Normal(n) => {
                out.push(n);
                any = true;
            }
            Component::CurDir => {}
            _ => return None,
        }
    }
    any.then_some(out)
}

fn parse_odc(h: &[u8]) -> Result<OdcHeader, XipError> {
    if &h[..6] != ODC_MAGIC {
        return Err(XipError::Cpio("an entry has no `070707` magic".into()));
    }
    let field = |at: usize, len: usize| -> Result<u64, XipError> {
        std::str::from_utf8(&h[at..at + len])
            .ok()
            .and_then(|s| u64::from_str_radix(s, 8).ok())
            .ok_or_else(|| XipError::Cpio("a header field is not octal".into()))
    };
    Ok(OdcHeader {
        dev: field(6, 6)?,
        ino: field(12, 6)?,
        mode: u32::try_from(field(18, 6)?).map_err(|_| XipError::Cpio("mode".into()))?,
        nlink: field(36, 6)?,
        mtime: field(48, 11)?,
        name_len: usize::try_from(field(59, 6)?).map_err(|_| XipError::Cpio("name length".into()))?,
        size: field(65, 11)?,
    })
    .and_then(|h| if h.name_len == 0 || h.name_len > 4096 { Err(XipError::Cpio("a name length out of range".into())) } else { Ok(h) })
}

#[cfg(unix)]
fn set_file_mode(file: &File, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(mode & 0o7777))
}

#[cfg(not(unix))]
fn set_file_mode(_: &File, _: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn set_dir_mode(path: &Path, mode: u32) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(mode & 0o7777))
}

#[cfg(not(unix))]
fn set_dir_mode(_: &Path, _: u32) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn make_symlink(target: &str, link: &Path) -> Result<(), XipError> {
    std::os::unix::fs::symlink(target, link).map_err(XipError::Io)
}

#[cfg(not(unix))]
fn make_symlink(_: &str, link: &Path) -> Result<(), XipError> {
    Err(XipError::Unsupported(format!("symlink {} needs a Unix host", link.display())))
}

#[cfg(test)]
#[path = "xip_tests.rs"]
mod tests;
