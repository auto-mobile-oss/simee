//! A client for a running emulator's display socket (`<avd>/simee/display.sock`, protocol in
//! `sim_core::stream`): input lines out, frames in. Frames arrive on the socket, or, for a client
//! that asked ([`Display::request_shared`]), in a shared ring file the emulator writes and this
//! side reads with `pread` ([`Frames`] takes either). A client that asked for IOSurfaces
//! (`Input::Surfaces`) gets their records from [`Frames::newest_into`]; the surface itself comes
//! over Mach, which this crate doesn't touch.

use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use emu_avd::display_link::{self, Stream};
use emu_proto::frame_trace::{self, Stage};
use sim_core::hostfs::FileExt;
use sim_core::rotation::Rotation;
use sim_core::stream::{FrameHeader, HEADER_LEN, Input, Record, ring};

/// Readies the calling thread to read a device's frames: `USER_INTERACTIVE` (which brings timer
/// latency tier 0) on macOS, nothing elsewhere. The desktop's frame reader calls it first, so a host
/// compiling doesn't queue it behind default-class work. A safe wrapper over `emu_hvf::host`, whose
/// `unsafe` stays there (docs/research/frame-path-qos.md).
pub fn prioritize_frame_thread() {
    emu_hvf::host::set_frame_thread();
}

/// The display socket of the AVD in `avd_dir`: `<avd>/simee/display.sock`, or on Windows the
/// named pipe `\\.\pipe\simee-display-<hash>` ([`display_link::endpoint`]).
pub fn socket(avd_dir: &Path) -> PathBuf {
    display_link::endpoint(avd_dir)
}

/// What to add to a failed connect. Under a deep AVD home emu serves the socket at a short path
/// ([`display_link::endpoint`]), so the hint names the AVD's own `display.sock` as well. Otherwise
/// the path's length when it is over a socket's limit, else whether the device runs with a display.
fn hint(avd_dir: &Path, path: &Path) -> String {
    // The canonical path, which `display_link::endpoint` decides on: on macOS `/tmp` is `/private/tmp`.
    let canonical = std::fs::canonicalize(avd_dir).unwrap_or_else(|_| avd_dir.to_path_buf());
    let own = emu_avd::state_dir(&canonical).join("display.sock");
    if cfg!(unix) && path != own {
        let why = if display_link::length_note(&own).is_empty() { "on a drive without Unix sockets" } else { "too long for a Unix socket" };
        return format!(
            " (is the device running with a display? Its socket is {}, {why}: emu serves it at {})",
            own.display(),
            path.display()
        );
    }
    match display_link::length_note(path) {
        note if note.is_empty() => " (is the device running with a display?)".to_owned(),
        note => note,
    }
}

/// One connection to a display socket.
pub struct Display {
    stream: Stream,
}

impl Display {
    pub fn connect(avd_dir: &Path) -> Result<Display, String> {
        let path = socket(avd_dir);
        let stream = Stream::connect(&path).map_err(|e| format!("{}: {e}{}", path.display(), hint(avd_dir, &path)))?;
        Ok(Display { stream })
    }

    /// Sends one input line.
    pub fn send(&mut self, input: &Input) -> Result<(), String> {
        let mut line = input.to_line();
        line.push('\n');
        self.stream.write_all(line.as_bytes()).map_err(|e| e.to_string())
    }

    /// Asks for frames through the shared ring rather than the socket. Send it before `hello`;
    /// an emulator that predates the ring ignores it and keeps sending frames on the socket.
    pub fn request_shared(&mut self) -> Result<(), String> {
        self.send(&Input::Shared)
    }

    /// Asks for a turned device's frames as the panel lies, with how to turn them
    /// ([`Frames::rotation`]), for a client that turns them as it draws. Send it before `hello`;
    /// an emulator that predates it ignores it, and its frames are never turned.
    pub fn request_rotation(&mut self) -> Result<(), String> {
        self.send(&Input::Rotates)
    }

    /// Caps the frame rate at `fps` (`fps <n>`, 1 to 240). Send it before `hello`; an emulator
    /// that predates it ignores the line, and so does `sim_core::stream`'s parser.
    pub fn cap_fps(&mut self, fps: u32) -> Result<(), String> {
        self.stream.write_all(format!("fps {fps}\n").as_bytes()).map_err(|e| e.to_string())
    }

    /// A second handle on the same connection (for a reader thread).
    pub fn try_clone(&self) -> Result<Stream, String> {
        self.stream.try_clone().map_err(|e| e.to_string())
    }
}

/// What a running emulator's guest turned its display to, as the turns happen: a display
/// connection of its own that asks for frames as the panel lies (`rotates`), so the emulator
/// sends an `EMUO` record ([`Record::Rotation`]) ahead of the first frame after each turn. Its
/// frames are the smallest the emulator makes, at a few a second, and are never read. Dropping
/// it closes the connection, and its thread ends.
pub struct RotationWatch {
    stream: Stream,
    /// Cleared when the connection ends on the emulator's side (it quit or restarted).
    running: Arc<AtomicBool>,
}

/// Frames a [`RotationWatch`] asks for per second: a turn is seen within this many of one.
const WATCH_FPS: u32 = 10;
/// The `hello` width a [`RotationWatch`] asks for: frames this narrow cost the emulator a few
/// bytes each.
const WATCH_WIDTH: u32 = 16;

impl RotationWatch {
    /// Watches the AVD in `avd_dir`: `on_turn` gets the guest's rotation from the emulator's first
    /// record (where it is when the watch starts), then each turn, on the watch's own thread.
    pub fn start(avd_dir: &Path, on_turn: impl FnMut(Rotation) + Send + 'static) -> Result<RotationWatch, String> {
        let mut display = Display::connect(avd_dir)?;
        display.request_rotation()?;
        display.cap_fps(WATCH_FPS)?;
        display.send(&Input::Hello { max_width: WATCH_WIDTH })?;
        let mut frames = Frames::new(display.try_clone()?).on_rotation(on_turn);
        let running = Arc::new(AtomicBool::new(true));
        let ended = running.clone();
        std::thread::Builder::new()
            .name("simee-rotation".into())
            .spawn(move || {
                // Returns only when the connection ends: every frame is passed over unread.
                let _ = frames.next_frame_when(|| false);
                ended.store(false, Ordering::Release);
            })
            .map_err(|e| e.to_string())?;
        Ok(RotationWatch { stream: display.stream, running })
    }

    /// Whether the connection is still up: false once the emulator closed it (it quit, or
    /// restarted and serves a new socket), after which the watch sees no more turns.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
}

impl Drop for RotationWatch {
    fn drop(&mut self) {
        let _ = display_link::shutdown(&self.stream);
    }
}

/// Reads one frame: its header and RGBA rows. Only frames sent on the socket; [`Frames`] also
/// takes them from the shared ring.
pub fn read_frame(r: &mut impl Read) -> std::io::Result<(FrameHeader, Vec<u8>)> {
    let mut hdr = [0u8; HEADER_LEN];
    r.read_exact(&mut hdr)?;
    let header = FrameHeader::decode(&hdr).map_err(std::io::Error::other)?;
    Ok((header, read_exactly(r, header.len as usize)?))
}

/// `len` bytes, read straight into reserved capacity: no zero-fill of a multi-megabyte frame
/// first.
fn read_exactly(r: &mut impl Read, len: usize) -> std::io::Result<Vec<u8>> {
    let mut out = Vec::new();
    read_exactly_into(r, len, &mut out)?;
    Ok(out)
}

/// [`read_exactly`] into `out`, replacing what it held: a buffer that already has room for `len`
/// bytes is refilled without allocating.
fn read_exactly_into(r: &mut impl Read, len: usize, out: &mut Vec<u8>) -> std::io::Result<()> {
    out.clear();
    out.reserve_exact(len);
    r.take(len as u64).read_to_end(out)?;
    if out.len() != len {
        return Err(std::io::ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

/// Bytes of socket input read ahead: room for 256 queued ring notices, so one `read` sees every
/// notice that piled up while the previous frame was being read and shown.
const READ_AHEAD: usize = 8 * 1024;

/// What [`Frames::newest_into`] read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Next {
    /// A frame whose RGBA rows are now in the buffer.
    Pixels(FrameHeader),
    /// A frame the server handed over as IOSurface `seq` (`sim_core::stream::Record::Surface`):
    /// its surface is in the client's Mach port, and the client sends `release <seq>` when done.
    Surface { header: FrameHeader, seq: u32 },
}

/// The frames of one display connection, wherever the server puts their pixels.
pub struct Frames<R> {
    /// Buffered, so the notices already waiting on the socket are visible without another
    /// syscall (a read returns what has arrived; it doesn't wait to fill the buffer).
    reader: BufReader<R>,
    ring: Option<Ring>,
    /// Where to ask for socket frames when an announced ring can't be opened.
    fallback: Option<Stream>,
    /// Frames announced in the ring but overwritten before they could be read (or in a ring
    /// that couldn't be opened).
    pub torn: u64,
    /// Ring frames skipped unread because a newer one was already announced behind them.
    pub superseded: u64,
    /// Frames passed over unread because nobody wanted them ([`Frames::next_frame_when`]).
    pub skipped: u64,
    /// How far to turn the frame just read, clockwise, to show it upright (after
    /// [`Display::request_rotation`]; always upright without it).
    pub rotation: Rotation,
    /// Told each rotation record ([`Frames::on_rotation`]).
    on_rotation: Option<Box<dyn FnMut(Rotation) + Send>>,
    /// The frame trace lane this connection stamps on ([`Frames::trace_lane`]); 0 until it
    /// takes one.
    lane: u16,
}

impl<R: Read> Frames<R> {
    pub fn new(reader: R) -> Frames<R> {
        Frames {
            reader: BufReader::with_capacity(READ_AHEAD, reader),
            ring: None,
            fallback: None,
            torn: 0,
            superseded: 0,
            skipped: 0,
            rotation: Rotation::Deg0,
            on_rotation: None,
            lane: 0,
        }
    }

    /// The frame trace lane this connection stamps `Recv` and `Ready` on, taken from
    /// `frame_trace::client_lane` the first time it is asked for (or a frame is read): two
    /// devices' connections in one process stamp the same frame numbers, and each keeps its own
    /// times. A connection that never reads a frame (a rotation watch) takes none. The caller
    /// stamps its own later stages (`Handed`, `Shown`) on the same lane.
    pub fn trace_lane(&mut self) -> u16 {
        if self.lane == 0 {
            self.lane = frame_trace::client_lane();
        }
        self.lane
    }

    /// Calls `f` with each rotation record as it is read, before the frames it applies to: the
    /// emulator sends one ahead of the first frame (where the guest's display is) and one after
    /// each turn, to a client that asked ([`Display::request_rotation`]).
    pub fn on_rotation(mut self, f: impl FnMut(Rotation) + Send + 'static) -> Frames<R> {
        self.on_rotation = Some(Box::new(f));
        self
    }

    /// The ring notice already read ahead behind the current record, if the next record is one.
    /// Only whole buffered records count: this never blocks or reads.
    fn queued_notice(&mut self) -> Option<(FrameHeader, u32)> {
        let raw: &[u8; HEADER_LEN] = self.reader.buffer().get(..HEADER_LEN)?.try_into().ok()?;
        match Record::decode(raw) {
            Ok(Record::Shared { header, slot }) => {
                self.reader.consume(HEADER_LEN);
                Some((header, slot))
            }
            _ => None,
        }
    }

    /// When an announced ring can't be opened (another user's file, a sandbox), ask for frames on
    /// the socket through `writer` (the connection's write side) instead of skipping them.
    pub fn with_fallback(mut self, writer: Stream) -> Frames<R> {
        self.fallback = Some(writer);
        self
    }

    /// The next whole frame, one per announcement, in order: its header and RGBA rows. Ring
    /// announcements are followed, and a frame the server overwrote before it was read (or that
    /// names a ring this side couldn't open) is skipped for the next one.
    pub fn next_frame(&mut self) -> std::io::Result<(FrameHeader, Vec<u8>)> {
        self.read_next(false, || true)
    }

    /// Like [`Frames::next_frame`], but a client that fell behind (a window showing frames) gets
    /// only the newest of the ring frames already announced: the ones before it are skipped
    /// unread (counted in `superseded`). Socket frames and ring announcements are never skipped.
    pub fn newest_frame(&mut self) -> std::io::Result<(FrameHeader, Vec<u8>)> {
        self.read_next(true, || true)
    }

    /// [`Frames::next_frame`], reading a frame's pixels only if `wanted()` says so when it
    /// arrives: one nobody wants (its window is hidden) is passed over without reading it from
    /// the ring (a socket frame's bytes are drained without keeping them).
    pub fn next_frame_when(&mut self, wanted: impl Fn() -> bool) -> std::io::Result<(FrameHeader, Vec<u8>)> {
        self.read_next(false, wanted)
    }

    /// [`Frames::newest_frame`] with [`Frames::next_frame_when`]'s `wanted()`: a shown window gets
    /// the newest announced frame, a hidden one reads none.
    pub fn newest_frame_when(&mut self, wanted: impl Fn() -> bool) -> std::io::Result<(FrameHeader, Vec<u8>)> {
        self.read_next(true, wanted)
    }

    /// [`Frames::newest_frame_when`], reading the frame's pixels into `buf` (replacing what it
    /// held) rather than a new buffer: a window that gets its previous frame's buffer back
    /// (Rune's `Pixels::replace`) refills it, so a steady stream allocates nothing per frame.
    /// `buf` holds nothing useful after an error.
    pub fn newest_frame_into(&mut self, buf: &mut Vec<u8>, wanted: impl Fn() -> bool) -> std::io::Result<FrameHeader> {
        self.read_next_into(true, wanted, buf)
    }

    /// [`Frames::newest_frame_into`] for a client that asked for IOSurfaces: a surface record is
    /// returned as it is ([`Next::Surface`], never skipped, since each one has to be released),
    /// and any other frame's pixels are read into `buf`.
    pub fn newest_into(&mut self, buf: &mut Vec<u8>, wanted: impl Fn() -> bool) -> std::io::Result<Next> {
        self.read_record(true, wanted, buf, true)
    }

    fn read_next(&mut self, skip_to_newest: bool, wanted: impl Fn() -> bool) -> std::io::Result<(FrameHeader, Vec<u8>)> {
        let mut rgba = Vec::new();
        let header = self.read_next_into(skip_to_newest, wanted, &mut rgba)?;
        Ok((header, rgba))
    }

    fn read_next_into(&mut self, skip_to_newest: bool, wanted: impl Fn() -> bool, buf: &mut Vec<u8>) -> std::io::Result<FrameHeader> {
        match self.read_record(skip_to_newest, wanted, buf, false)? {
            Next::Pixels(header) => Ok(header),
            // Never returned without `surfaces`.
            Next::Surface { .. } => Err(std::io::Error::other("unexpected surface frame")),
        }
    }

    /// The next frame; surface records are returned when `surfaces`, else passed over (a client
    /// that never asked for them gets none).
    fn read_record(&mut self, skip_to_newest: bool, wanted: impl Fn() -> bool, buf: &mut Vec<u8>, surfaces: bool) -> std::io::Result<Next> {
        loop {
            let mut hdr = [0u8; HEADER_LEN];
            self.reader.read_exact(&mut hdr)?;
            match Record::decode(&hdr).map_err(std::io::Error::other)? {
                Record::Frame(header) if !wanted() => {
                    let len = u64::from(header.len);
                    if std::io::copy(&mut (&mut self.reader).take(len), &mut std::io::sink())? != len {
                        return Err(std::io::ErrorKind::UnexpectedEof.into());
                    }
                    self.skipped += 1;
                }
                Record::Frame(header) => {
                    frame_trace::mark_lane(self.trace_lane(), header.frame, Stage::Recv);
                    read_exactly_into(&mut self.reader, header.len as usize, buf)?;
                    frame_trace::mark_lane(self.lane, header.frame, Stage::Ready);
                    return Ok(Next::Pixels(header));
                }
                Record::Surface { header, seq } if surfaces => return Ok(Next::Surface { header, seq }),
                Record::Surface { .. } => self.skipped += 1,
                Record::Ring { path_len } => {
                    let path = read_exactly(&mut self.reader, path_len as usize)?;
                    // A ring that can't be opened leaves none: its frames are skipped, and the
                    // server is asked to send frames on the socket if there's a way to ask.
                    self.ring = String::from_utf8(path).ok().and_then(|p| Ring::open(&p).ok());
                    if self.ring.is_none()
                        && let Some(w) = self.fallback.as_mut()
                    {
                        w.write_all(format!("{}\n", Input::Socket.to_line()).as_bytes())?;
                    }
                }
                // Before the frames it applies to; a frame ahead of it keeps the turn it had.
                Record::Rotation(r) => {
                    self.rotation = r;
                    if let Some(f) = self.on_rotation.as_mut() {
                        f(r);
                    }
                }
                Record::Shared { .. } if !wanted() => self.skipped += 1,
                Record::Shared { mut header, mut slot } => {
                    // A client that fell behind reads only the newest of the frames announced
                    // so far: the older ones would be replaced before anything showed them.
                    while skip_to_newest && let Some(newer) = self.queued_notice() {
                        self.superseded += 1;
                        (header, slot) = newer;
                    }
                    frame_trace::mark_lane(self.trace_lane(), header.frame, Stage::Recv);
                    match self.ring.as_ref().map(|r| r.read_into(slot, &header, buf)) {
                        Some(Ok(true)) => {
                            frame_trace::mark_lane(self.lane, header.frame, Stage::Ready);
                            return Ok(Next::Pixels(header));
                        }
                        Some(Err(e)) => return Err(e),
                        Some(Ok(false)) | None => self.torn += 1,
                    }
                }
            }
        }
    }
}

/// A shared frame ring, open for reading: a file read with `pread`, or a POSIX shared memory
/// object (announced as `/simee-<pid>-<n>`) mapped read-only, which macOS can't `pread`.
struct Ring {
    source: Source,
    layout: ring::Layout,
}

enum Source {
    File(File),
    #[cfg(unix)]
    Shm(emu_hvf::SharedView),
}

impl Ring {
    fn open(name: &str) -> std::io::Result<Ring> {
        let mut head = [0u8; ring::FILE_HEADER_LEN];
        let source = if ring::parse_shm_name(name).is_some() {
            #[cfg(unix)]
            {
                let view = emu_hvf::SharedView::new(&emu_hvf::shm::open_read(name)?)?;
                if view.len() < ring::FILE_HEADER_LEN {
                    return Err(std::io::Error::other("short ring header"));
                }
                view.read_at(0, &mut head);
                Source::Shm(view)
            }
            #[cfg(not(unix))]
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "shared memory rings need a unix host"));
        } else {
            let file = File::open(name)?;
            file.read_exact_at(&mut head, 0)?;
            Source::File(file)
        };
        let layout = ring::Layout::decode(&head).map_err(std::io::Error::other)?;
        #[cfg(unix)]
        if let Source::Shm(view) = &source
            && (view.len() as u64) < layout.file_len()
        {
            return Err(std::io::Error::other("frame ring shorter than its layout"));
        }
        Ok(Ring { source, layout })
    }

    /// Reads slot `slot`'s pixels into `buf`: `true` if it still held the frame `header`
    /// announced, whole; `false` if it was being (or has been) rewritten.
    fn read_into(&self, slot: u32, header: &FrameHeader, buf: &mut Vec<u8>) -> std::io::Result<bool> {
        if slot >= self.layout.slots || u64::from(header.len) > self.layout.capacity {
            return Err(std::io::Error::other(format!("frame ring slot {slot} out of range")));
        }
        let at = self.layout.slot_header_offset(slot);
        let mut raw = [0u8; ring::SLOT_HEADER_LEN];
        self.read_at(&mut raw, at)?;
        let before = ring::Slot::decode(&raw).unwrap_or_default();
        if before.len != header.len || !before.read_is_whole(before.seq, header.frame) {
            return Ok(false);
        }
        // The seqlock reader's barriers: the pixels are read after the header, and the second
        // read of the sequence number after the pixels (the syscalls order them in practice).
        std::sync::atomic::fence(Ordering::Acquire);
        let data = self.layout.slot_data_offset(slot);
        match &self.source {
            Source::File(file) => {
                let mut f = file;
                f.seek(SeekFrom::Start(data))?;
                read_exactly_into(&mut f, header.len as usize, buf)?;
            }
            #[cfg(unix)]
            Source::Shm(view) => {
                // Zeroed only when the size changes: a steady stream overwrites in place.
                buf.resize(header.len as usize, 0);
                view.read_at(data as usize, buf);
            }
        }
        std::sync::atomic::fence(Ordering::Acquire);
        let mut seq = [0u8; 8];
        self.read_at(&mut seq, at)?;
        Ok(before.read_is_whole(u64::from_le_bytes(seq), header.frame))
    }

    fn read_at(&self, buf: &mut [u8], at: u64) -> std::io::Result<()> {
        match &self.source {
            Source::File(file) => file.read_exact_at(buf, at),
            #[cfg(unix)]
            Source::Shm(view) => {
                view.read_at(at as usize, buf);
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::gesture::Phase;
    #[cfg(unix)]
    use sim_core::net::UnixStream;
    use std::io::{BufRead, BufReader};

    /// Where a test's AVD directory goes: under /tmp on unix, since the socket path must fit a
    /// unix socket address (104 bytes on macOS); the pipe's name doesn't depend on it elsewhere.
    fn scratch(tag: &str) -> PathBuf {
        let root = if cfg!(unix) { PathBuf::from("/tmp") } else { std::env::temp_dir() };
        root.join(format!("sa-{tag}-{}", std::process::id()))
    }

    #[test]
    fn sends_input_lines_and_reads_frames() {
        let dir = scratch("display");
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = display_link::Listener::bind(socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn.try_clone().expect("clone")).lines();
            let got: Vec<String> = (0..3).map(|_| lines.next().expect("line").expect("utf8")).collect();
            let h = FrameHeader { width: 1, height: 1, device_width: 2, device_height: 2, frame: 1, len: 4 };
            conn.write_all(&h.encode()).and_then(|()| conn.write_all(&[1, 2, 3, 4])).expect("frame");
            got
        });
        let mut d = Display::connect(&dir).expect("connect");
        d.request_shared().expect("shm");
        d.send(&Input::Hello { max_width: 720 }).expect("hello");
        d.send(&Input::Touch { x: 5.0, y: 6.0, phase: Phase::Down }).expect("touch");
        let (h, rgba) = read_frame(&mut d.try_clone().expect("clone")).expect("frame");
        // A frame cut short is an error, not a short frame.
        let cut = FrameHeader { width: 1, height: 2, device_width: 2, device_height: 2, frame: 2, len: 8 };
        let mut short = std::io::Cursor::new([cut.encode().to_vec(), vec![1; 5]].concat());
        assert_eq!(read_frame(&mut short).map(|_| ()).map_err(|e| e.kind()), Err(std::io::ErrorKind::UnexpectedEof));
        assert_eq!((h.device_width, rgba), (2, vec![1, 2, 3, 4]));
        assert_eq!(server.join().expect("server"), vec!["shm".to_owned(), "hello 720".to_owned(), "touch 5 6 down".to_owned()]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_missing_socket_says_so() {
        let err = Display::connect(Path::new("/nonexistent-avd")).err().expect("no socket");
        assert!(err.contains(&*socket(Path::new("/nonexistent-avd")).to_string_lossy()) && err.contains("is the device running"), "{err}");
    }

    /// Under a deep AVD home (a farm's or CI's work directory) emu serves the socket at a short path:
    /// a missing one still names the AVD's own `display.sock`, the file a user would look for.
    #[cfg(unix)]
    #[test]
    fn a_deep_avd_homes_missing_socket_names_the_avds_own() {
        let deep = PathBuf::from(format!("/tmp/{}-{}/avd/x.avd", "deep-directory-name".repeat(8), std::process::id()));
        let own = deep.join("simee").join("display.sock");
        assert!(!display_link::fits(&own), "{own:?} must be too long for the short path");
        let err = Display::connect(&deep).err().expect("no socket");
        assert!(err.contains(&*own.to_string_lossy()) && err.contains("is the device running"), "{err}");
    }

    /// An AVD home reached through a link, as everything under `/tmp` is on macOS: only the spelling differs.
    #[cfg(unix)]
    #[test]
    fn a_linked_avd_homes_missing_socket_blames_neither_the_drive_nor_the_length() {
        let root = sim_core::scratch::Scratch::short("sim-android-link");
        std::fs::create_dir_all(root.join("real/x.avd/simee")).expect("avd");
        std::os::unix::fs::symlink(root.join("real"), root.join("l")).expect("link");
        let err = Display::connect(&root.join("l/x.avd")).err().expect("no socket");
        assert!(err.ends_with(" (is the device running with a display?)"), "{err}");
    }

    #[test]
    fn a_rotation_watch_reports_each_record_and_closes_on_drop() {
        let dir = scratch("rotwatch");
        std::fs::create_dir_all(dir.join("simee")).expect("dir");
        let listener = display_link::Listener::bind(socket(&dir)).expect("bind");
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().expect("accept");
            let mut lines = BufReader::new(conn.try_clone().expect("clone")).lines();
            let got: Vec<String> = (0..3).map(|_| lines.next().expect("line").expect("utf8")).collect();
            let frame = |n: u64| {
                let h = FrameHeader { width: 1, height: 2, device_width: 16, device_height: 32, frame: n, len: 8 };
                [h.encode().to_vec(), vec![9; 8]].concat()
            };
            let mut out = Vec::new();
            out.extend(Record::Rotation(Rotation::Deg0).encode());
            out.extend(frame(1));
            out.extend(frame(2));
            out.extend(Record::Rotation(Rotation::Deg90).encode());
            out.extend(frame(3));
            out.extend(Record::Rotation(Rotation::Deg270).encode());
            out.extend(frame(4));
            conn.write_all(&out).expect("records");
            // The watch's drop closes the connection: no more lines, then the end.
            let rest = lines.next();
            (got, rest.is_none())
        });
        let (tx, rx) = std::sync::mpsc::channel();
        let watch = RotationWatch::start(&dir, move |r| tx.send(r).expect("send")).expect("watch");
        let wait = || rx.recv_timeout(std::time::Duration::from_secs(5)).expect("rotation");
        assert_eq!([wait(), wait(), wait()], [Rotation::Deg0, Rotation::Deg90, Rotation::Deg270]);
        assert!(watch.is_running());
        drop(watch);
        let (lines, closed) = server.join().expect("server");
        assert_eq!(lines, vec!["rotates".to_owned(), "fps 10".to_owned(), "hello 16".to_owned()]);
        assert!(closed, "the connection ends with the watch");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn frames_tell_their_rotation_observer_before_the_frame() {
        let header = FrameHeader::new(1, 1, 1, 1, 7).expect("size");
        let input = [Record::Rotation(Rotation::Deg180).encode().to_vec(), header.encode().to_vec(), vec![1, 2, 3, 4]].concat();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let s = seen.clone();
        let mut frames = Frames::new(std::io::Cursor::new(input)).on_rotation(move |r| s.lock().expect("lock").push(r));
        let (h, _) = frames.next_frame().expect("frame");
        assert_eq!((h.frame, frames.rotation, seen.lock().expect("lock").clone()), (7, Rotation::Deg180, vec![Rotation::Deg180]));
    }

    /// #1652: a ring announced as `/simee-<pid>-<n>` is shared memory, mapped read-only (macOS
    /// can't `pread` it); a torn or rewritten slot is still caught by its sequence number.
    #[cfg(unix)]
    #[test]
    fn reads_a_shared_memory_ring() {
        // This process's own PID with an id no server hands out: `remove_stale_rings` in a
        // concurrent test only unlinks rings of processes that are gone, and this one is not.
        let name = ring::shm_name(std::process::id(), 2_147_483_000).expect("name");
        let file = emu_hvf::shm::create(&name).expect("object");
        let layout = ring::Layout::new(3, 8);
        let mut map = emu_hvf::SharedMap::new(&file, layout.file_len() as usize).expect("map");
        map.as_mut_slice()[..ring::FILE_HEADER_LEN].copy_from_slice(&layout.encode());
        let slot = ring::Slot { seq: 2, frame: 9, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
        let at = layout.slot_header_offset(1) as usize;
        map.as_mut_slice()[at..at + ring::SLOT_HEADER_LEN].copy_from_slice(&slot.encode());
        let data = layout.slot_data_offset(1) as usize;
        map.as_mut_slice()[data..data + 8].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);

        let opened = Ring::open(&name);
        emu_hvf::shm::unlink(&name).expect("unlink");
        let reader = opened.expect("open");
        let header = FrameHeader::new(2, 1, 4, 2, 9).expect("size");
        let mut buf = Vec::new();
        assert!(reader.read_into(1, &header, &mut buf).expect("read"));
        assert_eq!(buf, [1, 2, 3, 4, 5, 6, 7, 8]);
        // The slot is being rewritten: not whole.
        map.store_u64(at, 3);
        assert!(!reader.read_into(1, &header, &mut buf).expect("read"));
        assert!(reader.read_into(3, &header, &mut buf).is_err(), "slot out of range");
        // A name that isn't there, or a file path that isn't, can't be opened.
        assert!(Ring::open(&name).is_err());
        assert!(Ring::open("/nonexistent/frames.ring").is_err());
    }

    /// Writes a ring file the way the server does, with plain file writes.
    fn write_ring(path: &Path, layout: ring::Layout, slots: &[(u32, ring::Slot, &[u8])]) {
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(path).expect("ring");
        file.set_len(layout.file_len()).expect("len");
        file.write_all_at(&layout.encode(), 0).expect("header");
        for (i, slot, px) in slots {
            file.write_all_at(&slot.encode(), layout.slot_header_offset(*i)).expect("slot");
            file.write_all_at(px, layout.slot_data_offset(*i)).expect("pixels");
        }
    }

    /// A client that fell behind: the server announces 8 phone-sized frames in one burst before
    /// the client reads any. Prints the time to catch up per burst and the frames read.
    /// `cargo test --release -p simee-android display_burst_bench -- --ignored --nocapture`
    #[cfg(unix)]
    #[test]
    #[ignore = "bench"]
    fn display_burst_bench() {
        const SLOTS: u32 = 8;
        const BURSTS: usize = 40;
        let (w, h) = (1080u32, 2400u32);
        let len = w * h * 4;
        let dir = PathBuf::from("/tmp").join(format!("sa-burst-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("frames.ring");
        let layout = ring::Layout::new(SLOTS, u64::from(len));
        let px = vec![7u8; len as usize];
        let slots: Vec<(u32, ring::Slot, &[u8])> = (0..SLOTS)
            .map(|i| {
                let slot = ring::Slot { seq: 2, frame: u64::from(i), width: w, height: h, device_width: w, device_height: h, len };
                (i, slot, px.as_slice())
            })
            .collect();
        write_ring(&path, layout, &slots);
        // Every frame in order (`next_frame`), then the window's path: a new buffer per frame
        // (`newest_frame`), and the buffer the frame before last came back in
        // (`newest_frame_into`, two alternating as `Pixels::replace` hands them back).
        for how in [How::Next, How::Newest, How::NewestInto] {
            burst_run(&path, how, SLOTS, BURSTS, (w, h));
        }
        std::fs::remove_dir_all(dir).ok();
    }

    #[cfg(unix)]
    #[derive(Clone, Copy, Debug)]
    enum How {
        Next,
        Newest,
        NewestInto,
    }

    #[cfg(unix)]
    fn burst_run(path: &Path, how: How, slots: u32, bursts: usize, (w, h): (u32, u32)) {
        let len = w * h * 4;
        let (client, mut server) = UnixStream::pair().expect("pair");
        let (caught_up, wait) = std::sync::mpsc::channel::<()>();
        let p = path.to_str().expect("utf8").as_bytes().to_vec();
        let writer = std::thread::spawn(move || {
            let mut ring = Record::Ring { path_len: p.len() as u32 }.encode().to_vec();
            ring.extend(&p);
            server.write_all(&ring).expect("ring");
            let mut burst = Vec::new();
            for i in 0..slots {
                let header = FrameHeader::new(w, h, w, h, u64::from(i)).expect("size");
                burst.extend(Record::Shared { header, slot: i }.encode());
            }
            for _ in 0..bursts {
                server.write_all(&burst).expect("burst");
                wait.recv().expect("caught up");
            }
        });
        let mut frames = Frames::new(client);
        let (mut read, mut times) = (0usize, Vec::new());
        let mut bufs = [Vec::new(), Vec::new()];
        for _ in 0..bursts {
            let start = std::time::Instant::now();
            loop {
                let header = match how {
                    How::Next => frames.next_frame().map(|(h, px)| (h, px.len())),
                    // Held until the next frame replaces it, as the window's `Pixels` holds it.
                    How::Newest => frames.newest_frame().map(|(h, px)| {
                        let n = px.len();
                        bufs[0] = px;
                        (h, n)
                    }),
                    How::NewestInto => frames.newest_frame_into(&mut bufs[read % 2], || true).map(|h| (h, bufs[read % 2].len())),
                };
                let (header, got) = header.expect("frame");
                assert_eq!(got, len as usize);
                read += 1;
                if header.frame == u64::from(slots - 1) {
                    break;
                }
            }
            times.push(start.elapsed());
            caught_up.send(()).expect("send");
        }
        writer.join().expect("writer");
        times.sort();
        println!(
            "{:?}: burst of {slots} {w}x{h} notices: median {:?} to catch up, {} frames read ({:.1} per burst, {:.0} MB per burst)",
            how,
            times[bursts / 2],
            read,
            read as f64 / bursts as f64,
            read as f64 / bursts as f64 * f64::from(len) / 1e6
        );
    }

    /// A reader that hands out at most one record header's worth of bytes per read.
    #[cfg(unix)]
    struct Trickle<R>(R);

    #[cfg(unix)]
    impl<R: Read> Read for Trickle<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(HEADER_LEN);
            self.0.read(&mut buf[..n])
        }
    }

    /// A fake emulator announces 120 frames at once (the window was busy): the client reads
    /// only the newest from the ring, once.
    #[cfg(unix)]
    #[test]
    fn a_backlog_of_notices_reads_only_the_newest_frame() {
        let dir = PathBuf::from("/tmp").join(format!("sa-backlog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("frames.ring");
        let layout = ring::Layout::new(3, 8);
        let slot = |frame| ring::Slot { seq: 2, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
        // The ring holds the last three frames announced, frame n in slot n % 3.
        let (old, newest) = ([1u8; 8], [2u8; 8]);
        write_ring(&path, layout, &[(1, slot(118), &old), (2, slot(119), &old), (0, slot(120), &newest)]);
        let header = |frame| FrameHeader::new(2, 1, 4, 2, frame).expect("size");
        let p = path.to_str().expect("utf8").as_bytes();
        let mut msg = Record::Ring { path_len: p.len() as u32 }.encode().to_vec();
        msg.extend(p);
        for n in 1..=120u64 {
            msg.extend(Record::Shared { header: header(n), slot: (n % 3) as u32 }.encode());
        }
        let (client, mut server) = UnixStream::pair().expect("pair");
        server.write_all(&msg).expect("send");
        drop(server);
        let mut frames = Frames::new(client);
        assert_eq!(frames.newest_frame().expect("frame"), (header(120), newest.to_vec()));
        assert_eq!((frames.superseded, frames.torn), (119, 0), "one ring read for 120 notices");
        assert!(frames.newest_frame().is_err(), "nothing else announced");
        // `next_frame` keeps its meaning: one frame per notice, in order (frames 1-117 were
        // overwritten in the 3-slot ring, so they're torn, not skipped).
        let mut frames = Frames::new(std::io::Cursor::new(msg.clone()));
        let got: Vec<u64> = std::iter::from_fn(|| frames.next_frame().ok()).map(|(h, _)| h.frame).collect();
        assert_eq!(got, vec![118, 119, 120]);
        assert_eq!((frames.superseded, frames.torn), (0, 117));
        // Neighbors: a socket frame or a new ring behind the notices stops the skipping, and
        // the newest notice still wins over the ones before it.
        let mut msg = Record::Ring { path_len: p.len() as u32 }.encode().to_vec();
        msg.extend(p);
        msg.extend(Record::Shared { header: header(119), slot: 2 }.encode());
        msg.extend(Record::Frame(header(121)).encode());
        msg.extend([9; 8]);
        msg.extend(Record::Shared { header: header(118), slot: 1 }.encode());
        msg.extend(Record::Shared { header: header(120), slot: 0 }.encode());
        let mut frames = Frames::new(std::io::Cursor::new(msg));
        assert_eq!(frames.newest_frame().expect("ring frame").0, header(119));
        assert_eq!(frames.newest_frame().expect("socket frame"), (header(121), vec![9; 8]));
        assert_eq!(frames.newest_frame().expect("newest"), (header(120), newest.to_vec()));
        assert_eq!((frames.superseded, frames.torn), (1, 0));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn surface_records_go_to_clients_that_take_them_and_past_the_rest() {
        let header = |frame| FrameHeader::new(2, 1, 2, 1, frame).expect("size");
        let mut msg = Record::Surface { header: header(1), seq: 10 }.encode().to_vec();
        msg.extend(Record::Surface { header: header(2), seq: 11 }.encode());
        msg.extend(Record::Frame(header(3)).encode());
        msg.extend([7; 8]);
        // Every surface record is returned, the newest not skipping the older: each one has to be
        // released. A socket frame after them still comes with its pixels.
        let mut frames = Frames::new(std::io::Cursor::new(msg.clone()));
        let mut buf = Vec::new();
        assert_eq!(frames.newest_into(&mut buf, || true).expect("first"), Next::Surface { header: header(1), seq: 10 });
        assert_eq!(frames.newest_into(&mut buf, || true).expect("second"), Next::Surface { header: header(2), seq: 11 });
        assert_eq!(frames.newest_into(&mut buf, || true).expect("pixels"), Next::Pixels(header(3)));
        assert_eq!(buf, vec![7; 8]);
        // A client reading only pixels passes them over.
        let mut frames = Frames::new(std::io::Cursor::new(msg));
        assert_eq!(frames.newest_frame().expect("pixels"), (header(3), vec![7; 8]));
        assert_eq!(frames.skipped, 2);
    }

    #[cfg(unix)]
    #[test]
    fn frames_come_from_the_socket_or_the_ring() {
        let dir = PathBuf::from("/tmp").join(format!("sa-frames-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("frames.ring");
        let layout = ring::Layout::new(3, 8);
        let px = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let slot = |frame, seq| ring::Slot { seq, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
        write_ring(&path, layout, &[(1, slot(5, 2), &px), (2, slot(6, 3), &px), (0, slot(4, 2), &px)]);
        let header = |frame| FrameHeader::new(2, 1, 4, 2, frame).expect("size");
        let p = path.to_str().expect("utf8").as_bytes();
        let mut stream = Vec::new();
        // A shared frame before any ring is announced: skipped.
        stream.extend(Record::Shared { header: header(3), slot: 0 }.encode());
        stream.extend(Record::Ring { path_len: p.len() as u32 }.encode());
        stream.extend(p);
        stream.extend(Record::Shared { header: header(5), slot: 1 }.encode());
        // Slot 2 is mid-write (odd sequence) and slot 0 holds another frame: both skipped.
        stream.extend(Record::Shared { header: header(6), slot: 2 }.encode());
        stream.extend(Record::Shared { header: header(9), slot: 0 }.encode());
        stream.extend(Record::Frame(header(10)).encode());
        stream.extend([9; 8]);
        stream.extend(Record::Shared { header: header(11), slot: 7 }.encode());
        // One record per read: a client keeping up, so no notice is ever queued behind another.
        let mut frames = Frames::new(Trickle(std::io::Cursor::new(stream)));
        assert_eq!(frames.next_frame().expect("ring frame"), (header(5), px.to_vec()));
        assert_eq!(frames.next_frame().expect("socket frame"), (header(10), vec![9; 8]));
        assert_eq!(frames.torn, 3);
        let err = frames.next_frame().expect_err("slot out of range");
        assert!(err.to_string().contains("slot 7 out of range"), "{err}");
        assert!(frames.next_frame().is_err(), "end of stream");
        // A ring that can't be opened (gone, or not a ring) leaves its frames skipped.
        let mut stream = Vec::new();
        let gone = dir.join("gone.ring");
        let g = gone.to_str().expect("utf8").as_bytes();
        stream.extend(Record::Ring { path_len: g.len() as u32 }.encode());
        stream.extend(g);
        stream.extend(Record::Shared { header: header(1), slot: 0 }.encode());
        let (asks, server) = UnixStream::pair().expect("pair");
        let mut frames = Frames::new(std::io::Cursor::new(stream)).with_fallback(asks);
        assert!(frames.next_frame().is_err());
        assert_eq!(frames.torn, 1);
        let mut line = String::new();
        BufReader::new(server).read_line(&mut line).expect("line");
        assert_eq!(line, "socket\n", "asked for socket frames");
        std::fs::remove_dir_all(dir).ok();
    }

    /// A window hands back the buffer its previous frame was in: ring and socket frames are read
    /// into that same allocation, so a steady stream allocates nothing per frame (#17).
    #[test]
    fn frames_refill_a_recycled_buffer_in_place() {
        let dir = PathBuf::from("/tmp").join(format!("sa-recycle-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("frames.ring");
        let layout = ring::Layout::new(2, 8);
        let slot = |frame| ring::Slot { seq: 2, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
        write_ring(&path, layout, &[(0, slot(1), &[1; 8]), (1, slot(3), &[3; 8])]);
        let header = |frame| FrameHeader::new(2, 1, 4, 2, frame).expect("size");
        let p = path.to_str().expect("utf8").as_bytes();
        let mut stream = Vec::new();
        stream.extend(Record::Ring { path_len: p.len() as u32 }.encode());
        stream.extend(p);
        stream.extend(Record::Shared { header: header(1), slot: 0 }.encode());
        stream.extend(Record::Frame(header(2)).encode());
        stream.extend([2; 8]);
        stream.extend(Record::Shared { header: header(3), slot: 1 }.encode());
        let mut frames = Frames::new(std::io::Cursor::new(stream));
        let mut buf = vec![0xee; 8];
        let at = buf.as_ptr();
        for n in 1..=3u8 {
            let h = frames.newest_frame_into(&mut buf, || true).expect("frame");
            assert_eq!((h, buf.as_slice()), (header(u64::from(n)), &[n; 8][..]));
            assert_eq!(buf.as_ptr(), at, "frame {n} was read into the same buffer");
        }
        assert!(frames.newest_frame_into(&mut buf, || true).is_err(), "end of stream");
        // An empty buffer (the first frame) is filled without zeroing it first.
        let mut frames = Frames::new(std::io::Cursor::new([Record::Frame(header(4)).encode().to_vec(), vec![4; 8]].concat()));
        let mut empty = Vec::new();
        assert_eq!(frames.newest_frame_into(&mut empty, || true).expect("frame"), header(4));
        assert_eq!(empty, [4; 8]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn unwanted_frames_are_passed_over_unread() {
        let dir = PathBuf::from("/tmp").join(format!("sa-unwanted-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("frames.ring");
        let layout = ring::Layout::new(2, 8);
        let slot = |frame| ring::Slot { seq: 2, frame, width: 2, height: 1, device_width: 4, device_height: 2, len: 8 };
        write_ring(&path, layout, &[(0, slot(1), &[1; 8]), (1, slot(2), &[2; 8])]);
        let header = |frame| FrameHeader::new(2, 1, 4, 2, frame).expect("size");
        let p = path.to_str().expect("utf8").as_bytes();
        let mut stream = Vec::new();
        stream.extend(Record::Ring { path_len: p.len() as u32 }.encode());
        stream.extend(p);
        stream.extend(Record::Shared { header: header(1), slot: 0 }.encode());
        stream.extend(Record::Frame(header(3)).encode());
        stream.extend([3; 8]);
        stream.extend(Record::Shared { header: header(2), slot: 1 }.encode());
        // Wanted again only from the third frame on.
        let asked = std::cell::Cell::new(0);
        let wanted = || {
            asked.set(asked.get() + 1);
            asked.get() > 2
        };
        let mut frames = Frames::new(std::io::Cursor::new(stream));
        assert_eq!(frames.next_frame_when(wanted).expect("frame"), (header(2), vec![2; 8]), "the socket frame's bytes were drained");
        assert_eq!((frames.skipped, frames.torn), (2, 0));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn two_connections_stamp_one_frame_number_on_their_own_lanes() {
        fn tick() -> u64 {
            static NOW: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1000);
            NOW.fetch_add(1, Ordering::Relaxed)
        }
        let trace = frame_trace::enable(tick);
        let header = |frame| FrameHeader::new(2, 1, 4, 2, frame).expect("size");
        // Two devices' streams, both on their frame 5.
        let stream = |px: u8| std::io::Cursor::new([Record::Frame(header(5)).encode().to_vec(), vec![px; 8]].concat());
        let (mut a, mut b) = (Frames::new(stream(1)), Frames::new(stream(2)));
        assert_eq!(a.next_frame().expect("a").1, [1; 8]);
        assert_eq!(b.next_frame().expect("b").1, [2; 8]);
        let (la, lb) = (a.trace_lane(), b.trace_lane());
        assert!(la != 0 && lb != 0 && la != lb, "{la} {lb}");
        let s = trace.snapshot();
        for lane in [la, lb] {
            let r = s.iter().find(|r| r.lane == lane && r.frame == 5).unwrap_or_else(|| panic!("lane {lane}: {s:?}"));
            let (recv, ready) = (r.at[frame_trace::Stage::Recv as usize], r.at[frame_trace::Stage::Ready as usize]);
            assert!(recv != 0 && ready > recv, "lane {lane}: {r:?}");
        }
        // A connection that reads no frame takes no lane.
        assert_eq!(Frames::new(std::io::empty()).lane, 0);
    }
}
