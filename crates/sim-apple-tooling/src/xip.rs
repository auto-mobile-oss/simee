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
//! [`expand`] reads the chunks in order, decodes them on worker threads (xz dominates the time)
//! and hands the results to the cpio writer in order, so files are created in archive order with a
//! bounded number of chunks in flight; a few more threads fill the small ones. It does not check
//! the signature (`pkgutil`'s job, run before expanding) or the table of contents' checksum.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};

const XAR_MAGIC: u32 = 0x7861_7221;
const XAR_HEADER_LEN: u64 = 28;
/// A table of contents past this size is not an Xcode xip (they are a few kilobytes).
const MAX_TOC: u64 = 64 << 20;
/// A pbzx chunk past this size is refused (Xcode's are 16 MiB).
const MAX_CHUNK: u64 = 64 << 20;
const ODC_HEADER_LEN: usize = 76;
const ODC_MAGIC: &[u8] = b"070707";
const TRAILER: &str = "TRAILER!!!";
const S_IFMT: u32 = 0o170_000;
const S_IFREG: u32 = 0o100_000;
const S_IFDIR: u32 = 0o040_000;
const S_IFLNK: u32 = 0o120_000;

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
    /// Valid, but something this reader doesn't do (a member encoding, a file type, a platform).
    Unsupported(String),
}

impl fmt::Display for XipError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XipError::Io(e) => write!(f, "xip: {e}"),
            XipError::NotXar(m) => write!(f, "not an xip: {m}"),
            XipError::Pbzx(m) => write!(f, "xip content is damaged: {m}"),
            XipError::Cpio(m) => write!(f, "xip payload is damaged: {m}"),
            XipError::UnsafePath(p) => write!(f, "xip entry {p:?} would leave the destination"),
            XipError::Unsupported(m) => write!(f, "xip: {m}"),
        }
    }
}

impl std::error::Error for XipError {}

impl From<io::Error> for XipError {
    fn from(e: io::Error) -> Self {
        XipError::Io(e)
    }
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
}

/// A xar archive's table of contents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Xar {
    /// Where the heap starts in the file.
    pub heap_start: u64,
    pub files: Vec<XarFile>,
}

impl Xar {
    pub fn find(&self, path: &str) -> Option<&XarFile> {
        self.files.iter().find(|f| f.path == path)
    }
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
    let files = parse_toc(&xml)?;
    let heap_start = header_len.checked_add(packed).ok_or_else(|| XipError::NotXar("offset out of range".into()))?;
    Ok(Xar { heap_start, files })
}

/// The files of a xar table of contents. A small tag scanner: the table is machine-written and
/// only `file`, `name`, `data`, `offset`, `length`, `size` and `encoding` matter.
fn parse_toc(xml: &str) -> Result<Vec<XarFile>, XipError> {
    struct Open {
        name: String,
        file: Option<XarFile>,
    }
    let bad = |m: &str| XipError::NotXar(format!("table of contents: {m}"));
    let mut stack: Vec<Open> = Vec::new();
    let mut files = Vec::new();
    let mut in_data = 0usize;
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
                    file: Some(XarFile { path: parent, offset: 0, length: 0, size: 0, encoding: String::new() }),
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
    Ok(files)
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
            return Err(XipError::Pbzx("no `pbzx` magic".into()));
        }
        Ok(PbzxReader { r, left: len.saturating_sub(12) })
    }

    /// The next chunk, or `None` at a clean end.
    fn next_chunk(&mut self) -> Result<Option<Chunk>, XipError> {
        let mut h = [0u8; 16];
        let mut got = 0;
        while got < h.len() {
            match self.r.read(&mut h[got..])? {
                0 if got == 0 => return Ok(None),
                0 => return Err(XipError::Pbzx("a chunk header is cut short".into())),
                n => got += n,
            }
        }
        let size = be_u64(&h[0..8]);
        let stored_len = be_u64(&h[8..16]);
        self.left = self.left.saturating_sub(16);
        if size > MAX_CHUNK || stored_len > MAX_CHUNK || stored_len > self.left {
            return Err(XipError::Pbzx(format!("a chunk of {size}/{stored_len} bytes")));
        }
        let mut stored = vec![0u8; stored_len as usize];
        self.r.read_exact(&mut stored).map_err(|_| XipError::Pbzx("a chunk is cut short".into()))?;
        self.left -= stored_len;
        Ok(Some(Chunk { size, stored }))
    }
}

/// A sink that fails once more than `cap` bytes arrive, so a chunk that expands past its declared
/// size is stopped, not buffered.
struct Capped {
    buf: Vec<u8>,
    cap: usize,
}

impl Write for Capped {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.buf.len() + data.len() > self.cap {
            return Err(io::Error::other("a chunk expands past its declared size"));
        }
        self.buf.extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn decode_chunk(c: Chunk) -> Result<Vec<u8>, XipError> {
    if c.stored.len() as u64 == c.size {
        return Ok(c.stored);
    }
    let mut out = Capped { buf: Vec::with_capacity(c.size as usize), cap: c.size as usize };
    lzma_rs::xz_decompress(&mut &c.stored[..], &mut out).map_err(|e| XipError::Pbzx(format!("xz: {e}")))?;
    let out = out.buf;
    if out.len() as u64 != c.size {
        return Err(XipError::Pbzx(format!("a chunk decoded to {} bytes, not {}", out.len(), c.size)));
    }
    Ok(out)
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

/// Expand the xip in `r` into `dest` (created if missing).
pub fn expand<R: Read + Seek + Send>(r: &mut R, dest: &Path, opts: &ExpandOptions) -> Result<ExpandStats, XipError> {
    let xar = read_xar(r)?;
    let content = xar.find("Content").ok_or_else(|| XipError::NotXar("no `Content` member".into()))?;
    if content.encoding != "application/octet-stream" && !content.encoding.is_empty() {
        return Err(XipError::Unsupported(format!("`Content` is encoded as {}", content.encoding)));
    }
    let start = xar.heap_start.checked_add(content.offset).ok_or_else(|| XipError::NotXar("offset out of range".into()))?;
    r.seek(SeekFrom::Start(start))?;
    let pbzx = PbzxReader::new(r.take(content.length), content.length)?;
    fs::create_dir_all(dest)?;
    let mut cpio = CpioWriter::new(dest.to_path_buf());
    let chunks = decode_in_order(pbzx, opts, |data| cpio.feed(data))?;
    let mut stats = cpio.finish()?;
    stats.chunks = chunks;
    Ok(stats)
}

/// Read chunks from `pbzx`, decode them on `opts.threads` threads and call `sink` with each decoded
/// chunk in stream order. Returns the chunk count. At most `opts.window` chunks are in flight.
fn decode_in_order<R: Read + Send>(
    mut pbzx: PbzxReader<R>,
    opts: &ExpandOptions,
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
            while let Ok((index, decoded)) = done_rx.recv() {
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
    /// A file written as its bytes come, and how many did.
    File(File, u64),
    /// A file of at most [`SMALL`] bytes, collected here and written by a helper thread.
    Small(File, Vec<u8>),
    Link(Vec<u8>),
    Skip,
}

struct Entry {
    path: PathBuf,
    mode: u32,
    mtime: u64,
    sink: Sink,
}

/// The largest file a helper thread writes. Xcode's 126,000 files are nearly all smaller, and most of
/// the time one takes is system calls, not bytes.
const SMALL: u64 = 1 << 20;
/// Helper threads, and the files that may wait for them (an open descriptor and up to [`SMALL`] bytes each).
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
    fn write(mut self) -> io::Result<()> {
        self.file.write_all(&self.data)?;
        seal(&self.file, self.mode, self.mtime)
    }
}

/// Sets a written file's mode and time.
fn seal(file: &File, mode: u32, mtime: u64) -> io::Result<()> {
    set_file_mode(file, mode)?;
    let _ = file.set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime));
    Ok(())
}

/// Threads that fill small files. The files are created in archive order before they get here, so
/// what exists at a path never depends on how far the helpers are.
struct Helpers {
    /// None once [`Helpers::finish`] ran.
    work: Option<mpsc::SyncSender<Filling>>,
    threads: Vec<std::thread::JoinHandle<io::Result<()>>>,
}

impl Helpers {
    fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel::<Filling>(WAITING);
        let rx = Arc::new(Mutex::new(rx));
        let threads = (0..HELPERS).map(|_| {
            let rx = Arc::clone(&rx);
            std::thread::spawn(move || {
                let mut result = Ok(());
                loop {
                    let next = rx.lock().unwrap_or_else(|p| p.into_inner()).recv();
                    let Ok(filling) = next else { return result };
                    // After an error the rest is taken and dropped, so the sender never waits for good.
                    if result.is_ok() {
                        result = filling.write();
                    }
                }
            })
        });
        Helpers { work: Some(tx), threads: threads.collect() }
    }

    fn fill(&self, filling: Filling) -> io::Result<()> {
        match &self.work {
            Some(work) => work.send(filling).map_err(|_| io::Error::other("the threads that write files are gone")),
            None => filling.write(),
        }
    }

    /// Waits until every file is written; the first error, if one failed.
    fn finish(&mut self) -> io::Result<()> {
        self.work = None;
        let mut all = Ok(());
        for t in self.threads.drain(..) {
            all = all.and(t.join().unwrap_or_else(|_| Err(io::Error::other("a thread that writes files panicked"))));
        }
        all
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
    /// Files with several links, by (device, inode): where the first was written.
    links: HashMap<(u64, u64), PathBuf>,
    /// Directories whose mode is applied at the end (a read-only one would block its children).
    dir_modes: Vec<(PathBuf, u32)>,
    /// The last parent directory checked for symlinks.
    checked_parent: Option<PathBuf>,
    helpers: Helpers,
}

impl CpioWriter {
    fn new(dest: PathBuf) -> Self {
        CpioWriter {
            dest,
            phase: Phase::Header,
            buf: Vec::new(),
            stats: ExpandStats::default(),
            links: HashMap::new(),
            dir_modes: Vec::new(),
            checked_parent: None,
            helpers: Helpers::new(),
        }
    }

    fn feed(&mut self, mut data: &[u8]) -> Result<(), XipError> {
        while !data.is_empty() {
            match &mut self.phase {
                Phase::Done => return Ok(()),
                Phase::Header => {
                    let take = (ODC_HEADER_LEN - self.buf.len()).min(data.len());
                    self.buf.extend_from_slice(&data[..take]);
                    data = &data[take..];
                    if self.buf.len() == ODC_HEADER_LEN {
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
                        self.begin_entry(header, &raw)?;
                    }
                }
                Phase::Data { entry, left } => {
                    let take = usize::try_from(*left).unwrap_or(usize::MAX).min(data.len());
                    match &mut entry.sink {
                        Sink::File(w, written) => {
                            w.write_all(&data[..take])?;
                            *written += take as u64;
                        }
                        Sink::Small(_, bytes) | Sink::Link(bytes) => bytes.extend_from_slice(&data[..take]),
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
            S_IFLNK => Sink::Link(Vec::new()),
            S_IFREG => {
                let key = (h.dev, h.ino);
                let first = if h.nlink > 1 { self.links.get(&key).cloned() } else { None };
                match first {
                    // A later name of a file already written: link it, and take the bytes if this
                    // entry carries them (newc puts them on the last name).
                    Some(first) if h.size == 0 => {
                        self.check_link_source(&first, name)?;
                        self.replace(&path)?;
                        fs::hard_link(&first, &path)?;
                        self.stats.files += 1;
                        Sink::Skip
                    }
                    Some(first) => {
                        self.check_link_source(&first, name)?;
                        self.replace(&path)?;
                        fs::hard_link(&first, &path)?;
                        self.stats.files += 1;
                        Sink::File(open_existing(&path)?, 0)
                    }
                    None => {
                        self.replace(&path)?;
                        if h.nlink > 1 {
                            self.links.insert(key, path.clone());
                        }
                        self.stats.files += 1;
                        let file = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
                        // One with more names may be opened again under the next: it is written here, in order.
                        if h.size <= SMALL && h.nlink <= 1 {
                            Sink::Small(file, Vec::with_capacity(h.size as usize))
                        } else {
                            Sink::File(file, 0)
                        }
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
            Sink::File(file, written) => {
                self.stats.bytes += written;
                seal(&file, entry.mode, entry.mtime)?;
            }
            Sink::Small(file, data) => {
                self.stats.bytes += data.len() as u64;
                self.helpers.fill(Filling { file, data, mode: entry.mode, mtime: entry.mtime })?;
            }
            Sink::Link(target) => {
                let target = String::from_utf8(target).map_err(|_| XipError::Cpio("a symlink target is not UTF-8".into()))?;
                self.replace(&entry.path)?;
                make_symlink(&target, &entry.path)?;
                self.stats.symlinks += 1;
            }
            Sink::Skip => {}
        }
        Ok(())
    }

    /// Remove whatever is at `path` and forget what was recorded at or under it: a hard-link
    /// source, a directory mode to apply at the end, the verified parent. Everything recorded exists,
    /// so where nothing was there is nothing to forget: a fresh expansion never searches the records
    /// (Xcode has 126,000 files and 11,000 directories).
    fn replace(&mut self, path: &Path) -> io::Result<()> {
        if !remove_if_exists(path)? {
            return Ok(());
        }
        self.links.retain(|_, p| !p.starts_with(path));
        self.dir_modes.retain(|(p, _)| !p.starts_with(path));
        self.checked_parent = None;
        Ok(())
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

/// Open a file that exists for writing from the start, never following a symlink.
fn open_existing(path: &Path) -> io::Result<File> {
    let mut o = fs::OpenOptions::new();
    o.write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW);
    }
    o.open(path)
}

/// Removes what is at `path`; whether anything was.
fn remove_if_exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => fs::remove_dir_all(path)?,
        Ok(_) => fs::remove_file(path)?,
        Err(_) => return Ok(false),
    }
    Ok(true)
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
