//! virtio mac80211_hwsim (virtio id 29): the guest's Wi-Fi radio, and the access point it
//! hears (`crate::net::wifi`), as stock's `virtio-wifi` device (#836).
//!
//! Two queues: the guest transmits on the first (one hwsim netlink message per buffer, the
//! buffer longer than the message) and posts buffers for what it receives on the second. The
//! device has no features of its own (event-idx is the ring's) and no config space. The AP's Ethernet side is a
//! [`Backend`], the second NAT; the worker beacons every 100 TU once the guest has a radio, and
//! sleeps otherwise.
use std::collections::VecDeque;
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

use super::net::{Backend, RxReady};
use super::queue::{Chain, Queue};
use super::{Activation, Doorbell, ID_WIFI, Interrupt, VirtioDevice, queue_bit};
use crate::net::wifi::{Wifi as Ap, ap::BEACON_TU};

const TXQ: usize = 0;
const RXQ: usize = 1;
/// The longest message taken from the guest: a frame of at most 2304 bytes and its attributes,
/// in a buffer that may be several pages.
const MAX_MSG: usize = 65_536;
/// Messages held for the guest while it has no rx buffer: the NAT's frames and beacons wait (or
/// are skipped) past this.
const RX_BACKLOG: usize = 64;
/// Past this the oldest held messages drop, transmit statuses included (the guest's driver then
/// drops the frames waiting for them, as its own queue would).
const RX_HARD_CAP: usize = 1024;

/// The NAT and the AP: the device's while no worker runs, the worker's while one does.
type Parts = (Box<dyn Backend>, Ap);

pub struct Wifi {
    parts: Option<Parts>,
    /// Both queues' and the backend's.
    bell: Arc<Doorbell>,
    worker: Option<JoinHandle<Parts>>,
}

impl Wifi {
    pub fn new(backend: Box<dyn Backend>) -> Wifi {
        Wifi { parts: Some((backend, Ap::default())), bell: Arc::default(), worker: None }
    }

    fn stop_worker(&mut self) {
        if let Some(handle) = self.worker.take() {
            self.bell.stop();
            if let Ok(p) = handle.join() {
                self.parts = Some(p);
            }
            self.bell.restart();
        }
    }
}

impl Drop for Wifi {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl VirtioDevice for Wifi {
    fn device_id(&self) -> u32 {
        ID_WIFI
    }
    fn features(&self) -> u64 {
        super::mmio::F_RING_EVENT_IDX
    }
    fn num_queues(&self) -> usize {
        2
    }
    fn read_config(&self, _offset: u64, data: &mut [u8]) {
        data.fill(0);
    }
    fn activate(&mut self, act: Activation) -> Result<(), String> {
        let txq = act.queues.get(TXQ).copied().flatten().ok_or("wifi tx queue not enabled")?;
        let rxq = act.queues.get(RXQ).copied().flatten().ok_or("wifi rx queue not enabled")?;
        self.stop_worker();
        let (mut backend, mut ap) = self.parts.take().ok_or("wifi backend lost")?;
        ap.reset();
        backend.attach(RxReady::new(self.bell.clone()));
        let event_idx = act.features & super::mmio::F_RING_EVENT_IDX != 0;
        let mut w = Worker {
            mem: act.mem,
            irq: act.irq,
            txq: Queue::new(txq, event_idx),
            rxq: Queue::new(rxq, event_idx),
            backend,
            ap,
            pending: VecDeque::new(),
            tx_chain: Chain::default(),
            tx_buf: Vec::new(),
            to_guest: Vec::new(),
            to_lan: Vec::new(),
            irq_due: 0,
            dropped: 0,
            start: Instant::now(),
            next_beacon: None,
        };
        let b = self.bell.clone();
        let handle = std::thread::Builder::new()
            .name("virtio-wifi".into())
            .spawn(move || {
                crate::device_thread();
                loop {
                    let woke = match w.next_beacon {
                        Some(at) => b.wait_timeout(at.saturating_duration_since(Instant::now())),
                        None => b.wait().then_some(true),
                    };
                    if woke.is_none() {
                        break;
                    }
                    // No frame the guest sends may end Wi-Fi for the rest of the run: the parsers
                    // index nothing unchecked, and a panic anyway costs the pass, not the worker.
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.pass())).is_err() {
                        eprintln!("emu: virtio-wifi: a pass panicked; continuing");
                    }
                }
                (w.backend, w.ap)
            })
            .map_err(|e| e.to_string())?;
        self.worker = Some(handle);
        Ok(())
    }
    fn notify(&mut self, _queue: u16) {
        if self.worker.is_some() {
            self.bell.ring();
        }
    }
    fn doorbell(&self, _queue: u16) -> Option<Arc<Doorbell>> {
        Some(self.bell.clone())
    }
    fn reset(&mut self) {
        self.stop_worker();
    }
}

fn beacon_interval() -> Duration {
    Duration::from_micros(u64::from(BEACON_TU) * 1024)
}

struct Worker {
    mem: Arc<GuestRam>,
    irq: Arc<Interrupt>,
    txq: Queue,
    rxq: Queue,
    backend: Box<dyn Backend>,
    ap: Ap,
    /// Messages for the guest waiting for an rx buffer.
    pending: VecDeque<Vec<u8>>,
    tx_chain: Chain,
    tx_buf: Vec<u8>,
    to_guest: Vec<Vec<u8>>,
    to_lan: Vec<Vec<u8>>,
    irq_due: u64,
    /// Messages dropped for being larger than the guest's rx buffer.
    dropped: u64,
    /// The AP's clock (its TSF) counts from here.
    start: Instant,
    next_beacon: Option<Instant>,
}

impl Worker {
    fn tsf(&self) -> u64 {
        self.start.elapsed().as_micros() as u64
    }

    fn hold(&mut self, msg: Vec<u8>) {
        if self.pending.len() >= RX_HARD_CAP {
            self.pending.pop_front();
        }
        self.pending.push_back(msg);
    }

    /// One wakeup: what the guest sent, a beacon if one is due, then the NAT's frames while
    /// there is room for them.
    fn pass(&mut self) {
        self.drain_tx();
        if self.ap.has_radio() {
            let now = Instant::now();
            let due = *self.next_beacon.get_or_insert(now);
            if now >= due {
                if self.pending.len() < RX_BACKLOG
                    && let Some(b) = self.ap.beacon(self.tsf())
                {
                    self.hold(b);
                }
                // On schedule, unless the worker fell more than an interval behind.
                let next = due + beacon_interval();
                self.next_beacon = Some(if next > now { next } else { now + beacon_interval() });
            }
        } else {
            self.next_beacon = None;
        }
        loop {
            let mut drained = false;
            while self.pending.len() < RX_BACKLOG {
                match self.backend.receive() {
                    Some(f) => {
                        if let Some(m) = self.ap.from_lan(&f) {
                            self.pending.push_back(m);
                        }
                    }
                    None => {
                        drained = true;
                        break;
                    }
                }
            }
            self.fill_rx();
            if !self.pending.is_empty() || drained {
                break;
            }
        }
        self.irq.raise_queues(std::mem::take(&mut self.irq_due));
    }

    fn drain_tx(&mut self) {
        let mut used = false;
        loop {
            match self.txq.pop_draining(&self.mem, &mut self.tx_chain) {
                Ok(true) => {}
                Ok(false) => break,
                Err(e) => {
                    eprintln!("emu: virtio-wifi tx: {e}");
                    break;
                }
            }
            match self.tx_chain.read_all_into(&self.mem, MAX_MSG, &mut self.tx_buf) {
                Ok(()) => {
                    let tsf = self.tsf();
                    self.ap.from_guest(&self.tx_buf, tsf, &mut self.to_guest, &mut self.to_lan);
                }
                Err(e) => eprintln!("emu: virtio-wifi tx: {e}"),
            }
            if let Err(e) = self.txq.add_used(&self.mem, self.tx_chain.head, 0) {
                eprintln!("emu: virtio-wifi tx: {e}");
            }
            for f in self.to_lan.drain(..) {
                self.backend.transmit(&f);
            }
            for m in std::mem::take(&mut self.to_guest) {
                self.hold(m);
            }
            used = true;
        }
        if used && self.txq.should_notify(&self.mem) {
            self.irq_due |= queue_bit(TXQ);
        }
    }

    /// Puts held messages in rx buffers until either runs out, asking for the guest's refill
    /// kick only while starved (as virtio-net's rx does).
    fn fill_rx(&mut self) {
        let mut used = false;
        while let Some(msg) = self.pending.front() {
            self.rxq.disable_notify(&self.mem);
            let chain = loop {
                match self.rxq.pop(&self.mem) {
                    Ok(Some(c)) => break Some(c),
                    Ok(None) if self.rxq.enable_notify(&self.mem) => self.rxq.disable_notify(&self.mem),
                    Ok(None) => break None,
                    Err(e) => {
                        eprintln!("emu: virtio-wifi rx: {e}");
                        self.rxq.enable_notify(&self.mem);
                        break None;
                    }
                }
            };
            let Some(chain) = chain else { break };
            let room: usize = chain.writable().map(|d| d.len as usize).sum();
            // One that doesn't fit is dropped (and counted) rather than cut short, which the driver
            // would reject, or completed empty: the buffer stays for the next message.
            if room < msg.len() {
                self.rxq.unpop();
                self.pending.pop_front();
                self.dropped += 1;
                continue;
            }
            let written = chain.write_all(&self.mem, msg).unwrap_or(0);
            if let Err(e) = self.rxq.add_used(&self.mem, chain.head, written) {
                eprintln!("emu: virtio-wifi rx: {e}");
            }
            self.pending.pop_front();
            used = true;
        }
        if used && self.rxq.should_notify(&self.mem) {
            self.irq_due |= queue_bit(RXQ);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;
    use crate::bus::MmioDevice;
    use crate::irq::TestLine;
    use crate::net::wifi::ap::tests::{assoc, auth, data_from_sta, probe};
    use crate::net::wifi::{ap, hwsim};
    use crate::ram_reports::Reports;
    use crate::virtio::mmio::{F_RING_EVENT_IDX, F_VERSION_1, MmioTransport};
    use crate::virtio::queue::tests::{Driver, RAM_BASE};

    const RING: u16 = 16;
    const RADIO: [u8; 6] = ap::tests::STA;

    #[derive(Default)]
    struct Lan {
        sent: Vec<Vec<u8>>,
        inbound: VecDeque<Vec<u8>>,
        ready: Option<RxReady>,
    }

    struct TestLan(Arc<Mutex<Lan>>);

    impl Backend for TestLan {
        fn attach(&mut self, ready: RxReady) {
            self.0.lock().expect("lan").ready = Some(ready);
        }
        fn transmit(&mut self, frame: &[u8]) {
            self.0.lock().expect("lan").sent.push(frame.to_vec());
        }
        fn receive(&mut self) -> Option<Vec<u8>> {
            self.0.lock().expect("lan").inbound.pop_front()
        }
    }

    struct Guest {
        mem: Arc<GuestRam>,
        dev: Wifi,
        lan: Arc<Mutex<Lan>>,
        tx: Driver,
        rx: Driver,
        posted: u16,
        sent: u16,
        seen: u16,
    }

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let start = Instant::now();
        while !done() {
            assert!(start.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    impl Guest {
        fn new() -> Guest {
            let lan = Arc::new(Mutex::new(Lan::default()));
            let mut g = Guest {
                mem: Arc::new(GuestRam::new(RAM_BASE, 0x20_0000).expect("ram")),
                dev: Wifi::new(Box::new(TestLan(lan.clone()))),
                lan,
                tx: Driver::at(RAM_BASE + 0x1000, RING),
                rx: Driver::at(RAM_BASE + 0x4000, RING),
                posted: 0,
                sent: 0,
                seen: 0,
            };
            let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
            let queues = vec![Some(g.tx.cfg), Some(g.rx.cfg)];
            g.dev.activate(Activation { mem: g.mem.clone(), irq, queues, features: F_RING_EVENT_IDX | F_VERSION_1 }).expect("activate");
            for _ in 0..RING {
                g.post_rx();
            }
            g
        }

        fn rx_buf(i: u16) -> u64 {
            RAM_BASE + 0x10_000 + u64::from(i % RING) * 0x1000
        }

        /// Posts a page for the device to write a message into, as the driver's `fill_vq` does.
        fn post_rx(&mut self) {
            let old = self.rx.avail_idx();
            self.rx.push(&self.mem, &[(Self::rx_buf(self.posted), 0x1000, true)]);
            self.posted += 1;
            if self.rx.needs_kick(&self.mem, old, true) {
                self.dev.notify(RXQ as u16);
            }
        }

        /// The radio transmits `frame`: one message in a buffer longer than it.
        fn send(&mut self, frame: &[u8], flags: u32) {
            let msg = hwsim::tests::guest_frame(RADIO, frame, flags, u64::from(self.sent), ap::FREQ);
            let at = RAM_BASE + 0x100_000 + u64::from(self.sent % RING) * 0x1000;
            self.mem.write(at, &msg).expect("msg");
            let old = self.tx.avail_idx();
            self.tx.push(&self.mem, &[(at, msg.len() as u32, false)]);
            self.sent += 1;
            if self.tx.needs_kick(&self.mem, old, true) {
                self.dev.notify(TXQ as u16);
            }
        }

        /// The next message the device wrote, reposting its buffer: (command, attributes).
        fn next(&mut self) -> (u8, Vec<(u16, Vec<u8>)>) {
            wait_for("a message for the guest", || self.rx.used_idx(&self.mem) != self.seen);
            let (id, len) = self.rx.used(&self.mem, self.seen % RING);
            let mut b = vec![0u8; len as usize];
            self.mem.read(Self::rx_buf(id as u16), &mut b).expect("rx");
            self.seen = self.seen.wrapping_add(1);
            self.post_rx();
            hwsim::tests::read(&b)
        }

        /// The next frame for the radio, skipping statuses and beacons.
        fn next_frame(&mut self) -> Vec<u8> {
            loop {
                let (cmd, a) = self.next();
                if cmd == hwsim::CMD_FRAME {
                    let f = hwsim::tests::attr(&a, 3).expect("frame").to_vec();
                    if f[0] != 0x80 {
                        return f;
                    }
                }
            }
        }
    }

    #[test]
    fn the_slot_identifies_as_hwsim_with_two_queues_and_only_ring_features() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x4000).expect("ram"));
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let t = MmioTransport::new(Some(Box::new(Wifi::new(Box::new(super::super::net::LinkOnly)))), irq, mem);
        let r32 = |offset: u64| {
            let mut b = [0u8; 4];
            t.read(offset, &mut b);
            u32::from_le_bytes(b)
        };
        assert_eq!(r32(0x008), 29);
        t.write(0x014, &0u32.to_le_bytes());
        assert_eq!(r32(0x010), F_RING_EVENT_IDX as u32);
        for (q, present) in [(0u32, true), (1, true), (2, false)] {
            t.write(0x030, &q.to_le_bytes());
            assert_eq!(r32(0x034) != 0, present, "queue {q}");
        }
    }

    #[test]
    fn the_guest_associates_beacons_arrive_and_frames_cross_to_the_lan_and_back() {
        let mut g = Guest::new();
        g.send(&probe(ap::SSID), hwsim::TX_CTL_NO_ACK);
        let (cmd, _) = g.next();
        assert_eq!(cmd, hwsim::CMD_TX_INFO_FRAME, "the status comes first");
        assert_eq!(g.next_frame()[0], 0x50, "probe response");
        // With a radio known, beacons follow on their own, the worker otherwise idle.
        let t = Instant::now();
        loop {
            let (cmd, a) = g.next();
            if cmd == hwsim::CMD_FRAME && hwsim::tests::attr(&a, 3).expect("frame")[0] == 0x80 {
                break;
            }
            assert!(t.elapsed() < Duration::from_secs(5), "no beacon");
        }
        g.send(&auth(0), 0);
        assert_eq!(g.next_frame()[0], 0xb0);
        g.send(&assoc(ap::SSID), 0);
        assert_eq!(g.next_frame()[0], 0x10);
        g.send(&data_from_sta(crate::net::GATEWAY_MAC, 0x0806, b"who-has"), 0);
        wait_for("the frame on the LAN", || !g.lan.lock().expect("lan").sent.is_empty());
        assert_eq!(&g.lan.lock().expect("lan").sent[0][14..], b"who-has");
        let ready = {
            let mut lan = g.lan.lock().expect("lan");
            let mut f = RADIO.to_vec();
            f.extend_from_slice(&crate::net::GATEWAY_MAC);
            f.extend_from_slice(b"\x08\x06is-at");
            lan.inbound.push_back(f);
            lan.ready.clone().expect("attached")
        };
        ready.ring();
        let f = g.next_frame();
        assert_eq!((f[0], &f[f.len() - 5..]), (0x08, &b"is-at"[..]));
    }

    #[test]
    fn a_message_larger_than_the_rx_buffer_is_dropped_and_the_buffer_kept() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x20_0000).expect("ram"));
        let (tx, mut rx) = (Driver::at(RAM_BASE + 0x1000, RING), Driver::at(RAM_BASE + 0x4000, RING));
        rx.push(&mem, &[(RAM_BASE + 0x10_000, 16, true)]);
        let lan = Arc::new(Mutex::new(Lan::default()));
        let mut w = Worker {
            mem: mem.clone(),
            irq: Arc::new(Interrupt::new(Arc::new(TestLine::default()))),
            txq: Queue::new(tx.cfg, true),
            rxq: Queue::new(rx.cfg, true),
            backend: Box::new(TestLan(lan)),
            ap: Ap::default(),
            pending: VecDeque::new(),
            tx_chain: Chain::default(),
            tx_buf: Vec::new(),
            to_guest: Vec::new(),
            to_lan: Vec::new(),
            irq_due: 0,
            dropped: 0,
            start: Instant::now(),
            next_beacon: None,
        };
        w.pending.push_back(vec![7; 64]);
        w.pending.push_back(vec![8; 10]);
        let reports = Reports::watch(&mem, &[rx.used_idx_at()]);
        w.fill_rx();
        reports.completed(1, &[RAM_BASE + 0x10_000]);
        assert_eq!((w.dropped, w.pending.len()), (1, 0), "the big one dropped, the small one delivered");
        assert_eq!(rx.used_idx(&mem), 1);
        assert_eq!(rx.used(&mem, 0).1, 10, "only the one that fit completed the buffer");
    }

    #[test]
    fn reset_hands_back_the_backend_and_the_ap_forgets_the_radio() {
        let mut g = Guest::new();
        g.send(&probe(b""), hwsim::TX_CTL_NO_ACK);
        g.next_frame();
        g.dev.reset();
        let (_, ap) = g.dev.parts.as_ref().expect("handed back");
        assert!(ap.has_radio(), "kept until the next activation resets it");
        g.dev.notify(TXQ as u16); // nothing to wake
    }
}
