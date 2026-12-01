//! The stock emulator's gRPC service (`android.emulation.control.EmulatorController`), as far as
//! tools reach it here: `streamAudio` (what the guest plays, from the sound card's tap) and
//! `injectAudio` (audio the guest records, into the card's capture). Every other method answers
//! UNIMPLEMENTED, so a client sees which ones exist.
//!
//! Plaintext HTTP/2 on 127.0.0.1, as stock serves it, on `-grpc <port>` or the first free port
//! from 8554. Calls carry `authorization: Bearer <token>`, the token stock's `-grpc-use-token`
//! advertises: `grpc.port` and `grpc.token` go in the running-instance file, where tools look.
//! Both methods work under `-no-audio` (the tap and the injection sit ahead of the host's audio).
//!
//! One thread reads each connection; a `streamAudio` call writes from its own thread. The frame,
//! header and message codecs are `sim_core::grpc`'s.
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use emu_vmm::audio::inject::{Claim, Inject};
use emu_vmm::audio::tap::{PcmFormat, Tap};
use emu_vmm::audio::{Frame, Resampler};
use sim_core::grpc::audio::{AudioFormat, AudioPacket, SERVICE, decode_samples, encode_samples};
use sim_core::grpc::{Deframer, h2, hpack, status};

/// Stock's default gRPC port, and the last one tried after it.
pub const FIRST_PORT: u16 = 8554;
pub const LAST_PORT: u16 = 8653;

/// The largest frame this server takes (the HTTP/2 default; it announces no other).
const MAX_FRAME: usize = h2::DEFAULT_MAX_FRAME;
/// Buffers a `streamAudio` listener may fall behind by (each about one guest period).
const LISTENER_DEPTH: usize = 64;

/// What the service reaches.
#[derive(Clone)]
pub struct Services {
    pub tap: Arc<Tap>,
    pub inject: Arc<Inject>,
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
    let listener = match port {
        Some(p) => TcpListener::bind((Ipv4Addr::LOCALHOST, p))?,
        None => (FIRST_PORT..=LAST_PORT)
            .find_map(|p| TcpListener::bind((Ipv4Addr::LOCALHOST, p)).ok())
            .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::AddrInUse, format!("no free port in {FIRST_PORT}-{LAST_PORT}")))?,
    };
    let port = listener.local_addr()?.port();
    let token = sim_core::entropy::hex(16)?;
    let auth = format!("Bearer {token}");
    std::thread::Builder::new().name("grpc".into()).spawn(move || {
        for conn in listener.incoming().flatten() {
            let (services, auth) = (services.clone(), auth.clone());
            let _ = std::thread::Builder::new().name("grpc-conn".into()).spawn(move || {
                let _ = serve(conn, &services, &auth);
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
    flow: Mutex<Flow>,
    changed: Condvar,
}

impl Conn {
    fn flow(&self) -> std::sync::MutexGuard<'_, Flow> {
        self.flow.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn write(&self, bytes: &[u8]) -> bool {
        let ok = self.out.lock().unwrap_or_else(|e| e.into_inner()).write_all(bytes).is_ok();
        if !ok {
            self.close();
        }
        ok
    }

    fn close(&self) {
        self.flow().closed = true;
        self.changed.notify_all();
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
        self.headers(id, &sim_core::grpc::trailers(code, message, !headers_sent), true);
        self.end_stream(id);
    }

    /// Sends `data` on stream `id` as its windows allow, waiting for window updates; false when
    /// the stream or the connection ends first.
    fn data(&self, id: u32, mut data: &[u8]) -> bool {
        while !data.is_empty() {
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
                    f = self.changed.wait(f).unwrap_or_else(|e| e.into_inner());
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

enum Method {
    StreamAudio { started: bool },
    InjectAudio { claim: Claim, format: Option<AudioFormat> },
}

struct Call {
    method: Method,
    deframer: Deframer,
    /// Set when the client resets the stream or the connection ends: a writer thread stops.
    cancel: Arc<AtomicBool>,
}

/// Serves one connection until the peer closes it or breaks the protocol.
fn serve(stream: TcpStream, services: &Services, auth: &str) -> std::io::Result<()> {
    stream.set_nodelay(true)?;
    let mut input = std::io::BufReader::new(stream.try_clone()?);
    let conn = Arc::new(Conn {
        out: Mutex::new(stream),
        flow: Mutex::new(Flow {
            conn: h2::DEFAULT_WINDOW,
            streams: HashMap::new(),
            initial: h2::DEFAULT_WINDOW,
            max_frame: h2::DEFAULT_MAX_FRAME,
            closed: false,
        }),
        changed: Condvar::new(),
    });
    let mut preface = [0u8; 24];
    input.read_exact(&mut preface)?;
    if &preface != h2::PREFACE {
        return Ok(());
    }
    conn.write(&h2::settings(&[(h2::SETTINGS_MAX_CONCURRENT_STREAMS, 100)]));
    let mut decoder = hpack::Decoder::default();
    let mut calls: HashMap<u32, Call> = HashMap::new();
    // A header block that continues: its stream, END_STREAM, and the block so far.
    let mut continuing: Option<(u32, bool, Vec<u8>)> = None;
    let mut last_stream = 0;
    let result = (|| -> std::io::Result<()> {
        loop {
            let mut head = [0u8; 9];
            input.read_exact(&mut head)?;
            let h = h2::Header::parse(&head);
            if h.len > MAX_FRAME {
                conn.write(&h2::goaway(last_stream, h2::FRAME_SIZE_ERROR));
                return Ok(());
            }
            let mut payload = vec![0u8; h.len];
            input.read_exact(&mut payload)?;
            if continuing.is_some() && h.kind != h2::CONTINUATION {
                conn.write(&h2::goaway(last_stream, h2::PROTOCOL_ERROR));
                return Ok(());
            }
            match h.kind {
                h2::SETTINGS if !h.has(h2::ACK) => {
                    let Some(settings) = h2::parse_settings(&payload) else {
                        conn.write(&h2::goaway(last_stream, h2::FRAME_SIZE_ERROR));
                        return Ok(());
                    };
                    {
                        let mut f = conn.flow();
                        for (id, v) in settings {
                            match id {
                                h2::SETTINGS_INITIAL_WINDOW_SIZE => {
                                    let delta = i64::from(v) - f.initial;
                                    f.initial = i64::from(v);
                                    f.streams.values_mut().for_each(|w| *w += delta);
                                }
                                h2::SETTINGS_MAX_FRAME_SIZE => f.max_frame = (v as usize).clamp(MAX_FRAME, 1 << 24),
                                _ => {}
                            }
                        }
                    }
                    conn.changed.notify_all();
                    conn.write(&h2::frame(h2::SETTINGS, h2::ACK, 0, &[]));
                }
                h2::PING if !h.has(h2::ACK) => {
                    conn.write(&h2::frame(h2::PING, h2::ACK, 0, &payload));
                }
                h2::WINDOW_UPDATE if payload.len() == 4 => {
                    let inc = i64::from(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) & 0x7fff_ffff);
                    {
                        let mut f = conn.flow();
                        if h.stream == 0 {
                            f.conn = (f.conn + inc).min(h2::MAX_WINDOW);
                        } else if let Some(w) = f.streams.get_mut(&h.stream) {
                            *w = (*w + inc).min(h2::MAX_WINDOW);
                        }
                    }
                    conn.changed.notify_all();
                }
                h2::RST_STREAM => {
                    if let Some(call) = calls.remove(&h.stream) {
                        call.cancel.store(true, Ordering::Release);
                    }
                    conn.end_stream(h.stream);
                }
                h2::GOAWAY => return Ok(()),
                h2::HEADERS | h2::CONTINUATION => {
                    let (id, end_stream, mut block) = match continuing.take() {
                        Some(c) if h.kind == h2::CONTINUATION && c.0 == h.stream => c,
                        None if h.kind == h2::HEADERS => {
                            let Some(range) = h2::unpad(&h, &payload) else {
                                conn.write(&h2::goaway(last_stream, h2::PROTOCOL_ERROR));
                                return Ok(());
                            };
                            let c = (h.stream, h.has(h2::END_STREAM), payload[range].to_vec());
                            payload.clear();
                            c
                        }
                        _ => {
                            conn.write(&h2::goaway(last_stream, h2::PROTOCOL_ERROR));
                            return Ok(());
                        }
                    };
                    block.extend_from_slice(&payload);
                    if !h.has(h2::END_HEADERS) {
                        continuing = Some((id, end_stream, block));
                        continue;
                    }
                    let Ok(fields) = decoder.decode(&block) else {
                        conn.write(&h2::goaway(last_stream, h2::COMPRESSION_ERROR));
                        return Ok(());
                    };
                    if calls.contains_key(&id) {
                        // The client's trailers: only their END_STREAM matters.
                        if end_stream {
                            end_of_requests(&conn, &mut calls, id);
                        }
                        continue;
                    }
                    if id % 2 == 0 || id <= last_stream {
                        conn.write(&h2::goaway(last_stream, h2::PROTOCOL_ERROR));
                        return Ok(());
                    }
                    last_stream = id;
                    conn.open_stream(id);
                    if let Some(call) = open_call(&conn, services, auth, id, &fields) {
                        calls.insert(id, call);
                        if end_stream {
                            end_of_requests(&conn, &mut calls, id);
                        }
                    }
                }
                h2::DATA => {
                    // Credit it back at once, padding included: the pacing is in `injectAudio`.
                    if h.len > 0 {
                        conn.write(&h2::window_update(0, h.len as u32));
                    }
                    let Some(range) = h2::unpad(&h, &payload) else {
                        conn.write(&h2::goaway(last_stream, h2::PROTOCOL_ERROR));
                        return Ok(());
                    };
                    if let Some(call) = calls.get_mut(&h.stream) {
                        let messages = call.deframer.push(&payload[range]);
                        let open = match messages {
                            Ok(messages) => messages.iter().all(|m| on_message(&conn, services, call, h.stream, m)),
                            Err(e) => {
                                conn.finish(h.stream, status::INTERNAL, &format!("bad message: {e:?}"), true);
                                false
                            }
                        };
                        if !open {
                            calls.remove(&h.stream);
                        } else if h.has(h2::END_STREAM) {
                            end_of_requests(&conn, &mut calls, h.stream);
                        } else if h.len > 0 {
                            conn.write(&h2::window_update(h.stream, h.len as u32));
                        }
                    }
                }
                _ => {}
            }
        }
    })();
    for call in calls.into_values() {
        call.cancel.store(true, Ordering::Release);
    }
    conn.close();
    result
}

fn header<'a>(fields: &'a [(String, String)], name: &str) -> Option<&'a str> {
    fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
}

/// A new call: checks its credentials and method, answering the ones it refuses at once.
fn open_call(conn: &Conn, services: &Services, auth: &str, id: u32, fields: &[(String, String)]) -> Option<Call> {
    let refuse = |code, message: &str| {
        conn.finish(id, code, message, false);
        None
    };
    if header(fields, "authorization") != Some(auth) {
        return refuse(status::UNAUTHENTICATED, "a valid token is required (grpc.token in the running-instance file)");
    }
    let path = header(fields, ":path").unwrap_or("");
    let method = match path.strip_prefix(SERVICE).and_then(|m| m.strip_prefix('/')) {
        Some("streamAudio") => Method::StreamAudio { started: false },
        Some("injectAudio") => {
            let Some(claim) = services.inject.claim() else {
                return refuse(status::FAILED_PRECONDITION, "another audio injection is active");
            };
            conn.headers(id, &sim_core::grpc::response_headers(), false);
            Method::InjectAudio { claim, format: None }
        }
        _ => return refuse(status::UNIMPLEMENTED, &format!("{path} is not implemented by simee's emu")),
    };
    // `streamAudio`'s request comes next; the stream starts on it.
    Some(Call { method, deframer: Deframer::default(), cancel: Arc::new(AtomicBool::new(false)) })
}

/// One request message; false when the call ended on it.
fn on_message(conn: &Arc<Conn>, services: &Services, call: &mut Call, id: u32, message: &[u8]) -> bool {
    match &mut call.method {
        Method::StreamAudio { started } => {
            if *started {
                return true;
            }
            *started = true;
            let Some(format) = AudioFormat::decode(message) else {
                conn.finish(id, status::INVALID_ARGUMENT, "malformed AudioFormat", false);
                return false;
            };
            if let Err(e) = format.check() {
                conn.finish(id, status::INVALID_ARGUMENT, &e, false);
                return false;
            }
            stream_audio(conn.clone(), &services.tap, id, format, call.cancel.clone());
            true
        }
        Method::InjectAudio { claim, format } => {
            let Some(packet) = AudioPacket::decode(message) else {
                conn.finish(id, status::INVALID_ARGUMENT, "malformed AudioPacket", true);
                return false;
            };
            if let Some(f) = packet.format {
                if let Err(e) = f.check() {
                    conn.finish(id, status::INVALID_ARGUMENT, &e, true);
                    return false;
                }
                *format = Some(f);
            }
            let Some(f) = format else {
                conn.finish(id, status::INVALID_ARGUMENT, "the first AudioPacket must carry its format", true);
                return false;
            };
            let mut frames = Vec::with_capacity(packet.audio.len() / f.frame_bytes().max(1));
            decode_samples(f, &packet.audio, &mut frames);
            claim.push(f.rate, &frames);
            true
        }
    }
}

/// The client half-closed call `id`: `injectAudio` lets what it queued play out, then answers.
fn end_of_requests(conn: &Conn, calls: &mut HashMap<u32, Call>, id: u32) {
    let Some(call) = calls.get(&id) else { return };
    match &call.method {
        Method::StreamAudio { started: true } => {}
        Method::StreamAudio { started: false } => {
            conn.finish(id, status::INVALID_ARGUMENT, "streamAudio needs an AudioFormat", false);
            calls.remove(&id);
        }
        Method::InjectAudio { claim, format } => {
            let rate = format.map_or(48_000, |f| f.rate).max(1);
            let budget = Duration::from_secs_f64(claim.queued() as f64 / f64::from(rate)) + Duration::from_millis(100);
            let until = std::time::Instant::now() + budget;
            while claim.queued() > 0 && std::time::Instant::now() < until && !call.cancel.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
            // google.protobuf.Empty, then OK.
            conn.data(id, &sim_core::grpc::frame_message(&[]));
            conn.finish(id, status::OK, "", true);
            calls.remove(&id);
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
/// the call is cancelled or the connection ends.
fn stream_audio(conn: Arc<Conn>, tap: &Arc<Tap>, id: u32, format: AudioFormat, cancel: Arc<AtomicBool>) {
    if !tap.has_card() {
        conn.finish(id, status::UNAVAILABLE, "this device has no sound card", false);
        return;
    }
    let listener = tap.subscribe(LISTENER_DEPTH);
    let writer = conn.clone();
    let spawned = std::thread::Builder::new().name("grpc-audio".into()).spawn(move || {
        let conn = writer;
        if !conn.headers(id, &sim_core::grpc::response_headers(), false) {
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
                    if !conn.data(id, &sim_core::grpc::frame_message(&packet.encode())) {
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_vmm::audio::Format;
    use sim_core::grpc::audio::{Mode, SampleFormat};
    use sim_core::grpc::frame_message;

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
    }

    impl Reply {
        fn status(&self) -> Option<&str> {
            self.headers.iter().flatten().find(|(n, _)| n == "grpc-status").map(|(_, v)| v.as_str())
        }
    }

    impl Client {
        fn connect(port: u16) -> Client {
            let mut s = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).expect("connect");
            s.set_read_timeout(Some(Duration::from_secs(5))).expect("timeout");
            s.write_all(h2::PREFACE).expect("preface");
            s.write_all(&h2::settings(&[])).expect("settings");
            Client { s, decoder: hpack::Decoder::default(), next: 1 }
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
            let flags = if end_stream { h2::END_STREAM } else { 0 };
            self.s.write_all(&h2::frame(h2::DATA, flags, id, &frame_message(message))).expect("data");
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
                    _ => {}
                }
            }
            r
        }
    }

    fn server() -> (Server, Services) {
        let services = Services { tap: Arc::new(Tap::default()), inject: Arc::new(Inject::default()) };
        services.tap.set_card(true);
        (start(Some(0), services.clone()).expect("start"), services)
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
        let id = c.call("getScreenshot", &srv.token, true);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("12"), "UNIMPLEMENTED");
        let id = c.call("streamAudio", &srv.token, false);
        c.send(id, &AudioFormat { rate: 96_000, ..MONO_S16_16K }.encode(), true);
        assert_eq!(c.read(id, |r| r.ended).status(), Some("3"), "INVALID_ARGUMENT above 48 kHz");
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
        assert!(!services.inject.is_busy() && services.inject.current().is_none());
    }
}
