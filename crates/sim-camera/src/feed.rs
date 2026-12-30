//! The camera feed: one device camera's linked source, served over a Unix socket (an owner-only
//! named pipe on Windows, `crate::link`) to whatever reads that camera. Two readers speak it: the
//! capture shim injected into an iOS simulator's apps (`shims/ios-camera`), and emu's camera HAL
//! through a `feed:<socket>` source ([`open`]), which is how an Android device gets another
//! device's screen (`device:`) without emu capturing it.
//!
//! A [`Feed`] listens on a socket path (by default in the device's data directory, see
//! [`socket_path`] and [`socket_path_in`]) and serves every reader that connects: each says the
//! size and rate it wants, gets its own hub subscription (readers of one source share one capture)
//! and is sent frames as the source produces them, so the source paces them. [`Feed::set_source`]
//! relinks the feed: every reader moves to the new source within [`POLL`] plus a frame, without
//! reconnecting.
//!
//! The wire format, little-endian:
//!
//! - reader to feed, once after connecting: a [`Hello`], 20 bytes: `SIMC`, the version (1, or 2
//!   below), and the width, height and frame rate it wants (0 for the feed's default).
//! - feed to reader, per frame: a [`FrameHeader`], 32 bytes: `SIMF`, width, height, the link's
//!   generation (bumped by every relink), the source's frame number and its time since the capture
//!   started in nanoseconds; then `width * height * 4` bytes of BGRA, top row first.
//!
//! Version 2 ([`SURFACE_VERSION`], #679) hands the frame's pixels across as an IOSurface instead of
//! socket bytes: the iOS shim checks a Mach name in to its simulator's launchd_sim and sends it
//! after the hello (a u32 length, then 1 to [`MAX_NAME`] bytes of printable ASCII). The feed answers
//! with a [`Reply`], 8 bytes: `SIMA` and the transport it chose. [`TRANSPORT_SURFACES`]: each frame
//! is a Mach message to that name, id [`SURFACE_MSG_ID`], carrying the surface's port and the
//! frame's 32-byte header, and the socket carries nothing more (it stays open: closing it is how
//! either side says it's done). [`TRANSPORT_BYTES`]: frames come on the socket as in version 1;
//! the feed answers that when it has no [`SurfaceLink`] (a host that can't reach the device's
//! namespace) or the link can't find the name. A feed of version 1 only closes the connection on a
//! version-2 hello, before any reply, and the shim connects again with version 1. The surfaces come
//! from platform code this crate doesn't link (it's emu's too): the caller's [`SurfaceLink`], on
//! macOS `sim_coresim::SurfaceRing` and `SurfaceOutbox` behind `sim-api`'s iOS backend.
//!
//! A reader that stops reading for [`WRITE_TIMEOUT`] is dropped; the shim reconnects. A reader
//! that goes away while its source is failing to open or silent is noticed within [`POLL`]. A
//! source that fails (to open, or mid-stream before its first frame) is tried again after
//! [`RETRY_MIN`], doubling to [`RETRY_MAX`], so a source that can't work never turns into a storm of
//! opens.
//!
//! Access: the socket is mode 0600 and a fallback path lives in a private (0700, ours) directory,
//! but any process running as the same user can connect, and so read a linked camera without a
//! camera permission of its own. On Windows the pipe is open to this account alone, and a reader
//! checks who serves it before it sends its hello.

use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::error::{Error, Result};
use crate::frame::{CameraFrame, FrameSpec, Tick};
use crate::hub::Hub;
use crate::id::SourceSpec;
use crate::link::{self, Listener, Stream};
use crate::source::Source;
#[cfg(unix)]
use std::fs::{DirBuilder, OpenOptions, Permissions};
#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};

/// The environment variable that names the feed's socket to the shim: its back camera's, and its
/// front camera's too when [`FRONT_SOCKET_ENV`] is unset.
pub const SOCKET_ENV: &str = "SIMEE_CAMERA_SOCKET";

/// The environment variable that names the front camera's feed socket to the shim (#691), so the
/// back and front cameras read different sources. [`NO_CAMERA`] in either variable leaves that
/// camera out.
pub const FRONT_SOCKET_ENV: &str = "SIMEE_CAMERA_SOCKET_FRONT";

/// A socket variable's value for a camera the device doesn't have (an unlinked facing).
pub const NO_CAMERA: &str = "none";

/// The protocol version a [`Hello`] carries: frames as bytes on the socket.
pub const VERSION: u32 = 1;

/// The protocol version that asks for frames as IOSurfaces handed across ([`SurfaceLink`]).
pub const SURFACE_VERSION: u32 = 2;

/// The longest Mach name a version-2 reader sends.
pub const MAX_NAME: usize = 128;

/// The prefix of every name the shim checks in. The feed sends surface messages only to a name
/// with it: any process in the device can connect to the feed's socket, and it mustn't be able to
/// point the feed at another process's service. A reader that names anything else gets bytes.
pub const SURFACE_NAME_PREFIX: &str = "dev.simee.camera.";

/// A [`Reply`]'s transport: frames as bytes on the socket (version 1's framing).
pub const TRANSPORT_BYTES: u32 = 1;

/// A [`Reply`]'s transport: frames as surface messages to the reader's Mach name.
pub const TRANSPORT_SURFACES: u32 = 2;

/// The Mach message id of a surface frame (`SIMF` read as a big-endian number).
pub const SURFACE_MSG_ID: i32 = i32::from_be_bytes(*b"SIMF");

/// How often a reader's thread checks for a relink or a stop while it waits for a frame.
pub const POLL: Duration = Duration::from_millis(50);

/// How long a reader may stall a frame write before it is dropped.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// How long a new reader has to send its [`Hello`].
const HELLO_TIMEOUT: Duration = Duration::from_secs(2);

/// The first wait before a reader subscribes again after its source failed to open or stopped;
/// each failure in a row doubles it, up to [`RETRY_MAX`]. A source that delivered frames before it
/// failed starts over at the first wait.
pub const RETRY_MIN: Duration = Duration::from_millis(500);
pub const RETRY_MAX: Duration = Duration::from_secs(8);

/// How long a `feed:` source goes without a frame from its feed (none yet, or none since the last)
/// before it shows the test card in their place: the feed is up but its source isn't delivering
/// (the source device isn't booted yet, or shut down). A live feed sends at its rate even while
/// the picture is still, so a second of nothing is a source that is gone, not a still screen.
pub const STALL: Duration = Duration::from_secs(1);

/// The longest socket path `bind` takes (`sun_path` is 104 bytes on macOS, NUL included).
#[cfg(unix)]
const MAX_SOCKET_PATH: usize = 103;

/// Where an iOS device's feed listens: `cam.sock` in its data directory ([`socket_path_in`]).
pub fn socket_path(data_dir: &Path) -> Result<PathBuf> {
    socket_path_in(data_dir, "cam.sock")
}

/// Where camera `facing` of an iOS device listens: the back camera on [`socket_path`], the front
/// on `cam-front.sock` beside it.
pub fn facing_socket_path(data_dir: &Path, facing: &str) -> Result<PathBuf> {
    if facing == "front" { socket_path_in(data_dir, "cam-front.sock") } else { socket_path(data_dir) }
}

/// Whether something accepts connections on the feed socket `path` now: a feed some process
/// serves (a stale socket file nobody accepts on is not).
pub fn is_served(path: &Path) -> bool {
    link::is_served(path)
}

/// Where a feed named `name` of the device whose directory is `dir` listens: `dir/name`, or, when
/// that path is too long for a Unix socket (a long home directory), a name derived from `dir` in
/// `/tmp/simee-<uid>` (`<hash of dir>.sock` for `cam.sock`, `<hash of dir>-<name>` otherwise). That
/// directory is named by the user id, not `$USER` or `$TMPDIR`, so the server and a boot run with
/// another environment agree on it, and it is short enough for any `name` (about 50 bytes in all).
/// It is created 0700, and refused if it exists and isn't ours and 0700, so another user can't
/// plant the socket. `sim_android::camera_feed_socket` computes the same path for an AVD's
/// `device:` cameras, so a boot hands emu the socket this side serves.
pub fn socket_path_in(dir: &Path, name: &str) -> Result<PathBuf> {
    #[cfg(windows)]
    {
        Ok(link::pipe_endpoint(dir, name))
    }
    #[cfg(unix)]
    {
        unix_socket_path_in(dir, name)
    }
}

#[cfg(unix)]
fn unix_socket_path_in(dir: &Path, name: &str) -> Result<PathBuf> {
    let path = dir.join(name);
    if path.as_os_str().len() <= MAX_SOCKET_PATH {
        return Ok(path);
    }
    let hash = dir
        .as_os_str()
        .as_encoded_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x0000_0100_0000_01b3));
    let dir = match sim_core::dirs::short_socket_dir() {
        Some(dir) => {
            let (base, name) = (dir.parent().unwrap_or(&dir), dir.file_name().unwrap_or_default());
            std::fs::create_dir_all(base).map_err(|e| Error::Io(format!("camera feed: creating {}: {e}", base.display())))?;
            private_dir_in(base, &name.to_string_lossy())?
        }
        None => {
            let base = Path::new(FALLBACK_BASE);
            let uid = own_uid(base).map_err(|e| Error::Io(format!("camera feed: finding the user id in {FALLBACK_BASE}: {e}")))?;
            private_dir_in(base, &format!("simee-{uid}"))?
        }
    };
    let file = if name == "cam.sock" { format!("{hash:016x}.sock") } else { format!("{hash:016x}-{name}") };
    let path = dir.join(file);
    if path.as_os_str().len() > MAX_SOCKET_PATH {
        return Err(Error::Invalid(format!("camera feed: socket path {} is longer than {MAX_SOCKET_PATH} bytes", path.display())));
    }
    Ok(path)
}

/// Where the fallback directory is made: `/tmp`, whatever `$TMPDIR` says (a macOS one is ~50 bytes
/// already, a sandboxed one longer).
#[cfg(unix)]
const FALLBACK_BASE: &str = "/tmp";

/// `base/name` as a directory only this user can use: created 0700, or, if it exists, accepted
/// only when it is a real directory (not a symlink) owned by this user with mode exactly 0700.
#[cfg(unix)]
fn private_dir_in(base: &Path, name: &str) -> Result<PathBuf> {
    let dir = base.join(name);
    let io = |what: &str, e: io::Error| Error::Io(format!("camera feed: {what} {}: {e}", dir.display()));
    match DirBuilder::new().mode(0o700).create(&dir) {
        Ok(()) => std::fs::set_permissions(&dir, Permissions::from_mode(0o700)).map_err(|e| io("securing", e))?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(&dir).map_err(|e| io("inspecting", e))?;
            let mine = own_uid(base).map_err(|e| io("finding the user for", e))?;
            if !meta.file_type().is_dir() || meta.uid() != mine || meta.mode() & 0o7777 != 0o700 {
                return Err(Error::Invalid(format!(
                    "camera feed: {} exists and is not a private (0700) directory of this user; refusing to use it",
                    dir.display()
                )));
            }
        }
        Err(e) => return Err(io("creating", e)),
    }
    Ok(dir)
}

/// How many probe names `own_uid` tries before giving up on `EEXIST`.
#[cfg(unix)]
const PROBE_ATTEMPTS: usize = 8;

/// This process's user id, read off a file created (exclusively) in `dir`. Safe to call from many
/// threads at once: the name carries a process-wide counter, and a name already taken is retried.
#[cfg(unix)]
fn own_uid(dir: &Path) -> io::Result<u32> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    own_uid_with(dir, || {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        format!(".simee-uid-{}-{}-{nanos}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed))
    })
}

/// `own_uid` with the probe names from `next_name`: up to `PROBE_ATTEMPTS` of them, moving on
/// when one already exists. The probe this call created is removed on every path.
#[cfg(unix)]
fn own_uid_with(dir: &Path, mut next_name: impl FnMut() -> String) -> io::Result<u32> {
    for _ in 0..PROBE_ATTEMPTS {
        let probe = dir.join(next_name());
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&probe) {
            Ok(file) => {
                let uid = file.metadata().map(|m| m.uid());
                drop(file);
                let _ = std::fs::remove_file(&probe);
                return uid;
            }
            Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(io::Error::new(ErrorKind::AlreadyExists, format!("no free probe name in {} after {PROBE_ATTEMPTS} tries", dir.display())))
}

/// The launch environment that gives an app the camera: the shim inserted, and the feed's socket.
pub fn launch_env(shim: &Path, socket: &Path) -> Vec<(String, String)> {
    vec![("DYLD_INSERT_LIBRARIES".into(), shim.display().to_string()), (SOCKET_ENV.into(), socket.display().to_string())]
}

/// What a reader asks for when it connects. Zero fields take the feed's default.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hello {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

impl Hello {
    pub const LEN: usize = 20;
    const MAGIC: &'static [u8; 4] = b"SIMC";

    /// The hello of a version-1 reader (frames as bytes).
    pub fn to_bytes(self) -> [u8; Self::LEN] {
        self.to_bytes_version(VERSION)
    }

    /// The hello with `version` in it ([`VERSION`] or [`SURFACE_VERSION`]).
    pub fn to_bytes_version(self, version: u32) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..4].copy_from_slice(Self::MAGIC);
        b[4..8].copy_from_slice(&version.to_le_bytes());
        b[8..12].copy_from_slice(&self.width.to_le_bytes());
        b[12..16].copy_from_slice(&self.height.to_le_bytes());
        b[16..20].copy_from_slice(&self.fps.to_le_bytes());
        b
    }

    /// A hello and the protocol version it asks for ([`VERSION`] or [`SURFACE_VERSION`]).
    pub fn parse(b: &[u8; Self::LEN]) -> Result<(Hello, u32)> {
        if &b[0..4] != Self::MAGIC {
            return Err(Error::Invalid("camera feed: not a hello (bad magic)".into()));
        }
        let version = u32_at(b, 4);
        if version != VERSION && version != SURFACE_VERSION {
            return Err(Error::Invalid(format!(
                "camera feed: protocol version {version}, this feed speaks {VERSION} and {SURFACE_VERSION}"
            )));
        }
        Ok((Hello { width: u32_at(b, 8), height: u32_at(b, 12), fps: u32_at(b, 16) }, version))
    }

    /// The spec this hello asks for: `default`'s fields where it says 0, and `default` itself when
    /// the result is out of range.
    pub fn spec(self, default: FrameSpec) -> FrameSpec {
        let pick = |v: u32, d: u32| if v == 0 { d } else { v };
        FrameSpec::new(pick(self.width, default.width), pick(self.height, default.height), pick(self.fps, default.fps)).unwrap_or(default)
    }
}

/// The header before each frame's pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    pub width: u32,
    pub height: u32,
    /// The link's generation: 0 for the source the feed started with, one more per relink.
    pub generation: u32,
    /// The source's frame number ([`crate::Tick::seq`]; the test card draws it).
    pub seq: u64,
    /// The frame's time since its capture started, in nanoseconds.
    pub pts_ns: u64,
}

impl FrameHeader {
    pub const LEN: usize = 32;
    const MAGIC: &'static [u8; 4] = b"SIMF";

    pub fn of(frame: &CameraFrame, generation: u32) -> FrameHeader {
        let pts_ns = u64::try_from(frame.tick.pts.as_nanos()).unwrap_or(u64::MAX);
        FrameHeader { width: frame.width, height: frame.height, generation, seq: frame.tick.seq, pts_ns }
    }

    /// Bytes of pixels after the header.
    pub fn pixel_len(&self) -> usize {
        self.width as usize * self.height as usize * 4
    }

    pub fn to_bytes(self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..4].copy_from_slice(Self::MAGIC);
        b[4..8].copy_from_slice(&self.width.to_le_bytes());
        b[8..12].copy_from_slice(&self.height.to_le_bytes());
        b[12..16].copy_from_slice(&self.generation.to_le_bytes());
        b[16..24].copy_from_slice(&self.seq.to_le_bytes());
        b[24..32].copy_from_slice(&self.pts_ns.to_le_bytes());
        b
    }

    /// A header, checked: the magic, and a size each side of which a frame can have.
    pub fn parse(b: &[u8; Self::LEN]) -> Result<FrameHeader> {
        if &b[0..4] != Self::MAGIC {
            return Err(Error::Invalid("camera feed: not a frame header (bad magic)".into()));
        }
        let h =
            FrameHeader { width: u32_at(b, 4), height: u32_at(b, 8), generation: u32_at(b, 12), seq: u64_at(b, 16), pts_ns: u64_at(b, 24) };
        let side = FrameSpec::MIN_SIDE..=FrameSpec::MAX_SIDE;
        if !side.contains(&h.width) || !side.contains(&h.height) {
            return Err(Error::Invalid(format!("camera feed: frame size {}x{} is out of range", h.width, h.height)));
        }
        Ok(h)
    }
}

/// The feed's answer to a version-2 hello: the transport its frames come by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    /// [`TRANSPORT_BYTES`] or [`TRANSPORT_SURFACES`].
    pub transport: u32,
}

impl Reply {
    pub const LEN: usize = 8;
    const MAGIC: &'static [u8; 4] = b"SIMA";

    pub fn to_bytes(self) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[0..4].copy_from_slice(Self::MAGIC);
        b[4..8].copy_from_slice(&self.transport.to_le_bytes());
        b
    }

    pub fn parse(b: &[u8; Self::LEN]) -> Result<Reply> {
        if &b[0..4] != Self::MAGIC {
            return Err(Error::Invalid("camera feed: not a reply (bad magic)".into()));
        }
        match u32_at(b, 4) {
            t @ (TRANSPORT_BYTES | TRANSPORT_SURFACES) => Ok(Reply { transport: t }),
            t => Err(Error::Invalid(format!("camera feed: unknown transport {t}"))),
        }
    }
}

/// A version-2 reader's Mach name, as it follows the hello: a little-endian u32 length, then the
/// name.
pub fn name_bytes(name: &str) -> Result<Vec<u8>> {
    check_name(name.as_bytes())?;
    let mut b = (name.len() as u32).to_le_bytes().to_vec();
    b.extend_from_slice(name.as_bytes());
    Ok(b)
}

/// A Mach name is 1 to [`MAX_NAME`] bytes of printable ASCII.
fn check_name(b: &[u8]) -> Result<()> {
    if b.is_empty() || b.len() > MAX_NAME || !b.iter().all(|c| c.is_ascii_graphic()) {
        return Err(Error::Invalid(format!("camera feed: a surface name is 1 to {MAX_NAME} printable ASCII bytes")));
    }
    Ok(())
}

/// Reads a version-2 reader's name off `r`.
fn read_name(r: &mut impl Read) -> Result<String> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).map_err(|e| Error::Io(format!("camera feed: reading a surface name: {e}")))?;
    let len = u32::from_le_bytes(len) as usize;
    if len == 0 || len > MAX_NAME {
        return Err(Error::Invalid(format!("camera feed: a surface name of {len} bytes")));
    }
    let mut name = vec![0u8; len];
    r.read_exact(&mut name).map_err(|e| Error::Io(format!("camera feed: reading a surface name: {e}")))?;
    check_name(&name)?;
    String::from_utf8(name).map_err(|e| Error::Invalid(e.to_string()))
}

/// How a version-2 reader's frames are handed across as surfaces: platform code this crate doesn't
/// link (on macOS, `sim-api`'s iOS backend finds the name in the device's launchd_sim and sends
/// surfaces from a `sim_coresim::SurfaceRing`).
pub trait SurfaceLink: Send + Sync {
    /// A sink for the reader that checked `name` in. An error: the reader gets its frames as
    /// bytes on its socket instead.
    fn open(&self, name: &str) -> Result<Box<dyn SurfaceSink>>;
}

/// One reader's surface handoff.
pub trait SurfaceSink: Send {
    /// Hands one frame (packed BGRA, `header`'s size) across: `Ok(true)` sent, `Ok(false)` dropped
    /// because the reader still holds every surface or its queue is full, an error when the reader
    /// is gone.
    fn send(&mut self, header: &FrameHeader, bgra: &[u8]) -> Result<bool>;
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    let mut v = [0u8; 4];
    v.copy_from_slice(&b[at..at + 4]);
    u32::from_le_bytes(v)
}

fn u64_at(b: &[u8], at: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(v)
}

/// The source the feed is linked to, and how many times it has been relinked.
struct Link {
    source: SourceSpec,
    generation: u32,
}

struct Shared {
    hub: Arc<Hub>,
    /// How version-2 readers get surfaces; `None`: they get bytes.
    surfaces: Option<Arc<dyn SurfaceLink>>,
    default_spec: FrameSpec,
    link: Mutex<Link>,
    stop: AtomicBool,
    readers: Mutex<Vec<Reader>>,
    /// The first wait before a failed source is opened again ([`RETRY_MIN`] outside tests).
    retry_min: Duration,
}

/// A connected reader: a handle on its socket (to cut it off when the feed stops) and its thread.
struct Reader {
    /// The feed's clone of the reader's stream. A pipe's clones share one handle, which closes (and
    /// so gives the client its end of stream) only when the last is dropped, so the reader's thread
    /// empties this slot when it ends.
    stream: Arc<Mutex<Option<Stream>>>,
    thread: JoinHandle<()>,
}

/// A running feed: listening on its socket until dropped.
pub struct Feed {
    shared: Arc<Shared>,
    path: PathBuf,
    accept: Option<JoinHandle<()>>,
}

impl Feed {
    /// Listens on `path` and serves `source` from `hub` to every reader that connects, at the
    /// size and rate each asks for (`default_spec` where it doesn't say). A stale socket file at
    /// `path` (nothing accepting) is replaced; a live one is an error.
    pub fn serve(hub: Arc<Hub>, path: impl Into<PathBuf>, source: SourceSpec, default_spec: FrameSpec) -> Result<Feed> {
        Feed::serve_with(hub, path, source, default_spec, None)
    }

    /// [`Feed::serve`], handing version-2 readers their frames as surfaces through `surfaces`.
    pub fn serve_with(
        hub: Arc<Hub>,
        path: impl Into<PathBuf>,
        source: SourceSpec,
        default_spec: FrameSpec,
        surfaces: Option<Arc<dyn SurfaceLink>>,
    ) -> Result<Feed> {
        Feed::serve_retrying(hub, path, source, default_spec, surfaces, RETRY_MIN)
    }

    /// [`Feed::serve_with`], waiting `retry_min` (not [`RETRY_MIN`]) before the first retry.
    fn serve_retrying(
        hub: Arc<Hub>,
        path: impl Into<PathBuf>,
        source: SourceSpec,
        default_spec: FrameSpec,
        surfaces: Option<Arc<dyn SurfaceLink>>,
        retry_min: Duration,
    ) -> Result<Feed> {
        let path = path.into();
        let listener = bind(&path)?;
        let shared = Arc::new(Shared {
            hub,
            surfaces,
            default_spec,
            link: Mutex::new(Link { source, generation: 0 }),
            stop: AtomicBool::new(false),
            readers: Mutex::new(Vec::new()),
            retry_min,
        });
        let run = shared.clone();
        let accept = thread::Builder::new()
            .name("camera feed".into())
            .spawn(move || accept_loop(&run, &listener))
            .map_err(|e| Error::Capture(format!("camera feed: can't start the accept thread: {e}")))?;
        Ok(Feed { shared, path, accept: Some(accept) })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The source the feed is linked to now.
    pub fn source(&self) -> SourceSpec {
        lock(&self.shared.link).source.clone()
    }

    /// The link's generation: 0 at the start, one more per [`Feed::set_source`].
    pub fn generation(&self) -> u32 {
        lock(&self.shared.link).generation
    }

    /// Relinks the feed: every reader moves to `source` (within [`POLL`] and its first frame).
    /// Returns the new generation, which the frames of `source` carry.
    pub fn set_source(&self, source: SourceSpec) -> u32 {
        let mut link = lock(&self.shared.link);
        link.source = source;
        link.generation = link.generation.wrapping_add(1);
        link.generation
    }

    /// Readers connected now.
    pub fn readers(&self) -> usize {
        let mut readers = lock(&self.shared.readers);
        readers.retain(|r| !r.thread.is_finished());
        readers.len()
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        // A socket's accept loop polls `stop`, so this needs neither the socket file nor a
        // connection; a pipe's accept blocks, and `wake` ends it.
        if let Some(accept) = self.accept.take() {
            link::wake(&self.path);
            let _ = accept.join();
        }
        let readers = std::mem::take(&mut *lock(&self.shared.readers));
        // A pipe has no write deadline, and `shutdown` cancels only the I/O in flight: a write that
        // starts just after it would block for good. So shut down again until the thread is done,
        // and give up on one that never is (detached; it ends with its client) rather than hang.
        let give_up = Instant::now() + Duration::from_secs(5);
        for reader in readers {
            while !reader.thread.is_finished() && Instant::now() < give_up {
                if let Some(stream) = lock(&reader.stream).as_ref() {
                    let _ = link::shutdown(stream);
                }
                thread::sleep(Duration::from_millis(5));
            }
            if reader.thread.is_finished() {
                let _ = reader.thread.join();
            }
        }
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.path);
    }
}

/// Listens at `path`: a stale socket file (nothing accepting) is replaced, a live feed there is
/// [`Error::Busy`]; a socket is made owner-only (0600) and nonblocking, and a pipe is owner-only
/// from its creation.
fn bind(path: &Path) -> Result<Listener> {
    #[cfg(unix)]
    {
        if path.as_os_str().len() > MAX_SOCKET_PATH {
            return Err(Error::Invalid(format!("camera feed: socket path {} is longer than {MAX_SOCKET_PATH} bytes", path.display())));
        }
        if path.exists() {
            if link::connect(path).is_ok() {
                return Err(Error::Busy(format!("camera feed: {} is already served", path.display())));
            }
            std::fs::remove_file(path).map_err(|e| Error::Io(format!("camera feed: removing stale {}: {e}", path.display())))?;
        }
        let listener = Listener::bind(path).map_err(|e| Error::Io(format!("camera feed: binding {}: {e}", path.display())))?;
        // Owner-only before anything can connect; the accept loop polls so a stop never depends on the file.
        let secured = std::fs::set_permissions(path, Permissions::from_mode(0o600));
        if let Err(e) = secured.and_then(|()| listener.set_nonblocking(true)) {
            let _ = std::fs::remove_file(path);
            return Err(Error::Io(format!("camera feed: securing {}: {e}", path.display())));
        }
        Ok(listener)
    }
    #[cfg(windows)]
    {
        Listener::bind(path).map_err(|e| match e.kind() {
            ErrorKind::AddrInUse => Error::Busy(format!("camera feed: {} is already served", path.display())),
            _ => Error::Io(format!("camera feed: binding {}: {e}", path.display())),
        })
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn accept_loop(shared: &Arc<Shared>, listener: &Listener) {
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(stream) = link::accept(listener) else {
            thread::sleep(POLL);
            continue;
        };
        // The connection that woke a pipe's accept at the stop is not a reader.
        if shared.stop.load(Ordering::SeqCst) {
            return;
        }
        let Ok(handle) = stream.try_clone() else { continue };
        let slot = Arc::new(Mutex::new(Some(handle)));
        let (run, mine) = (shared.clone(), slot.clone());
        let spawned = thread::Builder::new().name("camera feed reader".into()).spawn(move || serve_reader(&run, stream, &mine));
        if let Ok(thread) = spawned {
            let mut readers = lock(&shared.readers);
            readers.retain(|r| !r.thread.is_finished());
            readers.push(Reader { stream: slot, thread });
        }
    }
}

/// One reader: its hello, then frames from the linked source until it goes away or the feed stops.
/// Then the socket is shut down, so the reader sees the end although the feed keeps a handle.
fn serve_reader(shared: &Shared, mut stream: Stream, feed_side: &Mutex<Option<Stream>>) {
    serve(shared, &mut stream);
    let _ = link::shutdown(&stream);
    // The feed's handle goes first, so `stream`'s drop is the last and a pipe closes.
    drop(lock(feed_side).take());
}

fn serve(shared: &Shared, stream: &mut Stream) {
    let mut hello = [0u8; Hello::LEN];
    let _ = link::set_read_timeout(stream, HELLO_TIMEOUT);
    if stream.read_exact(&mut hello).is_err() {
        return;
    }
    let Ok((hello, version)) = Hello::parse(&hello) else { return };
    let spec = hello.spec(shared.default_spec);
    let _ = link::set_write_timeout(stream, WRITE_TIMEOUT);
    let mut out = Out::Socket;
    if version == SURFACE_VERSION {
        let Ok(name) = read_name(stream) else { return };
        let sink = shared.surfaces.as_ref().filter(|_| name.starts_with(SURFACE_NAME_PREFIX)).and_then(|link| link.open(&name).ok());
        let transport = if sink.is_some() { TRANSPORT_SURFACES } else { TRANSPORT_BYTES };
        if stream.write_all(&Reply { transport }.to_bytes()).is_err() {
            return;
        }
        if let Some(sink) = sink {
            out = Out::Surfaces(sink);
        }
    }
    let retry_min = shared.retry_min;
    let mut backoff = retry_min;
    while !shared.stop.load(Ordering::SeqCst) {
        let (source, generation) = {
            let link = lock(&shared.link);
            (link.source.clone(), link.generation)
        };
        match stream_source(shared, stream, &mut out, &source, generation, spec) {
            // Relinked: subscribe to the new source.
            Ok(Streamed::Relinked) => backoff = retry_min,
            // The source didn't open, or its capture ended: try again after the backoff (at once
            // on a relink).
            Ok(Streamed::Failed { delivered }) => {
                if delivered {
                    backoff = retry_min;
                }
                match wait_for_retry(shared, stream, generation, backoff) {
                    Retry::Gone => return,
                    Retry::Relinked => backoff = retry_min,
                    Retry::Again => backoff = (backoff * 2).min(RETRY_MAX),
                }
            }
            // The reader went away.
            Err(_) => return,
        }
    }
}

/// How a wait before the next try ended.
enum Retry {
    /// The wait is over: try the same source again.
    Again,
    /// Relinked meanwhile: try the new source now.
    Relinked,
    /// The reader went away, or the feed stopped.
    Gone,
}

/// Waits `delay` before the source is opened again, watching the reader meanwhile, so a reader of
/// a source that won't open doesn't leave a thread behind. A relink ends the wait early.
fn wait_for_retry(shared: &Shared, stream: &Stream, seen: u32, delay: Duration) -> Retry {
    let until = Instant::now() + delay;
    while Instant::now() < until {
        if shared.stop.load(Ordering::SeqCst) || link::peer_gone(stream) {
            return Retry::Gone;
        }
        if lock(&shared.link).generation != seen {
            return Retry::Relinked;
        }
        thread::sleep(POLL.min(until.saturating_duration_since(Instant::now())));
    }
    Retry::Again
}

/// Where a reader's frames go.
enum Out {
    /// As bytes on its socket.
    Socket,
    /// As surfaces (version 2).
    Surfaces(Box<dyn SurfaceSink>),
}

/// How streaming one source to a reader ended.
enum Streamed {
    /// The link changed.
    Relinked,
    /// The source failed to open, its capture ended, or the feed stopped; `delivered`: it sent a
    /// frame first.
    Failed { delivered: bool },
}

/// Streams `source` to the reader until the link changes, the source fails or the feed stops, or
/// a write fails (`Err`).
fn stream_source(
    shared: &Shared,
    stream: &mut Stream,
    out: &mut Out,
    source: &SourceSpec,
    generation: u32,
    spec: FrameSpec,
) -> io::Result<Streamed> {
    let Ok(sub) = shared.hub.subscribe(source, spec) else { return Ok(Streamed::Failed { delivered: false }) };
    let mut delivered = false;
    loop {
        if shared.stop.load(Ordering::SeqCst) {
            return Ok(Streamed::Failed { delivered });
        }
        if lock(&shared.link).generation != generation {
            return Ok(Streamed::Relinked);
        }
        match sub.recv_timeout(POLL) {
            Ok(Some(frame)) => {
                match out {
                    Out::Socket => write_frame(stream, &frame, generation)?,
                    Out::Surfaces(sink) => {
                        // Nothing is written to the socket, so a reader that closed it is seen here.
                        sink.send(&FrameHeader::of(&frame, generation), &frame.bgra()).map_err(io::Error::other)?;
                        if link::peer_gone(stream) {
                            return Err(io::Error::new(ErrorKind::BrokenPipe, "reader went away"));
                        }
                    }
                }
                delivered = true;
            }
            Ok(None) => {
                if link::peer_gone(stream) {
                    return Err(io::Error::new(ErrorKind::BrokenPipe, "reader went away"));
                }
            }
            Err(_) => return Ok(Streamed::Failed { delivered }),
        }
    }
}

/// Writes one frame: its header, then its pixels.
pub fn write_frame(w: &mut impl Write, frame: &CameraFrame, generation: u32) -> io::Result<()> {
    w.write_all(&FrameHeader::of(frame, generation).to_bytes())?;
    w.write_all(&frame.bgra())
}

/// A reader of a feed, as the shim reads it: for tests, probes and host-side consumers.
pub struct FeedReader {
    stream: Stream,
}

impl FeedReader {
    /// Connects to the feed at `path` and asks for `hello`.
    pub fn connect(path: &Path, hello: Hello) -> Result<FeedReader> {
        let mut stream = link::connect(path).map_err(|e| Error::Io(format!("camera feed: connecting to {}: {e}", path.display())))?;
        stream.write_all(&hello.to_bytes()).map_err(|e| Error::Io(format!("camera feed: hello: {e}")))?;
        Ok(FeedReader { stream })
    }

    /// The next frame, waiting up to `timeout` for it to start.
    pub fn next(&mut self, timeout: Duration) -> Result<(FrameHeader, Vec<u8>)> {
        link::set_read_timeout(&self.stream, timeout).map_err(|e| Error::Io(e.to_string()))?;
        read_frame(&mut self.stream)
    }
}

/// Reads one frame (header and pixels) from `r`.
pub fn read_frame(r: &mut impl Read) -> Result<(FrameHeader, Vec<u8>)> {
    let mut head = [0u8; FrameHeader::LEN];
    r.read_exact(&mut head).map_err(|e| Error::Io(format!("camera feed: reading a frame header: {e}")))?;
    let header = FrameHeader::parse(&head)?;
    let mut bgra = vec![0u8; header.pixel_len()];
    r.read_exact(&mut bgra).map_err(|e| Error::Io(format!("camera feed: reading {} bytes of pixels: {e}", bgra.len())))?;
    Ok((header, bgra))
}

/// Opens `feed:<path>`: a [`FeedSource`] reading the feed at `path`, asking for `spec`'s size and
/// rate. No feed listening there is [`Error::Missing`], which a camera shows as its source missing
/// and tries again later.
pub fn open(path: &Path, spec: FrameSpec) -> Result<Box<dyn Source>> {
    open_with(path, spec, STALL)
}

/// [`open`] with the stall time given (a short one in tests).
pub fn open_with(path: &Path, spec: FrameSpec, stall: Duration) -> Result<Box<dyn Source>> {
    Ok(Box::new(FeedSource::connect_with(path, spec, stall)?))
}

/// The newest frame a feed sent, as its reader thread posts it.
#[derive(Default)]
struct Newest {
    slot: Mutex<Slot>,
    arrived: Condvar,
}

#[derive(Default)]
struct Slot {
    /// Frames read so far, and the last of them.
    count: u64,
    frame: Option<(FrameHeader, Arc<[u8]>)>,
    at: Option<Instant>,
    gone: Option<String>,
}

/// A feed read as a camera source: emu's camera HAL reads another device's screen this way, from
/// the feed the simee server serves it on (`feed:<socket path>`). A thread reads the feed's frames,
/// which come at the size and rate the source was opened at, paced by the serving side; each
/// capture tick takes the newest, waiting up to a tick for one. While the feed is up but sends
/// nothing for [`STALL`] (none yet, or none since the last: its source isn't delivering on the
/// serving side), the source draws the test card instead, said once on stderr as the source
/// missing, and stays connected, so the feed's frames show again the moment they resume. The feed
/// closing (the server stopped) is [`Error::Missing`].
pub struct FeedSource {
    path: PathBuf,
    newest: Arc<Newest>,
    seen: u64,
    /// How long without a frame before the test card stands in.
    stall: Duration,
    /// When the source connected: the first frame is waited for until the stall after it.
    connected: Instant,
    /// The test card, drawn while the feed is stalled.
    card: Box<dyn Source>,
    /// The feed is stalled now, and that was said.
    stalled: bool,
    stream: Stream,
    thread: Option<JoinHandle<()>>,
}

impl FeedSource {
    pub fn connect(path: &Path, spec: FrameSpec) -> Result<FeedSource> {
        FeedSource::connect_with(path, spec, STALL)
    }

    /// Connects with `stall` as the time without a frame before the test card stands in.
    pub fn connect_with(path: &Path, spec: FrameSpec, stall: Duration) -> Result<FeedSource> {
        let missing = |e: io::Error| {
            Error::Missing(format!(
                "no camera feed at {} ({e}); the simee server serves it while the device's camera is linked",
                path.display()
            ))
        };
        let card = crate::synth::open(&SourceSpec::Pattern(crate::Pattern::Testcard))?;
        let mut stream = link::connect(path).map_err(missing)?;
        stream.write_all(&Hello { width: spec.width, height: spec.height, fps: spec.fps }.to_bytes()).map_err(missing)?;
        let newest = Arc::new(Newest::default());
        let mut reader = stream.try_clone().map_err(|e| Error::Io(format!("camera feed {}: {e}", path.display())))?;
        let (post, shown) = (newest.clone(), path.display().to_string());
        let thread = thread::Builder::new()
            .name("camera feed source".into())
            .spawn(move || {
                loop {
                    let read = read_frame(&mut reader);
                    let mut slot = lock(&post.slot);
                    match read {
                        Ok((header, bgra)) => {
                            slot.count += 1;
                            slot.frame = Some((header, bgra.into()));
                            slot.at = Some(Instant::now());
                        }
                        Err(e) => {
                            slot.gone = Some(format!("the camera feed at {shown} closed ({e})"));
                            drop(slot);
                            post.arrived.notify_all();
                            return;
                        }
                    }
                    drop(slot);
                    post.arrived.notify_all();
                }
            })
            .map_err(|e| Error::Capture(format!("camera feed: can't start the reader thread: {e}")))?;
        Ok(FeedSource {
            path: path.to_owned(),
            newest,
            seen: 0,
            stall,
            connected: Instant::now(),
            card,
            stalled: false,
            stream,
            thread: Some(thread),
        })
    }
}

impl Drop for FeedSource {
    fn drop(&mut self) {
        // Closing both directions ends the reader's blocking read, and tells the feed it left.
        let _ = link::shutdown(&self.stream);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Source for FeedSource {
    fn frame(&mut self, spec: FrameSpec, tick: Tick) -> Result<CameraFrame> {
        // The first frame is waited for (a capture's first tick), up to the stall; then a tick.
        let now = Instant::now();
        let deadline = if self.seen == 0 && !self.stalled { (self.connected + self.stall).max(now) } else { now + spec.interval() };
        let mut slot = lock(&self.newest.slot);
        while slot.count == self.seen && slot.gone.is_none() {
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            slot = self.newest.arrived.wait_timeout(slot, deadline - now).map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
        if let Some(why) = &slot.gone {
            return Err(Error::Missing(why.clone()));
        }
        let fresh = slot.at.is_some_and(|at| at.elapsed() < self.stall);
        if let Some((header, bgra)) = slot.frame.clone().filter(|_| fresh) {
            self.seen = slot.count;
            drop(slot);
            if std::mem::replace(&mut self.stalled, false) {
                sim_core::serve_log::info("sim_camera", &format!("camera feed {}: frames again", self.path.display()));
            }
            return Ok(CameraFrame::new(header.width, header.height, bgra, tick));
        }
        drop(slot);
        if !std::mem::replace(&mut self.stalled, true) {
            sim_core::serve_log::warn(
                "sim_camera",
                &format!(
                    "camera feed {}: source missing: no frame in {:?} (the device it serves isn't delivering); the test card stands in",
                    self.path.display(),
                    self.stall
                ),
            );
        }
        self.card.frame(spec, tick)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::time::SystemTime;

    use super::*;
    use crate::frame::Tick;
    use crate::source::{Opener, Source};

    /// Frames filled with one byte: the first byte of the source's id after `fake:`, so a reader
    /// can tell which source a frame came from. Counts opens.
    struct Fake {
        opened: Arc<AtomicUsize>,
    }

    struct Fill(u8);

    impl Source for Fill {
        fn frame(&mut self, spec: FrameSpec, tick: Tick) -> Result<CameraFrame> {
            let bgra = vec![self.0; spec.width as usize * spec.height as usize * 4];
            Ok(CameraFrame::new(spec.width, spec.height, bgra, tick))
        }

        fn synthetic(&self) -> bool {
            true
        }
    }

    impl Opener for Fake {
        fn open(&self, source: &SourceSpec, _spec: FrameSpec) -> Result<Box<dyn Source>> {
            self.opened.fetch_add(1, Ordering::SeqCst);
            match source {
                SourceSpec::Text(t) => Ok(Box::new(Fill(t.bytes().next().unwrap_or(0)))),
                other => Err(Error::Unsupported(format!("fake opener: {other}"))),
            }
        }
    }

    fn text(t: &str) -> SourceSpec {
        SourceSpec::Text(t.into())
    }

    fn sock(tag: &str) -> PathBuf {
        #[cfg(unix)]
        {
            std::path::PathBuf::from("/tmp").join(format!("simee-feed-{tag}-{}.sock", std::process::id()))
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"\\.\pipe\simee-feed-{tag}-{}", std::process::id()))
        }
    }

    fn feed(tag: &str, source: SourceSpec, fps: u32) -> (Feed, Arc<AtomicUsize>) {
        let opened = Arc::new(AtomicUsize::new(0));
        let hub = Arc::new(Hub::new(Fake { opened: opened.clone() }));
        let spec = FrameSpec::new(64, 48, fps).unwrap_or_default();
        let feed = Feed::serve(hub, sock(tag), source, spec).unwrap_or_else(|e| panic!("{e}"));
        (feed, opened)
    }

    fn reader(feed: &Feed, hello: Hello) -> FeedReader {
        FeedReader::connect(feed.path(), hello).unwrap_or_else(|e| panic!("{e}"))
    }

    fn next(r: &mut FeedReader) -> (FrameHeader, Vec<u8>) {
        r.next(Duration::from_secs(5)).unwrap_or_else(|e| panic!("{e}"))
    }

    const DEFAULT: Hello = Hello { width: 0, height: 0, fps: 0 };

    #[test]
    fn headers_and_hellos_round_trip() {
        let h = FrameHeader { width: 640, height: 480, generation: 3, seq: 0x1_0000_0002, pts_ns: 33_333_333 };
        assert_eq!(FrameHeader::parse(&h.to_bytes()), Ok(h));
        assert_eq!(h.pixel_len(), 640 * 480 * 4);
        let mut bad = h.to_bytes();
        bad[0] = b'X';
        assert!(FrameHeader::parse(&bad).is_err());
        let huge = FrameHeader { width: 9000, ..h };
        assert!(FrameHeader::parse(&huge.to_bytes()).is_err(), "a size no frame has is refused before allocating");

        let hello = Hello { width: 720, height: 960, fps: 30 };
        assert_eq!(Hello::parse(&hello.to_bytes()), Ok((hello, VERSION)));
        assert_eq!(Hello::parse(&hello.to_bytes_version(SURFACE_VERSION)), Ok((hello, SURFACE_VERSION)));
        let mut old = hello.to_bytes();
        old[4] = 9;
        assert!(Hello::parse(&old).is_err_and(|e| e.to_string().contains("version 9")));
        // Zero fields take the default; an out-of-range request gets the default whole.
        let d = FrameSpec::default();
        assert_eq!(DEFAULT.spec(d), d);
        assert_eq!(Hello { width: 0, height: 0, fps: 15 }.spec(d), FrameSpec { fps: 15, ..d });
        assert_eq!(Hello { width: 10, height: 10, fps: 30 }.spec(d), d);
    }

    #[test]
    fn replies_and_names_round_trip() {
        for transport in [TRANSPORT_BYTES, TRANSPORT_SURFACES] {
            assert_eq!(Reply::parse(&Reply { transport }.to_bytes()), Ok(Reply { transport }));
        }
        assert!(Reply::parse(&Reply { transport: 3 }.to_bytes()).is_err());
        let mut bad = Reply { transport: 1 }.to_bytes();
        bad[0] = b'X';
        assert!(Reply::parse(&bad).is_err());
        let wire = name_bytes("dev.simee.camera.42.1").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(&wire[..4], &21u32.to_le_bytes());
        assert_eq!(read_name(&mut wire.as_slice()).ok().as_deref(), Some("dev.simee.camera.42.1"));
        for bad in ["", "a b", "na\u{ef}ve", &"n".repeat(MAX_NAME + 1)] {
            assert!(name_bytes(bad).is_err(), "{bad:?}");
        }
        // A length over the cap is refused before reading (or allocating) the name.
        let mut huge = u32::MAX.to_le_bytes().to_vec();
        huge.extend_from_slice(b"x");
        assert!(read_name(&mut huge.as_slice()).is_err());
        assert_eq!(SURFACE_MSG_ID.to_be_bytes(), *b"SIMF");
    }

    /// What the fake surface link's sinks were sent: (name, header, the frame's first byte).
    #[derive(Default)]
    struct Handoffs {
        sent: Mutex<Vec<(String, FrameHeader, u8)>>,
        /// Sinks fail every send: the reader is gone.
        broken: AtomicBool,
        /// Sinks drop every frame: the reader holds every surface.
        busy: AtomicBool,
    }

    /// A surface link that finds every name but those ending in `missing`.
    struct FakeLink(Arc<Handoffs>);

    struct FakeSink {
        name: String,
        handoffs: Arc<Handoffs>,
    }

    impl SurfaceLink for FakeLink {
        fn open(&self, name: &str) -> Result<Box<dyn SurfaceSink>> {
            if name.ends_with("missing") {
                return Err(Error::Missing(format!("no {name} in the device")));
            }
            Ok(Box::new(FakeSink { name: name.into(), handoffs: self.0.clone() }))
        }
    }

    impl SurfaceSink for FakeSink {
        fn send(&mut self, header: &FrameHeader, bgra: &[u8]) -> Result<bool> {
            if self.handoffs.broken.load(Ordering::SeqCst) {
                return Err(Error::Io("the port is dead".into()));
            }
            assert_eq!(bgra.len(), header.pixel_len());
            if self.handoffs.busy.load(Ordering::SeqCst) {
                return Ok(false);
            }
            lock(&self.handoffs.sent).push((self.name.clone(), *header, bgra[0]));
            Ok(true)
        }
    }

    fn surface_feed(tag: &str, source: SourceSpec) -> (Feed, Arc<Handoffs>) {
        let handoffs = Arc::new(Handoffs::default());
        let hub = Arc::new(Hub::new(Fake { opened: Arc::new(AtomicUsize::new(0)) }));
        let spec = FrameSpec::new(64, 48, 30).unwrap_or_default();
        let link: Arc<dyn SurfaceLink> = Arc::new(FakeLink(handoffs.clone()));
        let feed = Feed::serve_with(hub, sock(tag), source, spec, Some(link)).unwrap_or_else(|e| panic!("{e}"));
        (feed, handoffs)
    }

    /// Connects as a version-2 reader that checked `name` in: the socket and the feed's reply.
    fn surface_reader(feed: &Feed, name: &str) -> (Stream, Reply) {
        let mut s = link::connect(feed.path()).unwrap_or_else(|e| panic!("{e}"));
        s.write_all(&DEFAULT.to_bytes_version(SURFACE_VERSION)).unwrap_or_else(|e| panic!("{e}"));
        s.write_all(&name_bytes(name).unwrap_or_else(|e| panic!("{e}"))).unwrap_or_else(|e| panic!("{e}"));
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap_or_else(|e| panic!("{e}"));
        let mut r = [0u8; Reply::LEN];
        s.read_exact(&mut r).unwrap_or_else(|e| panic!("{e}"));
        (s, Reply::parse(&r).unwrap_or_else(|e| panic!("{e}")))
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[cfg(unix)]
    fn a_version_2_reader_gets_surfaces_and_nothing_on_its_socket() {
        let (feed, handoffs) = surface_feed("v2", text("a"));
        let (mut s, reply) = surface_reader(&feed, "dev.simee.camera.1");
        assert_eq!(reply.transport, TRANSPORT_SURFACES);
        wait_for("three frames handed across", || lock(&handoffs.sent).len() >= 3);
        {
            let sent = lock(&handoffs.sent);
            let (name, header, byte) = &sent[0];
            assert_eq!((name.as_str(), header.width, header.height, header.generation, *byte), ("dev.simee.camera.1", 64, 48, 0, b'a'));
            assert!(sent.windows(2).all(|w| w[1].1.seq > w[0].1.seq), "in order");
        }
        // The socket carries nothing after the reply.
        s.set_read_timeout(Some(Duration::from_millis(150))).unwrap_or_else(|e| panic!("{e}"));
        let mut byte = [0u8; 1];
        assert!(matches!(s.read(&mut byte), Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)));
        // A relink reaches the surfaces too.
        feed.set_source(text("b"));
        wait_for("the new source's frames", || lock(&handoffs.sent).last().is_some_and(|(_, h, b)| h.generation == 1 && *b == b'b'));
        // Closing the socket ends the reader.
        drop(s);
        wait_for("the reader is gone", || feed.readers() == 0);
    }

    #[test]
    fn a_reader_that_holds_every_surface_misses_frames_but_stays() {
        let (feed, handoffs) = surface_feed("busy", text("a"));
        handoffs.busy.store(true, Ordering::SeqCst);
        let (_s, reply) = surface_reader(&feed, "dev.simee.camera.busy");
        assert_eq!(reply.transport, TRANSPORT_SURFACES);
        thread::sleep(Duration::from_millis(200));
        assert_eq!(feed.readers(), 1, "dropped frames don't drop the reader");
        handoffs.busy.store(false, Ordering::SeqCst);
        wait_for("frames once it lets go", || !lock(&handoffs.sent).is_empty());
    }

    #[test]
    fn a_reader_whose_surfaces_cant_be_sent_is_dropped() {
        let (feed, handoffs) = surface_feed("gone", text("a"));
        handoffs.broken.store(true, Ordering::SeqCst);
        let (mut s, reply) = surface_reader(&feed, "dev.simee.camera.gone");
        assert_eq!(reply.transport, TRANSPORT_SURFACES);
        let mut byte = [0u8; 1];
        assert_eq!(s.read(&mut byte).ok(), Some(0), "the feed shut the socket down");
        wait_for("the reader is gone", || feed.readers() == 0);
    }

    #[test]
    fn a_version_2_reader_gets_bytes_when_surfaces_cant_reach_it() {
        // No link at all (a feed served the version-1 way), a name the link can't find, and a name
        // the link would find but that isn't one the shim checks in (another process's service).
        let (plain, _) = feed("v2plain", text("c"), 30);
        let (linked, handoffs) = surface_feed("v2missing", text("c"));
        for (feed, name) in [(&plain, "dev.simee.camera.2"), (&linked, "dev.simee.camera.missing"), (&linked, "com.apple.springboard")] {
            let (mut s, reply) = surface_reader(feed, name);
            assert_eq!(reply.transport, TRANSPORT_BYTES, "{name}");
            let (h, px) = read_frame(&mut s).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!((h.width, h.height), (64, 48));
            assert!(px.iter().all(|&b| b == b'c'));
        }
        assert!(lock(&handoffs.sent).is_empty());
    }

    #[test]
    fn a_bad_surface_name_closes_the_connection_without_a_reply() {
        let (feed, handoffs) = surface_feed("badname", text("a"));
        let long = (MAX_NAME as u32 + 1).to_le_bytes();
        for tail in [&0u32.to_le_bytes()[..], &long[..], b"\x03\0\0\0a b"] {
            let mut s = link::connect(feed.path()).unwrap_or_else(|e| panic!("{e}"));
            s.write_all(&DEFAULT.to_bytes_version(SURFACE_VERSION)).unwrap_or_else(|e| panic!("{e}"));
            s.write_all(tail).unwrap_or_else(|e| panic!("{e}"));
            s.set_read_timeout(Some(Duration::from_secs(5))).unwrap_or_else(|e| panic!("{e}"));
            let mut r = [0u8; Reply::LEN];
            assert_eq!(s.read(&mut r).ok(), Some(0), "closed, no reply: {tail:?}");
        }
        assert!(lock(&handoffs.sent).is_empty());
    }

    #[test]
    fn a_version_1_reader_of_a_surface_feed_still_gets_bytes() {
        let (feed, handoffs) = surface_feed("v1", text("d"));
        let mut r = reader(&feed, DEFAULT);
        let (h, px) = next(&mut r);
        assert_eq!((h.width, h.height), (64, 48));
        assert!(px.iter().all(|&b| b == b'd'));
        assert!(lock(&handoffs.sent).is_empty());
    }

    #[test]
    fn frames_are_framed_as_header_then_pixels() {
        let tick = Tick { seq: 7, pts: Duration::from_millis(250), wall: SystemTime::now() };
        let frame = CameraFrame::new(32, 32, vec![9u8; 32 * 32 * 4], tick);
        let mut wire = Vec::new();
        write_frame(&mut wire, &frame, 2).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(wire.len(), FrameHeader::LEN + 32 * 32 * 4);
        let (h, px) = read_frame(&mut wire.as_slice()).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(h, FrameHeader { width: 32, height: 32, generation: 2, seq: 7, pts_ns: 250_000_000 });
        assert_eq!(&*px, &*frame.bgra());
        // A stream cut mid-frame is an error, not a short frame.
        assert!(read_frame(&mut &wire[..wire.len() - 1]).is_err());
    }

    #[test]
    fn a_reader_gets_frames_at_its_size_paced_by_the_source() {
        let (feed, _) = feed("pace", text("a"), 50);
        let mut r = reader(&feed, Hello { width: 40, height: 32, fps: 25 });
        let (first, px) = next(&mut r);
        assert_eq!((first.width, first.height, first.generation), (40, 32, 0));
        assert!(px.iter().all(|&b| b == b'a'));
        let started = Instant::now();
        let mut last = first.seq;
        for _ in 0..10 {
            let (h, _) = next(&mut r);
            assert!(h.seq > last, "frame numbers advance: {} after {last}", h.seq);
            last = h.seq;
        }
        // Ten frames at 25 fps take 400 ms; allow scheduling slack either way.
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(300), "paced by the source, not as fast as possible: {took:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");
    }

    #[test]
    fn readers_share_one_capture() {
        let (feed, opened) = feed("many", text("b"), 30);
        let mut a = reader(&feed, DEFAULT);
        let mut b = reader(&feed, DEFAULT);
        let ((ha, pa), (hb, pb)) = (next(&mut a), next(&mut b));
        assert_eq!((ha.width, ha.height), (64, 48), "the feed's default size");
        assert_eq!((hb.width, hb.height), (64, 48));
        assert_eq!(pa, pb);
        assert_eq!(opened.load(Ordering::SeqCst), 1, "one capture for both readers");
        assert_eq!(feed.readers(), 2);
        drop(a);
        // The dropped reader's thread ends at its next write.
        let deadline = Instant::now() + Duration::from_secs(5);
        while feed.readers() != 1 {
            assert!(Instant::now() < deadline, "the dropped reader is still counted");
            thread::sleep(Duration::from_millis(10));
        }
        let _ = next(&mut b);
    }

    #[test]
    fn relinking_moves_every_reader_to_the_new_source() {
        let (feed, _) = feed("relink", text("a"), 30);
        let mut r = reader(&feed, DEFAULT);
        assert_eq!(next(&mut r).0.generation, 0);
        let switched = Instant::now();
        assert_eq!(feed.set_source(text("z")), 1);
        assert_eq!(feed.source(), text("z"));
        loop {
            let (h, px) = next(&mut r);
            if h.generation == 1 {
                assert!(px.iter().all(|&b| b == b'z'), "a new-generation frame is the new source's");
                break;
            }
            assert!(px.iter().all(|&b| b == b'a'), "an old-generation frame is the old source's");
        }
        assert!(switched.elapsed() < Duration::from_secs(1), "relinked in {:?}", switched.elapsed());
    }

    #[test]
    fn a_source_that_fails_to_open_is_retried_until_relinked() {
        let (feed, opened) = feed("retry", SourceSpec::Solid("red".into()), 30);
        let mut r = reader(&feed, DEFAULT);
        assert!(r.next(Duration::from_millis(400)).is_err(), "no frames from a source that doesn't open");
        assert!(opened.load(Ordering::SeqCst) >= 1);
        feed.set_source(text("c"));
        let (h, px) = next(&mut r);
        assert_eq!((h.generation, px[0]), (1, b'c'));
    }

    #[test]
    fn a_bad_hello_is_dropped_and_the_feed_keeps_serving() {
        let (feed, _) = feed("hello", text("d"), 30);
        let mut bad = link::connect(feed.path()).unwrap_or_else(|e| panic!("{e}"));
        bad.write_all(&[0u8; Hello::LEN]).unwrap_or_else(|e| panic!("{e}"));
        let _ = bad.set_read_timeout(Some(Duration::from_secs(5)));
        let mut buf = [0u8; 1];
        assert_eq!(bad.read(&mut buf).ok(), Some(0), "closed without a frame");
        let mut good = reader(&feed, DEFAULT);
        assert_eq!(next(&mut good).1[0], b'd');
    }

    #[test]
    fn stopping_removes_the_socket_and_a_stale_one_is_replaced() {
        let path = sock("stale");
        // A leftover socket file nobody accepts on (a pipe has no leftovers).
        #[cfg(unix)]
        {
            drop(Listener::bind(&path));
            assert!(path.exists());
        }
        let hub = Arc::new(Hub::new(Fake { opened: Arc::default() }));
        let feed = Feed::serve(hub.clone(), &path, text("e"), FrameSpec::default()).unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(Feed::serve(hub, &path, text("e"), FrameSpec::default()), Err(Error::Busy(_))), "a live feed isn't replaced");
        let mut r = reader(&feed, DEFAULT);
        let _ = next(&mut r);
        drop(feed);
        assert!(!path.exists());
        assert!(r.next(Duration::from_secs(2)).is_err(), "readers are cut off");
    }

    #[test]
    fn a_socket_is_served_only_while_something_accepts_on_it() {
        let path = sock("served");
        assert!(!is_served(&path), "no file");
        let listener = Listener::bind(&path).unwrap_or_else(|e| panic!("{e}"));
        assert!(is_served(&path));
        drop(listener);
        assert!(!is_served(&path), "a stale file isn't a feed");
        #[cfg(unix)]
        std::fs::remove_file(&path).ok();
    }

    #[test]
    #[cfg(unix)]
    fn socket_paths_fit_a_unix_socket() {
        let short = Path::new("/Users/a/Library/Developer/CoreSimulator/Devices/0053A2F9-1FD0-4409-BCF1-6D32F934C172/data");
        assert_eq!(socket_path(short).ok(), Some(short.join("cam.sock")));
        let long =
            Path::new("/Users/someone-with-a-long-name/Library/Developer/CoreSimulator/Devices/0053A2F9-1FD0-4409-BCF1-6D32F934C172/data");
        let fallback = socket_path(long).unwrap_or_else(|e| panic!("{e}"));
        assert!(fallback.as_os_str().len() <= MAX_SOCKET_PATH, "{}", fallback.display());
        assert_ne!(Some(fallback.clone()), socket_path(short).ok());
        assert_eq!(Some(fallback.clone()), socket_path(long).ok(), "stable for one device");
        let env = launch_env(Path::new("/s/libsimee-camera.dylib"), &fallback);
        assert_eq!(env[0], ("DYLD_INSERT_LIBRARIES".into(), "/s/libsimee-camera.dylib".into()));
        assert_eq!(env[1].0, SOCKET_ENV);
    }

    #[test]
    #[cfg(unix)]
    fn a_reader_of_a_source_that_wont_open_is_let_go_when_it_leaves() {
        let (feed, opened) = feed("leaver", SourceSpec::Solid("red".into()), 30);
        let r = reader(&feed, DEFAULT);
        let deadline = Instant::now() + Duration::from_secs(5);
        while opened.load(Ordering::SeqCst) < 2 {
            assert!(Instant::now() < deadline, "the failing source is retried");
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(feed.readers(), 1);
        drop(r);
        while feed.readers() != 0 {
            assert!(Instant::now() < deadline, "the reader's thread outlived its client");
            thread::sleep(Duration::from_millis(10));
        }
        let settled = opened.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(600));
        assert_eq!(opened.load(Ordering::SeqCst), settled, "no more opens for a reader that left");
    }

    #[test]
    #[cfg(unix)]
    fn dropping_the_feed_does_not_need_its_socket_file() {
        let (feed, _) = feed("unlinked", text("f"), 30);
        let mut r = reader(&feed, DEFAULT);
        let _ = next(&mut r);
        std::fs::remove_file(feed.path()).unwrap_or_else(|e| panic!("{e}"));
        let started = Instant::now();
        drop(feed);
        assert!(started.elapsed() < Duration::from_secs(3), "drop took {:?}", started.elapsed());
    }

    #[test]
    #[cfg(unix)]
    fn the_socket_is_owner_only_and_the_fallback_directory_is_private() {
        let (feed, _) = feed("perms", text("g"), 30);
        let mode = std::fs::metadata(feed.path()).unwrap_or_else(|e| panic!("{e}")).mode();
        assert_eq!(mode & 0o777, 0o600);
        drop(feed);

        let base = std::env::temp_dir().join(format!("simee-feed-priv-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        DirBuilder::new().mode(0o700).create(&base).unwrap_or_else(|e| panic!("{e}"));
        let dir = private_dir_in(&base, "d").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(std::fs::metadata(&dir).unwrap_or_else(|e| panic!("{e}")).mode() & 0o7777, 0o700);
        assert_eq!(private_dir_in(&base, "d").ok(), Some(dir.clone()), "an existing private directory is reused");
        std::fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap_or_else(|e| panic!("{e}"));
        assert!(private_dir_in(&base, "d").is_err(), "a directory others can enter is refused");
        std::os::unix::fs::symlink(&base, base.join("link")).unwrap_or_else(|e| panic!("{e}"));
        assert!(private_dir_in(&base, "link").is_err(), "a symlink is refused");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_source_that_keeps_failing_is_retried_with_a_doubling_wait() {
        let opened = Arc::new(AtomicUsize::new(0));
        let hub = Arc::new(Hub::new(Fake { opened: opened.clone() }));
        let spec = FrameSpec::new(64, 48, 30).unwrap_or_default();
        let source = SourceSpec::Solid("red".into());
        let feed =
            Feed::serve_retrying(hub, sock("backoff"), source, spec, None, Duration::from_millis(50)).unwrap_or_else(|e| panic!("{e}"));
        let _r = reader(&feed, DEFAULT);
        // Opens at 0, 50 ms, 150 ms, 350 ms: three in 220 ms (a flat 25 ms retry would make nine).
        thread::sleep(Duration::from_millis(220));
        let n = opened.load(Ordering::SeqCst);
        assert!((2..=3).contains(&n), "{n} opens in 220 ms");
    }

    #[test]
    #[cfg(unix)]
    fn socket_paths_in_a_device_directory_fit_and_keep_the_ios_name() {
        let short = Path::new("/Users/a/.android/avd/Pixel_9.avd/simee");
        assert_eq!(socket_path_in(short, "cam-back.sock").ok(), Some(short.join("cam-back.sock")));
        let long = Path::new("/Users/someone-with-a-long-name/some/deeply/nested/avd/home/that/goes/on/Pixel_9_API_36.avd/simee");
        let (back, front) = (socket_path_in(long, "cam-back.sock"), socket_path_in(long, "cam-front.sock"));
        let (back, front) = (back.unwrap_or_else(|e| panic!("{e}")), front.unwrap_or_else(|e| panic!("{e}")));
        assert_ne!(back, front, "one socket per camera");
        assert!(back.file_name().is_some_and(|n| n.to_string_lossy().ends_with("-cam-back.sock")), "{}", back.display());
        let data = Path::new("/Users/someone-with-a-long-name/Library/Developer/CoreSimulator/Devices/0053A2F9-1FD0/data/x/y/zz");
        assert_eq!(socket_path(data).ok(), socket_path_in(data, "cam.sock").ok(), "the iOS feed's path is unchanged");
        assert!(socket_path(data).is_ok_and(|p| p.file_name().is_some_and(|n| !n.to_string_lossy().contains('-'))));
    }

    /// #691: a simulator's back camera keeps `cam.sock`, its front camera gets its own socket, short
    /// or long, so the two read different feeds.
    #[test]
    #[cfg(unix)]
    fn a_simulators_back_and_front_cameras_listen_on_two_sockets() {
        let short = Path::new("/Users/a/CoreSimulator/Devices/0053A2F9-1FD0-4409-BCF1-6D32F934C172/data");
        assert_eq!(facing_socket_path(short, "back").ok(), socket_path(short).ok());
        assert_eq!(facing_socket_path(short, "front").ok(), Some(short.join("cam-front.sock")));
        let long =
            Path::new("/Users/someone-with-a-long-name/Library/Developer/CoreSimulator/Devices/0053A2F9-1FD0-4409-BCF1-6D32F934C172/data");
        let (back, front) = (facing_socket_path(long, "back"), facing_socket_path(long, "front"));
        let (back, front) = (back.unwrap_or_else(|e| panic!("{e}")), front.unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(Some(&back), socket_path(long).ok().as_ref());
        assert_ne!(back, front, "one socket per camera");
        assert!(front.as_os_str().len() <= MAX_SOCKET_PATH, "{}", front.display());
    }

    /// A scratch directory for one test, removed on drop.
    #[cfg(unix)]
    struct Scratch(PathBuf);

    #[cfg(unix)]
    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("simee-{tag}-{}-{:?}", std::process::id(), SystemTime::now()));
            std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
            Scratch(dir)
        }
    }

    #[cfg(unix)]
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// `own_uid` is called concurrently by every `socket_path`: threads in one process must not
    /// pick the same probe name (#490), and none may leave a probe file behind.
    #[test]
    #[cfg(unix)]
    fn own_uid_succeeds_from_many_threads_at_once_and_leaves_nothing_behind() {
        let scratch = Scratch::new("own-uid");
        let threads = 32;
        let gate = Arc::new(std::sync::Barrier::new(threads));
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let (dir, gate) = (scratch.0.clone(), gate.clone());
                thread::spawn(move || {
                    gate.wait();
                    (0..20).map(|_| own_uid(&dir)).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut uids = Vec::new();
        for h in handles {
            for r in h.join().unwrap_or_else(|_| panic!("a thread panicked")) {
                uids.push(r.unwrap_or_else(|e| panic!("own_uid failed: {e}")));
            }
        }
        assert!(uids.windows(2).all(|w| w[0] == w[1]), "one uid for one process");
        let left: Vec<_> = std::fs::read_dir(&scratch.0).map(|d| d.flatten().map(|e| e.file_name()).collect()).unwrap_or_default();
        assert!(left.is_empty(), "probe files left behind: {left:?}");
    }

    /// A pinned clock gives every call the same name: the taken ones are skipped without removing
    /// someone else's file, and a directory with no free name is an error, not a hang.
    #[test]
    #[cfg(unix)]
    fn own_uid_skips_taken_probe_names_and_gives_up_after_a_bounded_number() {
        let scratch = Scratch::new("own-uid-retry");
        let taken = scratch.0.join("taken");
        std::fs::write(&taken, b"theirs").unwrap_or_else(|e| panic!("{e}"));
        let mut names = vec!["taken", "taken", "free"].into_iter().map(String::from);
        let uid = own_uid_with(&scratch.0, || names.next().unwrap_or_else(|| panic!("asked for a fourth name")));
        assert_eq!(uid.ok(), std::fs::metadata(&taken).ok().map(|m| m.uid()), "found the uid after two collisions");
        assert!(taken.exists() && !scratch.0.join("free").exists(), "the other's file stays, ours goes");

        let mut asked = 0;
        let err = own_uid_with(&scratch.0, || {
            asked += 1;
            "taken".to_string()
        });
        assert!(err.is_err_and(|e| e.kind() == ErrorKind::AlreadyExists));
        assert_eq!(asked, PROBE_ATTEMPTS);
    }

    /// The fallback is in `/tmp/simee-<uid>`, whatever TMPDIR or USER say: short enough for any
    /// device directory, and the same for the server and a boot run with another environment.
    #[test]
    #[cfg(unix)]
    fn the_fallback_directory_is_short_and_named_by_the_uid_not_the_environment() {
        let long = Path::new("/Users/someone-with-a-long-name/some/deeply/nested/avd/home/that/goes/on/Pixel_9_API_36.avd/simee");
        let back = socket_path_in(long, "cam-back.sock").unwrap_or_else(|e| panic!("{e}"));
        let probe = Path::new("/tmp").join(format!("simee-feed-uid-{}", std::process::id()));
        std::fs::write(&probe, b"").unwrap_or_else(|e| panic!("{e}"));
        let uid = std::fs::metadata(&probe).unwrap_or_else(|e| panic!("{e}")).uid();
        let _ = std::fs::remove_file(&probe);
        let dir = PathBuf::from(format!("/tmp/simee-{uid}"));
        assert_eq!(back.parent(), Some(dir.as_path()), "{}", back.display());
        assert!(back.as_os_str().len() <= 60, "{}", back.display());
        let meta = std::fs::symlink_metadata(&dir).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((meta.uid(), meta.mode() & 0o7777), (uid, 0o700), "private and ours");
    }

    #[cfg(windows)]
    #[test]
    fn a_device_directory_names_its_pipes_and_the_ios_name_is_kept() {
        let dir = Path::new(r"C:\Users\a\.android\avd\Pixel_9.avd\simee");
        let (back, front) = (socket_path_in(dir, "cam-back.sock"), socket_path_in(dir, "cam-front.sock"));
        let (back, front) = (back.unwrap_or_else(|e| panic!("{e}")), front.unwrap_or_else(|e| panic!("{e}")));
        assert_ne!(back, front, "one pipe per camera");
        assert_eq!(facing_socket_path(dir, "back").ok(), socket_path(dir).ok());
        assert!(back.starts_with(r"\\.\pipe\"), "{}", back.display());
        assert!(!is_served(&back), "nothing serves it");
    }

    /// A feed's opener that records the spec each capture was opened at.
    struct Recording(Arc<Mutex<Vec<FrameSpec>>>);

    impl Opener for Recording {
        fn open(&self, source: &SourceSpec, spec: FrameSpec) -> Result<Box<dyn Source>> {
            self.0.lock().unwrap_or_else(|p| p.into_inner()).push(spec);
            match source {
                SourceSpec::Text(t) => Ok(Box::new(Fill(t.bytes().next().unwrap_or(0)))),
                other => Err(Error::Unsupported(format!("recording opener: {other}"))),
            }
        }
    }

    /// emu's side: a camera hub that opens `feed:<socket>` through the host opener reads the feed
    /// at the size and rate it subscribes at, relinks included, and a feed that stops is missing.
    #[test]
    fn a_feed_source_reads_the_feed_at_the_size_and_rate_it_asks_for() {
        let specs = Arc::new(Mutex::new(Vec::new()));
        let serving = Arc::new(Hub::new(Recording(specs.clone())));
        let feed = Feed::serve(serving, sock("source"), text("k"), FrameSpec::default()).unwrap_or_else(|e| panic!("{e}"));
        let emu = Hub::new(crate::HostOpener::new());
        let linked = SourceSpec::parse(&format!("feed:{}", feed.path().display())).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(linked, SourceSpec::Feed(feed.path().to_owned()));
        let want = FrameSpec::new(176, 144, 15).unwrap_or_default();
        let sub = emu.subscribe(&linked, want).unwrap_or_else(|e| panic!("{e}"));
        let frame = sub.recv_timeout(Duration::from_secs(5)).ok().flatten().expect("a frame");
        assert_eq!((frame.width, frame.height, frame.bgra()[0]), (176, 144, b'k'));
        assert_eq!(lock(&specs).first(), Some(&want), "the serving side captures at the camera's size and rate");
        feed.set_source(text("m"));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let f = sub.recv_timeout(Duration::from_secs(5)).ok().flatten().expect("a frame");
            if f.bgra()[0] == b'm' {
                break;
            }
            assert!(Instant::now() < deadline, "the relink reached the camera");
        }
        drop(feed);
        let end = loop {
            match sub.recv_timeout(Duration::from_secs(5)) {
                Ok(Some(_)) => continue,
                other => break other,
            }
        };
        assert!(matches!(&end, Err(Error::Missing(m)) if m.contains("closed")), "{end:?}");
        // Nothing listening: missing at once, naming who serves it.
        let err = open(&sock("absent"), want).err();
        assert!(matches!(&err, Some(Error::Missing(m)) if m.contains("simee server")), "{err:?}");
    }
}
