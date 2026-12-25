//! A client for the emulator's gRPC `injectAudio` (#3480): stream a WAV or PCM buffer into the
//! guest's microphone on an AVD's gRPC port. Stock and simee's `emu` speak the same protocol, so
//! one client serves both paths of `audio_inject`.
//!
//! It is a small blocking HTTP/2 client built from `emu_proto::grpc`'s pieces (the same frames and
//! HPACK `apps/emu/src/grpc.rs` serves with), not a gRPC library. One call: a reader thread keeps
//! the peer's flow-control windows and the call's trailers, the caller's thread sends one 20 ms
//! `AudioPacket` per 20 ms of wall time (the first carries the format), then half-closes and waits
//! for `grpc-status`. A non-OK status is an [`Error::Status`] naming its code and message.
//!
//! The port and the token come from the running advertisement (`grpc.port=`, `grpc.token=`):
//! [`Target::from_advertisement`]. Nothing here links the VMM.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use emu_proto::grpc::audio::{self, AudioFormat, AudioPacket, Frame, MAX_RATE, MIN_RATE, Mode, SERVICE, SampleFormat};
use emu_proto::grpc::{frame_message, h2, hpack, status};

/// Real time one packet carries; the pacing sends one per this.
const PACKET: Duration = Duration::from_millis(20);
/// How long connecting, a write or waiting for flow-control credit may take.
const IO: Duration = Duration::from_secs(10);
/// How long the call may take to answer after the last packet, on top of the audio playing out.
const DRAIN: Duration = Duration::from_secs(15);

/// Why an injection failed.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// Refused before connecting: the input can't be injected.
    Refused(String),
    /// The connection failed or broke.
    Io(String),
    /// The peer broke the protocol.
    Protocol(String),
    /// The call ended with a non-OK `grpc-status`.
    Status { code: u32, message: String },
}

impl Error {
    /// The gRPC code's name, `INVALID_ARGUMENT` for 3.
    pub fn code_name(code: u32) -> &'static str {
        match code {
            1 => "CANCELLED",
            2 => "UNKNOWN",
            3 => "INVALID_ARGUMENT",
            5 => "NOT_FOUND",
            7 => "PERMISSION_DENIED",
            8 => "RESOURCE_EXHAUSTED",
            9 => "FAILED_PRECONDITION",
            12 => "UNIMPLEMENTED",
            13 => "INTERNAL",
            14 => "UNAVAILABLE",
            16 => "UNAUTHENTICATED",
            _ => "ERROR",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Refused(m) => write!(f, "audio not injected: {m}"),
            Error::Io(m) => write!(f, "injectAudio: {m}"),
            Error::Protocol(m) => write!(f, "injectAudio: the emulator broke the protocol: {m}"),
            Error::Status { code, message } => write!(f, "injectAudio: {} ({code}): {message}", Error::code_name(*code)),
        }
    }
}

impl std::error::Error for Error {}

fn io(e: std::io::Error) -> Error {
    Error::Io(e.to_string())
}

/// Where an emulator's gRPC service listens and the token it wants, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub port: u16,
    /// Sent as `authorization: Bearer <token>` (`-grpc-use-token`).
    pub token: Option<String>,
}

impl Target {
    /// The port and token in a running-instance file's text (`grpc.port=8554`, `grpc.token=...`);
    /// `None` when it advertises no gRPC port.
    pub fn from_advertisement(text: &str) -> Option<Target> {
        let value = |key: &str| text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(str::trim);
        let port = value("grpc.port")?.parse().ok().filter(|&p| p != 0)?;
        Some(Target { port, token: value("grpc.token").filter(|t| !t.is_empty()).map(str::to_owned) })
    }
}

/// What an injection sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Injected {
    pub packets: usize,
    pub bytes: usize,
    pub duration_ms: u64,
}

/// Injects a WAV file's audio (16-bit, 32-bit or float; mono or stereo; 8 to 48 kHz).
pub fn inject_wav(target: &Target, wav: &[u8]) -> Result<Injected, Error> {
    let pcm = sim_core::wav::parse(wav).map_err(Error::Refused)?;
    inject_pcm(target, pcm.rate, pcm.channels, &pcm.samples)
}

/// Injects interleaved samples in -1..1, paced in real time.
pub fn inject_pcm(target: &Target, rate: u32, channels: u16, samples: &[f32]) -> Result<Injected, Error> {
    let (format, frames) = prepare(rate, channels, samples)?;
    let per_packet = (u64::from(rate) * PACKET.as_millis() as u64 / 1000).max(1) as usize;
    let packets: Vec<Vec<u8>> = frames
        .chunks(per_packet)
        .map(|chunk| {
            let mut audio = Vec::new();
            audio::encode_samples(&format, chunk, &mut audio);
            audio
        })
        .collect();
    run(target, format, &packets, PACKET, DRAIN)
}

/// Checks the input and turns it into stereo frames and the format that carries them.
fn prepare(rate: u32, channels: u16, samples: &[f32]) -> Result<(AudioFormat, Vec<Frame>), Error> {
    let format = AudioFormat { rate, channels: if channels == 2 { 2 } else { 1 }, format: SampleFormat::S16, mode: Mode::Unspecified };
    format.check_inject().map_err(|e| Error::Refused(format!("{e} (the emulator takes {MIN_RATE} to {MAX_RATE} Hz)")))?;
    if !(1..=2).contains(&channels) {
        return Err(Error::Refused(format!("{channels} channels: injectAudio takes mono or stereo")));
    }
    let frames: Vec<Frame> = match channels {
        1 => samples.iter().map(|&s| [s, s]).collect(),
        _ => samples.as_chunks::<2>().0.to_vec(),
    };
    if frames.is_empty() {
        return Err(Error::Refused("no audio samples".into()));
    }
    Ok((format, frames))
}

/// What the reader thread learned, and what the sender waits on.
#[derive(Default)]
struct State {
    conn_window: i64,
    stream_window: i64,
    /// SETTINGS_INITIAL_WINDOW_SIZE as last announced.
    initial: i64,
    max_frame: usize,
    /// The call's status once its trailers arrived.
    done: Option<Result<(), Error>>,
    /// The connection ended without an answer.
    closed: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

const STREAM: u32 = 1;

fn run(target: &Target, format: AudioFormat, packets: &[Vec<u8>], pace: Duration, drain: Duration) -> Result<Injected, Error> {
    let started = Instant::now();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, target.port));
    let mut socket = TcpStream::connect_timeout(&addr, IO).map_err(io)?;
    socket.set_nodelay(true).map_err(io)?;
    socket.set_write_timeout(Some(IO)).map_err(io)?;

    let mut fields = vec![
        (":method", "POST".to_owned()),
        (":scheme", "http".to_owned()),
        (":path", format!("{SERVICE}/injectAudio")),
        (":authority", addr.to_string()),
        ("content-type", "application/grpc".to_owned()),
        ("te", "trailers".to_owned()),
        ("user-agent", "simee-grpc/1".to_owned()),
    ];
    if let Some(t) = &target.token {
        fields.push(("authorization", format!("Bearer {t}")));
    }
    let fields: Vec<(&str, &str)> = fields.iter().map(|(n, v)| (*n, v.as_str())).collect();

    let mut hello = h2::PREFACE.to_vec();
    // The server never sends DATA, so the default windows to us stay as they are.
    hello.extend(h2::settings(&[]));
    hello.extend(h2::headers(STREAM, &hpack::encode(&fields), false, h2::DEFAULT_MAX_FRAME));
    socket.write_all(&hello).map_err(io)?;

    let shared = Arc::new(Shared {
        state: Mutex::new(State {
            conn_window: h2::DEFAULT_WINDOW,
            stream_window: h2::DEFAULT_WINDOW,
            initial: h2::DEFAULT_WINDOW,
            max_frame: h2::DEFAULT_MAX_FRAME,
            ..State::default()
        }),
        wake: Condvar::new(),
    });
    let writer = Arc::new(Mutex::new(socket.try_clone().map_err(io)?));
    let reader = {
        let (shared, writer) = (shared.clone(), writer.clone());
        std::thread::Builder::new().name("grpc-audio-reader".into()).spawn(move || read_loop(socket, &shared, &writer)).map_err(io)?
    };
    let result = send_all(&shared, &writer, format, packets, pace, drain);
    // Closing our side ends the reader whichever way the call went.
    let _ = writer.lock().unwrap_or_else(|e| e.into_inner()).shutdown(std::net::Shutdown::Both);
    let _ = reader.join();
    let (count, bytes) = result?;
    Ok(Injected { packets: count, bytes, duration_ms: started.elapsed().as_millis() as u64 })
}

fn write(writer: &Mutex<TcpStream>, bytes: &[u8]) -> Result<(), Error> {
    writer.lock().unwrap_or_else(|e| e.into_inner()).write_all(bytes).map_err(io)
}

/// The call's end, if the reader has seen it: trailers or a closed connection.
fn ended(s: &mut State) -> Option<Error> {
    match s.done.take() {
        Some(Ok(())) => Some(Error::Protocol("the call ended OK before the audio was sent".into())),
        Some(Err(e)) => Some(e),
        None => s.closed.clone().map(Error::Io),
    }
}

fn send_all(
    shared: &Shared,
    writer: &Mutex<TcpStream>,
    format: AudioFormat,
    packets: &[Vec<u8>],
    pace: Duration,
    drain: Duration,
) -> Result<(usize, usize), Error> {
    let begin = Instant::now();
    let mut total = 0;
    for (i, audio) in packets.iter().enumerate() {
        // Real time: packet `i` goes out when `i` packets' worth of audio has played.
        let due = begin + pace * i as u32;
        if let Some(wait) = due.checked_duration_since(Instant::now()) {
            // The call may end (refused, say) while we wait.
            let s = shared.lock();
            let (mut s, _) =
                shared.wake.wait_timeout_while(s, wait, |s| s.done.is_none() && s.closed.is_none()).unwrap_or_else(|e| e.into_inner());
            if let Some(e) = ended(&mut s) {
                return Err(e);
            }
        }
        let packet = AudioPacket { format: (i == 0).then_some(format), timestamp_us: unix_micros(), audio: audio.clone() };
        let message = frame_message(&packet.encode());
        send_data(shared, writer, &message)?;
        total += audio.len();
    }
    write(writer, &h2::frame(h2::DATA, h2::END_STREAM, STREAM, &[]))?;
    // The server lets what it queued play out before it answers.
    let deadline = Instant::now() + drain + pace;
    let mut s = shared.lock();
    loop {
        match s.done.take() {
            Some(Ok(())) => return Ok((packets.len(), total)),
            Some(Err(e)) => return Err(e),
            None => {}
        }
        if let Some(m) = &s.closed {
            return Err(Error::Io(m.clone()));
        }
        let left = deadline.checked_duration_since(Instant::now()).ok_or_else(|| Error::Io("no answer after the last packet".into()))?;
        s = shared.wake.wait_timeout(s, left).unwrap_or_else(|e| e.into_inner()).0;
    }
}

/// One gRPC message as DATA frames, each within the peer's frame size and flow-control windows.
fn send_data(shared: &Shared, writer: &Mutex<TcpStream>, message: &[u8]) -> Result<(), Error> {
    let mut rest = message;
    while !rest.is_empty() {
        let n = {
            let s = shared.lock();
            let (mut s, timeout) = shared
                .wake
                .wait_timeout_while(s, IO, |s| s.done.is_none() && s.closed.is_none() && s.conn_window.min(s.stream_window) <= 0)
                .unwrap_or_else(|e| e.into_inner());
            if let Some(e) = ended(&mut s) {
                return Err(e);
            }
            if timeout.timed_out() {
                return Err(Error::Io("the emulator gave no flow-control credit".into()));
            }
            let n = rest.len().min(s.max_frame).min(s.conn_window.min(s.stream_window) as usize);
            s.conn_window -= n as i64;
            s.stream_window -= n as i64;
            n
        };
        write(writer, &h2::frame(h2::DATA, 0, STREAM, &rest[..n]))?;
        rest = &rest[n..];
    }
    Ok(())
}

fn unix_micros() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_micros() as u64)
}

/// Reads the server's frames until the call ends or the connection does.
fn read_loop(mut socket: TcpStream, shared: &Shared, writer: &Mutex<TcpStream>) {
    let outcome = read_frames(&mut socket, shared, writer);
    let mut s = shared.lock();
    if s.done.is_none() {
        s.closed = Some(match outcome {
            Err(Error::Io(m)) | Err(Error::Protocol(m)) => m,
            _ => "the connection closed before the call ended".into(),
        });
    }
    shared.wake.notify_all();
}

fn read_frames(socket: &mut TcpStream, shared: &Shared, writer: &Mutex<TcpStream>) -> Result<(), Error> {
    let mut decoder = hpack::Decoder::new(4096);
    let mut block: Vec<u8> = Vec::new();
    loop {
        let mut head = [0u8; 9];
        socket.read_exact(&mut head).map_err(io)?;
        let h = h2::Header::parse(&head);
        if h.len > 1 << 20 {
            return Err(Error::Protocol(format!("a {} byte frame", h.len)));
        }
        let mut payload = vec![0u8; h.len];
        socket.read_exact(&mut payload).map_err(io)?;
        match h.kind {
            h2::SETTINGS if !h.has(h2::ACK) => {
                let list = h2::parse_settings(&payload).ok_or_else(|| Error::Protocol("a malformed SETTINGS".into()))?;
                {
                    let mut s = shared.lock();
                    for (id, v) in list {
                        match id {
                            h2::SETTINGS_INITIAL_WINDOW_SIZE => {
                                // A change applies to the open stream (RFC 9113 §6.9.2).
                                s.stream_window += i64::from(v) - s.initial;
                                s.initial = i64::from(v);
                            }
                            h2::SETTINGS_MAX_FRAME_SIZE => s.max_frame = (v as usize).clamp(h2::DEFAULT_MAX_FRAME, 1 << 24),
                            _ => {}
                        }
                    }
                    shared.wake.notify_all();
                }
                write(writer, &h2::frame(h2::SETTINGS, h2::ACK, 0, &[]))?;
            }
            h2::PING if !h.has(h2::ACK) => write(writer, &h2::frame(h2::PING, h2::ACK, 0, &payload))?,
            h2::WINDOW_UPDATE => {
                let inc = payload.get(..4).map_or(0, |b| i64::from(u32::from_be_bytes([b[0], b[1], b[2], b[3]]) & 0x7fff_ffff));
                let mut s = shared.lock();
                if h.stream == 0 {
                    s.conn_window += inc;
                } else if h.stream == STREAM {
                    s.stream_window += inc;
                }
                shared.wake.notify_all();
            }
            h2::HEADERS | h2::CONTINUATION if h.stream == STREAM => {
                let range = if h.kind == h2::HEADERS {
                    h2::unpad(&h, &payload).ok_or_else(|| Error::Protocol("bad padding".into()))?
                } else {
                    0..payload.len()
                };
                block.extend_from_slice(&payload[range]);
                if h.has(h2::END_HEADERS) {
                    let fields = decoder.decode(&std::mem::take(&mut block)).map_err(|e| Error::Protocol(format!("headers: {e:?}")))?;
                    if let Some(result) = call_status(&fields) {
                        let mut s = shared.lock();
                        s.done = Some(result);
                        shared.wake.notify_all();
                        return Ok(());
                    }
                }
            }
            h2::RST_STREAM if h.stream == STREAM => {
                let code = payload.get(..4).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                return Err(Error::Io(format!("the emulator reset the call (HTTP/2 error {code})")));
            }
            h2::GOAWAY => {
                let code = payload.get(4..8).map_or(0, |b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]));
                return Err(Error::Io(format!("the emulator closed the connection (HTTP/2 error {code})")));
            }
            _ => {}
        }
    }
}

/// The result a header block carries, if it is the call's trailers (or a trailers-only answer).
fn call_status(fields: &[(String, String)]) -> Option<Result<(), Error>> {
    let get = |name: &str| fields.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str());
    let Some(code) = get("grpc-status") else {
        // Response headers: only a non-200 HTTP status is an answer.
        return get(":status").filter(|s| *s != "200").map(|s| Err(Error::Protocol(format!("HTTP status {s}"))));
    };
    let code: u32 = code.parse().unwrap_or(status::INTERNAL);
    Some(if code == status::OK { Ok(()) } else { Err(Error::Status { code, message: percent_decode(get("grpc-message").unwrap_or("")) }) })
}

/// A `grpc-message` value with its `%XX` escapes decoded.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = |c: u8| (c as char).to_digit(16);
        match (b[i], b.get(i + 1).and_then(|&c| hex(c)), b.get(i + 2).and_then(|&c| hex(c))) {
            (b'%', Some(hi), Some(lo)) => {
                out.push((hi * 16 + lo) as u8);
                i += 3;
            }
            (c, ..) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use emu_proto::grpc::{self, Deframer};
    use std::net::TcpListener;

    /// What the fake server saw.
    struct Seen {
        headers: Vec<(String, String)>,
        packets: Vec<AudioPacket>,
        half_closed: bool,
    }

    /// A server built from the same pieces as `emu`'s: it answers the call with `code` and
    /// `message` once the client half-closes, or on the first message when `early`.
    fn fake(code: u32, message: &'static str, early: bool) -> (u16, std::thread::JoinHandle<Seen>) {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            s.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
            let mut preface = [0u8; 24];
            s.read_exact(&mut preface).unwrap();
            assert_eq!(&preface, h2::PREFACE);
            s.write_all(&h2::settings(&[])).unwrap();
            let (mut dec, mut deframer) = (hpack::Decoder::new(4096), Deframer::with_max(1 << 20));
            let mut seen = Seen { headers: Vec::new(), packets: Vec::new(), half_closed: false };
            let mut answered = false;
            loop {
                let mut head = [0u8; 9];
                if s.read_exact(&mut head).is_err() {
                    return seen;
                }
                let h = h2::Header::parse(&head);
                let mut p = vec![0u8; h.len];
                s.read_exact(&mut p).unwrap();
                match h.kind {
                    h2::HEADERS => {
                        seen.headers = dec.decode(&p).unwrap();
                        s.write_all(&h2::headers(1, &grpc::response_headers(), false, 16384)).unwrap();
                    }
                    h2::DATA => {
                        for m in deframer.push(&p).unwrap() {
                            seen.packets.push(AudioPacket::decode(&m).unwrap());
                        }
                        seen.half_closed |= h.has(h2::END_STREAM);
                        if !p.is_empty() {
                            // The client may have gone already, after an early answer.
                            let _ = s.write_all(&[h2::window_update(1, p.len() as u32), h2::window_update(0, p.len() as u32)].concat());
                        }
                    }
                    _ => {}
                }
                if !answered && (seen.half_closed || (early && !seen.packets.is_empty())) {
                    answered = true;
                    s.write_all(&h2::headers(1, &grpc::trailers(code, message, false), true, 16384)).unwrap();
                    if seen.half_closed {
                        // Closing with unread bytes would reset the connection under the trailers.
                        while s.read(&mut [0u8; 512]).is_ok_and(|n| n > 0) {}
                        return seen;
                    }
                }
            }
        });
        (port, handle)
    }

    fn tone(rate: u32, ms: u32) -> Vec<f32> {
        (0..rate * ms / 1000).map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / rate as f32).sin() * 0.5).collect()
    }

    fn header<'a>(seen: &'a Seen, name: &str) -> Option<&'a str> {
        seen.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }

    #[test]
    fn grpc_audio_tone_arrives_as_packets() {
        let (port, server) = fake(0, "", false);
        let samples = tone(16_000, 500);
        let started = Instant::now();
        let sent = inject_pcm(&Target { port, token: None }, 16_000, 1, &samples).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(450), "paced in real time, not sent at once");
        let seen = server.join().unwrap();
        assert!(seen.half_closed);
        assert_eq!(sent.packets, 25);
        assert_eq!(seen.packets.len(), 25);
        let format = AudioFormat { rate: 16_000, channels: 1, format: SampleFormat::S16, mode: Mode::Unspecified };
        assert_eq!(seen.packets[0].format, Some(format), "the first packet carries the format");
        assert!(seen.packets[1..].iter().all(|p| p.format.is_none() && p.timestamp_us > 0));
        let mut frames = Vec::new();
        for p in &seen.packets {
            audio::decode_samples(&format, &p.audio, &mut frames);
        }
        assert_eq!(frames.len(), samples.len());
        for (f, s) in frames.iter().zip(&samples) {
            assert!((f[0] - s).abs() < 1.0 / 16_000.0, "{f:?} vs {s}");
        }
        assert_eq!(sent.bytes, samples.len() * 2);
    }

    /// An emulator that takes the call and never answers, nor hangs up, fails the call at its deadline (#5045).
    #[test]
    fn grpc_audio_gives_up_on_an_emulator_that_never_answers() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let target = Target { port: listener.local_addr().unwrap().port(), token: None };
        let format = AudioFormat { rate: 8_000, channels: 1, format: SampleFormat::S16, mode: Mode::Unspecified };
        let call = std::thread::spawn(move || run(&target, format, &[vec![0; 320]], PACKET, Duration::from_millis(300)));
        let (_silent, _) = listener.accept().unwrap();
        let started = Instant::now();
        while !call.is_finished() {
            assert!(started.elapsed() < Duration::from_secs(5), "the call outlives its deadline");
            std::thread::sleep(Duration::from_millis(5));
        }
        let e = call.join().unwrap().unwrap_err();
        assert!(matches!(&e, Error::Io(m) if m.contains("no answer")), "{e}");
    }

    #[test]
    fn grpc_audio_request_has_path_te_and_token() {
        let (port, server) = fake(0, "", false);
        inject_pcm(&Target { port, token: Some("s3cret".into()) }, 8_000, 1, &tone(8_000, 20)).unwrap();
        let seen = server.join().unwrap();
        assert_eq!(header(&seen, ":path"), Some("/android.emulation.control.EmulatorController/injectAudio"));
        assert_eq!(header(&seen, ":method"), Some("POST"));
        assert_eq!(header(&seen, "te"), Some("trailers"));
        assert_eq!(header(&seen, "content-type"), Some("application/grpc"));
        assert_eq!(header(&seen, "authorization"), Some("Bearer s3cret"));

        let (port, server) = fake(0, "", false);
        inject_pcm(&Target { port, token: None }, 8_000, 1, &tone(8_000, 20)).unwrap();
        assert_eq!(header(&server.join().unwrap(), "authorization"), None, "no token, no header");
    }

    #[test]
    fn grpc_audio_stereo_wav_is_read_and_sent() {
        let (port, server) = fake(0, "", false);
        let mut wav = Vec::new();
        let data: Vec<u8> = (0..16_000 / 50).flat_map(|i: i16| [i, -i]).flat_map(i16::to_le_bytes).collect();
        wav.extend(b"RIFF");
        wav.extend((36 + data.len() as u32).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        for v in [1u16, 2] {
            wav.extend(v.to_le_bytes());
        }
        wav.extend(16_000u32.to_le_bytes());
        wav.extend((16_000u32 * 4).to_le_bytes());
        wav.extend(4u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((data.len() as u32).to_le_bytes());
        wav.extend(&data);
        inject_wav(&Target { port, token: None }, &wav).unwrap();
        let seen = server.join().unwrap();
        assert_eq!(seen.packets[0].format.map(|f| (f.rate, f.channels)), Some((16_000, 2)));
        assert_eq!(seen.packets.iter().map(|p| p.audio.len()).sum::<usize>(), data.len());
    }

    #[test]
    fn grpc_audio_rate_below_minimum_is_refused_before_connecting() {
        // Port 1 has no listener: reaching it would be an Io error, not Refused.
        let target = Target { port: 1, token: None };
        let e = inject_pcm(&target, MIN_RATE - 1, 1, &[0.0; 80]).unwrap_err();
        assert!(matches!(&e, Error::Refused(m) if m.contains("7999")), "{e}");
        assert!(matches!(inject_pcm(&target, MAX_RATE + 1, 1, &[0.0; 80]), Err(Error::Refused(_))));
        assert!(matches!(inject_pcm(&target, 16_000, 3, &[0.0; 80]), Err(Error::Refused(_))));
        assert!(matches!(inject_pcm(&target, 16_000, 1, &[]), Err(Error::Refused(_))));
        assert!(matches!(inject_wav(&target, b"not a wav"), Err(Error::Refused(_))));
        assert!(matches!(inject_pcm(&target, 16_000, 1, &[0.0; 80]), Err(Error::Io(_))), "a valid input does connect");
    }

    #[test]
    fn grpc_audio_invalid_argument_trailer_is_an_error_with_its_message() {
        let (port, server) = fake(status::INVALID_ARGUMENT, "sampling rate 7 Hz is not in range", false);
        let e = inject_pcm(&Target { port, token: None }, 8_000, 1, &tone(8_000, 40)).unwrap_err();
        assert_eq!(e, Error::Status { code: 3, message: "sampling rate 7 Hz is not in range".into() });
        assert_eq!(e.to_string(), "injectAudio: INVALID_ARGUMENT (3): sampling rate 7 Hz is not in range");
        server.join().unwrap();
    }

    #[test]
    fn grpc_audio_early_refusal_stops_the_stream() {
        let (port, server) = fake(status::UNAUTHENTICATED, "a valid token is required", true);
        let started = Instant::now();
        let e = inject_pcm(&Target { port, token: None }, 8_000, 1, &tone(8_000, 2_000)).unwrap_err();
        assert!(matches!(e, Error::Status { code: 16, .. }), "{e}");
        assert!(started.elapsed() < Duration::from_millis(1_000), "stopped well before 2 s of audio");
        server.join().unwrap();
    }

    #[test]
    fn grpc_audio_advertisement_gives_port_and_token() {
        let text = "port.serial=5554\ngrpc.port=8554\ngrpc.token=abc\n";
        assert_eq!(Target::from_advertisement(text), Some(Target { port: 8554, token: Some("abc".into()) }));
        assert_eq!(Target::from_advertisement("grpc.port=8760\n"), Some(Target { port: 8760, token: None }));
        assert_eq!(Target::from_advertisement("port.serial=5554\n"), None);
        assert_eq!(Target::from_advertisement("grpc.port=0\n"), None);
    }

    #[test]
    fn grpc_audio_messages_are_percent_decoded() {
        assert_eq!(percent_decode("rate%20is%25 bad"), "rate is% bad");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(Error::code_name(3), "INVALID_ARGUMENT");
    }
}
