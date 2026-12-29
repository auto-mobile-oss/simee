//! A guest socket as a host `TcpStream`, over simee's own adb client: what `adb forward` gives a
//! long-lived client (the UI server's), with no `adb` binary and no adb server (#4749).
//!
//! The caller holds one end of a loopback connection. Two threads carry its bytes to and from one
//! adb stream on a connection of its own, and end when either side closes.

use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_proto::adb_wire::{Device, Event, Message, Stream};

use super::super::OpError;
use super::{Chan, Conn, IoStop, Kind, NativeAdb, REFUSED, wire};
use crate::apps::Adb;

/// One read of the device's side; a stream may be silent for as long as it likes.
const SILENCE: Duration = Duration::from_secs(3600);
/// How long one message may take to be written to the device, and how long the next one waits for
/// the device to acknowledge it, before the tunnel gives up. A caller that writes must also read: the `OKAY`
/// comes behind the device's own bytes.
const SEND: Duration = Duration::from_secs(30);

/// The caller's end of a tunnel, and the threads that carry it.
type Carried = (TcpStream, [JoinHandle<()>; 2]);

/// What both threads write: the stream's state and the adb connection's sending side.
struct Side {
    stream: Stream,
    tcp: TcpStream,
}

struct Shared {
    side: Mutex<Side>,
    /// Told when the device took a write or closed the stream.
    moved: Condvar,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Side> {
        self.side.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Ends the tunnel for both threads.
    fn end(&self) {
        let mut side = self.lock();
        side.stream.closed = true;
        crate::end_connection(&side.tcp);
        self.moved.notify_all();
    }
}

impl Side {
    fn send(&mut self, m: &Message) -> std::io::Result<()> {
        self.tcp.write_all(&m.encode())
    }
}

/// Both ends of a fresh loopback connection: the caller's, and the tunnel's.
fn pair() -> std::io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let ours = TcpStream::connect(listener.local_addr()?)?;
    loop {
        let (theirs, from) = listener.accept()?;
        // Another program may have dialed the port in the moment it listened.
        if from == ours.local_addr()? {
            let _ = (ours.set_nodelay(true), theirs.set_nodelay(true));
            return Ok((ours, theirs));
        }
    }
}

impl NativeAdb {
    /// A connection to the guest socket `service` (`localabstract:<name>`), opened by `limit`.
    /// `None` when adbd refused it: nothing listens there. It closes when the caller drops the
    /// stream (every clone of it), the guest closes its end, or a write waits 30 seconds for the guest to
    /// acknowledge the last one.
    pub fn tunnel(&self, service: &str, limit: Duration) -> Result<Option<TcpStream>, OpError> {
        Ok(self.tunnel_threads(service, limit, SEND)?.map(|(ours, _)| ours))
    }

    /// [`NativeAdb::tunnel`] and the two threads that carry it, for the tests that watch them end;
    /// `taken` is how long the device may leave a write unacknowledged.
    pub(super) fn tunnel_threads(&self, service: &str, limit: Duration, taken: Duration) -> Result<Option<Carried>, OpError> {
        let what = self.what(&format!("connect {service}"));
        let failed = |e: std::io::Error| OpError::Failed(format!("`{what}`: {e}"));
        let chan = match self.open(Kind::Calls, &|_: &Device| service.to_owned(), Instant::now() + limit, &what) {
            Ok(chan) => chan,
            Err(OpError::NotRun(m)) if m.ends_with(REFUSED) => return Ok(None),
            Err(e) => return Err(e),
        };
        let Chan { conn, stream, .. } = chan;
        let max = conn.device.max_payload.clamp(wire::MAX_PAYLOAD_V1, conn.kind.max_payload()) as usize;
        let (ours, theirs) = pair().map_err(failed)?;
        let tcp = conn.tcp.try_clone().map_err(failed)?;
        // One timeout for the socket both threads write; the reader sets its own for reads.
        tcp.set_write_timeout(Some(SEND)).map_err(failed)?;
        let to_host = theirs.try_clone().map_err(failed)?;
        let shared = Arc::new(Shared { side: Mutex::new(Side { stream, tcp }), moved: Condvar::new() });
        let from_device = shared.clone();
        let spawn = |name: &str, run: Box<dyn FnOnce() + Send>| std::thread::Builder::new().name(name.into()).spawn(run);
        let inward = spawn("adb-tunnel-in", Box::new(move || device_to_host(conn, &from_device, to_host))).map_err(failed)?;
        let to_device = shared.clone();
        match spawn("adb-tunnel-out", Box::new(move || host_to_device(theirs, &to_device, max, taken))) {
            Ok(outward) => Ok(Some((ours, [inward, outward]))),
            Err(e) => {
                shared.end();
                Err(failed(e))
            }
        }
    }
}

impl Adb {
    /// A running stream of the device's (`localabstract:simee-ui`, `exec:logcat -v brief`) over
    /// simee's own client. `None` when this device has none or it couldn't reach adbd and may fall
    /// back: the caller then runs the binary.
    pub fn native_stream(&self, service: &str) -> Result<Option<TcpStream>, String> {
        let Some(native) = &self.native else { return Ok(None) };
        match native.tunnel(service, self.deadlines.query) {
            Ok(Some(stream)) => Ok(Some(stream)),
            Ok(None) => Err(format!("nothing answers `{service}` on {}", self.serial)),
            Err(OpError::NotRun(_)) if native.fallback => Ok(None),
            Err(e) => Err(e.message()),
        }
    }
}

/// The device's messages: its bytes to the host, each acknowledged once the host's side took it.
fn device_to_host(mut conn: Conn, shared: &Shared, mut host: TcpStream) {
    loop {
        let msg = match conn.recv(Instant::now() + SILENCE) {
            Ok(msg) => msg,
            Err(IoStop::Timeout) => continue,
            Err(_) => break,
        };
        let event = shared.lock().stream.on(msg);
        match event {
            Ok(Event::Data { bytes, ack }) => {
                if host.write_all(&bytes).is_err() || shared.lock().send(&ack).is_err() {
                    break;
                }
            }
            Ok(Event::Closed) | Err(_) => break,
            Ok(Event::Writable) => shared.moved.notify_all(),
            Ok(Event::Opened | Event::Other) => {}
        }
    }
    shared.end();
    // The other thread may be waiting for the caller's next bytes.
    crate::end_connection(&host);
}

/// The host's bytes to the device, each write after the last one's `OKAY`, which may take `taken`.
fn host_to_device(mut host: TcpStream, shared: &Shared, max: usize, taken: Duration) {
    let mut buf = vec![0u8; max];
    loop {
        let n = match host.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let mut side = shared.lock();
        // This thread isn't reading meanwhile, so it can't see the caller go: hence the limit.
        let waiting = |side: &mut Side| side.stream.unacked && !side.stream.closed;
        side = shared.moved.wait_timeout_while(side, taken, waiting).unwrap_or_else(PoisonError::into_inner).0;
        // A closed stream refuses the write, and so does one still waiting: either ends the tunnel too.
        let sent = side.stream.write(&buf[..n]).is_ok_and(|m| side.send(&m).is_ok());
        drop(side);
        if !sent {
            break;
        }
    }
    let mut side = shared.lock();
    if !side.stream.closed {
        let close = side.stream.close();
        let _ = side.send(&close);
    }
    drop(side);
    shared.end();
}
