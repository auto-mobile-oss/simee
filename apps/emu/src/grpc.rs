//! The stock emulator's gRPC service (`android.emulation.control.EmulatorController`), as far as
//! tools reach it here: `streamAudio` (what the guest plays, from the sound card's tap),
//! `injectAudio` (audio the guest records, into the card's capture), and the five unary methods
//! AndroidEnv calls: `getStatus`, `sendTouch`, `sendKey`, `getScreenshot` and `setVmState`. Every
//! other method answers UNIMPLEMENTED, so a client sees which ones exist.
//!
//! The unary methods reach the machine through [`Input`], [`Frames`] and [`Run`], which
//! `apps/emu` implements over the real input devices, frame store and run state and the tests
//! fake. Each runs on its own thread, so a slow frame read never stalls the connection's reader.
//!
//! Off unless asked for, as stock: `-grpc <port>`, or [`GRPC_VAR`] (`SIMEE_EMU_GRPC=1` for the
//! first free port from 8554, or a port). Plaintext HTTP/2 on 127.0.0.1, as stock serves it.
//! Calls carry `authorization: Bearer <token>`, the token stock's `-grpc-use-token` advertises:
//! `grpc.port` and `grpc.token` go in the running-instance file (written 0600), where tools look.
//! Both methods work under `-no-audio` (the tap and the injection sit ahead of the host's audio).
//!
//! Anything that can reach the port can talk to it before it authenticates, so what a peer can
//! make the server hold is bounded ([`Limits`]): connections, streams, a header block and the list
//! it decodes to, buffered request bytes, and how long a peer may take to authenticate, to finish
//! a frame or to take what the server writes.
//!
//! One thread reads each connection and never waits on the guest: a `streamAudio` call writes
//! from its own thread, and an `injectAudio` call paces its audio into the card from its own. The
//! frame, header and message codecs are `emu_proto::grpc`'s.
use std::collections::HashMap;
use std::io::{BufReader, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use emu_proto::grpc::audio::{AudioFormat, AudioPacket, MAX_RATE, SERVICE, decode_samples, encode_samples};
use emu_proto::grpc::controller::{
    self, Controller, EmulatorStatus, Failure, Image, ImageFormat, ImgFormat, KeyboardEvent, RunState, TouchEvent, VmConfiguration,
    VmRunState,
};
use emu_proto::grpc::{Deframer, h2, hpack, status};
use emu_vmm::audio::inject::{Claim, Inject};
use emu_vmm::audio::tap::{PcmFormat, Tap};
use emu_vmm::audio::{Frame, Resampler};

/// Stock's default gRPC port, and the last one tried after it.
pub const FIRST_PORT: u16 = 8554;
pub const LAST_PORT: u16 = 8653;

/// The environment variable that turns the service on without `-grpc`: `1` (or `true`, `on`)
/// for the first free port from [`FIRST_PORT`], or a port number. `0`, `false`, `off` or unset
/// leave it off.
pub const GRPC_VAR: &str = emu_avd::GRPC_VAR;

/// Where the service listens, if anywhere: `-grpc <port>` wins, then [`GRPC_VAR`]. None is off;
/// `Some(None)` is the first free port from [`FIRST_PORT`]. An unreadable variable is an error,
/// so a typo doesn't silently leave the service off.
pub fn wanted(flag: Option<u16>, env: Option<&str>) -> Result<Option<Option<u16>>, String> {
    if let Some(port) = flag {
        return Ok(Some(Some(port)));
    }
    match env.map(str::trim) {
        None | Some("" | "0" | "false" | "off" | "no") => Ok(None),
        Some("1" | "true" | "on" | "yes") => Ok(Some(None)),
        Some(v) => v
            .parse::<u16>()
            .map(|p| Some(Some(p)))
            .map_err(|_| format!("{GRPC_VAR}={v:?}: expected 1 (the first free port from {FIRST_PORT}), a port, or 0")),
    }
}

/// The largest frame this server takes (the HTTP/2 default; it announces no other).
const MAX_FRAME: usize = h2::DEFAULT_MAX_FRAME;
/// Buffers a `streamAudio` listener may fall behind by (each about one guest period).
const LISTENER_DEPTH: usize = 64;
/// The longest an `injectAudio` packet may be, in real time: the pacing waits about this long
/// per packet at most. AutoMobile sends 20 ms.
const MAX_PUSH: Duration = Duration::from_secs(1);
/// The largest `injectAudio` message: [`MAX_PUSH`] at 48 kHz stereo S16, with room for the
/// fields around the samples.
const INJECT_MAX_MESSAGE: usize = 256 << 10;
/// The largest `streamAudio` request (an `AudioFormat` is a dozen bytes).
const REQUEST_MAX_MESSAGE: usize = 4 << 10;
/// Request bytes an `injectAudio` call may have waiting for the pacing before the server stops
/// crediting its stream window: past this the client waits on flow control.
const INJECT_BUFFER: usize = 64 << 10;

/// What one connection, and the server, may make the server hold or wait for.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Connections served at once. At the cap a new connection takes the place of the oldest one
    /// that has not authenticated yet and is older than `grace`; with none to evict it is closed
    /// as it is accepted. So a peer without the token can't hold every slot against a client that
    /// has it, and can't evict a client that authenticates within its grace.
    pub connections: usize,
    /// How long a connection is safe from eviction while it authenticates. A flood can't push
    /// out a client that is already connected and authenticates within this. It does not get a
    /// client in during a sustained flood: while the flood holds every slot, newcomers are
    /// refused at accept.
    pub grace: Duration,
    /// Calls open at once on one connection (announced as SETTINGS_MAX_CONCURRENT_STREAMS); more
    /// are refused with RST_STREAM(REFUSED_STREAM).
    pub streams: usize,
    /// A header block, HEADERS plus CONTINUATIONs, before it is decoded.
    pub header_block: usize,
    /// The header list a block decodes to (announced as SETTINGS_MAX_HEADER_LIST_SIZE).
    pub header_list: usize,
    /// From accepting a connection to its first authenticated call (the preface included).
    pub handshake: Duration,
    /// A frame begun must arrive whole within this, and a write must complete within it.
    pub io: Duration,
    /// An authenticated connection with no call open is closed after this.
    pub idle: Duration,
    /// A writer waits this long for the peer to open its flow-control window, then resets the
    /// stream.
    pub window_stall: Duration,
    /// How long a half-closed `injectAudio` waits for what it queued to play out.
    pub drain: Duration,
    /// After its last frame (a GOAWAY) the server half-closes and reads what the peer still
    /// sends, for at most this long, before closing: closing with unread input sends a TCP reset,
    /// and a peer's stack may then discard the GOAWAY it has not read yet (Windows does; RFC 9112
    /// §9.6, "tear-down"). The connection's slot is free meanwhile.
    pub linger: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connections: 8,
            grace: Duration::from_millis(500),
            streams: 4,
            header_block: 16 << 10,
            header_list: hpack::DEFAULT_MAX_LIST,
            handshake: Duration::from_secs(5),
            io: Duration::from_secs(5),
            idle: Duration::from_secs(60),
            window_stall: Duration::from_secs(10),
            drain: Duration::from_secs(3),
            linger: Duration::from_secs(1),
        }
    }
}

/// The largest unary request (a `TouchEvent` of ten fingers is a few hundred bytes).
const UNARY_MAX_MESSAGE: usize = 64 << 10;
/// The largest screenshot side, and the most pixels one may have (an 8K frame is 33 million).
const MAX_SHOT_SIDE: u32 = 16_384;
const MAX_SHOT_PIXELS: u64 = 1 << 26;

/// Touch and key injection into the machine.
pub trait Input: Send + Sync {
    fn touch(&self, event: &TouchEvent) -> Result<(), Failure>;
    fn key(&self, event: &KeyboardEvent) -> Result<(), Failure>;
}

/// The display's latest frame, upright, as tightly packed RGBA.
pub struct RawFrame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Where `getScreenshot` reads from.
pub trait Frames: Send + Sync {
    /// None before the first frame or when it can't be read.
    fn latest(&self) -> Option<RawFrame>;
}

/// The machine's run state. `set` answers a [`Failure`] (UNIMPLEMENTED naming what is missing)
/// for a state the machine can't enter.
pub trait Run: Send + Sync {
    fn booted(&self) -> bool;
    fn set(&self, state: RunState) -> Result<(), Failure>;
}

/// What the service reaches.
#[derive(Clone)]
pub struct Services {
    pub tap: Arc<Tap>,
    pub inject: Arc<Inject>,
    pub input: Arc<dyn Input>,
    pub frames: Arc<dyn Frames>,
    pub run: Arc<dyn Run>,
    /// What `getStatus` reports about the machine, set by the caller.
    pub vm_config: VmConfiguration,
    pub hardware_config: Arc<Vec<(String, String)>>,
    /// When the emulator started, for `getStatus`'s uptime.
    pub started: Instant,
    counters: Arc<Counters>,
}

#[derive(Default)]
struct Counters {
    heartbeat: AtomicU32,
    seq: AtomicU32,
}

impl Services {
    pub fn new(tap: Arc<Tap>, inject: Arc<Inject>, input: Arc<dyn Input>, frames: Arc<dyn Frames>, run: Arc<dyn Run>) -> Services {
        Services {
            tap,
            inject,
            input,
            frames,
            run,
            vm_config: VmConfiguration::default(),
            hardware_config: Arc::new(Vec::new()),
            started: Instant::now(),
            counters: Arc::new(Counters::default()),
        }
    }
}

impl Controller for Services {
    fn status(&self) -> Result<EmulatorStatus, Failure> {
        Ok(EmulatorStatus {
            version: env!("CARGO_PKG_VERSION").to_string(),
            uptime_ms: self.started.elapsed().as_millis() as u64,
            booted: self.run.booted(),
            vm_config: Some(self.vm_config.clone()),
            hardware_config: self.hardware_config.as_ref().clone(),
            heartbeat: self.counters.heartbeat.fetch_add(1, Ordering::Relaxed) + 1,
        })
    }

    fn touch(&self, event: &TouchEvent) -> Result<(), Failure> {
        self.input.touch(event)
    }

    fn key(&self, event: &KeyboardEvent) -> Result<(), Failure> {
        self.input.key(event)
    }

    /// The latest frame in the format asked for (PNG, RGBA8888 or RGB888), at the size
    /// [`shot_size`] fits it to. Frames are upright, so `rotation` is echoed, not applied.
    fn screenshot(&self, format: &ImageFormat) -> Result<Image, Failure> {
        let invalid = |m: String| Failure::new(status::INVALID_ARGUMENT, m);
        if format.display != 0 {
            return Err(invalid(format!("display {} does not exist (only 0)", format.display)));
        }
        if matches!(format.format, ImgFormat::Other(_)) {
            return Err(invalid(format!("unknown image format {:?}", format.format)));
        }
        let Some(frame) = self.frames.latest() else {
            return Err(Failure::new(status::UNAVAILABLE, "no frame has been drawn yet"));
        };
        let (w, h) = shot_size(format, (frame.width, frame.height)).map_err(invalid)?;
        let rgba = sim_core::pixels::resize_nearest(frame.width, frame.height, &frame.rgba, w, h)
            .ok_or_else(|| Failure::new(status::INTERNAL, "the frame's size does not match its pixels"))?;
        let image = match format.format {
            ImgFormat::Png => sim_core::frame::encode_rgba(w, h, &rgba).map_err(|e| Failure::new(status::INTERNAL, e))?,
            ImgFormat::Rgb888 => sim_core::pixels::rgba_to_rgb(&rgba),
            _ => rgba,
        };
        Ok(Image {
            format: ImageFormat { width: w, height: h, ..*format },
            width: w,
            height: h,
            image,
            seq: self.counters.seq.fetch_add(1, Ordering::Relaxed) + 1,
            timestamp_us: unix_micros(),
        })
    }

    /// RUNNING, PAUSED and RESET go to the machine; any other state is UNIMPLEMENTED.
    fn set_vm_state(&self, state: &VmRunState) -> Result<(), Failure> {
        match state.state {
            s @ (RunState::Running | RunState::Paused | RunState::Reset) => self.run.set(s),
            other => Err(Failure::new(
                status::UNIMPLEMENTED,
                format!("setVmState {other:?} is not implemented; only RUNNING, PAUSED and RESET are"),
            )),
        }
    }
}

/// The size a screenshot is made at. The asked width and height are a maximum, as stock's: the
/// display's own size when either is 0, else the display's size scaled to fit inside them with its
/// aspect kept (rounded, at least 1 a side), bounded by [`MAX_SHOT_SIDE`] and [`MAX_SHOT_PIXELS`].
fn shot_size(format: &ImageFormat, (w, h): (u32, u32)) -> Result<(u32, u32), String> {
    if format.width == 0 || format.height == 0 || w == 0 || h == 0 {
        return Ok((w, h));
    }
    let fit = (f64::from(format.width) / f64::from(w)).min(f64::from(format.height) / f64::from(h));
    let side = |n: u32| (f64::from(n) * fit).round().max(1.0);
    let (tw, th) = (side(w), side(h));
    if tw > f64::from(MAX_SHOT_SIDE) || th > f64::from(MAX_SHOT_SIDE) || tw * th > MAX_SHOT_PIXELS as f64 {
        return Err(format!("{tw}x{th} is larger than a screenshot may be ({MAX_SHOT_SIDE} a side, {MAX_SHOT_PIXELS} pixels)"));
    }
    Ok((tw as u32, th as u32))
}

/// A running server: where it listens and the token its calls must carry.
pub struct Server {
    pub port: u16,
    pub token: String,
}

impl Server {
    /// The running-instance file's lines for it.
    pub fn advertisement(&self) -> String {
        format!("grpc.port={}\ngrpc.token={}\n", self.port, self.token)
    }
}

/// Listens on `port` (else the first free one from [`FIRST_PORT`] to [`LAST_PORT`]) and serves
/// calls until the process ends.
pub fn start(port: Option<u16>, services: Services) -> std::io::Result<Server> {
    start_with(port, services, Limits::default())
}

/// One connection the server holds a slot for.
struct Held {
    id: u64,
    /// When it was accepted.
    since: Instant,
    /// To shut the connection down when a newer one takes its slot.
    sock: TcpStream,
    /// Set once one of its calls carries the token.
    authed: Arc<AtomicBool>,
}

/// The connections being served, oldest first.
#[derive(Default)]
struct Slots {
    held: Mutex<Vec<Held>>,
    next: AtomicU64,
}

impl Slots {
    fn held(&self) -> std::sync::MutexGuard<'_, Vec<Held>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A slot for `sock` accepted at `now`, evicting the oldest unauthenticated connection older
    /// than `grace` when `cap` are held; None when every one is authenticated or still within
    /// its grace. (`now` is a parameter so the policy is tested without waiting.)
    fn take(self: &Arc<Self>, sock: &TcpStream, cap: usize, grace: Duration, now: Instant) -> Option<Slot> {
        let mut held = self.held();
        if held.len() >= cap {
            let at = held.iter().position(|h| !h.authed.load(Ordering::Acquire) && now.saturating_duration_since(h.since) >= grace)?;
            // Its thread ends on the closed socket; its own release then finds nothing to remove.
            let _ = held.remove(at).sock.shutdown(Shutdown::Both);
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let authed = Arc::new(AtomicBool::new(false));
        held.push(Held { id, since: now, sock: sock.try_clone().ok()?, authed: authed.clone() });
        Some(Slot { slots: self.clone(), id, authed })
    }
}

/// A connection slot: given back when the connection's thread ends (or never starts).
struct Slot {
    slots: Arc<Slots>,
    id: u64,
    authed: Arc<AtomicBool>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.slots.held().retain(|h| h.id != self.id);
    }
}

/// What the server reads the time from for the eviction grace: `Instant::now` outside tests.
type Clock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// [`start`] with `limits`.
pub fn start_with(port: Option<u16>, services: Services, limits: Limits) -> std::io::Result<Server> {
    start_clocked(port, services, limits, Arc::new(Instant::now))
}

/// [`start_with`], reading the time a connection is accepted at, which its grace runs from, from
/// `clock`. The handshake, I/O and idle deadlines are socket timeouts and stay on the host's clock.
fn start_clocked(port: Option<u16>, services: Services, limits: Limits, clock: Clock) -> std::io::Result<Server> {
    let listener = match port {
        Some(p) => TcpListener::bind((Ipv4Addr::LOCALHOST, p))?,
        None => (FIRST_PORT..=LAST_PORT)
            .find_map(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).ok())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("no free port in {FIRST_PORT}-{LAST_PORT}")))?,
    };
    let port = listener.local_addr()?.port();
    let token = sim_core::entropy::hex(16)?;
    let auth = format!("Bearer {token}");
    let slots = Arc::new(Slots::default());
    std::thread::Builder::new().name("grpc".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let Some(slot) = slots.take(&conn, limits.connections, limits.grace, clock()) else {
                // Full of authenticated or newly accepted connections: closed at once, before it costs a thread.
                drop(conn);
                continue;
            };
            let (services, auth) = (services.clone(), auth.clone());
            let _ = std::thread::Builder::new().name("grpc-conn".into()).spawn(move || {
                let _ = serve(conn, &services, &auth, &limits, slot);
            });
        }
    })?;
    Ok(Server { port, token })
}

/// Flow-control state the reader and the writers share.
struct Flow {
    /// The peer's send windows: the connection's and each open stream's.
    conn: i64,
    streams: HashMap<u32, i64>,
    initial: i64,
    max_frame: usize,
    closed: bool,
}

/// The connection's sending side: one writer at a time, windows under one lock.
struct Conn {
    out: Mutex<TcpStream>,
    /// The same socket, to shut down without waiting for a writer.
    sock: TcpStream,
    flow: Mutex<Flow>,
    changed: Condvar,
    window_stall: Duration,
}

impl Conn {
    fn flow(&self) -> std::sync::MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes `bytes` whole, or closes the connection: a write that fails or outlasts the
    /// socket's write timeout (a peer that stopped reading) ends it, which also ends the reader.
    fn write(&self, bytes: &[u8]) -> bool {
        if self.flow().closed {
            return false;
        }
        let ok = self.out.lock().unwrap_or_else(|e| e.into_inner()).write_all(bytes).is_ok();
        if !ok {
            self.close();
        }
        ok
    }

    fn close(&self) {
        self.close_as(Shutdown::Both);
    }

    /// Stops the writers and shuts the socket down `how`: `Write` sends the peer a FIN after
    /// what was written and keeps reading possible.
    fn close_as(&self, how: Shutdown) {
        self.flow().closed = true;
        self.changed.notify_all();
        let _ = self.sock.shutdown(how);
    }

    fn open_stream(&self, id: u32) {
        let mut f = self.flow();
        let initial = f.initial;
        f.streams.insert(id, initial);
    }

    /// Forgets stream `id`: a writer waiting on its window gives up.
    fn end_stream(&self, id: u32) {
        self.flow().streams.remove(&id);
        self.changed.notify_all();
    }

    fn headers(&self, id: u32, block: &[u8], end_stream: bool) -> bool {
        let max = self.flow().max_frame;
        self.write(&h2::headers(id, block, end_stream, max))
    }

    /// Ends call `id` with `code`: trailers after its headers, or a trailers-only response.
    fn finish(&self, id: u32, code: u32, message: &str, headers_sent: bool) {
        self.headers(id, &emu_proto::grpc::trailers(code, message, !headers_sent), true);
        self.end_stream(id);
    }

    /// Sends `data` on stream `id` as its windows allow, waiting for window updates; false when
    /// the stream or the connection ends first, or when the peer leaves the window shut for
    /// `window_stall` (the stream is reset then).
    fn data(&self, id: u32, mut data: &[u8]) -> bool {
        while !data.is_empty() {
            let deadline = Instant::now() + self.window_stall;
            let n = {
                let mut f = self.flow();
                loop {
                    if f.closed {
                        return false;
                    }
                    let Some(&stream) = f.streams.get(&id) else { return false };
                    let n = f.conn.min(stream).min(f.max_frame as i64).min(data.len() as i64);
                    if n > 0 {
                        f.conn -= n;
                        if let Some(s) = f.streams.get_mut(&id) {
                            *s -= n;
                        }
                        break n as usize;
                    }
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        drop(f);
                        self.write(&h2::rst_stream(id, h2::CANCEL));
                        self.end_stream(id);
                        return false;
                    }
                    f = self.changed.wait_timeout(f, left).unwrap_or_else(|e| e.into_inner()).0;
                }
            };
            if !self.write(&h2::frame(h2::DATA, 0, id, &data[..n])) {
                return false;
            }
            data = &data[n..];
        }
        true
    }
}

/// An `injectAudio` stream's receive window and the request bytes waiting for its pacing: the
/// window is credited back as the bytes are consumed, so a client can't make the server buffer
/// more than [`INJECT_BUFFER`] plus a window.
#[derive(Debug)]
struct Credit {
    /// What the client may still send on the stream (what this server has credited, less what
    /// arrived).
    window: i64,
    /// Message bytes handed to the pacing and not yet pushed into the card.
    queued: usize,
    /// Bytes received and not yet credited back, held while `queued` is over the buffer.
    owed: u32,
    buffer: usize,
}

impl Credit {
    fn new(buffer: usize) -> Credit {
        Credit { window: h2::DEFAULT_WINDOW, queued: 0, owed: 0, buffer }
    }

    /// `n` bytes of DATA arrived; `queued` more message bytes went to the pacing. The credit to
    /// send now, or Err when the client overran the window it was given.
    fn received(&mut self, n: usize, queued: usize) -> Result<u32, ()> {
        self.window -= n as i64;
        if self.window < 0 {
            return Err(());
        }
        self.queued += queued;
        self.owed = self.owed.saturating_add(n as u32);
        Ok(self.release())
    }

    /// The pacing pushed `bytes` into the card: the credit that frees, if any.
    fn consumed(&mut self, bytes: usize) -> u32 {
        self.queued = self.queued.saturating_sub(bytes);
        self.release()
    }

    fn release(&mut self) -> u32 {
        if self.queued > self.buffer || self.owed == 0 {
            return 0;
        }
        let n = std::mem::take(&mut self.owed);
        self.window += i64::from(n);
        n
    }
}

/// What the reader hands an `injectAudio` call's pacing thread.
enum Feed {
    /// Frames at `rate` Hz, from a message of `bytes` bytes.
    Frames { rate: u32, frames: Vec<Frame>, bytes: usize },
    /// The client half-closed: play out what is queued, then answer.
    End,
}

enum Method {
    StreamAudio {
        started: bool,
    },
    InjectAudio {
        format: Option<AudioFormat>,
        feed: Sender<Feed>,
        credit: Arc<Mutex<Credit>>,
    },
    /// One of the five [`controller`] methods: its request message, answered when the client
    /// half-closes.
    Unary {
        path: String,
        request: Option<Vec<u8>>,
        started: bool,
    },
}

struct Call {
    method: Method,
    deframer: Deframer,
    /// Set when the client resets the stream or the connection ends (and when the call is
    /// dropped): the call's thread stops, and an injection gives its claim back.
    cancel: Arc<AtomicBool>,
    /// Set by the call's thread when it has ended the call: it no longer counts as open.
    done: Arc<AtomicBool>,
}

impl Call {
    fn is_open(&self) -> bool {
        !self.done.load(Ordering::Acquire)
    }

    /// Whether the call's response headers went out (an injection sends them when it opens).
    fn headers_sent(&self) -> bool {
        matches!(self.method, Method::InjectAudio { .. })
    }
}

impl Drop for Call {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn timed_out(e: &std::io::Error) -> bool {
    matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
}

/// Fills `buf` by `deadline`, however the peer trickles it in: the socket's read timeout is the
/// time left before each read.
fn read_by(input: &mut BufReader<TcpStream>, buf: &mut [u8], deadline: Instant) -> std::io::Result<()> {
    let mut at = 0;
    while at < buf.len() {
        if input.buffer().is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            input.get_ref().set_read_timeout(Some(left))?;
        }
        match input.read(&mut buf[at..]) {
            Ok(0) => return Err(std::io::ErrorKind::UnexpectedEof.into()),
            Ok(n) => at += n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Serves one connection until the peer closes it, breaks the protocol or a limit.
fn serve(stream: TcpStream, services: &Services, auth: &str, limits: &Limits, slot: Slot) -> std::io::Result<()> {
    let accepted = Instant::now();
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(limits.io))?;
    let mut rest = stream.try_clone()?;
    let input = BufReader::new(stream.try_clone()?);
    let conn = Arc::new(Conn {
        sock: stream.try_clone()?,
        out: Mutex::new(stream),
        flow: Mutex::new(Flow {
            conn: h2::DEFAULT_WINDOW,
            streams: HashMap::new(),
            initial: h2::DEFAULT_WINDOW,
            max_frame: h2::DEFAULT_MAX_FRAME,
            closed: false,
        }),
        changed: Condvar::new(),
        window_stall: limits.window_stall,
    });
    let mut calls: HashMap<u32, Call> = HashMap::new();
    let reader =
        Reader { conn: &conn, services, auth, limits, input, handshake: accepted + limits.handshake, authed: false, shared: &slot.authed };
    let result = reader.run(&mut calls);
    // Dropping a call cancels it: writers stop and an injection gives its claim back.
    calls.clear();
    // The FIN follows the last frame; the connection is done, so its slot is free while it lingers.
    conn.close_as(Shutdown::Write);
    drop(slot);
    linger(&mut rest, Instant::now() + limits.linger);
    conn.close();
    result
}

/// Reads and discards what the peer still sends until it closes, the socket fails or `until`
/// passes, so the close that follows finds no unread input and sends a FIN, not a reset.
fn linger(sock: &mut TcpStream, until: Instant) {
    let mut sink = [0u8; 4096];
    loop {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() || sock.set_read_timeout(Some(left)).is_err() {
            return;
        }
        match sock.read(&mut sink) {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// The reading side of one connection.
struct Reader<'a> {
    conn: &'a Arc<Conn>,
    services: &'a Services,
    auth: &'a str,
    limits: &'a Limits,
    input: BufReader<TcpStream>,
    /// Until a call authenticates, everything (the preface included) must arrive by this.
    handshake: Instant,
    authed: bool,
    /// The connection's slot's flag: set with `authed`, for a newer connection to see.
    shared: &'a AtomicBool,
}

impl Reader<'_> {
    fn goaway(&self, last_stream: u32, code: u32) -> std::io::Result<()> {
        self.conn.write(&h2::goaway(last_stream, code));
        Ok(())
    }

    /// The deadline for the rest of a frame begun now.
    fn frame_deadline(&self) -> Instant {
        let by = Instant::now() + self.limits.io;
        if self.authed { by } else { by.min(self.handshake) }
    }

    /// Waits for the next frame's first byte: false when the connection should close (the
    /// handshake deadline passed, or it sat idle with no call open past the idle limit).
    fn next_frame(&mut self, calls: &mut HashMap<u32, Call>, first: &mut [u8; 1]) -> std::io::Result<bool> {
        let mut idle_since = Instant::now();
        loop {
            calls.retain(|_, c| c.is_open());
            let until = if !self.authed {
                self.handshake
            } else if calls.is_empty() {
                idle_since + self.limits.idle
            } else {
                // Calls are open: wake now and then to notice they ended.
                idle_since = Instant::now();
                idle_since + self.limits.io
            };
            match read_by(&mut self.input, first, until) {
                Ok(()) => return Ok(true),
                Err(e) if timed_out(&e) => {
                    if !self.authed || (calls.is_empty() && Instant::now() >= idle_since + self.limits.idle) {
                        return Ok(false);
                    }
                }
                Err(e) => return Err(e),
            }
        }
    }

    fn run(mut self, calls: &mut HashMap<u32, Call>) -> std::io::Result<()> {
        let mut preface = [0u8; 24];
        read_by(&mut self.input, &mut preface, self.handshake)?;
        if &preface != h2::PREFACE {
            return Ok(());
        }
        self.conn.write(&h2::settings(&[
            (h2::SETTINGS_MAX_CONCURRENT_STREAMS, self.limits.streams as u32),
            (h2::SETTINGS_MAX_HEADER_LIST_SIZE, self.limits.header_list as u32),
        ]));
        let mut decoder = hpack::Decoder::default().with_max_list(self.limits.header_list);
        // A header block that continues: its stream, END_STREAM, and the block so far.
        let mut continuing: Option<(u32, bool, Vec<u8>)> = None;
        let mut last_stream = 0;
        loop {
            let mut head = [0u8; 9];
            let mut first = [0u8; 1];
            if !self.next_frame(calls, &mut first)? {
                return self.goaway(last_stream, h2::NO_ERROR);
            }
            head[0] = first[0];
            let deadline = self.frame_deadline();
            read_by(&mut self.input, &mut head[1..], deadline)?;
            let h = h2::Header::parse(&head);
            if h.len > MAX_FRAME {
                return self.goaway(last_stream, h2::FRAME_SIZE_ERROR);
            }
            let mut payload = vec![0u8; h.len];
            read_by(&mut self.input, &mut payload, deadline)?;
            if continuing.is_some() && h.kind != h2::CONTINUATION {
                return self.goaway(last_stream, h2::PROTOCOL_ERROR);
            }
            match h.kind {
                h2::SETTINGS if !h.has(h2::ACK) => {
                    let Some(settings) = h2::parse_settings(&payload) else {
                        return self.goaway(last_stream, h2::FRAME_SIZE_ERROR);
                    };
                    {
                        let mut f = self.conn.flow();
                        for (id, v) in settings {
                            match id {
                                h2::SETTINGS_INITIAL_WINDOW_SIZE => {
                                    if i64::from(v) > h2::MAX_WINDOW {
                                        drop(f);
                                        return self.goaway(last_stream, h2::FLOW_CONTROL_ERROR);
                                    }
                                    let delta = i64::from(v) - f.initial;
                                    f.initial = i64::from(v);
                                    f.streams.values_mut().for_each(|w| *w += delta);
                                }
                                h2::SETTINGS_MAX_FRAME_SIZE => {
                                    // RFC 9113 6.5.2: outside 2^14..2^24-1 is a PROTOCOL_ERROR.
                                    if !(MAX_FRAME..(1 << 24)).contains(&(v as usize)) {
                                        drop(f);
                                        return self.goaway(last_stream, h2::PROTOCOL_ERROR);
                                    }
                                    f.max_frame = v as usize;
                                }
                                _ => {}
                            }
                        }
                    }
                    self.conn.changed.notify_all();
                    self.conn.write(&h2::frame(h2::SETTINGS, h2::ACK, 0, &[]));
                }
                h2::PING if !h.has(h2::ACK) => {
                    self.conn.write(&h2::frame(h2::PING, h2::ACK, 0, &payload));
                }
                h2::WINDOW_UPDATE if payload.len() == 4 => {
                    let inc = i64::from(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) & 0x7fff_ffff);
                    {
                        let mut f = self.conn.flow();
                        if h.stream == 0 {
                            f.conn = (f.conn + inc).min(h2::MAX_WINDOW);
                        } else if let Some(w) = f.streams.get_mut(&h.stream) {
                            *w = (*w + inc).min(h2::MAX_WINDOW);
                        }
                    }
                    self.conn.changed.notify_all();
                }
                h2::RST_STREAM => {
                    // Dropping the call cancels it.
                    calls.remove(&h.stream);
                    self.conn.end_stream(h.stream);
                }
                h2::GOAWAY => return Ok(()),
                h2::HEADERS | h2::CONTINUATION => {
                    let (id, end_stream, mut block) = match continuing.take() {
                        Some(c) if h.kind == h2::CONTINUATION && c.0 == h.stream => c,
                        None if h.kind == h2::HEADERS => {
                            let Some(range) = h2::unpad(&h, &payload) else {
                                return self.goaway(last_stream, h2::PROTOCOL_ERROR);
                            };
                            let c = (h.stream, h.has(h2::END_STREAM), payload[range].to_vec());
                            payload.clear();
                            c
                        }
                        _ => return self.goaway(last_stream, h2::PROTOCOL_ERROR),
                    };
                    if block.len() + payload.len() > self.limits.header_block {
                        return self.goaway(last_stream, h2::ENHANCE_YOUR_CALM);
                    }
                    block.extend_from_slice(&payload);
                    if !h.has(h2::END_HEADERS) {
                        continuing = Some((id, end_stream, block));
                        continue;
                    }
                    let fields = match decoder.decode(&block) {
                        Ok(fields) => fields,
                        Err(hpack::Error::ListTooLarge(_)) => return self.goaway(last_stream, h2::ENHANCE_YOUR_CALM),
                        Err(_) => return self.goaway(last_stream, h2::COMPRESSION_ERROR),
                    };
                    if calls.contains_key(&id) {
                        // The client's trailers: only their END_STREAM matters.
                        if end_stream {
                            self.end_of_requests(calls, id);
                        }
                        continue;
                    }
                    if id % 2 == 0 {
                        return self.goaway(last_stream, h2::PROTOCOL_ERROR);
                    }
                    if id <= last_stream {
                        // A stream this server already ended (trailers after its answer).
                        continue;
                    }
                    last_stream = id;
                    calls.retain(|_, c| c.is_open());
                    if calls.len() >= self.limits.streams {
                        self.conn.write(&h2::rst_stream(id, h2::REFUSED_STREAM));
                        continue;
                    }
                    self.conn.open_stream(id);
                    if let Some(call) = self.open_call(id, &fields) {
                        calls.insert(id, call);
                        if end_stream {
                            self.end_of_requests(calls, id);
                        }
                    }
                }
                h2::DATA => self.on_data(calls, &h, &payload)?,
                _ => {}
            }
        }
    }

    fn on_data(&self, calls: &mut HashMap<u32, Call>, h: &h2::Header, payload: &[u8]) -> std::io::Result<()> {
        // The connection's window is credited at once: what a stream may hold is bounded per stream.
        if h.len > 0 {
            self.conn.write(&h2::window_update(0, h.len as u32));
        }
        let Some(range) = h2::unpad(h, payload) else {
            self.conn.write(&h2::goaway(h.stream, h2::PROTOCOL_ERROR));
            return Err(std::io::ErrorKind::InvalidData.into());
        };
        let Some(call) = calls.get_mut(&h.stream) else { return Ok(()) };
        let mut queued = 0;
        let open = match call.deframer.push(&payload[range]) {
            Ok(messages) => messages.iter().all(|m| {
                queued += m.len();
                on_message(self.conn, self.services, call, h.stream, m)
            }),
            Err(e) => {
                self.conn.finish(h.stream, status::INVALID_ARGUMENT, &format!("bad message: {e:?}"), call.headers_sent());
                false
            }
        };
        if !open {
            calls.remove(&h.stream);
            return Ok(());
        }
        let credit = match &call.method {
            Method::InjectAudio { credit, .. } => {
                let received = credit.lock().unwrap_or_else(|e| e.into_inner()).received(h.len, queued);
                match received {
                    Ok(n) => n,
                    Err(()) => {
                        self.conn.write(&h2::rst_stream(h.stream, h2::FLOW_CONTROL_ERROR));
                        self.conn.end_stream(h.stream);
                        calls.remove(&h.stream);
                        return Ok(());
                    }
                }
            }
            Method::StreamAudio { .. } | Method::Unary { .. } => h.len as u32,
        };
        if h.has(h2::END_STREAM) {
            self.end_of_requests(calls, h.stream);
        } else if credit > 0 {
            self.conn.write(&h2::window_update(h.stream, credit));
        }
        Ok(())
    }

    /// A new call: checks its credentials and method, answering the ones it refuses at once.
    fn open_call(&mut self, id: u32, fields: &[(String, String)]) -> Option<Call> {
        let conn = self.conn;
        let refuse = |code, message: &str| {
            conn.finish(id, code, message, false);
            None
        };
        let given = header(fields, "authorization").unwrap_or("");
        if !emu_proto::grpc::ct_eq(given.as_bytes(), self.auth.as_bytes()) {
            return refuse(status::UNAUTHENTICATED, "a valid token is required (grpc.token in the running-instance file)");
        }
        self.authed = true;
        self.shared.store(true, Ordering::Release);
        let path = header(fields, ":path").unwrap_or("");
        let (cancel, done) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (method, max) = match path.strip_prefix(SERVICE).and_then(|m| m.strip_prefix('/')) {
            // `streamAudio`'s request comes next; the stream starts on it.
            Some("streamAudio") => (Method::StreamAudio { started: false }, REQUEST_MAX_MESSAGE),
            Some("injectAudio") => {
                let Some(claim) = self.services.inject.claim() else {
                    return refuse(status::FAILED_PRECONDITION, "another audio injection is active");
                };
                let (feed, rx) = std::sync::mpsc::channel();
                let credit = Arc::new(Mutex::new(Credit::new(INJECT_BUFFER)));
                let pacing = Pacing {
                    conn: conn.clone(),
                    id,
                    claim,
                    rx,
                    credit: credit.clone(),
                    cancel: cancel.clone(),
                    done: done.clone(),
                    drain: self.limits.drain,
                };
                if std::thread::Builder::new().name("grpc-inject".into()).spawn(move || pacing.run()).is_err() {
                    return refuse(status::INTERNAL, "could not start the injection");
                }
                conn.headers(id, &emu_proto::grpc::response_headers(), false);
                (Method::InjectAudio { format: None, feed, credit }, INJECT_MAX_MESSAGE)
            }
            _ if controller::handles(path) => (Method::Unary { path: path.to_string(), request: None, started: false }, UNARY_MAX_MESSAGE),
            _ => return refuse(status::UNIMPLEMENTED, &format!("{path} is not implemented by simee's emu")),
        };
        Some(Call { method, deframer: Deframer::with_max(max), cancel, done })
    }

    /// The client half-closed call `id`: `injectAudio` lets what it queued play out (on its own
    /// thread), then answers.
    fn end_of_requests(&self, calls: &mut HashMap<u32, Call>, id: u32) {
        let Some(call) = calls.get_mut(&id) else { return };
        match &mut call.method {
            Method::StreamAudio { started: true } => {}
            Method::StreamAudio { started: false } => {
                self.conn.finish(id, status::INVALID_ARGUMENT, "streamAudio needs an AudioFormat", false);
                calls.remove(&id);
            }
            Method::InjectAudio { feed, .. } => {
                if feed.send(Feed::End).is_err() {
                    calls.remove(&id);
                }
            }
            Method::Unary { path, request, started } => {
                if std::mem::replace(started, true) {
                    return;
                }
                let (path, request) = (path.clone(), request.take().unwrap_or_default());
                let (conn, services, done) = (self.conn.clone(), self.services.clone(), call.done.clone());
                let spawned = std::thread::Builder::new().name("grpc-unary".into()).spawn(move || {
                    let _done = Done(done);
                    answer(&conn, &services, id, &path, &request);
                });
                if spawned.is_err() {
                    self.conn.finish(id, status::INTERNAL, "could not start the call", false);
                    calls.remove(&id);
                }
            }
        }
    }
}

fn header<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// Runs a unary call and writes its answer: headers, the response message and OK, or a
/// trailers-only failure.
fn answer(conn: &Arc<Conn>, services: &Services, id: u32, path: &str, request: &[u8]) {
    let r = controller::dispatch(services, path, request);
    if r.code != status::OK {
        conn.finish(id, r.code, &r.message, false);
    } else if conn.headers(id, &emu_proto::grpc::response_headers(), false) && conn.data(id, &emu_proto::grpc::frame_message(&r.body)) {
        conn.finish(id, status::OK, "", true);
    }
}

/// One request message; false when the call ended on it.
fn on_message(conn: &Arc<Conn>, services: &Services, call: &mut Call, id: u32, message: &[u8]) -> bool {
    match &mut call.method {
        Method::Unary { request, .. } => {
            request.get_or_insert_with(|| message.to_vec());
            true
        }
        Method::StreamAudio { started } => {
            if *started {
                return true;
            }
            *started = true;
            let Some(format) = AudioFormat::decode(message) else {
                conn.finish(id, status::INVALID_ARGUMENT, "malformed AudioFormat", false);
                return false;
            };
            if let Err(e) = format.check_stream() {
                conn.finish(id, status::INVALID_ARGUMENT, &e, false);
                return false;
            }
            stream_audio(conn.clone(), &services.tap, id, format, call.cancel.clone(), call.done.clone());
            true
        }
        Method::InjectAudio { format, feed, .. } => {
            let Some(packet) = AudioPacket::decode(message) else {
                conn.finish(id, status::INVALID_ARGUMENT, "malformed AudioPacket", true);
                return false;
            };
            if let Some(f) = packet.format {
                if let Err(e) = f.check_inject() {
                    conn.finish(id, status::INVALID_ARGUMENT, &e, true);
                    return false;
                }
                *format = Some(f);
            }
            let Some(f) = format else {
                conn.finish(id, status::INVALID_ARGUMENT, "the first AudioPacket must carry its format", true);
                return false;
            };
            let frames_in = packet.audio.len() / f.frame_bytes().max(1);
            if frames_in as u128 > u128::from(f.rate) * MAX_PUSH.as_millis() / 1000 {
                let message = format!("an AudioPacket may carry at most {} ms of audio", MAX_PUSH.as_millis());
                conn.finish(id, status::INVALID_ARGUMENT, &message, true);
                return false;
            }
            let mut frames = Vec::with_capacity(frames_in);
            decode_samples(f, &packet.audio, &mut frames);
            feed.send(Feed::Frames { rate: f.rate, frames, bytes: message.len() }).is_ok()
        }
    }
}

/// An `injectAudio` call's own thread: paces the client's frames into the card at real time,
/// credits the stream back as it goes, and answers when the client half-closes. A cancel (a
/// reset, GOAWAY or a closed connection) stops it within [`emu_vmm::audio::inject::CANCEL_SLICE`]
/// and drops the claim.
struct Pacing {
    conn: Arc<Conn>,
    id: u32,
    claim: Claim,
    rx: Receiver<Feed>,
    credit: Arc<Mutex<Credit>>,
    cancel: Arc<AtomicBool>,
    done: Arc<AtomicBool>,
    drain: Duration,
}

impl Pacing {
    fn run(mut self) {
        let mut rate = MAX_RATE;
        while !self.cancel.load(Ordering::Acquire) {
            match self.rx.recv_timeout(Duration::from_millis(50)) {
                Ok(Feed::Frames { rate: r, frames, bytes }) => {
                    rate = r;
                    if self.claim.push_cancellable(r, &frames, &self.cancel).is_none() {
                        break;
                    }
                    let credit = self.credit.lock().unwrap_or_else(|e| e.into_inner()).consumed(bytes);
                    if credit > 0 {
                        self.conn.write(&h2::window_update(self.id, credit));
                    }
                }
                Ok(Feed::End) => {
                    self.finish(rate);
                    break;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        self.done.store(true, Ordering::Release);
        // The claim drops here: the next injection may start.
    }

    /// Waits (at most `drain`) for what is queued to play, then sends `google.protobuf.Empty`
    /// and OK.
    fn finish(&self, rate: u32) {
        let playing = Duration::from_secs_f64(self.claim.queued() as f64 / f64::from(rate.max(1))) + Duration::from_millis(100);
        let until = Instant::now() + playing.min(self.drain);
        while self.claim.queued() > 0 && Instant::now() < until {
            if self.cancel.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(emu_vmm::audio::inject::CANCEL_SLICE);
        }
        if self.conn.data(self.id, &emu_proto::grpc::frame_message(&[])) {
            self.conn.finish(self.id, status::OK, "", true);
        }
    }
}

/// Converts what the guest plays to the caller's format: decode, resample, re-encode.
struct Converter {
    to: AudioFormat,
    from: Option<(PcmFormat, Resampler)>,
    frames: Vec<Frame>,
    out: Vec<Frame>,
}

impl Converter {
    fn new(to: AudioFormat) -> Converter {
        Converter { to, from: None, frames: Vec::new(), out: Vec::new() }
    }

    fn convert(&mut self, format: PcmFormat, data: &[u8]) -> Vec<u8> {
        if self.from.as_ref().is_none_or(|(f, _)| *f != format) {
            self.from = Some((format, Resampler::new(format.rate, self.to.rate)));
        }
        self.frames.clear();
        emu_vmm::audio::decode(format.format, usize::from(format.channels), data, &mut self.frames);
        self.out.clear();
        if let Some((_, rs)) = self.from.as_mut() {
            let mut input = self.frames.iter().copied();
            while let Some(f) = rs.next(|| input.next()) {
                self.out.push(f);
            }
        }
        let mut bytes = Vec::with_capacity(self.out.len() * self.to.frame_bytes());
        encode_samples(&self.to, &self.out, &mut bytes);
        bytes
    }
}

fn unix_micros() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// `streamAudio`'s writer: each buffer the guest plays, as an `AudioPacket` in `format`, until
/// the call is canceled or the connection ends.
fn stream_audio(conn: Arc<Conn>, tap: &Arc<Tap>, id: u32, format: AudioFormat, cancel: Arc<AtomicBool>, done: Arc<AtomicBool>) {
    if !tap.has_card() {
        conn.finish(id, status::UNAVAILABLE, "this device has no sound card", false);
        done.store(true, Ordering::Release);
        return;
    }
    let listener = tap.subscribe(LISTENER_DEPTH);
    let writer = conn.clone();
    let ended = done.clone();
    let spawned = std::thread::Builder::new().name("grpc-audio".into()).spawn(move || {
        let conn = writer;
        // However it ends, the call no longer counts as open.
        let _done = Done(ended);
        if !conn.headers(id, &emu_proto::grpc::response_headers(), false) {
            return;
        }
        let mut converter = Converter::new(format);
        while !cancel.load(Ordering::Acquire) {
            match listener.recv_timeout(Duration::from_millis(100)) {
                Ok((pcm, data)) => {
                    let audio = converter.convert(pcm, &data);
                    if audio.is_empty() {
                        continue;
                    }
                    let packet = AudioPacket { format: Some(format), timestamp_us: unix_micros(), audio };
                    if !conn.data(id, &emu_proto::grpc::frame_message(&packet.encode())) {
                        return;
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
    });
    if spawned.is_err() {
        conn.finish(id, status::INTERNAL, "could not start the audio stream", false);
        done.store(true, Ordering::Release);
    }
}

/// Sets its flag when dropped.
struct Done(Arc<AtomicBool>);

impl Drop for Done {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_proto::grpc::audio::{Mode, SampleFormat};
    use emu_proto::grpc::frame_message;
    use emu_vmm::audio::Format;

    /// A bare HTTP/2 client: what AutoMobile's node:http2 sends, frame by frame.
    struct Client {
        s: TcpStream,
        decoder: hpack::Decoder,
        next: u32,
    }

    #[derive(Debug, Default)]
    struct Reply {
        headers: Vec<Vec<(String, String)>>,
        data: Vec<u8>,
        ended: bool,
        /// A RST_STREAM's error code.
        reset: Option<u32>,
    }

    impl Reply {
        fn status(&self) -> Option<&str> {
            self.headers.iter().flatten().find(|(n, _)| n == "grpc-status").map(|(_, v)| v.as_str())
        }
    }

    impl Client {
        fn connect(port: u16) -> Client {
            let mut c = Client::connect_raw(port);
            c.s.write_all(h2::PREFACE).expect("preface");
            c.s.write_all(&h2::settings(&[])).expect("settings");
            c
        }

        /// Connected, nothing sent.
        fn connect_raw(port: u16) -> Client {
            let s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
            s.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
            Client { s, decoder: hpack::Decoder::default(), next: 1 }
        }

        /// Like `connect`, for a server that may already have refused it: only a write the
        /// peer's reset or close interrupts is tolerated.
        fn connect_maybe_refused(port: u16) -> Client {
            let mut c = Client::connect_raw(port);
            if let Err(e) = c.s.write_all(h2::PREFACE).and_then(|()| c.s.write_all(&h2::settings(&[]))) {
                use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset};
                assert!(matches!(e.kind(), BrokenPipe | ConnectionReset | ConnectionAborted), "{e}");
            }
            c
        }

        fn call(&mut self, method: &str, token: &str, end_stream: bool) -> u32 {
            let id = self.next;
            self.next += 2;
            let path = format!("{SERVICE}/{method}");
            let auth = format!("Bearer {token}");
            let block = hpack::encode(&[
                (":method", "POST"),
                (":scheme", "http"),
                (":path", &path),
                (":authority", "localhost"),
                ("content-type", "application/grpc"),
                ("te", "trailers"),
                ("authorization", &auth),
            ]);
            self.s.write_all(&h2::headers(id, &block, end_stream, MAX_FRAME)).expect("headers");
            id
        }

        fn send(&mut self, id: u32, message: &[u8], end_stream: bool) {
            let wire = frame_message(message);
            let mut chunks = wire.chunks(MAX_FRAME).peekable();
            while let Some(chunk) = chunks.next() {
                let flags = if end_stream && chunks.peek().is_none() { h2::END_STREAM } else { 0 };
                self.s.write_all(&h2::frame(h2::DATA, flags, id, chunk)).expect("data");
            }
        }

        /// Frames for stream `id` until `until` says the reply is enough; answers the server's
        /// SETTINGS and credits back what it reads.
        fn read(&mut self, id: u32, until: impl Fn(&Reply) -> bool) -> Reply {
            let mut r = Reply::default();
            while !until(&r) {
                let mut head = [0u8; 9];
                self.s.read_exact(&mut head).expect("frame");
                let h = h2::Header::parse(&head);
                let mut p = vec![0u8; h.len];
                self.s.read_exact(&mut p).expect("payload");
                match h.kind {
                    h2::SETTINGS if !h.has(h2::ACK) => self.s.write_all(&h2::frame(h2::SETTINGS, h2::ACK, 0, &[])).expect("ack"),
                    h2::HEADERS if h.stream == id => {
                        r.headers.push(self.decoder.decode(&p).expect("hpack"));
                        r.ended |= h.has(h2::END_STREAM);
                    }
                    h2::DATA if h.stream == id => {
                        r.data.extend_from_slice(&p);
                        r.ended |= h.has(h2::END_STREAM);
                        self.s.write_all(&h2::window_update(0, h.len as u32)).expect("credit");
                        self.s.write_all(&h2::window_update(id, h.len as u32)).expect("credit");
                    }
                    h2::RST_STREAM if h.stream == id => {
                        r.reset = Some(u32::from_be_bytes([p[0], p[1], p[2], p[3]]));
                        r.ended = true;
                    }
                    _ => {}
                }
            }
            r
        }

        /// Reads until the server's GOAWAY: its error code; None when the connection ends first.
        fn goaway(&mut self) -> Option<u32> {
            loop {
                let mut head = [0u8; 9];
                self.s.read_exact(&mut head).ok()?;
                let h = h2::Header::parse(&head);
                let mut p = vec![0u8; h.len];
                self.s.read_exact(&mut p).ok()?;
                if h.kind == h2::GOAWAY {
                    return Some(u32::from_be_bytes([p[4], p[5], p[6], p[7]]));
                }
            }
        }

        /// Reads to the end of what the server sends: Ok at its FIN, the error a reset or the read
        /// timeout gives otherwise.
        fn end(&mut self) -> std::io::Result<()> {
            let mut sink = [0u8; 4096];
            while self.s.read(&mut sink)? > 0 {}
            Ok(())
        }

        /// Whether the server has closed the connection (reads end) within the read timeout.
        fn closed(&mut self) -> bool {
            let mut sink = [0u8; 4096];
            loop {
                match self.s.read(&mut sink) {
                    Ok(0) => return true,
                    Ok(_) => {}
                    Err(e) => return !timed_out(&e),
                }
            }
        }
    }

    fn eventually(what: &str, within: Duration, ok: impl Fn() -> bool) {
        let t0 = std::time::Instant::now();
        while !ok() {
            assert!(t0.elapsed() < within, "{what} within {within:?}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[derive(Default)]
    struct FakeInput {
        log: Mutex<Vec<String>>,
    }

    impl Input for FakeInput {
        fn touch(&self, e: &TouchEvent) -> Result<(), Failure> {
            self.log.lock().expect("log").push(format!("touch {:?}", e.touches.iter().map(|t| (t.x, t.y, t.pressure)).collect::<Vec<_>>()));
            Ok(())
        }

        fn key(&self, e: &KeyboardEvent) -> Result<(), Failure> {
            if e.key == "Nope" {
                return Err(Failure::new(status::INVALID_ARGUMENT, "no such key"));
            }
            self.log.lock().expect("log").push(format!("key {} {:?}", e.key, e.event_type));
            Ok(())
        }
    }

    /// A 4x2 frame whose pixel `i` is `[i, 2i, 3i, 255]`.
    #[derive(Default)]
    struct FakeFrames {
        none: AtomicBool,
    }

    impl Frames for FakeFrames {
        fn latest(&self) -> Option<RawFrame> {
            if self.none.load(Ordering::Relaxed) {
                return None;
            }
            let rgba = (0..8u8).flat_map(|i| [i, 2 * i, 3 * i, 255]).collect();
            Some(RawFrame { width: 4, height: 2, rgba })
        }
    }

    struct FakeRun(Mutex<RunState>);

    impl Default for FakeRun {
        fn default() -> Self {
            FakeRun(Mutex::new(RunState::Running))
        }
    }

    impl FakeRun {
        fn state(&self) -> RunState {
            *self.0.lock().expect("state")
        }
    }

    impl Run for FakeRun {
        fn booted(&self) -> bool {
            true
        }

        fn set(&self, state: RunState) -> Result<(), Failure> {
            *self.0.lock().expect("state") = state;
            Ok(())
        }
    }

    /// A server whose fakes the test keeps.
    fn fakes() -> (Server, Arc<FakeInput>, Arc<FakeFrames>, Arc<FakeRun>) {
        let (input, frames, run) = (Arc::new(FakeInput::default()), Arc::new(FakeFrames::default()), Arc::new(FakeRun::default()));
        let mut services = Services::new(Arc::new(Tap::default()), Arc::new(Inject::default()), input.clone(), frames.clone(), run.clone());
        services.vm_config = VmConfiguration { hypervisor_type: 4, cpu_cores: 4, ram_size_bytes: 4 << 30 };
        services.hardware_config = Arc::new(vec![("hw.lcd.width".into(), "1080".into())]);
        (start(Some(0), services).expect("start"), input, frames, run)
    }

    /// One unary call: the status and the response message's bytes.
    fn unary(srv: &Server, method: &str, request: &[u8]) -> (String, Vec<u8>) {
        let mut c = Client::connect(srv.port);
        let id = c.call(method, &srv.token, false);
        c.send(id, request, true);
        let r = c.read(id, |r| r.ended);
        let body = messages(&r.data).into_iter().next().unwrap_or_default();
        (r.status().unwrap_or("?").to_string(), body)
    }

    #[test]
    fn get_status_reports_the_machine() {
        let (srv, ..) = fakes();
        let (code, body) = unary(&srv, "getStatus", &[]);
        assert_eq!(code, "0");
        let s = EmulatorStatus::decode(&body).expect("status");
        assert_eq!(s.version, env!("CARGO_PKG_VERSION"));
        assert!(s.booted);
        assert_eq!(s.vm_config, Some(VmConfiguration { hypervisor_type: 4, cpu_cores: 4, ram_size_bytes: 4 << 30 }));
        assert_eq!(s.hardware_config, vec![("hw.lcd.width".to_string(), "1080".to_string())]);
        assert_eq!(s.heartbeat, 1);
        let again = EmulatorStatus::decode(&unary(&srv, "getStatus", &[]).1).expect("status");
        assert_eq!(again.heartbeat, 2, "a heartbeat counts the calls");
        assert!(again.uptime_ms >= s.uptime_ms);
    }

    #[test]
    fn touch_and_key_reach_the_input_in_order() {
        let (srv, input, ..) = fakes();
        let mut c = Client::connect(srv.port);
        let touch = |x, pressure| TouchEvent { touches: vec![controller::Touch { x, y: 7, pressure, ..Default::default() }], display: 0 };
        // One connection, one call after another, so the order is the client's.
        for e in [touch(1, 255), touch(2, 255), touch(2, 0)] {
            let id = c.call("sendTouch", &srv.token, false);
            c.send(id, &e.encode(), true);
            assert_eq!(c.read(id, |r| r.ended).status(), Some("0"));
        }
        let key = KeyboardEvent { key: "Enter".into(), event_type: controller::KeyEventType::KeyPress, ..Default::default() };
        let id = c.call("sendKey", &srv.token, false);
        c.send(id, &key.encode(), true);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("0"));
        let log = input.log.lock().expect("log").clone();
        assert_eq!(log, ["touch [(1, 7, 255)]", "touch [(2, 7, 255)]", "touch [(2, 7, 0)]", "key Enter KeyPress"]);
        let bad = KeyboardEvent { key: "Nope".into(), ..Default::default() };
        assert_eq!(unary(&srv, "sendKey", &bad.encode()).0, "3", "the input's failure is the call's status");
        assert_eq!(unary(&srv, "sendTouch", &[0x0a, 0x05, 1]).0, "3", "a request that doesn't decode");
    }

    #[test]
    fn get_screenshot_honors_format_and_size() {
        let (srv, _, frames, _) = fakes();
        let shot = |f: ImageFormat| {
            let (code, body) = unary(&srv, "getScreenshot", &f.encode());
            (code, Image::decode(&body).expect("image"))
        };
        let (code, own) = shot(ImageFormat { format: ImgFormat::Rgba8888, ..Default::default() });
        assert_eq!((code.as_str(), own.width, own.height), ("0", 4, 2));
        assert_eq!(own.image.len(), 4 * 2 * 4);
        assert_eq!(&own.image[4..8], &[1, 2, 3, 255], "the fake frame's second pixel");
        assert_eq!((own.format.format, own.format.width), (ImgFormat::Rgba8888, 4));
        let (_, rgb) = shot(ImageFormat { format: ImgFormat::Rgb888, width: 2, height: 1, ..Default::default() });
        assert_eq!((rgb.width, rgb.height, rgb.image.clone()), (2, 1, vec![0, 0, 0, 2, 4, 6]));
        let (_, zero) = shot(ImageFormat { format: ImgFormat::Rgb888, width: 2, ..Default::default() });
        assert_eq!((zero.width, zero.height), (4, 2), "a zero side means the display's own size");
        let (_, fit) = shot(ImageFormat { format: ImgFormat::Rgb888, width: 4, height: 4, ..Default::default() });
        assert_eq!(
            (fit.width, fit.height, fit.format.width, fit.format.height),
            (4, 2, 4, 2),
            "a maximum, aspect kept, actual size reported"
        );
        assert_ne!(fit.seq, rgb.seq);
        let (_, png) = shot(ImageFormat { width: 8, height: 4, ..Default::default() });
        assert_eq!(sim_core::frame::png_size(&png.image), Some((8, 4)));
        assert_eq!((png.width, png.height), (8, 4));
        assert_eq!(unary(&srv, "getScreenshot", &ImageFormat { display: 3, ..Default::default() }.encode()).0, "3");
        assert_eq!(unary(&srv, "getScreenshot", &ImageFormat { width: 100_000, height: 100_000, ..Default::default() }.encode()).0, "3");
        frames.none.store(true, Ordering::Relaxed);
        assert_eq!(unary(&srv, "getScreenshot", &[]).0, "14", "UNAVAILABLE before a frame");
    }

    #[test]
    fn set_vm_state_reaches_the_run_state() {
        let (srv, _, _, run) = fakes();
        for state in [RunState::Paused, RunState::Running, RunState::Reset] {
            assert_eq!(unary(&srv, "setVmState", &VmRunState { state }.encode()).0, "0");
            assert_eq!(run.state(), state);
        }
        let (code, _) = unary(&srv, "setVmState", &VmRunState { state: RunState::SaveVm }.encode());
        assert_eq!(code, "12", "UNIMPLEMENTED for a state the machine has no control for");
        assert_eq!(run.state(), RunState::Reset, "and the state is left alone");
    }

    #[test]
    fn unary_calls_need_the_token() {
        let (srv, input, _, run) = fakes();
        let mut c = Client::connect(srv.port);
        for method in ["getStatus", "sendTouch", "sendKey", "getScreenshot", "setVmState"] {
            let id = c.call(method, "wrong", false);
            c.send(id, &[], true);
            let r = c.read(id, |r| r.ended);
            assert_eq!(r.status(), Some("16"), "{method}: {r:?}");
            assert!(r.data.is_empty());
        }
        assert!(input.log.lock().expect("log").is_empty());
        assert_eq!(run.state(), RunState::Running);
    }

    fn server() -> (Server, Services) {
        server_with(Limits::default())
    }

    fn server_with(limits: Limits) -> (Server, Services) {
        server_clocked(limits, Arc::new(Instant::now))
    }

    fn server_clocked(limits: Limits, clock: Clock) -> (Server, Services) {
        let services = Services::new(
            Arc::new(Tap::default()),
            Arc::new(Inject::default()),
            Arc::new(FakeInput::default()),
            Arc::new(FakeFrames::default()),
            Arc::new(FakeRun::default()),
        );
        services.tap.set_card(true);
        (start_clocked(Some(0), services.clone(), limits, clock).expect("start"), services)
    }

    /// A clock that moves only when a test steps it, so a grace can't run out under a slow host.
    #[derive(Clone)]
    struct StepClock(Arc<(Instant, Mutex<Duration>)>);

    impl StepClock {
        fn new() -> StepClock {
            StepClock(Arc::new((Instant::now(), Mutex::new(Duration::ZERO))))
        }

        fn reader(&self) -> Clock {
            let me = self.clone();
            Arc::new(move || me.0.0 + *me.0.1.lock().expect("clock"))
        }

        fn advance(&self, by: Duration) {
            *self.0.1.lock().expect("clock") += by;
        }
    }

    fn messages(data: &[u8]) -> Vec<Vec<u8>> {
        let mut d = Deframer::default();
        let out = d.push(data).expect("deframe");
        assert_eq!(d.pending(), 0, "whole messages");
        out
    }

    const MONO_S16_16K: AudioFormat = AudioFormat { rate: 16_000, channels: 1, format: SampleFormat::S16, mode: Mode::Unspecified };

    #[test]
    fn refuses_bad_tokens_and_unknown_methods() {
        let (srv, _) = server();
        assert_eq!(srv.advertisement(), format!("grpc.port={}\ngrpc.token={}\n", srv.port, srv.token));
        assert_eq!(srv.token.len(), 32);
        let mut c = Client::connect(srv.port);
        let id = c.call("streamAudio", "wrong", true);
        let r = c.read(id, |r| r.ended);
        assert_eq!(r.status(), Some("16"), "UNAUTHENTICATED, trailers-only: {r:?}");
        let id = c.call("getClipboard", &srv.token, true);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("12"), "UNIMPLEMENTED");
        let id = c.call("streamAudio", &srv.token, false);
        c.send(id, &AudioFormat { rate: 96_000, ..MONO_S16_16K }.encode(), true);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("3"), "INVALID_ARGUMENT above 48 kHz");
        // Stock's output rates go down to 1 Hz; only injectAudio keeps the 8 kHz floor.
        let id = c.call("streamAudio", &srv.token, false);
        c.send(id, &AudioFormat { rate: 1, ..MONO_S16_16K }.encode(), true);
        let r = c.read(id, |r| !r.headers.is_empty());
        assert_eq!(r.status(), None, "accepted: {r:?}");
    }

    #[test]
    fn stream_audio_sends_what_the_guest_plays_in_the_callers_format() {
        let (srv, services) = server();
        let mut c = Client::connect(srv.port);
        let id = c.call("streamAudio", &srv.token, false);
        c.send(id, &MONO_S16_16K.encode(), true);
        let headers = c.read(id, |r| !r.headers.is_empty());
        assert_eq!(headers.status(), None, "response headers, no status: {headers:?}");
        // The guest plays 48 kHz stereo S16 at +0.5 / -0.25 until the listener has it.
        let guest = PcmFormat { rate: 48_000, channels: 2, format: Format::S16 };
        let buffer: Vec<u8> = (0..480).flat_map(|_| [0x00, 0x40, 0x00, 0xe0]).collect();
        let t0 = std::time::Instant::now();
        while !services.tap.is_active() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        for _ in 0..30 {
            services.tap.offer(guest, &buffer);
        }
        // 30 × 10 ms at 16 kHz mono: 4800 samples, less the resampler's first.
        let r = c.read(id, |r| messages_len(&r.data) >= 4799 * 2);
        let packets: Vec<AudioPacket> = messages(&r.data).iter().map(|m| AudioPacket::decode(m).expect("packet")).collect();
        assert!(packets.iter().all(|p| p.format == Some(MONO_S16_16K) && p.timestamp_us > 0));
        let samples: Vec<i16> = packets.iter().flat_map(|p| p.audio.as_chunks::<2>().0.iter().map(|b| i16::from_le_bytes(*b))).collect();
        assert!(samples.len() >= 4799, "{}", samples.len());
        // Mono is the mean of the sides: 0.125.
        assert!(samples[10..].iter().all(|&s| (s - 4096).abs() <= 1), "{:?}", &samples[..20]);
        // A reset ends the listener.
        c.s.write_all(&h2::rst_stream(id, h2::CANCEL)).expect("rst");
        let t0 = std::time::Instant::now();
        while services.tap.is_active() && t0.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(!services.tap.is_active(), "the listener is gone");
    }

    fn messages_len(data: &[u8]) -> usize {
        let mut d = Deframer::default();
        d.push(data).map_or(0, |m| m.iter().map(|m| AudioPacket::decode(m).map_or(0, |p| p.audio.len())).sum())
    }

    #[test]
    fn inject_audio_feeds_the_capture_one_at_a_time() {
        let (srv, services) = server();
        let mut c = Client::connect(srv.port);
        let id = c.call("injectAudio", &srv.token, false);
        let r = c.read(id, |r| !r.headers.is_empty());
        assert_eq!(r.status(), None, "accepted: headers without a status");
        assert!(services.inject.is_busy());
        let second = c.call("injectAudio", &srv.token, false);
        assert_eq!(c.read(second, |r| r.ended).status(), Some("9"), "FAILED_PRECONDITION while one runs");
        // 20 ms of 16 kHz mono S16 at -0.5, as AutoMobile packets it.
        let audio: Vec<u8> = (0..320).flat_map(|_| (-16_384i16).to_le_bytes()).collect();
        let packet = AudioPacket { format: Some(MONO_S16_16K), timestamp_us: 1, audio };
        c.send(id, &packet.encode(), false);
        let t0 = std::time::Instant::now();
        let ring = loop {
            if let Some((_, ring)) = services.inject.current().filter(|(_, r)| r.len() == 320) {
                break ring;
            }
            assert!(t0.elapsed() < Duration::from_secs(5), "the packet never arrived");
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!((ring.rate(), ring.pop()), (16_000, Some([-0.5, -0.5])));
        // Half-close: what's queued plays out (here nobody reads it), then Empty and OK.
        c.send(id, &AudioPacket { format: None, timestamp_us: 2, audio: vec![0; 64] }.encode(), true);
        let r = c.read(id, |r| r.ended);
        assert_eq!(r.status(), Some("0"), "{r:?}");
        assert_eq!(messages(&r.data), [Vec::<u8>::new()], "google.protobuf.Empty");
        eventually("the claim is given back", Duration::from_secs(2), || !services.inject.is_busy() && services.inject.current().is_none());
    }

    #[test]
    fn the_service_is_opt_in() {
        assert_eq!(wanted(None, None), Ok(None), "off by default, as stock");
        for off in ["", "0", "false", "off"] {
            assert_eq!(wanted(None, Some(off)), Ok(None), "{off:?}");
        }
        assert_eq!(wanted(None, Some("1")), Ok(Some(None)), "the first free port from 8554");
        assert_eq!(wanted(None, Some(" 8600 ")), Ok(Some(Some(8600))));
        assert_eq!(wanted(Some(9000), Some("0")), Ok(Some(Some(9000))), "-grpc wins");
        assert!(wanted(None, Some("please")).is_err());
    }

    /// #1524: the server stops reading at the 16 KiB limit with the rest of the block unread. It
    /// still ends with GOAWAY then a FIN, never a reset that a peer's stack (Windows') may answer by
    /// discarding the unread GOAWAY.
    #[test]
    fn a_header_block_past_the_limit_ends_the_connection() {
        // Lingering until the client closes, however slow the host: the test doesn't race it.
        let (srv, _) = server_with(Limits { linger: Duration::from_secs(60), ..Limits::default() });
        let mut c = Client::connect(srv.port);
        // HEADERS without END_HEADERS, then CONTINUATIONs: 40 KiB in all, never decoded, in one
        // write, so the 16 KiB past the limit is waiting unread when the server gives up.
        let mut block = h2::frame(h2::HEADERS, 0, 1, &[0u8; 8192]);
        for _ in 0..4 {
            block.extend(h2::frame(h2::CONTINUATION, 0, 1, &[0u8; 8192]));
        }
        c.s.write_all(&block).expect("block");
        assert_eq!(c.goaway(), Some(h2::ENHANCE_YOUR_CALM));
        assert_eq!(c.end().map_err(|e| e.kind()), Ok(()), "a FIN after GOAWAY, not a reset");
        // The server still reads what the client sends after the GOAWAY (a reset would fail
        // these writes): its close finds no unread input, so it is never a reset.
        for _ in 0..4 {
            c.s.write_all(&h2::frame(h2::CONTINUATION, 0, 1, &[0u8; 8192])).expect("the server still reads");
        }
    }

    #[test]
    fn a_header_list_past_the_limit_ends_the_connection() {
        let (srv, _) = server();
        let mut c = Client::connect(srv.port);
        // A call without a token that also indexes a 4000-byte field...
        let mut block = hpack::encode(&[(":method", "POST"), (":path", "/x")]);
        block.extend([0x40, 0x01, b'x', 0x7f, 0xa1, 0x1e]);
        block.extend(std::iter::repeat_n(b'v', 4000));
        c.s.write_all(&h2::headers(1, &block, true, MAX_FRAME)).expect("headers");
        assert_eq!(c.read(1, |r| r.ended).status(), Some("16"), "decoded, then refused");
        // ...then five bytes that would decode to five copies of it, 20 KB.
        c.s.write_all(&h2::headers(3, &[0xbe; 5], true, MAX_FRAME)).expect("headers");
        assert_eq!(c.goaway(), Some(h2::ENHANCE_YOUR_CALM));
        assert!(c.closed());
    }

    #[test]
    fn connections_must_authenticate_in_time() {
        let handshake = Duration::from_millis(200);
        let (srv, _) = server_with(Limits { connections: 2, handshake, ..Limits::default() });
        let t0 = std::time::Instant::now();
        let (mut a, mut b) = (Client::connect_raw(srv.port), Client::connect_raw(srv.port));
        // The two that never send a preface are closed at the deadline.
        assert!(a.closed() && b.closed());
        let waited = t0.elapsed();
        assert!(waited >= handshake - Duration::from_millis(50) && waited < handshake + Duration::from_secs(10), "{waited:?}");
        // Their slots come back: a client that speaks gets the server's SETTINGS.
        eventually("a slot frees", Duration::from_secs(2), || {
            let mut c = Client::connect(srv.port);
            let mut head = [0u8; 9];
            c.s.read_exact(&mut head).is_ok() && h2::Header::parse(&head).kind == h2::SETTINGS
        });
        // A client that says only PINGs is still closed at the deadline (with GOAWAY).
        let mut pinger = Client::connect(srv.port);
        let t1 = std::time::Instant::now();
        for _ in 0..3 {
            let _ = pinger.s.write_all(&h2::frame(h2::PING, 0, 0, &[0; 8]));
            std::thread::sleep(Duration::from_millis(40));
        }
        assert_eq!(pinger.goaway(), Some(h2::NO_ERROR));
        assert!(t1.elapsed() < handshake + Duration::from_secs(10), "{:?}", t1.elapsed());
    }

    #[test]
    fn a_newcomer_takes_the_place_of_a_connection_past_its_grace() {
        // A handshake no test outlasts: a connection that closes here was evicted.
        let clock = StepClock::new();
        let limits = Limits { connections: 2, handshake: Duration::from_secs(3600), ..Limits::default() };
        let (srv, _) = server_clocked(limits, clock.reader());
        let (mut first, _second) = (Client::connect_raw(srv.port), Client::connect_raw(srv.port));
        // Every slot is unauthenticated and inside its grace: a newcomer is refused at accept...
        let mut early = Client::connect_maybe_refused(srv.port);
        assert!(early.closed(), "refused inside the grace");
        // ...and once the oldest is past its grace, the next one takes its place and authenticates.
        clock.advance(limits.grace);
        let mut late = Client::connect(srv.port);
        assert!(first.closed(), "the oldest unauthenticated connection made room");
        let id = late.call("getClipboard", &srv.token, true);
        assert_eq!(late.read(id, |r| r.ended).status(), Some("12"));
    }

    #[test]
    fn unauthenticated_connections_cannot_hold_every_slot() {
        let (srv, _) = server_with(Limits { connections: 2, grace: Duration::ZERO, ..Limits::default() });
        let authed = |srv: &Server| {
            let mut c = Client::connect(srv.port);
            let id = c.call("getClipboard", &srv.token, true);
            assert_eq!(c.read(id, |r| r.ended).status(), Some("12"));
            c
        };
        let mut good = authed(&srv);
        // Reconnecting without the token only ever replaces the oldest connection without it.
        let mut first = Client::connect_maybe_refused(srv.port);
        let mut second = Client::connect_maybe_refused(srv.port);
        assert!(first.closed(), "the oldest unauthenticated connection made room");
        let _third = Client::connect_maybe_refused(srv.port);
        assert!(second.closed(), "and then the next");
        let id = good.call("getClipboard", &srv.token, true);
        assert_eq!(good.read(id, |r| r.ended).status(), Some("12"), "the authenticated one is untouched");
        // With every slot authenticated, a newcomer is the one refused.
        let mut other = authed(&srv);
        let mut late = Client::connect_maybe_refused(srv.port);
        assert!(late.closed(), "refused");
        let id = other.call("getClipboard", &srv.token, true);
        assert_eq!(other.read(id, |r| r.ended).status(), Some("12"));
        let id = good.call("getClipboard", &srv.token, true);
        assert_eq!(good.read(id, |r| r.ended).status(), Some("12"));
    }

    #[test]
    fn a_flood_cannot_evict_a_client_that_is_authenticating() {
        // The clock never moves: however long the flood takes, the honest client is inside its grace.
        let clock = StepClock::new();
        let (srv, _) = server_clocked(Limits { connections: 3, ..Limits::default() }, clock.reader());
        // The honest client is accepted first and has not spoken yet.
        let mut honest = Client::connect(srv.port);
        // A flood of connections without the token: none may take its slot.
        let _flood: Vec<Client> = (0..20).map(|_| Client::connect_maybe_refused(srv.port)).collect();
        let id = honest.call("getClipboard", &srv.token, true);
        assert_eq!(honest.read(id, |r| r.ended).status(), Some("12"), "authenticated late in the flood");
    }

    #[test]
    fn probe_an_evicted_connections_thread_ends_while_its_silent_client_stays() {
        let (_srv, services) = server();
        let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
        let addr = l.local_addr().expect("addr");
        let slots = Arc::new(Slots::default());
        let _silent = TcpStream::connect(addr).expect("connect");
        let served = l.accept().expect("accept").0;
        let slot = slots.take(&served, 1, Duration::ZERO, Instant::now()).expect("free");
        let thread = std::thread::spawn(move || drop(serve(served, &services, "Bearer x", &Limits::default(), slot)));
        std::thread::sleep(Duration::from_millis(200));
        let _second = TcpStream::connect(addr).expect("connect");
        let evicted = Instant::now();
        let _slot = slots.take(&l.accept().expect("accept").0, 1, Duration::ZERO, evicted).expect("evicts");
        while !thread.is_finished() && evicted.elapsed() < Duration::from_secs(20) {
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("PROBE grpc evicted thread: finished {} after {:?}", thread.is_finished(), evicted.elapsed());
    }

    #[test]
    fn eviction_waits_for_the_grace() {
        let pair = || {
            let l = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind");
            let c = TcpStream::connect(l.local_addr().expect("addr")).expect("connect");
            (c, l.accept().expect("accept").0)
        };
        let grace = Duration::from_millis(500);
        let slots = Arc::new(Slots::default());
        let t0 = Instant::now();
        let (_c1, s1) = pair();
        let (_c2, s2) = pair();
        let (_c3, s3) = pair();
        let a = slots.take(&s1, 2, grace, t0).expect("free");
        let _b = slots.take(&s2, 2, grace, t0 + Duration::from_millis(100)).expect("free");
        // Both are unauthenticated and inside their grace: the newcomer is refused.
        assert!(slots.take(&s3, 2, grace, t0 + Duration::from_millis(499)).is_none());
        // Past the first one's grace (not the second's) it takes the first's place.
        let _c = slots.take(&s3, 2, grace, t0 + grace).expect("evicts the oldest past its grace");
        assert_eq!(slots.held().len(), 2);
        assert!(slots.held().iter().all(|h| h.id != a.id), "the oldest went");
        // An authenticated connection is never evicted, however old.
        for h in slots.held().iter() {
            h.authed.store(true, Ordering::Release);
        }
        let (_c4, s4) = pair();
        assert!(slots.take(&s4, 2, grace, t0 + Duration::from_secs(3600)).is_none());
    }

    #[test]
    fn a_max_frame_size_outside_the_rfc_range_is_a_protocol_error() {
        let (srv, _) = server();
        for bad in [0, 16_383, 1 << 24, u32::MAX] {
            let mut c = Client::connect(srv.port);
            c.s.write_all(&h2::settings(&[(h2::SETTINGS_MAX_FRAME_SIZE, bad)])).expect("settings");
            assert_eq!(c.goaway(), Some(h2::PROTOCOL_ERROR), "{bad}");
        }
        for ok in [16_384, (1 << 24) - 1] {
            let mut c = Client::connect(srv.port);
            c.s.write_all(&h2::settings(&[(h2::SETTINGS_MAX_FRAME_SIZE, ok)])).expect("settings");
            c.s.write_all(&h2::frame(h2::PING, 0, 0, &[7; 8])).expect("ping");
            // The PING's reply follows the SETTINGS acks: no GOAWAY first.
            let mut acked = false;
            while !acked {
                let mut head = [0u8; 9];
                c.s.read_exact(&mut head).expect("frame");
                let h = h2::Header::parse(&head);
                let mut p = vec![0u8; h.len];
                c.s.read_exact(&mut p).expect("payload");
                assert_ne!(h.kind, h2::GOAWAY, "{ok}");
                acked = h.kind == h2::PING && h.has(h2::ACK);
            }
        }
    }

    #[test]
    fn a_peer_that_stops_reading_is_dropped() {
        let (srv, services) = server_with(Limits { io: Duration::from_millis(300), ..Limits::default() });
        let mut c = Client::connect(srv.port);
        // Windows wide open, so only the socket holds the server back; then never read.
        c.s.write_all(&h2::settings(&[(h2::SETTINGS_INITIAL_WINDOW_SIZE, h2::MAX_WINDOW as u32)])).expect("settings");
        c.s.write_all(&h2::window_update(0, (h2::MAX_WINDOW - h2::DEFAULT_WINDOW) as u32)).expect("window");
        let stereo = AudioFormat { rate: 48_000, channels: 2, ..MONO_S16_16K };
        let id = c.call("streamAudio", &srv.token, false);
        c.send(id, &stereo.encode(), true);
        eventually("the stream starts", Duration::from_secs(5), || services.tap.is_active());
        let guest = PcmFormat { rate: 48_000, channels: 2, format: Format::S16 };
        let buffer = vec![0x11u8; 4800 * 4];
        let t0 = std::time::Instant::now();
        while services.tap.is_active() {
            assert!(t0.elapsed() < Duration::from_secs(20), "the writer is still blocked");
            services.tap.offer(guest, &buffer);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn streams_are_capped_and_refused_past_it() {
        let (srv, _) = server();
        let mut c = Client::connect(srv.port);
        let mut open = Vec::new();
        for _ in 0..4 {
            let id = c.call("streamAudio", &srv.token, false);
            c.send(id, &MONO_S16_16K.encode(), false);
            assert_eq!(c.read(id, |r| !r.headers.is_empty()).status(), None);
            open.push(id);
        }
        let fifth = c.call("streamAudio", &srv.token, false);
        assert_eq!(c.read(fifth, |r| r.ended).reset, Some(h2::REFUSED_STREAM));
        // One ends; another may start.
        c.s.write_all(&h2::rst_stream(open[0], h2::CANCEL)).expect("rst");
        let sixth = c.call("streamAudio", &srv.token, false);
        c.send(sixth, &MONO_S16_16K.encode(), false);
        let r = c.read(sixth, |r| !r.headers.is_empty() || r.ended);
        assert_eq!((r.status(), r.reset), (None, None), "{r:?}");
    }

    #[test]
    fn injection_credit_follows_consumption() {
        let mut c = Credit::new(100);
        assert_eq!(c.received(60, 50), Ok(60), "under the buffer: credited at once");
        assert_eq!(c.received(80, 80), Ok(0), "130 queued: held");
        assert_eq!(c.received(10, 0), Ok(0), "still held");
        assert_eq!(c.consumed(50), 90, "80 queued: what was held");
        assert_eq!(c.window, h2::DEFAULT_WINDOW);
        // A client that sends past its window is refused.
        let mut tight = Credit::new(0);
        assert_eq!(tight.received(h2::DEFAULT_WINDOW as usize, 1), Ok(0));
        assert_eq!(tight.received(1, 0), Err(()));
    }

    #[test]
    fn injections_check_rates_and_packet_lengths() {
        let (srv, services) = server();
        let mut c = Client::connect(srv.port);
        let id = c.call("injectAudio", &srv.token, false);
        let slow = AudioFormat { rate: 7_999, ..MONO_S16_16K };
        c.send(id, &AudioPacket { format: Some(slow), timestamp_us: 1, audio: vec![0; 64] }.encode(), false);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("3"), "under 8 kHz");
        eventually("the claim is given back", Duration::from_secs(2), || !services.inject.is_busy());
        let id = c.call("injectAudio", &srv.token, false);
        // A second and one sample, in one packet.
        let audio = vec![0u8; 16_001 * 2];
        c.send(id, &AudioPacket { format: Some(MONO_S16_16K), timestamp_us: 1, audio }.encode(), false);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("3"), "longer than a second");
    }

    /// 20 ms of 16 kHz mono S16 silence, as AutoMobile packets it.
    fn packet(first: bool) -> Vec<u8> {
        AudioPacket { format: first.then_some(MONO_S16_16K), timestamp_us: 1, audio: vec![0; 640] }.encode()
    }

    #[test]
    fn a_paced_injection_leaves_the_reader_free_and_stops_on_a_reset() {
        let (srv, services) = server();
        let mut c = Client::connect(srv.port);
        let id = c.call("injectAudio", &srv.token, false);
        c.read(id, |r| !r.headers.is_empty());
        // 1.2 s of audio at once: the pacing holds all but the first 300 ms.
        for i in 0..60 {
            c.send(id, &packet(i == 0), false);
        }
        eventually("the pacing waits", Duration::from_secs(2), || services.inject.current().is_some_and(|(_, ring)| ring.len() >= 4800));
        // The reader still answers at once.
        let t0 = std::time::Instant::now();
        c.s.write_all(&h2::frame(h2::PING, 0, 0, b"12345678")).expect("ping");
        loop {
            let mut head = [0u8; 9];
            c.s.read_exact(&mut head).expect("frame");
            let h = h2::Header::parse(&head);
            let mut p = vec![0u8; h.len];
            c.s.read_exact(&mut p).expect("payload");
            if h.kind == h2::PING && h.has(h2::ACK) {
                break;
            }
        }
        assert!(t0.elapsed() < Duration::from_millis(200), "PING answered in {:?}", t0.elapsed());
        // A reset ends the injection mid-wait and frees the card.
        c.s.write_all(&h2::rst_stream(id, h2::CANCEL)).expect("rst");
        eventually("the claim is given back", Duration::from_millis(500), || !services.inject.is_busy());
        // So does a disconnect.
        let mut d = Client::connect(srv.port);
        let id = d.call("injectAudio", &srv.token, false);
        d.read(id, |r| !r.headers.is_empty());
        for i in 0..60 {
            d.send(id, &packet(i == 0), false);
        }
        eventually("the injection runs", Duration::from_secs(2), || services.inject.current().is_some());
        drop(d);
        eventually("the claim is given back", Duration::from_millis(500), || !services.inject.is_busy());
    }

    #[test]
    fn the_end_of_call_drain_is_bounded() {
        let drain = Duration::from_millis(300);
        let (srv, services) = server_with(Limits { drain, ..Limits::default() });
        let mut c = Client::connect(srv.port);
        let id = c.call("injectAudio", &srv.token, false);
        c.read(id, |r| !r.headers.is_empty());
        // 900 ms queued that nobody records.
        let audio = vec![0u8; 14_400 * 2];
        c.send(id, &AudioPacket { format: Some(MONO_S16_16K), timestamp_us: 1, audio }.encode(), false);
        eventually("queued", Duration::from_secs(2), || services.inject.current().is_some_and(|(_, ring)| ring.len() == 14_400));
        let t0 = std::time::Instant::now();
        c.send(id, &[], true);
        let r = c.read(id, |r| r.ended);
        assert_eq!(r.status(), Some("0"), "{r:?}");
        let took = t0.elapsed();
        assert!(took >= drain - Duration::from_millis(50) && took < drain * 3, "{took:?}");
    }
}
