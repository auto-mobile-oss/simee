//! The native adb transport (#2237): simee speaks the adb protocol to the guest's adbd itself, over
//! emu's adb port (the console port + 1), with no `adb` binary and no adb server on the path.
//!
//! emu's bridge (`emu-vmm`'s `pipe/adb.rs`) makes every TCP client of that port its own vsock
//! connection to adbd, so simee's connections sit beside a running adb server's and neither
//! disturbs the other: `adb devices` keeps listing the device.
//!
//! One operation is one stream on one connection. A connection that ends its stream cleanly is
//! kept for the next operation on the same port (a handshake costs an RSA signature and two round
//! trips); one that fails or runs out of time is dropped. Everything the wire carries is
//! `emu_proto::adb_wire`'s; this file is the sockets and the deadlines.

use std::collections::HashMap;
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use emu_proto::adb_wire::{
    self as wire, Decoder, Device, Event, Handshake, Message, ShellOutput, ShellPacket, ShellReader, Step, Stream, sync,
};

use sim_core::error_detail::coded;

use super::key::AdbKey;
use super::{AdbOps, OpError, Ran};

#[path = "tunnel.rs"]
mod tunnel;

/// What a call says whose time ran out before adbd took it: it may not have begun.
pub const OPEN_TIMED_OUT: &str = "timed out waiting for adbd";

/// How long connecting and the handshake may take before simee gives up on this way to the device.
const HANDSHAKE: Duration = Duration::from_secs(3);
/// Idle connections kept per port and kind.
const POOLED: usize = 4;
/// How an open's error ends when adbd refused the service (for a socket: nothing listens on it).
const REFUSED: &str = "adbd refused the service";
/// What a [`NativeAdb::exchange`] error says when the connection ended under an open stream
/// (the device hung up the whole connection) rather than timing out or the device closing the
/// stream: the request may or may not have reached the guest.
pub const DROPPED: &str = "the connection dropped before the reply ended";

/// Whether a read or write error is the peer hanging up the connection.
pub(crate) fn dropped(e: &std::io::Error) -> bool {
    matches!(e.kind(), ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe)
}

/// adb over a direct connection to one device's adbd.
#[derive(Clone, Debug)]
pub struct NativeAdb {
    pub addr: SocketAddr,
    /// The device's serial, for messages.
    pub serial: String,
    /// Whether a caller may take this transport's [`OpError::NotRun`] as "use the adb binary"
    /// instead. Without that the device is offered the key when it refuses the signature (adb's
    /// own behavior, which shows the device's user a prompt).
    pub fallback: bool,
    /// The host key; `None` is the one in `key_dir`. Loaded (or made) only when the device asks
    /// for a signature, so a refused connect or an unsecured adbd never touches it.
    pub key: Option<Arc<AdbKey>>,
    /// Where the host key lives when `key` is `None`; `None` is the user's ([`AdbKey::host`]).
    pub key_dir: Option<PathBuf>,
}

/// What a connection carries, which decides the payload its `CNXN` offers. Kept connections are
/// kept by kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    /// Commands and guest sockets, whose replies must survive a guest short of memory, as a
    /// restarting framework's is ([`wire::SMALL_PAYLOAD`], #4276).
    Calls,
    /// Files and streams (`sync:`, `exec:`, an APK install).
    Bulk,
}

impl Kind {
    fn max_payload(self) -> u32 {
        match self {
            Kind::Calls => wire::SMALL_PAYLOAD,
            Kind::Bulk => wire::MAX_PAYLOAD,
        }
    }
}

/// A connection that finished its handshake.
struct Conn {
    tcp: TcpStream,
    kind: Kind,
    dec: Decoder,
    device: Device,
}

/// Kept connections, by port and kind.
type Pool = HashMap<(SocketAddr, Kind), Vec<Conn>>;

static POOL: Mutex<Option<Pool>> = Mutex::new(None);
static NEXT_LOCAL: AtomicU64 = AtomicU64::new(1);

fn next_local() -> u32 {
    // Ids only need to differ among one connection's streams, late `CLSE`s included.
    (NEXT_LOCAL.fetch_add(1, Ordering::Relaxed) % u64::from(u32::MAX - 1)) as u32 + 1
}

/// Why a read or a write stopped.
enum IoStop {
    Timeout,
    Io(std::io::Error),
    Wire(wire::WireError),
}

impl IoStop {
    fn text(&self) -> String {
        match self {
            IoStop::Timeout => "timed out".into(),
            IoStop::Io(e) => e.to_string(),
            IoStop::Wire(e) => e.to_string(),
        }
    }
}

impl Conn {
    /// `msg`, written by `deadline`: a peer that stops reading stalls a write once its buffers
    /// fill, and that must end at the caller's deadline like a read does.
    fn send(&mut self, msg: &Message, deadline: Instant) -> Result<(), IoStop> {
        // `write_all` in pieces, so the timeout shrinks with the deadline across a long write.
        let bytes = msg.encode();
        let mut sent = 0;
        while sent < bytes.len() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(IoStop::Timeout);
            }
            self.tcp.set_write_timeout(Some(left)).map_err(IoStop::Io)?;
            match self.tcp.write(&bytes[sent..]) {
                Ok(0) => return Err(IoStop::Io(ErrorKind::WriteZero.into())),
                Ok(n) => sent += n,
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(IoStop::Timeout),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(IoStop::Io(e)),
            }
        }
        Ok(())
    }

    /// The next message, by `deadline`.
    fn recv(&mut self, deadline: Instant) -> Result<Message, IoStop> {
        let mut buf = [0u8; 64 * 1024];
        loop {
            if let Some(m) = self.dec.message().map_err(IoStop::Wire)? {
                return Ok(m);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(IoStop::Timeout);
            }
            self.tcp.set_read_timeout(Some(left)).map_err(IoStop::Io)?;
            match self.tcp.read(&mut buf) {
                Ok(0) => return Err(IoStop::Io(ErrorKind::UnexpectedEof.into())),
                Ok(n) => self.dec.feed(&buf[..n]),
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => return Err(IoStop::Timeout),
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                Err(e) => return Err(IoStop::Io(e)),
            }
        }
    }
}

/// One open stream and the connection it runs on.
struct Chan {
    conn: Conn,
    stream: Stream,
    deadline: Instant,
    /// Device bytes that arrived while a write waited for its `OKAY`.
    early: Vec<u8>,
}

impl Chan {
    /// Device bytes, acknowledged; `None` once the device closed the stream.
    fn read(&mut self) -> Result<Option<Vec<u8>>, IoStop> {
        if !self.early.is_empty() {
            return Ok(Some(std::mem::take(&mut self.early)));
        }
        if self.stream.closed {
            return Ok(None);
        }
        loop {
            let msg = self.conn.recv(self.deadline)?;
            match self.stream.on(msg).map_err(IoStop::Wire)? {
                Event::Data { bytes, ack } => {
                    self.conn.send(&ack, self.deadline)?;
                    return Ok(Some(bytes));
                }
                Event::Closed => return Ok(None),
                Event::Opened | Event::Writable | Event::Other => {}
            }
        }
    }

    /// Writes `bytes` in the device's payload size, each write after the last one's `OKAY`.
    /// False when the device closed the stream first.
    fn write(&mut self, bytes: &[u8]) -> Result<bool, IoStop> {
        // adbd holds both directions to the smaller of the two `CNXN`s' payloads.
        let max = (self.conn.device.max_payload.clamp(wire::MAX_PAYLOAD_V1, self.conn.kind.max_payload())) as usize;
        for chunk in bytes.chunks(max) {
            let msg = self.stream.write(chunk).map_err(IoStop::Wire)?;
            self.conn.send(&msg, self.deadline)?;
            while self.stream.unacked {
                let msg = self.conn.recv(self.deadline)?;
                match self.stream.on(msg).map_err(IoStop::Wire)? {
                    Event::Data { bytes, ack } => {
                        self.conn.send(&ack, self.deadline)?;
                        self.early.extend_from_slice(&bytes);
                    }
                    Event::Closed => return Ok(false),
                    Event::Opened | Event::Writable | Event::Other => {}
                }
            }
        }
        Ok(true)
    }
}

/// How long adbd has to answer a stream's close.
const CLOSE_ANSWER: Duration = Duration::from_secs(2);

impl NativeAdb {
    /// adb at 127.0.0.1:`port` (emu's adb port), for the device `serial`.
    pub fn new(port: u16, serial: &str, fallback: bool) -> NativeAdb {
        NativeAdb { addr: SocketAddr::from((Ipv4Addr::LOCALHOST, port)), serial: serial.into(), fallback, key: None, key_dir: None }
    }

    fn what(&self, op: &str) -> String {
        format!("adb -s {} {op}", self.serial)
    }

    fn key(&self) -> Result<Arc<AdbKey>, String> {
        match &self.key {
            Some(k) => Ok(k.clone()),
            None => match &self.key_dir {
                Some(dir) => AdbKey::host_in(dir),
                None => AdbKey::host(),
            },
        }
    }

    /// A new connection through its handshake, by `deadline`.
    fn connect(&self, kind: Kind, deadline: Instant) -> Result<Conn, OpError> {
        let not_run = |why: String| OpError::NotRun(format!("adb at {}: {why}", self.addr));
        let deadline = deadline.min(Instant::now() + HANDSHAKE);
        let left = deadline.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let tcp = TcpStream::connect_timeout(&self.addr, left)
            .map_err(|e| OpError::NotRun(coded("control_connection_lost", format!("adb at {}: {e}", self.addr))))?;
        let _ = tcp.set_nodelay(true);
        // Not checked during the handshake: our `CNXN` already told the device it may skip them, and
        // adbd does from its first `AUTH` on (with sums zero). Its `CNXN` says whether it's older.
        let mut conn = Conn { tcp, kind, dec: Decoder::default(), device: placeholder() };
        let mut hs = Handshake::offering(kind.max_payload());
        conn.send(&hs.start(), deadline).map_err(|e| not_run(e.text()))?;
        // The key is read (or made) only once the device asks for a signature.
        let mut key: Option<Arc<AdbKey>> = None;
        loop {
            let msg = conn.recv(deadline).map_err(|e| not_run(format!("no handshake ({})", e.text())))?;
            if msg.command == wire::A_AUTH && key.is_none() {
                key = Some(self.key().map_err(not_run)?);
            }
            let mut signed: Result<(), String> = Ok(());
            let mut sign = |token: &[u8]| match key.as_ref().map(|k| k.sign(token)) {
                Some(Ok(sig)) => sig,
                Some(Err(e)) => {
                    signed = Err(e);
                    Vec::new()
                }
                None => {
                    signed = Err("no host key".into());
                    Vec::new()
                }
            };
            let public = key.as_ref().map_or("", |k| k.public_line());
            let step = hs.on(msg, &mut sign, public, !self.fallback).map_err(|e| not_run(e.to_string()))?;
            signed.map_err(not_run)?;
            match step {
                Step::Send(m) => conn.send(&m, deadline).map_err(|e| not_run(e.text()))?,
                Step::Online(device) => {
                    conn.dec.check = device.checks_sums();
                    conn.dec.max_payload = wire::MAX_PAYLOAD.max(device.max_payload);
                    conn.device = device;
                    return Ok(conn);
                }
            }
        }
    }

    fn take_pooled(&self, kind: Kind) -> Option<Conn> {
        POOL.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(HashMap::new).get_mut(&(self.addr, kind))?.pop()
    }

    fn give_back(&self, conn: Conn) {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let idle = pool.get_or_insert_with(HashMap::new).entry((self.addr, conn.kind)).or_default();
        if idle.len() < POOLED {
            idle.push(conn);
        }
    }

    /// A connection: a pooled one, else a new one (always a new one when `fresh`).
    fn conn(&self, kind: Kind, deadline: Instant, fresh: bool) -> Result<(Conn, bool), OpError> {
        match if fresh { None } else { self.take_pooled(kind) } {
            Some(c) => Ok((c, true)),
            None => self.connect(kind, deadline).map(|c| (c, false)),
        }
    }

    /// Drops every kept connection to this port: one found dead means the device restarted adbd,
    /// and the others are as dead.
    fn drop_pooled(&self) {
        let mut pool = POOL.lock().unwrap_or_else(|e| e.into_inner());
        let pool = pool.get_or_insert_with(HashMap::new);
        for kind in [Kind::Calls, Kind::Bulk] {
            for c in pool.remove(&(self.addr, kind)).into_iter().flatten() {
                let _ = c.tcp.shutdown(Shutdown::Both);
            }
        }
    }

    /// Opens `service` (chosen once the device's features are known) by `deadline`. A pooled
    /// connection that turns out dead before the device answered the `OPEN` (adbd restarted, `adb
    /// root`) is replaced by a new one once: nothing ran on it.
    fn open(&self, kind: Kind, service: &dyn Fn(&Device) -> String, deadline: Instant, what: &str) -> Result<Chan, OpError> {
        let mut fresh = false;
        loop {
            let (mut conn, pooled) = self.conn(kind, deadline, fresh)?;
            let (mut stream, open) = Stream::open(next_local(), &service(&conn.device));
            let answered = conn.send(&open, deadline).and_then(|()| {
                loop {
                    let msg = conn.recv(deadline)?;
                    match stream.on(msg).map_err(IoStop::Wire)? {
                        Event::Opened => return Ok(true),
                        Event::Closed => return Ok(false),
                        _ => {}
                    }
                }
            });
            match answered {
                Ok(true) => return Ok(Chan { conn, stream, deadline, early: Vec::new() }),
                Ok(false) => {
                    self.give_back(conn);
                    return Err(OpError::NotRun(format!("`{what}`: {REFUSED}")));
                }
                Err(IoStop::Io(_)) if pooled && !fresh => {
                    // The retry is on a new connection, never on another kept one.
                    self.drop_pooled();
                    fresh = true;
                }
                Err(IoStop::Timeout) => return Err(OpError::Failed(format!("`{what}` {OPEN_TIMED_OUT}; stopped it"))),
                Err(e) => return Err(OpError::Failed(format!("`{what}`: {}", e.text()))),
            }
        }
    }

    /// Ends `chan`: a stream the device closed leaves its connection for the next call.
    fn finish(&self, chan: Chan) {
        if chan.stream.closed && chan.early.is_empty() {
            self.give_back(chan.conn);
        } else {
            let _ = chan.conn.tcp.shutdown(Shutdown::Both);
        }
    }

    fn failed(&self, what: &str, limit: Duration, e: IoStop) -> OpError {
        match e {
            IoStop::Timeout => OpError::Failed(format!("`{what}` timed out after {limit:?}; stopped it")),
            e => OpError::Failed(format!("`{what}`: {}", e.text())),
        }
    }

    /// `shell` with its streams and exit status (`shell,v2` where the device speaks it).
    pub fn shell_output(&self, command: &str, limit: Duration) -> Result<ShellOutput, OpError> {
        let what = self.what(&format!("shell {command}"));
        let deadline = Instant::now() + limit;
        let v2 = std::cell::Cell::new(false);
        let mut chan = self.open(
            Kind::Calls,
            &|d: &Device| {
                v2.set(d.has("shell_v2"));
                wire::shell_service(command, v2.get())
            },
            deadline,
            &what,
        )?;
        let mut out = ShellOutput::default();
        let mut reader = ShellReader::default();
        let read = (|| -> Result<(), IoStop> {
            if v2.get() {
                // Nothing goes to its input: say so, as adb does when its own stdin ends.
                chan.write(&ShellPacket::encode(wire::shell_id::CLOSE_STDIN, &[]))?;
            }
            while let Some(bytes) = chan.read()? {
                if v2.get() {
                    reader.feed(&bytes);
                    while let Some(p) = reader.packet() {
                        out.take(p);
                    }
                } else {
                    out.stdout.extend_from_slice(&bytes);
                }
            }
            Ok(())
        })();
        if let Err(e) = read {
            let _ = chan.conn.tcp.shutdown(Shutdown::Both);
            return Err(self.failed(&what, limit, e));
        }
        if !v2.get() {
            out.exit = Some(0);
        }
        self.finish(chan);
        Ok(out)
    }

    /// `shell` as [`crate::apps::capture`] runs the binary's (#2945), its errors naming `what`: at most `caps` bytes of
    /// stdout and of stderr, for at most `limit`. A stream that reaches its cap (`truncated`) or a
    /// command still running at `limit` (`timed_out`) drops the connection and is `stopped`, with
    /// what had arrived, not an error: the caller stops what may still run in the guest. Over the
    /// old `shell:` service everything is stdout and success is exit status 0.
    pub(crate) fn shell_capture(
        &self,
        command: &str,
        caps: [usize; 2],
        limit: Duration,
        what: &str,
    ) -> Result<crate::apps::Captured, OpError> {
        let deadline = Instant::now() + limit;
        let v2 = std::cell::Cell::new(false);
        let mut chan = self.open(
            Kind::Calls,
            &|d: &Device| {
                v2.set(d.has("shell_v2"));
                wire::shell_service(command, v2.get())
            },
            deadline,
            what,
        )?;
        let mut ran = crate::apps::Captured::default();
        let mut exit = None;
        // Keeps what fits of `bytes` under its cap; whether any didn't fit.
        let keep = |buf: &mut Vec<u8>, cap: usize, bytes: &[u8]| {
            let room = cap.saturating_sub(buf.len());
            buf.extend_from_slice(&bytes[..bytes.len().min(room)]);
            bytes.len() > room
        };
        let mut reader = ShellReader::default();
        let read = (|| -> Result<bool, IoStop> {
            if v2.get() {
                chan.write(&ShellPacket::encode(wire::shell_id::CLOSE_STDIN, &[]))?;
            }
            while let Some(bytes) = chan.read()? {
                if !v2.get() {
                    if keep(&mut ran.stdout, caps[0], &bytes) {
                        return Ok(true);
                    }
                    continue;
                }
                reader.feed(&bytes);
                while let Some(p) = reader.packet() {
                    let cut = match p.id {
                        wire::shell_id::STDOUT => keep(&mut ran.stdout, caps[0], &p.data),
                        wire::shell_id::STDERR => keep(&mut ran.stderr, caps[1], &p.data),
                        wire::shell_id::EXIT => {
                            exit = p.data.first().copied();
                            false
                        }
                        _ => false,
                    };
                    if cut {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })();
        match read {
            Ok(false) => {
                self.finish(chan);
                if v2.get() && exit.is_none() {
                    // adbd went away mid-command: what ran, and how it ended, are unknown.
                    return Err(OpError::Failed(format!("`{what}`: adbd closed the shell without an exit status")));
                }
                ran.code = if v2.get() { exit.map(i32::from) } else { Some(0) };
            }
            stopped => {
                let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                match stopped {
                    Ok(_) => ran.truncated = true,
                    Err(IoStop::Timeout) => ran.timed_out = true,
                    Err(e) => return Err(self.failed(what, limit, e)),
                }
                ran.stopped = true;
            }
        }
        Ok(ran)
    }

    /// `exec:`: the command's raw output, no shell protocol (what `adb exec-out` runs). Past
    /// `cap` bytes the stream is dropped and the call fails, so a command that prints more than
    /// was asked for never fills the host's memory.
    pub fn exec_out(&self, command: &str, cap: usize, limit: Duration) -> Result<Vec<u8>, OpError> {
        let what = self.what(&format!("exec-out {command}"));
        let deadline = Instant::now() + limit;
        let mut chan = self.open(Kind::Bulk, &|_: &Device| format!("exec:{command}"), deadline, &what)?;
        let mut out = Vec::new();
        loop {
            match chan.read() {
                Ok(Some(bytes)) => {
                    out.extend_from_slice(&bytes);
                    if out.len() > cap {
                        let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                        return Err(OpError::Failed(format!("`{what}` printed more than the {cap} bytes it was to read; stopped it")));
                    }
                }
                Ok(None) => break,
                Err(e) => {
                    let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                    return Err(self.failed(&what, limit, e));
                }
            }
        }
        self.finish(chan);
        Ok(out)
    }

    /// `exec:` with `bytes` as the command's input, then end of input (what `adb exec-in` runs).
    /// Neither the command's status nor its output comes back; a command that stopped reading
    /// early is no error here either.
    pub fn exec_in(&self, command: &str, bytes: &[u8], limit: Duration) -> Result<(), OpError> {
        // The command can hold a random name and quoting: only its verb goes into messages.
        let what = self.what("exec-in");
        let deadline = Instant::now() + limit;
        let mut chan = self.open(Kind::Bulk, &|_: &Device| format!("exec:{command}"), deadline, &what)?;
        let local = chan.stream.local;
        let sent = chan.write(bytes).and_then(|open| {
            if open {
                let close = chan.stream.close();
                chan.conn.send(&close, deadline)?;
                // adbd answers with its own close: dropping the connection sooner could lose the
                // last bytes. One that doesn't answer has had the time to read them.
                let answer = deadline.min(Instant::now() + CLOSE_ANSWER);
                loop {
                    match chan.conn.recv(answer) {
                        Ok(msg) if msg.command == wire::A_CLSE && msg.arg1 == local => break,
                        Ok(_) => {}
                        Err(_) => {
                            let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                            return Ok(false);
                        }
                    }
                }
            }
            Ok(true)
        });
        match sent {
            Ok(answered) => {
                chan.early.clear();
                if answered {
                    self.finish(chan);
                }
                Ok(())
            }
            Err(e) => {
                let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                Err(self.failed(&what, limit, e))
            }
        }
    }

    /// One exchange with a guest socket (a `localabstract:<name>` service): `request` written,
    /// then everything the guest sends until it closes the stream. `None` when adbd refused the
    /// service: nothing listens on that socket (no request reached the guest).
    pub fn exchange(&self, service: &str, request: &[u8], limit: Duration) -> Result<Option<Vec<u8>>, OpError> {
        let what = self.what(&format!("connect {service}"));
        let deadline = Instant::now() + limit;
        let mut chan = match self.open(Kind::Calls, &|_: &Device| service.to_owned(), deadline, &what) {
            Ok(chan) => chan,
            Err(OpError::NotRun(m)) if m.ends_with(REFUSED) => return Ok(None),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        let ran = (|| -> Result<(), IoStop> {
            chan.write(request)?;
            while let Some(bytes) = chan.read()? {
                out.extend_from_slice(&bytes);
            }
            Ok(())
        })();
        match ran {
            Ok(()) => {
                self.finish(chan);
                Ok(Some(out))
            }
            // The connection ended under the stream (adbd dropped the whole transport, #4276): the
            // guest may have taken the request, so only the caller knows whether it may be sent again.
            Err(IoStop::Io(e)) if dropped(&e) => {
                let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                Err(OpError::Failed(format!("`{what}`: {DROPPED} after {} bytes of the reply ({e})", out.len())))
            }
            Err(e) => {
                let _ = chan.conn.tcp.shutdown(Shutdown::Both);
                Err(self.failed(&what, limit, e))
            }
        }
    }

    /// Opens `sync:`.
    fn sync(&self, deadline: Instant, what: &str) -> Result<SyncChan, OpError> {
        Ok(SyncChan { chan: self.open(Kind::Bulk, &|_: &Device| "sync:".into(), deadline, what)?, reader: sync::Reader::default() })
    }

    /// `push`: `local` to `remote` (into it, when it is a directory), with the local file's mode
    /// and modification time.
    pub fn push_file(&self, local: &Path, remote: &str, limit: Duration) -> Result<Ran, OpError> {
        let what = self.what(&format!("push {} {remote}", local.display()));
        let meta = std::fs::metadata(local).map_err(|e| OpError::NotRun(format!("{}: {e}", local.display())))?;
        if !meta.is_file() {
            // A directory push is recursive: the adb binary's.
            return Err(OpError::NotRun(format!("{} isn't a file", local.display())));
        }
        let mut file = std::fs::File::open(local).map_err(|e| OpError::NotRun(format!("{}: {e}", local.display())))?;
        let deadline = Instant::now() + limit;
        let mut s = self.sync(deadline, &what)?;
        let ran = s.push(&mut file, &meta, local, remote);
        self.end_sync(s, ran, &what, limit)
    }

    /// `pull`: `remote` to `local` (into it, when it is a directory). Only files: a directory's
    /// pull is the adb binary's.
    pub fn pull_file(&self, remote: &str, local: &Path, limit: Duration) -> Result<Ran, OpError> {
        let what = self.what(&format!("pull {remote} {}", local.display()));
        let deadline = Instant::now() + limit;
        let mut s = self.sync(deadline, &what)?;
        let ran = s.pull(remote, local);
        self.end_sync(s, ran, &what, limit)
    }

    /// `QUIT`s a sync stream and keeps its connection when that ended cleanly.
    fn end_sync(&self, mut s: SyncChan, ran: Result<Ran, SyncStop>, what: &str, limit: Duration) -> Result<Ran, OpError> {
        match ran {
            Ok(ran) => {
                let quit = (|| -> Result<(), IoStop> {
                    if s.chan.write(&sync::quit())? {
                        while s.chan.read()?.is_some() {}
                    }
                    Ok(())
                })();
                match quit {
                    Ok(()) => self.finish(s.chan),
                    Err(_) => {
                        let _ = s.chan.conn.tcp.shutdown(Shutdown::Both);
                    }
                }
                Ok(ran)
            }
            Err(SyncStop::NotRun(why)) => {
                let _ = s.chan.conn.tcp.shutdown(Shutdown::Both);
                Err(OpError::NotRun(why))
            }
            Err(SyncStop::Io(e)) => {
                let _ = s.chan.conn.tcp.shutdown(Shutdown::Both);
                Err(self.failed(what, limit, e))
            }
        }
    }

    /// What the device said about itself, from a kept connection or a new one (kept afterwards).
    fn device(&self, deadline: Instant) -> Result<Device, OpError> {
        let (conn, _) = self.conn(Kind::Bulk, deadline, false)?;
        let device = conn.device.clone();
        self.give_back(conn);
        Ok(device)
    }

    /// `cmd package <args>` with `local` written to its input, then its output until it closes:
    /// `adb install`'s streamed install (#4387), with no scratch file on the device and no second
    /// copy of it there. `None` where the device has neither `abb_exec` nor `cmd`
    /// ([`wire::package_service`]). The output is the command's; neither service has an exit
    /// status, so `ok` says only that the stream ran to its end.
    pub fn package_stream(&self, args: &[String], local: &Path, limit: Duration) -> Result<Option<Ran>, OpError> {
        let what = self.what(&format!("exec-in cmd package {} < {}", args.join(" "), local.display()));
        let mut file = std::fs::File::open(local).map_err(|e| OpError::NotRun(format!("{}: {e}", local.display())))?;
        let deadline = Instant::now() + limit;
        let Some(service) = wire::package_service(&self.device(deadline)?, args) else {
            return Ok(None);
        };
        let mut chan = self.open(Kind::Bulk, &|_: &Device| service.clone(), deadline, &what)?;
        let mut out = Vec::new();
        let ran = (|| -> Result<(), IoStop> {
            // A payload at a time: `Chan::write` cuts it to the device's size.
            // At most the length stat'ed at open, which `-S` names: a file that grows mid-install
            // can't overrun the count, and one that shrinks is an error, not pm waiting out `limit`.
            let size = file.metadata().map_err(IoStop::Io)?.len();
            let mut file = (&mut file).take(size);
            let mut sent = 0u64;
            let mut buf = vec![0u8; wire::MAX_PAYLOAD as usize];
            loop {
                let n = match file.read(&mut buf) {
                    Ok(0) if sent < size => {
                        return Err(IoStop::Io(std::io::Error::new(
                            ErrorKind::UnexpectedEof,
                            format!("{} shrank while it was installed ({sent} of {size} bytes)", local.display()),
                        )));
                    }
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                    Err(e) => return Err(IoStop::Io(e)),
                };
                sent += n as u64;
                // Closed early: the command stopped reading (a refused install); its output says why.
                if !chan.write(&buf[..n])? {
                    break;
                }
            }
            while let Some(bytes) = chan.read()? {
                out.extend_from_slice(&bytes);
            }
            Ok(())
        })();
        if let Err(e) = ran {
            let _ = chan.conn.tcp.shutdown(Shutdown::Both);
            return Err(self.failed(&what, limit, e));
        }
        self.finish(chan);
        Ok(Some(Ran { ok: true, text: String::from_utf8_lossy(&out).into_owned() }))
    }

    /// `install -r`: the APK streamed into `cmd package install` where the device can take it
    /// ([`NativeAdb::package_stream`]), else pushed to a scratch file, `pm install -r`, the file removed.
    pub fn install_apk(&self, apk: &Path, limit: Duration) -> Result<Ran, OpError> {
        static N: AtomicU64 = AtomicU64::new(0);
        let deadline = Instant::now() + limit;
        let size = std::fs::metadata(apk).map_err(|e| OpError::NotRun(format!("{}: {e}", apk.display())))?.len();
        let args: Vec<String> = ["install", "-r", "-S"].into_iter().map(String::from).chain([size.to_string()]).collect();
        if let Some(ran) = self.package_stream(&args, apk, limit)? {
            // The stream has no exit status: pm's `Success` is the outcome, as for the adb binary.
            return Ok(Ran { ok: sim_guest::android_install::succeeded(&ran.text), text: ran.text });
        }
        let tmp = format!("/data/local/tmp/simee-install-{}-{}.apk", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
        // Best effort, and its failure never hides the operation's own result.
        let remove = || {
            let _ = self.shell_output(&format!("rm -f {tmp}"), HANDSHAKE);
        };
        let pushed = match self.push_file(apk, &tmp, limit) {
            Ok(p) => p,
            Err(e) => {
                // NotRun: nothing reached the device. Any other stop may have left the file.
                if !matches!(e, OpError::NotRun(_)) {
                    remove();
                }
                return Err(e);
            }
        };
        if !pushed.ok {
            remove();
            return Ok(pushed);
        }
        let left = |d: Instant| d.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        let installed = self.shell_output(&format!("pm install -r {tmp}"), left(deadline));
        remove();
        let out = installed.map_err(|e| match e {
            // The APK is on the device and pm may have run: no second try through the binary.
            OpError::NotRun(why) => OpError::Failed(why),
            e => e,
        })?;
        Ok(Ran::from_shell(&out))
    }
}

/// A `Device` before the handshake says what it is.
fn placeholder() -> Device {
    Device { version: wire::VERSION, max_payload: wire::MAX_PAYLOAD_V1, banner: String::new() }
}

enum SyncStop {
    /// Nothing changed on the device or the host: another transport may do it.
    NotRun(String),
    Io(IoStop),
}

impl From<IoStop> for SyncStop {
    fn from(e: IoStop) -> Self {
        SyncStop::Io(e)
    }
}

struct SyncChan {
    chan: Chan,
    reader: sync::Reader,
}

/// The last path component of a remote or local path.
fn base_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

impl SyncChan {
    /// The next reply; a stream that closed first is an I/O error.
    fn reply(&mut self) -> Result<sync::Reply, SyncStop> {
        loop {
            if let Some(r) = self.reader.reply().map_err(|e| SyncStop::Io(IoStop::Wire(e)))? {
                return Ok(r);
            }
            match self.chan.read()? {
                Some(bytes) => self.reader.feed(&bytes),
                None => return Err(SyncStop::Io(IoStop::Io(ErrorKind::UnexpectedEof.into()))),
            }
        }
    }

    fn send(&mut self, bytes: &[u8]) -> Result<(), SyncStop> {
        if self.chan.write(bytes)? {
            return Ok(());
        }
        // Closed while we wrote: a FAIL may have come first.
        match self.reply() {
            Ok(sync::Reply::Fail(m)) => Err(SyncStop::Io(IoStop::Wire(wire::WireError::Refused(m)))),
            _ => Err(SyncStop::Io(IoStop::Io(ErrorKind::UnexpectedEof.into()))),
        }
    }

    /// `STAT`: mode, or 0 when nothing is there.
    fn stat(&mut self, path: &str) -> Result<u32, SyncStop> {
        self.send(&sync::stat(path).map_err(|e| SyncStop::NotRun(e.to_string()))?)?;
        match self.reply()? {
            sync::Reply::Stat { mode, .. } => Ok(mode),
            other => Err(SyncStop::Io(IoStop::Wire(wire::WireError::Unexpected(format!("{other:?} for STAT"))))),
        }
    }

    fn push(&mut self, file: &mut std::fs::File, meta: &std::fs::Metadata, local: &Path, remote: &str) -> Result<Ran, SyncStop> {
        let mut target = remote.to_owned();
        if self.stat(remote)? & sync::S_IFMT == sync::S_IFDIR {
            let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            target = format!("{}/{name}", remote.trim_end_matches('/'));
        }
        let mode = {
            use sim_core::hostfs::PermissionsExt;
            match meta.permissions().mode() & 0o777 {
                0 => 0o644,
                m => m,
            }
        };
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        let mut batch = sync::send(&target, sync::S_IFREG | mode).map_err(|e| SyncStop::NotRun(e.to_string()))?;
        let mut buf = vec![0u8; sync::DATA_MAX];
        let mut sent = 0u64;
        loop {
            let n = match file.read(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == ErrorKind::Interrupted => continue,
                // The device has a partial file by now; nothing to fall back to.
                Err(e) => return Err(SyncStop::Io(IoStop::Io(e))),
            };
            if n == 0 {
                break;
            }
            batch.extend_from_slice(&sync::data(&buf[..n]));
            sent += n as u64;
            if batch.len() >= sync::DATA_MAX {
                self.send(&std::mem::take(&mut batch))?;
            }
        }
        batch.extend_from_slice(&sync::done(mtime));
        self.send(&batch)?;
        match self.reply()? {
            sync::Reply::Okay => Ok(Ran { ok: true, text: format!("{}: 1 file pushed, {sent} bytes\n", local.display()) }),
            sync::Reply::Fail(m) => {
                Ok(Ran { ok: false, text: format!("adb: error: failed to copy '{}' to '{target}': {m}\n", local.display()) })
            }
            other => Err(SyncStop::Io(IoStop::Wire(wire::WireError::Unexpected(format!("{other:?} after DONE"))))),
        }
    }

    fn pull(&mut self, remote: &str, local: &Path) -> Result<Ran, SyncStop> {
        let mode = self.stat(remote)?;
        if mode == 0 {
            return Ok(Ran { ok: false, text: format!("adb: error: remote object '{remote}' does not exist\n") });
        }
        if mode & sync::S_IFMT == sync::S_IFDIR {
            return Err(SyncStop::NotRun(format!("{remote} is a directory: simee's own adb pulls files")));
        }
        let target = if local.is_dir() { local.join(base_name(remote)) } else { local.to_owned() };
        let mut file = match std::fs::File::create(&target) {
            Ok(f) => f,
            Err(e) => return Ok(Ran { ok: false, text: format!("adb: error: cannot create '{}': {e}\n", target.display()) }),
        };
        let fail = |file: std::fs::File, target: &Path| {
            drop(file);
            let _ = std::fs::remove_file(target);
        };
        if let Err(e) = self.send(&sync::recv(remote).map_err(|e| SyncStop::NotRun(e.to_string()))?) {
            fail(file, &target);
            return Err(e);
        }
        let mut got = 0u64;
        loop {
            match self.reply() {
                Ok(sync::Reply::Data(bytes)) => {
                    got += bytes.len() as u64;
                    if let Err(e) = file.write_all(&bytes) {
                        fail(file, &target);
                        return Err(SyncStop::Io(IoStop::Io(e)));
                    }
                }
                Ok(sync::Reply::Done) => break,
                Ok(sync::Reply::Fail(m)) => {
                    fail(file, &target);
                    return Ok(Ran { ok: false, text: format!("adb: error: failed to copy '{remote}' to '{}': {m}\n", target.display()) });
                }
                Ok(other) => {
                    fail(file, &target);
                    return Err(SyncStop::Io(IoStop::Wire(wire::WireError::Unexpected(format!("{other:?} during RECV")))));
                }
                Err(e) => {
                    fail(file, &target);
                    return Err(e);
                }
            }
        }
        file.sync_all().map_err(|e| SyncStop::Io(IoStop::Io(e)))?;
        Ok(Ran { ok: true, text: format!("{remote}: 1 file pulled, {got} bytes\n") })
    }
}

impl AdbOps for NativeAdb {
    fn shell(&self, command: &str, limit: Duration) -> Result<Ran, OpError> {
        self.shell_output(command, limit).map(|o| Ran::from_shell(&o))
    }

    fn push(&self, local: &Path, remote: &str, limit: Duration) -> Result<Ran, OpError> {
        self.push_file(local, remote, limit)
    }

    fn pull(&self, remote: &str, local: &Path, limit: Duration) -> Result<Ran, OpError> {
        self.pull_file(remote, local, limit)
    }

    fn install(&self, apk: &Path, limit: Duration) -> Result<Ran, OpError> {
        self.install_apk(apk, limit)
    }

    fn package_stream(&self, args: &[String], local: &Path, limit: Duration) -> Result<Option<Ran>, OpError> {
        NativeAdb::package_stream(self, args, local, limit)
    }
}

#[cfg(test)]
#[path = "native_tests.rs"]
mod tests;
