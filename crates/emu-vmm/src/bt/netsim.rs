//! The `bluetooth` port bridged to a netsimd (#435): the guest's H4 goes to netsimd's packet
//! stream ([`sim_core::netsim`]) and rootcanal's events, ACL, SCO and ISO come back, so devices
//! on one netsimd discover, page and bond with each other as stock emulators on one host do.
//!
//! [`Link::connect`] joins before the machine starts (the caller falls back to the built-in
//! controller when nothing answers). After that the link keeps itself up: when netsimd goes away
//! the reader reconnects every [`RETRY`] and sends the device's init frame again (the guest's
//! stack times out on the commands it lost and restarts its controller, as it does on stock when
//! netsimd restarts). Packets the guest writes while it is down are dropped.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sim_core::netsim::{Deframer, frame};

use super::h4;
use crate::virtio::console::{PortBackend, PortHandle};

/// How long a connect may take: netsimd is on the host's loopback.
const CONNECT: Duration = Duration::from_secs(2);
/// How often a lost link tries netsimd again.
pub const RETRY: Duration = Duration::from_millis(500);
/// A write to netsimd that takes longer than this drops the link (it reconnects).
const WRITE: Duration = Duration::from_secs(2);

/// Something that hands the reader netsimd's bytes for the guest: the port's handle, or a test's.
pub trait Sink: Send + Sync {
    fn send(&self, data: Vec<u8>);

    /// The link joined netsimd again after losing it: a new device to netsimd, with nothing set.
    /// The guest needs no telling (its stack times out and restarts its controller).
    fn rejoined(&self) {}
}

impl Sink for PortHandle {
    fn send(&self, data: Vec<u8>) {
        PortHandle::send(self, data)
    }
}

/// One device's connection to a netsimd, shared by the port (writes) and its reader thread.
pub struct Link {
    addr: SocketAddr,
    /// The device's init frame, sent on every (re)connect.
    init: Vec<u8>,
    stream: Mutex<Option<TcpStream>>,
    sink: Mutex<Option<Arc<dyn Sink>>>,
    /// Whether the reader thread runs: there is exactly one per link, for the life of the process,
    /// however many machines (a guest reboot builds a new one) attach to it.
    reading: AtomicBool,
    stop: AtomicBool,
    /// Times the link was lost and joined again.
    pub reconnects: AtomicU64,
    /// Guest packets dropped while the link was down.
    pub dropped: AtomicU64,
}

impl Link {
    /// Connects to netsimd's packet stream at `addr` and sends `init` (`sim_core::netsim::init_frame`).
    pub fn connect(addr: SocketAddr, init: Vec<u8>) -> std::io::Result<Arc<Link>> {
        let s = open(addr, &init)?;
        Ok(Arc::new(Link {
            addr,
            init,
            stream: Mutex::new(Some(s)),
            sink: Mutex::new(None),
            reading: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            reconnects: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
        }))
    }

    /// Sends netsimd's packets to `sink` (the port's handle) from now on, starting the reader the
    /// first time. A guest reboot in the same process builds a new machine that attaches again:
    /// that only swaps the sink, since a second reader on the same connection would split its
    /// frames between two deframers.
    pub fn attach(self: &Arc<Link>, sink: Arc<dyn Sink>) {
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
        if self.reading.swap(true, Ordering::SeqCst) {
            return;
        }
        let link = self.clone();
        if std::thread::Builder::new().name("bt-netsim".into()).spawn(move || link.read_loop()).is_err() {
            self.reading.store(false, Ordering::SeqCst);
        }
    }

    /// The `bluetooth` port's backend for this link.
    pub fn port(self: &Arc<Link>) -> NetsimPort {
        NetsimPort { link: self.clone(), h4: h4::Parser::default() }
    }

    /// Whether the link is up now.
    pub fn connected(&self) -> bool {
        self.stream.lock().unwrap_or_else(|e| e.into_inner()).is_some()
    }

    /// Ends the reader, closes the connection (netsimd deletes the device) and lets go of the sink.
    pub fn close(&self) {
        self.stop.store(true, Ordering::SeqCst);
        self.hang_up();
        *self.sink.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }

    fn hang_up(&self) {
        if let Some(s) = self.stream.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = s.shutdown(std::net::Shutdown::Both);
        }
    }

    fn sink(&self) -> Option<Arc<dyn Sink>> {
        self.sink.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn send(&self, packet: &[u8]) {
        let mut guard = self.stream.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = guard.as_mut() else {
            self.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        };
        if s.write_all(&frame(packet)).is_err() {
            // The reader sees the close too and reconnects.
            let _ = s.shutdown(std::net::Shutdown::Both);
            *guard = None;
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn read_loop(&self) {
        let mut buf = vec![0u8; 16 << 10];
        while !self.stop.load(Ordering::SeqCst) {
            let reader = self.stream.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|s| s.try_clone().ok());
            let Some(mut reader) = reader else {
                std::thread::sleep(RETRY);
                if self.stop.load(Ordering::SeqCst) {
                    break;
                }
                if let Ok(s) = open(self.addr, &self.init) {
                    *self.stream.lock().unwrap_or_else(|e| e.into_inner()) = Some(s);
                    self.reconnects.fetch_add(1, Ordering::Relaxed);
                    eprintln!("emu: bluetooth: rejoined netsimd at {}", self.addr);
                    if let Some(sink) = self.sink() {
                        sink.rejoined();
                    }
                }
                continue;
            };
            let mut deframer = Deframer::default();
            loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => n,
                };
                let frames = match deframer.push(&buf[..n]) {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("emu: bluetooth: {e}; reconnecting");
                        break;
                    }
                };
                if let Some(sink) = self.sink() {
                    for f in frames {
                        sink.send(f);
                    }
                }
            }
            if self.stop.load(Ordering::SeqCst) {
                break;
            }
            eprintln!("emu: bluetooth: lost netsimd at {}; retrying every {} ms", self.addr, RETRY.as_millis());
            self.hang_up();
        }
        // `close` may have come while this was joining again.
        self.hang_up();
    }
}

fn open(addr: SocketAddr, init: &[u8]) -> std::io::Result<TcpStream> {
    let mut s = TcpStream::connect_timeout(&addr, CONNECT)?;
    s.set_nodelay(true)?;
    s.set_write_timeout(Some(WRITE))?;
    s.write_all(init)?;
    Ok(s)
}

/// The `bluetooth` port's backend on a [`Link`]: every whole H4 packet the guest writes goes to
/// netsimd as one frame; netsimd's packets come back through the port's handle (asynchronously),
/// so nothing is returned here.
pub struct NetsimPort {
    link: Arc<Link>,
    h4: h4::Parser,
}

impl PortBackend for NetsimPort {
    fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
        for p in self.h4.push(data) {
            self.link.send(&h4::frame(p.kind, &p.bytes));
        }
        Vec::new()
    }

    fn guest_open(&mut self, open: bool) -> Vec<u8> {
        if !open {
            self.h4.clear();
        }
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::mpsc::{Receiver, Sender, channel};

    struct Chan(Mutex<Sender<Vec<u8>>>);
    impl Sink for Chan {
        fn send(&self, data: Vec<u8>) {
            let _ = self.0.lock().expect("lock").send(data);
        }
    }

    fn sink() -> (Arc<dyn Sink>, Receiver<Vec<u8>>) {
        let (tx, rx) = channel();
        (Arc::new(Chan(Mutex::new(tx))), rx)
    }

    /// Reads `n` frames from a fake netsimd's side of a connection.
    fn frames(s: &mut TcpStream, n: usize) -> Vec<Vec<u8>> {
        s.set_read_timeout(Some(Duration::from_secs(5))).expect("test");
        let mut d = Deframer::default();
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        while out.len() < n {
            let k = s.read(&mut buf).expect("read");
            assert!(k > 0, "closed after {} of {n} frames", out.len());
            out.extend(d.push(&buf[..k]).expect("test"));
        }
        out
    }

    #[test]
    fn packets_cross_both_ways_and_nothing_is_dropped_before_the_first_command() {
        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let addr = server.local_addr().expect("test");
        let init = sim_core::netsim::init_frame(&sim_core::netsim::DeviceInfo { name: "a".into(), ..Default::default() });
        let link = Link::connect(addr, init.clone()).expect("test");
        let (mut peer, _) = server.accept().expect("test");
        let (sink, rx) = sink();
        link.attach(sink);
        let mut port = link.port();
        // Reset split across writes, then Read BD_ADDR and an ACL packet in one write.
        assert!(port.guest_data(&[1, 0x03]).is_empty());
        assert!(port.guest_data(&[0x0c, 0x00]).is_empty(), "replies come asynchronously");
        port.guest_data(&[1, 0x09, 0x10, 0x00, 2, 0x01, 0x00, 0x01, 0x00, 0xaa]);
        let got = frames(&mut peer, 4);
        assert_eq!(got[0], init[4..], "the init frame first");
        assert_eq!(got[1], [1, 0x03, 0x0c, 0x00]);
        assert_eq!(got[2], [1, 0x09, 0x10, 0x00]);
        assert_eq!(got[3], [2, 0x01, 0x00, 0x01, 0x00, 0xaa]);
        // netsimd's events reach the guest as H4, a frame split across writes included.
        let ev = frame(&[4, 0x0e, 0x04, 0x01, 0x03, 0x0c, 0x00]);
        peer.write_all(&ev[..5]).expect("test");
        peer.flush().expect("test");
        std::thread::sleep(Duration::from_millis(20));
        peer.write_all(&ev[5..]).expect("test");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("test"), [4, 0x0e, 0x04, 0x01, 0x03, 0x0c, 0x00]);
        assert_eq!(link.dropped.load(Ordering::Relaxed), 0);
        link.close();
    }

    #[test]
    fn the_link_rejoins_a_restarted_netsimd_with_its_init_frame() {
        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let addr = server.local_addr().expect("test");
        let link = Link::connect(addr, sim_core::netsim::frame(b"init")).expect("test");
        let (first, _) = server.accept().expect("test");
        let (sink, rx) = sink();
        link.attach(sink);
        // netsimd goes away: the connection closes.
        drop(first);
        let (mut second, _) = server.accept().expect("test");
        assert_eq!(frames(&mut second, 1), vec![b"init".to_vec()], "the init frame again");
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !link.connected() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(link.reconnects.load(Ordering::Relaxed) >= 1);
        let mut port = link.port();
        port.guest_data(&[1, 0x03, 0x0c, 0x00]);
        assert_eq!(frames(&mut second, 1), vec![vec![1, 0x03, 0x0c, 0x00]]);
        second.write_all(&frame(&[4, 0x0e, 0x04, 0x01, 0x03, 0x0c, 0x00])).expect("test");
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).expect("test")[0], 4);
        link.close();
    }

    /// A guest reboot attaches the link to the new machine's port: one reader still, so every
    /// frame arrives whole, and to the new sink only.
    #[test]
    fn attaching_again_swaps_the_sink_and_keeps_one_reader() {
        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let link = Link::connect(server.local_addr().expect("test"), frame(b"init")).expect("test");
        let (mut peer, _) = server.accept().expect("test");
        let (old, old_rx) = sink();
        link.attach(old);
        let (new, new_rx) = sink();
        link.attach(new);
        // Many frames, each written a byte at a time: two readers would each take some bytes.
        let packets: Vec<Vec<u8>> = (0u8..50).map(|i| vec![4, 0x0e, 0x04, 0x01, i, 0x0c, 0x00]).collect();
        for p in &packets {
            for b in frame(p) {
                peer.write_all(&[b]).expect("test");
            }
        }
        for p in &packets {
            assert_eq!(&new_rx.recv_timeout(Duration::from_secs(5)).expect("frame"), p);
        }
        assert!(old_rx.try_recv().is_err(), "the old machine's port gets nothing");
        assert_eq!(link.reconnects.load(Ordering::Relaxed), 0, "nothing split a frame and dropped the link");
        assert!(link.connected());
        link.close();
    }

    /// Closing the link ends its reader though netsimd keeps its end open and says nothing (#5045).
    #[test]
    fn closing_ends_the_reader_while_netsimd_stays() {
        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let link = Link::connect(server.local_addr().expect("test"), frame(b"init")).expect("test");
        let (mut peer, _) = server.accept().expect("test");
        let (sink, rx) = sink();
        link.attach(sink);
        // A packet that arrives says the reader runs; it goes straight back to its read.
        peer.write_all(&frame(&[4, 0x0e, 0x04, 0x01, 0x03, 0x0c, 0x00])).expect("test");
        rx.recv_timeout(Duration::from_secs(5)).expect("the reader runs");
        std::thread::sleep(Duration::from_millis(200));
        link.close();
        let closed = std::time::Instant::now();
        // The reader holds the only other handle.
        while Arc::strong_count(&link) > 1 {
            assert!(closed.elapsed() < Duration::from_secs(5), "the reader outlives the link");
            std::thread::sleep(Duration::from_millis(5));
        }
        drop(peer);
    }

    #[test]
    fn nothing_listening_is_an_error_the_caller_falls_back_on() {
        let addr = {
            let l = TcpListener::bind("127.0.0.1:0").expect("test");
            l.local_addr().expect("test")
        };
        assert!(Link::connect(addr, frame(b"init")).is_err());
    }

    #[test]
    fn packets_while_down_are_dropped_and_counted() {
        let server = TcpListener::bind("127.0.0.1:0").expect("test");
        let link = Link::connect(server.local_addr().expect("test"), frame(b"init")).expect("test");
        link.close();
        link.port().guest_data(&[1, 0x03, 0x0c, 0x00]);
        assert_eq!(link.dropped.load(Ordering::Relaxed), 1);
    }
}
