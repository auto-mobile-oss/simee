//! virtio-console with multiport: named byte-stream ports between guest services and the host.
//!
//! The guest's `qemu-props` walks `/sys/class/virtio-ports`, reads each port's name and sets
//! `vendor.qemu.vport.<name>=/dev/vportNpM`; HALs open their port by that property (the radio
//! HAL's `modem`, the GNSS HAL's `gnss`, ...). Unnamed ports are console ports: the guest makes
//! each one the next `/dev/hvcN` in port order (port 0 is `hvc0`; the next unnamed one `hvc1`,
//! where the ranchu images' `goldfish-logcat` writes `logcat -f /dev/hvc1`, as on stock's board).
//! A named port whose backend asks for it ([`PortBackend::console`]) is both: the guest publishes
//! its name and makes it the next `hvcN` (stock's `uwb` port, which the UWB HAL opens as
//! `/dev/hvc2`). The guest refuses to open a console port's `/dev/vportNpM`.
//!
//! Queues: port 0 rx/tx are 0/1, control rx/tx are 2/3, port n ≥ 1 uses 2n+2 / 2n+3. Control
//! messages are `{ id: u32, event: u16, value: u16 }` plus a payload for PORT_NAME. Handshake:
//! guest DEVICE_READY → host DEVICE_ADD per port → guest PORT_READY → host CONSOLE_PORT (console
//! ports) and PORT_NAME (named ports), in QEMU's order, then PORT_OPEN(1) since the host end is
//! always connected.
//! The guest reports its own opens with PORT_OPEN; data for a port the guest hasn't opened is
//! held until it does (the driver would discard it).
//!
//! A worker thread serves the ports, but output that only goes to a log ([`PortBackend::output_only`]:
//! the kernel's console, `logcat`) is taken on the vCPU that wrote it: Linux's `hvc` driver holds the
//! port's lock and spins until each write is used, and a boot writes tens of thousands of them. A log on a
//! plain port ([`LogPort`]) is the worker's: nothing waits for it.
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::mmio::F_RING_EVENT_IDX;
use super::queue::{Chain, Queue};
use super::{Activation, Interrupt, VirtioDevice, queue_bit};
use emu_hvf::GuestRam;

pub const ID_CONSOLE: u32 = 3;
const F_MULTIPORT: u64 = 1 << 1;

mod ctl {
    pub const DEVICE_READY: u16 = 0;
    pub const DEVICE_ADD: u16 = 1;
    pub const PORT_READY: u16 = 3;
    pub const CONSOLE_PORT: u16 = 4;
    pub const PORT_OPEN: u16 = 6;
    pub const PORT_NAME: u16 = 7;
}

/// The host end of one port.
pub trait PortBackend: Send {
    /// Bytes the guest wrote; returns bytes to send back.
    fn guest_data(&mut self, data: &[u8]) -> Vec<u8>;
    /// The guest opened (`true`) or closed the port; returns bytes to send once open.
    fn guest_open(&mut self, _open: bool) -> Vec<u8> {
        Vec::new()
    }
    /// For a named port: the guest should also make it a console port (`/dev/hvcN`), for a guest
    /// program that opens the tty rather than `/dev/vportNpM`. Unnamed ports always are.
    fn console(&self) -> bool {
        false
    }
    /// Whether [`PortBackend::guest_data`] neither blocks, nor answers, nor uses a [`PortHandle`]:
    /// the device then calls it on the vCPU that wrote, which waits for it.
    fn output_only(&self) -> bool {
        false
    }
}

/// Discards guest output (port 0 when nothing listens).
pub struct Sink;

impl PortBackend for Sink {
    fn guest_data(&mut self, _data: &[u8]) -> Vec<u8> {
        Vec::new()
    }
    fn output_only(&self) -> bool {
        true
    }
}

/// Writes guest output to a [`Spool`] (a log file, stdout), sending nothing back. The device
/// only queues it: a slow or stuck destination (a full pipe nobody reads) drops output instead of
/// stalling the vCPU that wrote it.
pub struct Writer(pub Spool);

impl PortBackend for Writer {
    fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
        self.0.send(data);
        Vec::new()
    }
    fn output_only(&self) -> bool {
        true
    }
}

/// [`Writer`] for a port that is no terminal ([`Console::with_log_port`]). The driver of those doesn't wait for its writes to
/// be used, so the worker takes them: the writing vCPU has only to tell it, and not even that while it is busy with the ones
/// before.
pub struct LogPort(pub Spool);

impl PortBackend for LogPort {
    fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
        self.0.send(data);
        Vec::new()
    }
}

/// A bounded queue in front of a writer, drained by its own thread. [`Spool::send`] never
/// blocks on the writer: when `depth` chunks are already waiting it drops the chunk and counts its
/// bytes; the writer notes the loss in the stream (`[emu: N bytes dropped ...]`) before the next
/// chunk it writes. Clones share the queue; the thread ends when every clone is gone.
///
/// A [`Tap`] ([`Spool::with_tap`], [`Spool::tap_only`]) reads every chunk on the sender's thread
/// before it's queued, so it never misses one however far the writer falls behind: for a reader
/// that must see each line (emu's watch for the guest's rotation) and is cheap enough to run
/// inline.
///
/// [`Spool::drain`] waits, up to a bound, for the writer to finish what's queued: a process that
/// ends with `_exit` loses whatever is still in the queue. A spool made [`Spool::drained_inline`]
/// doesn't wait on the writer thread getting turns (#1592, #1674): the drain writes the queue
/// itself, after at most the one chunk the writer thread is in.
#[derive(Clone)]
pub struct Spool {
    /// None with only a tap.
    queue: Option<Arc<Open>>,
    /// Bytes dropped so far.
    dropped: Arc<std::sync::atomic::AtomicU64>,
    tap: Option<Arc<std::sync::Mutex<Tap>>>,
    progress: Arc<Progress>,
    /// A drain may write queued chunks on its own thread ([`Spool::drained_inline`]).
    inline: bool,
}

/// How far a [`Spool`]'s writer has got: chunks queued, and chunks written (and flushed).
#[derive(Default)]
struct Progress {
    /// Changed only under [`SpoolQueue::chunks`]' lock, so a drain that reads it there counts
    /// exactly the chunks queued.
    queued: std::sync::atomic::AtomicU64,
    written: std::sync::Mutex<u64>,
    wrote: std::sync::Condvar,
}

/// What a [`Spool`]'s senders, its writer thread and a drain share.
struct SpoolQueue {
    chunks: std::sync::Mutex<Chunks>,
    /// A chunk was queued, or the queue closed.
    sent: std::sync::Condvar,
    depth: usize,
    /// Held while one chunk is taken from the queue and written, by the writer thread or by a
    /// drain, so chunks reach the output once each and in order.
    out: std::sync::Mutex<Box<dyn std::io::Write + Send>>,
    /// Dropped but not yet noted in the stream.
    unreported: std::sync::atomic::AtomicU64,
    /// [`Hooks::drain_waits`].
    drain_waits: Box<dyn Fn() + Send + Sync>,
}

#[derive(Default)]
struct Chunks {
    queued: VecDeque<Vec<u8>>,
    closed: bool,
    /// Inline drains under way: the writer thread takes no new chunk while there are any, so it
    /// can't take the output back between chunks ahead of a drain waiting for it (#1674).
    draining: usize,
}

/// An inline drain's announcement ([`Chunks::draining`]), withdrawn when the drain ends, however
/// it ends, so the writer thread goes on.
struct Draining<'a>(&'a SpoolQueue);

impl Drop for Draining<'_> {
    fn drop(&mut self) {
        lock(&self.0.chunks).draining -= 1;
        self.0.sent.notify_all();
    }
}

/// Where a test holds a [`Spool`]'s threads, as a host too loaded to give them a turn would.
#[derive(Default)]
struct Hooks {
    /// On the writer thread each time it has woken for a chunk, before it takes the output.
    stall: Option<Box<dyn FnMut() + Send>>,
    /// In an inline drain once the writer thread takes no new chunk, before the drain waits for
    /// the output.
    drain_waits: Option<Box<dyn Fn() + Send + Sync>>,
}

/// The senders' hold on a [`SpoolQueue`]: dropped with the last clone of the spool, which closes the
/// queue, so the writer thread ends once it has written what's left.
struct Open(Arc<SpoolQueue>);

impl Drop for Open {
    fn drop(&mut self) {
        lock(&self.0.chunks).closed = true;
        self.0.sent.notify_all();
    }
}

fn lock<T: ?Sized>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SpoolQueue {
    /// Takes the oldest chunk and writes it, through `out` (the queue's output, held by the
    /// caller); false when the queue is empty.
    fn write_next(&self, out: &mut dyn std::io::Write, progress: &Progress) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(chunk) = lock(&self.chunks).queued.pop_front() else { return false };
        let lost = self.unreported.swap(0, Relaxed);
        if lost > 0 {
            let _ = write!(out, "\n[emu: {lost} bytes dropped: this output fell behind]\n");
        }
        // A failed write (a full disk, a closed pipe) loses that chunk, nothing more.
        let _ = out.write_all(&chunk).and_then(|()| out.flush());
        *lock(&progress.written) += 1;
        progress.wrote.notify_all();
        true
    }
}

/// Reads a [`Spool`]'s chunks inline, as they're sent.
pub type Tap = Box<dyn FnMut(&[u8]) + Send>;

impl Spool {
    pub fn new(name: &str, out: Box<dyn std::io::Write + Send>, depth: usize) -> std::io::Result<Spool> {
        Spool::spawn(name, out, depth, Hooks::default())
    }

    /// [`Spool::new`] with a test's [`Hooks`].
    fn spawn(name: &str, out: Box<dyn std::io::Write + Send>, depth: usize, hooks: Hooks) -> std::io::Result<Spool> {
        let mut stall = hooks.stall.unwrap_or_else(|| Box::new(|| ()));
        let queue = Arc::new(SpoolQueue {
            chunks: Default::default(),
            sent: Default::default(),
            depth,
            out: std::sync::Mutex::new(out),
            unreported: Default::default(),
            drain_waits: hooks.drain_waits.unwrap_or_else(|| Box::new(|| ())),
        });
        let progress = Arc::new(Progress::default());
        let (writer, wrote) = (queue.clone(), progress.clone());
        std::thread::Builder::new().name(name.into()).spawn(move || {
            // Writes logcat to a file: nothing in the guest waits on it.
            emu_hvf::host::set_qos(emu_hvf::host::Qos::Utility);
            loop {
                {
                    let mut chunks = lock(&writer.chunks);
                    while chunks.queued.is_empty() || chunks.draining > 0 {
                        if chunks.closed && chunks.queued.is_empty() {
                            return;
                        }
                        chunks = writer.sent.wait(chunks).unwrap_or_else(|e| e.into_inner());
                    }
                }
                stall();
                // One chunk per hold, so a drain that started since waits for this one chunk at
                // most. Empty when a drain took it first.
                writer.write_next(&mut **lock(&writer.out), &wrote);
            }
        })?;
        Ok(Spool { queue: Some(Arc::new(Open(queue))), dropped: Default::default(), tap: None, progress, inline: false })
    }

    /// A [`Spool::drain`] writes the queued chunks itself, on the caller's thread: an exit's drain
    /// then never depends on a utility-priority thread getting turns on a loaded host (#1592). It
    /// stops the writer thread taking new chunks, waits for the one it may be writing (it holds
    /// the output, preempted or not: #1674), then writes the rest, so it catches up whatever its
    /// bound. Only for an output whose writes don't block for long (a regular file): to a pipe
    /// nobody reads, the drain would be stuck in the write.
    pub fn drained_inline(mut self) -> Spool {
        self.inline = true;
        self
    }

    /// Whether a drain may write the queue itself ([`Spool::drained_inline`]).
    pub fn drains_inline(&self) -> bool {
        self.inline
    }

    /// `tap` reads every chunk too, before it's queued.
    pub fn with_tap(mut self, tap: Tap) -> Spool {
        self.tap = Some(Arc::new(std::sync::Mutex::new(tap)));
        self
    }

    /// A spool with no writer: `tap` reads every chunk, and nothing is queued or dropped.
    pub fn tap_only(tap: Tap) -> Spool {
        Spool { queue: None, dropped: Default::default(), tap: None, progress: Default::default(), inline: false }.with_tap(tap)
    }

    /// Hands `data` to the tap, then queues it, or drops it when the queue is full.
    pub fn send(&self, data: &[u8]) {
        use std::sync::atomic::Ordering::Relaxed;
        if data.is_empty() {
            return;
        }
        if let Some(tap) = &self.tap {
            (lock(tap))(data);
        }
        let Some(Open(queue)) = self.queue.as_deref() else { return };
        let chunk = data.to_vec();
        let mut chunks = lock(&queue.chunks);
        if chunks.queued.len() < queue.depth {
            // Counted as it's queued, under the queue's lock: never behind the chunk the writer
            // holds (a `drain` covers it), and never ahead of the queue (a drain finds every
            // chunk it counted).
            self.progress.queued.fetch_add(1, Relaxed);
            chunks.queued.push_back(chunk);
            drop(chunks);
            queue.sent.notify_one();
        } else {
            drop(chunks);
            self.dropped.fetch_add(data.len() as u64, Relaxed);
            queue.unreported.fetch_add(data.len() as u64, Relaxed);
        }
    }

    /// Waits until every chunk queued before the call is written, or `bound` has passed, so a
    /// stuck writer (a pipe nobody reads) can't hold up the caller. Whether it caught up; a spool
    /// with only a tap always has. [`Spool::drained_inline`]: writes them itself, after at most
    /// the chunk the writer thread is in, and always catches up; `bound` doesn't apply.
    pub fn drain(&self, bound: std::time::Duration) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        let Some(Open(queue)) = self.queue.as_deref() else { return true };
        let caught_up = |target| *lock(&self.progress.written) >= target;
        if !self.inline {
            let target = {
                let _chunks = lock(&queue.chunks);
                self.progress.queued.load(Relaxed)
            };
            let written = lock(&self.progress.written);
            let (written, _) = self.progress.wrote.wait_timeout_while(written, bound, |w| *w < target).unwrap_or_else(|e| e.into_inner());
            return *written >= target;
        }
        let (target, _draining) = {
            let mut chunks = lock(&queue.chunks);
            chunks.draining += 1;
            (self.progress.queued.load(Relaxed), Draining(queue))
        };
        (queue.drain_waits)();
        // Held by the writer thread for the one chunk it took before the drain began, if any;
        // every other counted chunk is still queued, and the writer thread takes no more.
        let mut out = lock(&queue.out);
        while !caught_up(target) && queue.write_next(&mut **out, &self.progress) {}
        caught_up(target)
    }

    /// Bytes dropped so far because the writer fell behind.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }
}

pub struct PortSpec {
    /// Empty for a console port (`hvcN`); else the name the guest finds it by.
    pub name: String,
    pub backend: Box<dyn PortBackend>,
}

enum Msg {
    Kick,
    /// A vCPU took output: the guest's interrupt for it is due within [`OUTPUT_INTERRUPT`].
    Output,
    Host {
        port: u32,
        data: Vec<u8>,
    },
    Stop,
}

/// Pushes host-originated bytes to a port (unsolicited modem codes, GNSS sentences, ...).
#[derive(Clone)]
pub struct PortHandle {
    tx: Sender<Msg>,
    port: u32,
}

impl PortHandle {
    pub fn send(&self, data: Vec<u8>) {
        if !data.is_empty() {
            let _ = self.tx.send(Msg::Host { port: self.port, data });
        }
    }
}

/// The most buffers of output a vCPU takes itself before it leaves the rest to the worker thread: more
/// than a queue holds.
const INLINE_BUFFERS: usize = 256;

/// How long the interrupt for output a vCPU took may wait for more of it. Linux's `hvc` driver spins
/// until its write is used, so a line an interrupt is only cost: about 70,000 of them in a boot.
const OUTPUT_INTERRUPT: Duration = Duration::from_millis(1);

/// The most a backend's replies may leave queued for a guest that isn't reading them. A reply is
/// kept or dropped whole, so a framed protocol (H4, UCI) never loses half a message.
const REPLY_CAP: usize = 64 << 10;

/// Queues a backend's `reply` for the guest unless the port already holds [`REPLY_CAP`] bytes
/// (a guest that writes commands and never posts receive buffers); returns whether it was kept.
fn queue_reply(pending: &mut VecDeque<u8>, reply: Vec<u8>) -> bool {
    if pending.len() >= REPLY_CAP {
        return false;
    }
    pending.extend(reply);
    true
}

/// How the guest gets a port.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shown {
    /// As a console, by its name, or both ([`PortSpec`]).
    Spec,
    /// Neither: by its number only.
    Plain,
    /// Not at all: a number no port has.
    Not,
}

struct Port {
    name: String,
    backend: Box<dyn PortBackend>,
    shown: Shown,
    guest_open: bool,
    /// Bytes waiting for the guest to open the port or post receive buffers.
    pending: VecDeque<u8>,
}

pub struct Console {
    ports: Option<Vec<Port>>,
    nr_ports: u32,
    /// The transmit queues of the ports that only take output ([`PortBackend::output_only`]).
    output: Vec<usize>,
    tx: Sender<Msg>,
    rx: Option<Receiver<Msg>>,
    worker: Option<Running>,
}

/// The worker while the device runs: its thread, and its state, shared with the vCPUs that write output.
struct Running {
    state: Arc<Mutex<Worker>>,
    thread: JoinHandle<Receiver<Msg>>,
}

impl Console {
    /// `ports[0]` is the console port; the rest are named. Returns one handle per port.
    pub fn new(ports: Vec<PortSpec>) -> (Console, Vec<PortHandle>) {
        Console::with_log_port(ports, None)
    }

    /// [`Console::new`] with one more port, `log`'s, at its number, which has to be past `ports`: no console and without a
    /// name, for a guest program that is told `/dev/vportNp<number>`. The guest never hears of the numbers between.
    pub fn with_log_port(ports: Vec<PortSpec>, log: Option<(u32, LogPort)>) -> (Console, Vec<PortHandle>) {
        let (tx, rx) = channel();
        let handles = (0..ports.len() as u32).map(|port| PortHandle { tx: tx.clone(), port }).collect();
        let port = |name, backend, shown| Port { name, backend, shown, guest_open: false, pending: VecDeque::new() };
        let mut ports: Vec<Port> = ports.into_iter().map(|p| port(p.name, p.backend, Shown::Spec)).collect();
        if let Some((number, log)) = log {
            debug_assert!(number as usize >= ports.len(), "port {number} is taken");
            while ports.len() < number as usize {
                ports.push(port(String::new(), Box::new(Sink), Shown::Not));
            }
            ports.push(port(String::new(), Box::new(log), Shown::Plain));
        }
        let nr_ports = ports.len() as u32;
        let output =
            (0..nr_ports).zip(&ports).filter(|(_, p)| p.shown != Shown::Not && p.backend.output_only()).map(|(n, _)| tx_queue(n)).collect();
        (Console { ports: Some(ports), nr_ports, output, tx, rx: Some(rx), worker: None }, handles)
    }

    fn stop_worker(&mut self) {
        if let Some(Running { state, thread }) = self.worker.take() {
            let _ = self.tx.send(Msg::Stop);
            if let Ok(rx) = thread.join() {
                self.rx = Some(rx);
                self.ports = Some(std::mem::take(&mut lock(&state).ports));
            }
        }
    }
}

impl Drop for Console {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

impl VirtioDevice for Console {
    fn device_id(&self) -> u32 {
        ID_CONSOLE
    }
    /// Event-idx: transmit queues are drained with kicks off, and the guest kicks a receive
    /// queue only once the device has taken all its buffers.
    fn features(&self) -> u64 {
        F_MULTIPORT | F_RING_EVENT_IDX
    }
    fn num_queues(&self) -> usize {
        2 + 2 * self.nr_ports as usize
    }
    fn queue_max_size(&self) -> u16 {
        128
    }
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        // cols u16, rows u16, max_nr_ports u32, emerg_wr u32.
        let mut cfg = [0u8; 12];
        cfg[4..8].copy_from_slice(&self.nr_ports.to_le_bytes());
        for (i, b) in data.iter_mut().enumerate() {
            *b = cfg.get(offset as usize + i).copied().unwrap_or(0);
        }
    }
    fn activate(&mut self, act: Activation) -> Result<(), String> {
        self.stop_worker();
        let rx = self.rx.take().ok_or("console worker receiver missing")?;
        let mut ports = self.ports.take().ok_or("console ports missing")?;
        for p in &mut ports {
            p.guest_open = false;
            p.pending.clear();
        }
        let event_idx = act.features & F_RING_EVENT_IDX != 0;
        let queues: Vec<Option<Queue>> = act.queues.iter().map(|q| q.map(|c| Queue::new(c, event_idx))).collect();
        let used = vec![false; queues.len()];
        let worker =
            Arc::new(Mutex::new(Worker { mem: act.mem, irq: act.irq, queues, used, ports, told: false, ctl_out: VecDeque::new() }));
        let shared = worker.clone();
        let h = std::thread::Builder::new()
            .name("virtio-console".into())
            .spawn(move || {
                crate::device_thread();
                let mut due: Option<Instant> = None;
                loop {
                    let msg = match due {
                        Some(at) => rx.recv_timeout(at.saturating_duration_since(Instant::now())),
                        None => rx.recv().map_err(RecvTimeoutError::from),
                    };
                    let msg = match msg {
                        Ok(msg) => msg,
                        Err(RecvTimeoutError::Timeout) => {
                            due = None;
                            lock(&shared).interrupt();
                            continue;
                        }
                        Err(RecvTimeoutError::Disconnected) => break,
                    };
                    match msg {
                        Msg::Stop => break,
                        Msg::Kick => lock(&shared).service(),
                        Msg::Output => due = due.or_else(|| Some(Instant::now() + OUTPUT_INTERRUPT)),
                        Msg::Host { port, data } => {
                            let mut w = lock(&shared);
                            if let Some(p) = w.ports.get_mut(port as usize) {
                                p.pending.extend(data);
                            }
                            w.flush();
                        }
                    }
                }
                rx
            })
            .map_err(|e| e.to_string())?;
        self.worker = Some(Running { state: worker, thread: h });
        Ok(())
    }
    fn notify(&mut self, queue: u16) {
        // While the worker holds the lock it may already be past this queue: kick it instead.
        let running = self.worker.as_ref().filter(|_| self.serves_inline(queue));
        let tell = match running.map(|r| r.state.try_lock()) {
            Some(Ok(mut w)) => w.take_output(queue),
            _ => Some(Msg::Kick),
        };
        if let Some(msg) = tell {
            let _ = self.tx.send(msg);
        }
    }
    fn serves_inline(&self, queue: u16) -> bool {
        self.output.contains(&usize::from(queue))
    }
    fn reset(&mut self) {
        self.stop_worker();
    }
}

fn rx_queue(port: u32) -> usize {
    if port == 0 { 0 } else { 2 * port as usize + 2 }
}

fn tx_queue(port: u32) -> usize {
    rx_queue(port) + 1
}

const CTL_RX: usize = 2;
const CTL_TX: usize = 3;

fn ctl_msg(id: u32, event: u16, value: u16, payload: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(8 + payload.len());
    m.extend_from_slice(&id.to_le_bytes());
    m.extend_from_slice(&event.to_le_bytes());
    m.extend_from_slice(&value.to_le_bytes());
    m.extend_from_slice(payload);
    m
}

struct Worker {
    mem: Arc<GuestRam>,
    irq: Arc<Interrupt>,
    queues: Vec<Option<Queue>>,
    /// Queues given used entries since the last interrupt check (by queue index).
    used: Vec<bool>,
    ports: Vec<Port>,
    /// The worker thread has been told of output whose interrupt is still to be sent ([`Msg::Output`]).
    told: bool,
    /// Control messages waiting for control receive buffers.
    ctl_out: VecDeque<Vec<u8>>,
}

impl Worker {
    /// Drains every transmit queue (guest → host), then delivers what's pending.
    /// Transmit queues are drained with kicks off ([`Queue::pop_draining`]), so what the guest
    /// writes meanwhile costs it no exit.
    fn service(&mut self) {
        let mut c = Chain::default();
        // Control messages from the guest.
        let mut incoming = Vec::new();
        if let Some(q) = self.queues.get_mut(CTL_TX).and_then(Option::as_mut) {
            while let Ok(true) = q.pop_draining(&self.mem, &mut c) {
                if let Ok(b) = c.read_all(&self.mem, 4096) {
                    incoming.push(b);
                }
                let _ = q.add_used(&self.mem, c.head, 0);
                self.used[CTL_TX] = true;
            }
        }
        for m in incoming {
            self.control(&m);
        }
        // Port data from the guest.
        for port in 0..self.ports.len() as u32 {
            self.drain_port(port, &mut c, usize::MAX);
        }
        // The flush raises one interrupt for both directions.
        self.flush();
    }

    /// Hands what the guest wrote to `port`, `most` buffers of it, to its backend, and keeps the reply
    /// for the flush. Whether that was all: if not, kicks are still off and the caller sees to the rest.
    fn drain_port(&mut self, port: u32, c: &mut Chain, most: usize) -> bool {
        let mut data = Vec::new();
        let mut left = most;
        let qi = tx_queue(port);
        if let Some(q) = self.queues.get_mut(qi).and_then(Option::as_mut) {
            while left > 0 && matches!(q.pop_draining(&self.mem, c), Ok(true)) {
                left -= 1;
                if let Ok(b) = c.read_all(&self.mem, 1 << 16) {
                    data.extend_from_slice(&b);
                }
                let _ = q.add_used(&self.mem, c.head, 0);
                self.used[qi] = true;
            }
        }
        if !data.is_empty() {
            let p = &mut self.ports[port as usize];
            let reply = p.backend.guest_data(&data);
            queue_reply(&mut p.pending, reply);
        }
        left > 0
    }

    /// Serves an output port's transmit queue here and now, and returns what the worker thread has to be
    /// told: to send the interrupt, unless it has been told already, or to finish, since a guest that
    /// writes faster than this empties the queue mustn't hold the vCPU for ever.
    fn take_output(&mut self, queue: u16) -> Option<Msg> {
        let Some(port) = (0..self.ports.len() as u32).find(|&p| tx_queue(p) == usize::from(queue)) else { return Some(Msg::Kick) };
        if !self.drain_port(port, &mut Chain::default(), INLINE_BUFFERS) {
            return Some(Msg::Kick);
        }
        (self.used[usize::from(queue)] && !std::mem::replace(&mut self.told, true)).then_some(Msg::Output)
    }

    fn control(&mut self, m: &[u8]) {
        if m.len() < 8 {
            return;
        }
        let id = u32::from_le_bytes([m[0], m[1], m[2], m[3]]);
        let event = u16::from_le_bytes([m[4], m[5]]);
        let value = u16::from_le_bytes([m[6], m[7]]);
        match event {
            ctl::DEVICE_READY if value == 1 => {
                for (port, _) in (0..).zip(&self.ports).filter(|(_, p)| p.shown != Shown::Not) {
                    self.ctl_out.push_back(ctl_msg(port, ctl::DEVICE_ADD, 0, &[]));
                }
            }
            ctl::PORT_READY if value == 1 => {
                let Some(p) = self.ports.get(id as usize) else { return };
                if p.shown == Shown::Spec && (p.name.is_empty() || p.backend.console()) {
                    self.ctl_out.push_back(ctl_msg(id, ctl::CONSOLE_PORT, 1, &[]));
                }
                if !p.name.is_empty() {
                    let name = p.name.clone();
                    self.ctl_out.push_back(ctl_msg(id, ctl::PORT_NAME, 1, name.as_bytes()));
                }
                self.ctl_out.push_back(ctl_msg(id, ctl::PORT_OPEN, 1, &[]));
            }
            ctl::PORT_OPEN => {
                let Some(p) = self.ports.get_mut(id as usize) else { return };
                p.guest_open = value == 1;
                if !p.guest_open {
                    p.pending.clear();
                }
                let greet = p.backend.guest_open(value == 1);
                p.pending.extend(greet);
            }
            _ => {}
        }
    }

    /// Fills guest receive buffers: control first, then each open port's pending bytes.
    fn flush(&mut self) {
        if let Some(q) = self.queues.get_mut(CTL_RX).and_then(Option::as_mut) {
            while let Some(m) = self.ctl_out.front() {
                let Ok(Some(c)) = q.pop(&self.mem) else { break };
                let n = c.write_all(&self.mem, m).unwrap_or(0);
                let _ = q.add_used(&self.mem, c.head, n);
                self.ctl_out.pop_front();
                self.used[CTL_RX] = true;
            }
        }
        for port in 0..self.ports.len() as u32 {
            let p = &mut self.ports[port as usize];
            if !p.guest_open || p.pending.is_empty() {
                continue;
            }
            let qi = rx_queue(port);
            let Some(q) = self.queues.get_mut(qi).and_then(Option::as_mut) else { continue };
            while !p.pending.is_empty() {
                let Ok(Some(c)) = q.pop(&self.mem) else { break };
                let room: usize = c.writable().map(|d| d.len as usize).sum();
                let take = room.min(p.pending.len());
                let chunk: Vec<u8> = p.pending.drain(..take).collect();
                let n = c.write_all(&self.mem, &chunk).unwrap_or(0);
                let _ = q.add_used(&self.mem, c.head, n);
                self.used[qi] = true;
            }
        }
        self.interrupt();
    }

    /// Asks every queue that got used entries (each records the check), and gives the guest one
    /// interrupt for all that want it (one each, where queues have their own).
    fn interrupt(&mut self) {
        self.told = false;
        let mut due = 0;
        for (i, (q, used)) in self.queues.iter_mut().zip(self.used.iter_mut()).enumerate() {
            if let (true, Some(q)) = (std::mem::take(used), q.as_mut())
                && q.should_notify(&self.mem)
            {
                due |= queue_bit(i);
            }
        }
        self.irq.raise_queues(due);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;

    use super::*;
    use crate::irq::TestLine;
    use crate::ram_reports::Reports;
    use crate::virtio::INT_USED_RING;
    use crate::virtio::queue::tests::{Driver, RAM_BASE};

    /// A modem-like backend: greets on open, answers each write.
    struct Modem(Arc<std::sync::Mutex<Vec<String>>>);

    impl PortBackend for Modem {
        fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
            self.0.lock().expect("log").push(String::from_utf8_lossy(data).into_owned());
            b"OK\r\n".to_vec()
        }
        fn guest_open(&mut self, open: bool) -> Vec<u8> {
            self.0.lock().expect("log").push(format!("open={open}"));
            if open { b"READY\r\n".to_vec() } else { Vec::new() }
        }
    }

    /// The guest's virtio_console driver for two ports: receive queues get buffers up front.
    struct Guest {
        mem: Arc<GuestRam>,
        dev: Console,
        q: Vec<Driver>,
        seen: Vec<u16>,
        tx_next: u64,
        host: Vec<PortHandle>,
        log: Arc<std::sync::Mutex<Vec<String>>>,
        event_idx: bool,
        /// Kicks sent (MMIO exits on a real guest).
        kicks: u32,
    }

    const BUFS: u64 = RAM_BASE + 0x10_0000;

    fn guest() -> Guest {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (mut dev, host) = Console::new(vec![
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: "modem".into(), backend: Box::new(Modem(log.clone())) },
        ]);
        let mut q: Vec<Driver> = (0..6).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        // Receive queues (port 0, control, port 1): eight 64-byte buffers each.
        for rx in [0usize, CTL_RX, rx_queue(1)] {
            for b in 0..8u64 {
                q[rx].push(&mem, &[(BUFS + (rx as u64 * 8 + b) * 64, 64, true)]);
            }
        }
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let features = dev.features();
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features }).expect("activate");
        let event_idx = features & F_RING_EVENT_IDX != 0;
        Guest { mem, dev, q, seen: vec![0; 6], tx_next: RAM_BASE + 0x20_0000, host, log, event_idx, kicks: 0 }
    }

    impl Guest {
        /// Publishes `bytes` on `queue`, kicking only when the device asked for it.
        fn send(&mut self, queue: usize, bytes: &[u8]) {
            self.mem.write(self.tx_next, bytes).expect("tx");
            let old = self.q[queue].avail_idx();
            self.q[queue].push(&self.mem, &[(self.tx_next, bytes.len() as u32, false)]);
            self.tx_next += 0x100;
            self.kick_if_asked(queue, old);
        }
        fn kick_if_asked(&mut self, queue: usize, old: u16) -> bool {
            let kick = self.q[queue].needs_kick(&self.mem, old, self.event_idx);
            if kick {
                self.kicks += 1;
                self.dev.notify(queue as u16);
            }
            kick
        }
        fn control(&mut self, id: u32, event: u16, value: u16) {
            self.send(CTL_TX, &ctl_msg(id, event, value, &[]));
        }
        /// The next buffer the device filled on receive queue `rx`.
        fn recv(&mut self, rx: usize) -> Vec<u8> {
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.q[rx].used_idx(&self.mem) == self.seen[rx] {
                assert!(Instant::now() < deadline, "nothing on queue {rx}");
                std::thread::sleep(Duration::from_millis(1));
            }
            let (id, len) = self.q[rx].used(&self.mem, self.seen[rx]);
            self.seen[rx] += 1;
            let mut b = vec![0u8; len as usize];
            self.mem.read(BUFS + (rx as u64 * 8 + u64::from(id) % 8) * 64, &mut b).expect("rx");
            b
        }
        fn idle(&self, rx: usize) -> bool {
            std::thread::sleep(Duration::from_millis(50));
            self.q[rx].used_idx(&self.mem) == self.seen[rx]
        }
    }

    #[test]
    fn what_a_port_sends_is_reported_before_its_used_entry() {
        let mut g = guest();
        g.control(1, ctl::PORT_OPEN, 1);
        assert_eq!(g.recv(rx_queue(1)), b"READY\r\n");
        let reports = Reports::watch(&g.mem, &[g.q[CTL_RX].used_idx_at(), g.q[rx_queue(1)].used_idx_at()]);
        g.host[1].send(b"+CREG: 1\r\n".to_vec());
        reports.completed(1, &[BUFS + (rx_queue(1) as u64 * 8 + 1) * 64]);
        g.control(0, ctl::DEVICE_READY, 1);
        reports.completed(3, &[BUFS + CTL_RX as u64 * 8 * 64]);
    }

    #[test]
    fn multiport_bring_up_names_the_modem_and_carries_data_both_ways() {
        let mut g = guest();
        g.host[1].send(b"+CREG: 1\r\n".to_vec()); // before the guest opens the port: held
        g.control(0, ctl::DEVICE_READY, 1);
        assert_eq!(g.recv(CTL_RX), ctl_msg(0, ctl::DEVICE_ADD, 0, &[]));
        assert_eq!(g.recv(CTL_RX), ctl_msg(1, ctl::DEVICE_ADD, 0, &[]));
        g.control(0, ctl::PORT_READY, 1);
        assert_eq!(g.recv(CTL_RX), ctl_msg(0, ctl::CONSOLE_PORT, 1, &[]));
        assert_eq!(g.recv(CTL_RX), ctl_msg(0, ctl::PORT_OPEN, 1, &[]));
        g.control(1, ctl::PORT_READY, 1);
        assert_eq!(g.recv(CTL_RX), ctl_msg(1, ctl::PORT_NAME, 1, b"modem"));
        assert_eq!(g.recv(CTL_RX), ctl_msg(1, ctl::PORT_OPEN, 1, &[]));
        assert!(g.idle(rx_queue(1)), "nothing until the guest opens the port");

        g.control(1, ctl::PORT_OPEN, 1);
        let mut got = Vec::new();
        while got.len() < b"+CREG: 1\r\nREADY\r\n".len() {
            got.extend(g.recv(rx_queue(1)));
        }
        assert_eq!(got, b"+CREG: 1\r\nREADY\r\n", "held bytes, then the greeting");
        g.send(tx_queue(1), b"AT+CSQ\r");
        assert_eq!(g.recv(rx_queue(1)), b"OK\r\n");
        g.send(tx_queue(0), b"console output");
        assert!(g.idle(0), "port 0 is a sink");

        g.control(1, ctl::PORT_OPEN, 0);
        g.host[1].send(b"dropped".to_vec());
        assert!(g.idle(rx_queue(1)), "a closed port gets nothing");
        assert_eq!(*g.log.lock().expect("log"), ["open=true", "AT+CSQ\r", "open=false"]);
        g.control(9, ctl::PORT_READY, 1); // no such port: ignored
        g.send(CTL_TX, &[1, 2, 3]); // runt message: ignored
        assert!(g.idle(CTL_RX));
    }

    #[test]
    fn replies_to_a_guest_that_never_reads_are_bounded() {
        let mut pending = VecDeque::new();
        let mut kept = 0;
        for _ in 0..10_000 {
            if queue_reply(&mut pending, vec![0; 256]) {
                kept += 1;
            }
        }
        assert!(pending.len() < REPLY_CAP + 256, "{} bytes queued", pending.len());
        assert_eq!(pending.len(), kept * 256);
        // Once the guest drains it, replies queue again.
        pending.clear();
        assert!(queue_reply(&mut pending, b"OK\r\n".to_vec()));
    }

    #[test]
    fn host_bytes_wait_for_receive_buffers() {
        let mut g = guest();
        g.control(1, ctl::PORT_OPEN, 1);
        let _ = g.recv(rx_queue(1)); // READY
        // 8 buffers of 64 bytes are posted; send more than fits, then add buffers.
        let big = vec![b'x'; 64 * 10];
        let posted_before = g.q[rx_queue(1)].used_idx(&g.mem);
        g.host[1].send(big.clone());
        let mut got = Vec::new();
        for _ in posted_before..8 {
            got.extend(g.recv(rx_queue(1)));
        }
        assert!(g.idle(rx_queue(1)), "out of buffers");
        let old = g.q[rx_queue(1)].avail_idx();
        for b in 0..4u64 {
            let addr = BUFS + (rx_queue(1) as u64 * 8 + b) * 64;
            g.q[rx_queue(1)].push(&g.mem, &[(addr, 64, true)]);
        }
        g.host[1].send(Vec::new()); // empty sends are dropped; the next kick flushes
        assert!(g.kick_if_asked(rx_queue(1), old), "a device out of buffers asks for the refill");
        while got.len() < big.len() {
            got.extend(g.recv(rx_queue(1)));
        }
        assert_eq!(got, big);
    }

    /// A backend whose first write blocks the worker (mid-drain) until the test lets it go.
    struct Gate(Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>);

    impl PortBackend for Gate {
        fn guest_data(&mut self, _data: &[u8]) -> Vec<u8> {
            if let Some((entered, release)) = self.0.take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
            Vec::new()
        }
    }

    /// What the guest writes while the worker is busy costs it at most one kick per pass.
    #[test]
    fn writes_while_the_worker_drains_cost_no_kicks() {
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let (mut dev, _host) =
            Console::new(vec![PortSpec { name: String::new(), backend: Box::new(Gate(Some((entered_tx, release_rx)))) }]);
        let mut q: Vec<Driver> = (0..4).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        let features = dev.features();
        assert!(features & F_RING_EVENT_IDX != 0, "the device offers event-idx");
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features }).expect("activate");
        // Dropped before the device, so a failing assertion releases the worker.
        let release = release;
        let tx = tx_queue(0);
        let mut kicks = 0;
        let mut write = |q: &mut Driver, i: u64| {
            let at = RAM_BASE + 0x20_0000 + i * 0x100;
            mem.write(at, b"log line").expect("tx");
            let old = q.avail_idx();
            q.push(&mem, &[(at, 8, false)]);
            let kick = q.needs_kick(&mem, old, true);
            if kick {
                dev.notify(tx as u16);
            }
            u32::from(kick)
        };
        kicks += write(&mut q[tx], 0);
        entered.recv_timeout(Duration::from_secs(5)).expect("the worker took the first write");
        for i in 1..12 {
            kicks += write(&mut q[tx], i);
        }
        // The worker hands a port its data after draining the queue, so the gate holds it
        // with kicks back on: the next write kicks once, and the rest none until it catches up.
        assert_eq!(kicks, 2, "12 writes while the worker is busy: 2 kicks (12 with the flags)");
        release.send(()).expect("release");
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[tx].used_idx(&mem) != 12 {
            assert!(Instant::now() < deadline, "the worker never took the writes");
            std::thread::yield_now();
        }
    }

    /// Output that only goes to a log is used, and at its backend, when the store to the doorbell
    /// returns: the guest's `hvc` driver spins until then. Input ports stay the worker's.
    #[test]
    fn log_output_is_taken_on_the_vcpu_that_wrote_it() {
        let (entered_tx, entered) = std::sync::mpsc::channel();
        let (release, release_rx) = std::sync::mpsc::channel();
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let log = Shared::default();
        let mut tapped = log.clone();
        let spool = Spool::tap_only(Box::new(move |b| tapped.write_all(b).expect("tap")));
        let (mut dev, _host) = Console::new(vec![
            PortSpec { name: String::new(), backend: Box::new(Writer(spool)) },
            PortSpec { name: "modem".into(), backend: Box::new(Gate(Some((entered_tx, release_rx)))) },
        ]);
        let mut q: Vec<Driver> = (0..6).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let features = dev.features();
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features }).expect("activate");
        for i in 0..40u64 {
            let at = RAM_BASE + 0x20_0000 + i * 0x100;
            mem.write(at, b"line").expect("tx");
            q[tx_queue(0)].push(&mem, &[(at, 4, false)]);
            dev.notify(tx_queue(0) as u16);
            assert_eq!(u64::from(q[tx_queue(0)].used_idx(&mem)), i + 1, "used before the doorbell returns");
        }
        assert_eq!(log.0.lock().expect("log").len(), 160);
        // Only those stores have to exit; the kernel may complete every other queue's.
        assert_eq!((0..6).filter(|&n| dev.serves_inline(n)).collect::<Vec<_>>(), [tx_queue(0) as u16]);
        // The worker is held in the modem's backend: the log's output waits for it, and is taken then.
        q[tx_queue(1)].push(&mem, &[(RAM_BASE + 0x20_0000, 4, false)]);
        dev.notify(tx_queue(1) as u16);
        entered.recv_timeout(Duration::from_secs(5)).expect("the worker took the modem's write");
        q[tx_queue(0)].push(&mem, &[(RAM_BASE + 0x20_0000, 4, false)]);
        dev.notify(tx_queue(0) as u16);
        assert_eq!(q[tx_queue(0)].used_idx(&mem), 40, "not while the worker holds the ports");
        release.send(()).expect("release");
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[tx_queue(0)].used_idx(&mem) != 41 {
            assert!(Instant::now() < deadline, "the worker never took the output");
            std::thread::yield_now();
        }
    }

    /// A log on a plain port doesn't hold the vCPU that wrote it: the worker takes it, in order. The guest is told of the port
    /// alone: no numbers before it, no console, no name.
    #[test]
    fn a_log_on_a_plain_port_is_the_workers() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let log = Shared::default();
        let mut tapped = log.clone();
        let spool = Spool::tap_only(Box::new(move |b| tapped.write_all(b).expect("tap")));
        let (mut dev, host) =
            Console::with_log_port(vec![PortSpec { name: String::new(), backend: Box::new(Sink) }], Some((3, LogPort(spool))));
        assert_eq!((host.len(), dev.num_queues()), (1, 10));
        assert_eq!(
            (0..10).filter(|&n| dev.serves_inline(n)).collect::<Vec<_>>(),
            [tx_queue(0) as u16],
            "the kernel may complete the log's"
        );
        let mut q: Vec<Driver> = (0..10).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let features = dev.features();
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features }).expect("activate");
        let mut say = |q: &mut Vec<Driver>, at: u64, m: &[u8]| {
            mem.write(at, m).expect("control");
            q[CTL_TX].push(&mem, &[(at, m.len() as u32, false)]);
            dev.notify(CTL_TX as u16);
        };
        for b in 0..8u64 {
            q[CTL_RX].push(&mem, &[(RAM_BASE + 0x30_0000 + b * 64, 64, true)]);
        }
        say(&mut q, RAM_BASE + 0x31_0000, &ctl_msg(0, ctl::DEVICE_READY, 1, &[]));
        say(&mut q, RAM_BASE + 0x31_0040, &ctl_msg(3, ctl::PORT_READY, 1, &[]));
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[CTL_RX].used_idx(&mem) < 3 {
            assert!(Instant::now() < deadline, "the guest never heard of its ports");
            std::thread::yield_now();
        }
        let heard: Vec<(u32, u16)> = (0..u64::from(q[CTL_RX].used_idx(&mem)))
            .map(|b| {
                let mut m = [0u8; 8];
                mem.read(RAM_BASE + 0x30_0000 + b * 64, &mut m).expect("message");
                (u32::from_le_bytes([m[0], m[1], m[2], m[3]]), u16::from_le_bytes([m[4], m[5]]))
            })
            .collect();
        assert_eq!(heard, [(0, ctl::DEVICE_ADD), (3, ctl::DEVICE_ADD), (3, ctl::PORT_OPEN)]);
        let mut want = Vec::new();
        for i in 0..12u64 {
            let at = RAM_BASE + 0x20_0000 + i * 0x100;
            let line = format!("line {i:02}\n");
            mem.write(at, line.as_bytes()).expect("tx");
            q[tx_queue(3)].push(&mem, &[(at, line.len() as u32, false)]);
            dev.notify(tx_queue(3) as u16);
            want.extend_from_slice(line.as_bytes());
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[tx_queue(3)].used_idx(&mem) != 12 {
            assert!(Instant::now() < deadline, "the worker never took the log");
            std::thread::yield_now();
        }
        dev.reset();
        assert_eq!(*log.0.lock().expect("log"), want);
    }

    /// A guest that sleeps until its output is used gets its interrupt, a moment late.
    #[test]
    fn output_is_followed_by_the_interrupt_the_guest_asked_for() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let (mut dev, _host) = Console::new(vec![PortSpec { name: String::new(), backend: Box::new(Sink) }]);
        let mut q: Vec<Driver> = (0..4).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        let line = Arc::new(TestLine::default());
        let irq = Arc::new(Interrupt::new(line.clone()));
        let features = dev.features();
        dev.activate(Activation { mem: mem.clone(), irq: irq.clone(), queues: q.iter().map(|d| Some(d.cfg)).collect(), features })
            .expect("activate");
        let q = &mut q[tx_queue(0)];
        for n in 0..3 {
            q.enable_cb(&mem, n, true);
            q.push(&mem, &[(RAM_BASE + 0x20_0000, 4, false)]);
            dev.notify(tx_queue(0) as u16);
            assert_eq!(q.used_idx(&mem), n + 1);
            let deadline = Instant::now() + Duration::from_secs(5);
            while !line.level() {
                assert!(Instant::now() < deadline, "interrupt {n} never came");
                std::thread::yield_now();
            }
            // The worker raises the interrupt while it holds its state, and a doorbell rung then is left to it: wait until
            // it has let go, so that the next one is served here (#6352).
            drop(lock(&dev.worker.as_ref().expect("running").state));
            irq.ack(INT_USED_RING);
        }
    }

    /// The worker is told once of a run of output, and a guest that has seen all of it used by the time
    /// the interrupt is due, as Linux's `hvc` driver has, gets none.
    #[test]
    fn output_the_guest_has_seen_used_costs_it_no_interrupt() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let ports =
            vec![Port { name: String::new(), backend: Box::new(Sink), shown: Shown::Spec, guest_open: false, pending: VecDeque::new() }];
        let mut q = Driver::at(RAM_BASE + 0x3000, 16);
        let queues = vec![None, Some(Queue::new(q.cfg, true))];
        let line = Arc::new(TestLine::default());
        let irq = Arc::new(Interrupt::new(line.clone()));
        let mut w =
            Worker { mem: mem.clone(), irq: irq.clone(), used: vec![false; 2], queues, ports, told: false, ctl_out: VecDeque::new() };
        let mut run = |w: &mut Worker, seen: u16| {
            let told: Vec<bool> = (0..10)
                .map(|_| {
                    q.push(&mem, &[(RAM_BASE + 0x20_0000, 4, false)]);
                    matches!(w.take_output(1), Some(Msg::Output))
                })
                .collect();
            assert_eq!(told.iter().filter(|t| **t).count(), 1, "told once: {told:?}");
            assert!(told[0]);
            q.enable_cb(&mem, seen, true);
            w.interrupt();
        };
        // A queue's first interrupt is sent whatever the guest has seen.
        run(&mut w, 10);
        irq.ack(INT_USED_RING);
        run(&mut w, 20);
        assert!(!line.level(), "all ten were seen");
        run(&mut w, 29);
        assert!(line.level(), "the last wasn't");
    }

    /// The lost-wakeup window on a transmit queue: the guest writes after the worker's last pop
    /// came back empty but before kicks are back on, so it doesn't kick; the worker's recheck
    /// still takes the write.
    #[test]
    fn a_write_as_kicks_come_back_on_is_still_taken() {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let log = Arc::new(std::sync::Mutex::new(Vec::new()));
        let ports = vec![Port {
            name: "modem".into(),
            backend: Box::new(Modem(log.clone())),
            shown: Shown::Spec,
            guest_open: false,
            pending: VecDeque::new(),
        }];
        let tx = Arc::new(std::sync::Mutex::new(Driver::at(RAM_BASE + 0x3000, 16)));
        let txcfg = tx.lock().expect("tx").cfg;
        let mut txq = Queue::new(txcfg, true);
        let write = |mem: &GuestRam, d: &mut Driver, at: u64, b: &[u8]| {
            mem.write(at, b).expect("tx");
            let old = d.avail_idx();
            d.push(mem, &[(at, b.len() as u32, false)]);
            d.needs_kick(mem, old, true)
        };
        write(&mem, &mut tx.lock().expect("tx"), RAM_BASE + 0x20_0000, b"AT");
        let (m, t, missed) = (mem.clone(), tx.clone(), Arc::new(std::sync::Mutex::new(Vec::new())));
        let missed2 = missed.clone();
        let mut fired = false;
        txq.on_empty = Some(Box::new(move || {
            if !std::mem::replace(&mut fired, true) {
                let kicked = write(&m, &mut t.lock().expect("tx"), RAM_BASE + 0x20_0100, b"+CSQ");
                missed2.lock().expect("missed").push(!kicked);
            }
        }));
        let queues = vec![None, Some(txq)];
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        let mut w = Worker { mem: mem.clone(), irq, used: vec![false; queues.len()], queues, ports, told: false, ctl_out: VecDeque::new() };
        w.service();
        assert_eq!(*missed.lock().expect("missed"), [true], "the guest skipped its kick");
        assert_eq!(tx.lock().expect("tx").used_idx(&mem), 2, "both writes taken");
        assert_eq!(*log.lock().expect("log"), ["AT+CSQ"]);
    }

    /// A `Write` the test can read back.
    #[derive(Clone, Default)]
    struct Shared(Arc<std::sync::Mutex<Vec<u8>>>);

    impl std::io::Write for Shared {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("buf").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A writer that finishes every chunk at once: `drain` returns with all of them written.
    #[test]
    fn a_drain_writes_every_queued_chunk_when_the_writer_keeps_up() {
        let out = Shared::default();
        let spool = Spool::new("test-drain", Box::new(out.clone()), 1024).expect("spool");
        let mut want = Vec::new();
        for i in 0..500 {
            let line = format!("line {i}\n");
            spool.send(line.as_bytes());
            want.extend_from_slice(line.as_bytes());
        }
        assert!(spool.drain(Duration::from_secs(10)), "a writer that keeps up catches up");
        assert_eq!(spool.dropped(), 0);
        assert_eq!(*out.0.lock().expect("buf"), want, "every chunk, in order");
        // Nothing queued: at once.
        assert!(spool.drain(Duration::ZERO));
        assert!(Spool::tap_only(Box::new(|_| ())).drain(Duration::ZERO), "nothing to write");
    }

    /// A writer thread that doesn't get a turn (a utility-priority thread on a loaded host, #1592):
    /// `drain` writes the queue itself, so every chunk sent before it is out when it returns,
    /// however short its bound.
    #[test]
    fn a_drain_writes_the_queue_itself_when_the_writer_thread_gets_no_turn() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        // Until the test lets go (drops the sender), the writer thread never reaches its output.
        let stall = Box::new(move || {
            let _ = held.lock().expect("held").recv();
        });
        let out = Shared::default();
        let spool = Spool::spawn("test-starved", Box::new(out.clone()), 1024, Hooks { stall: Some(stall), ..Hooks::default() })
            .expect("spool")
            .drained_inline();
        let mut want = Vec::new();
        for i in 0..64 {
            let line = format!("line {i}\n");
            spool.send(line.as_bytes());
            want.extend_from_slice(line.as_bytes());
        }
        assert!(spool.drain(Duration::from_millis(50)), "caught up with no turn from the writer thread");
        assert_eq!(*out.0.lock().expect("buf"), want, "every chunk, in order, once");
        drop(release);
        spool.send(b"after\n");
        want.extend_from_slice(b"after\n");
        assert!(spool.drain(Duration::from_secs(10)));
        assert_eq!(*out.0.lock().expect("buf"), want, "the writer thread takes over again");
    }

    /// Holds a spool's writer thread inside its writes, holding the output, as a host too loaded
    /// to give it a turn does: each write on that thread waits for a turn the test gives, or for
    /// the gate to open. Writes on other threads (a drain's) pass at once.
    #[derive(Clone)]
    struct Preempt(Arc<(std::sync::Mutex<PreemptState>, std::sync::Condvar)>, &'static str, Shared);

    #[derive(Default)]
    struct PreemptState {
        /// Writes the writer thread has started.
        entered: usize,
        turns: usize,
        open: bool,
    }

    impl Preempt {
        fn new(writer: &'static str) -> Preempt {
            Preempt(Arc::default(), writer, Shared::default())
        }
        fn state(&self) -> std::sync::MutexGuard<'_, PreemptState> {
            self.0.0.lock().expect("gate")
        }
        fn turn(&self) {
            self.state().turns += 1;
            self.0.1.notify_all();
        }
        fn open(&self) {
            self.state().open = true;
            self.0.1.notify_all();
        }
        /// Waits until the writer thread has started `n` writes.
        fn entered(&self, n: usize) {
            drop(self.0.1.wait_while(self.state(), |s| s.entered < n).expect("gate"));
        }
    }

    impl std::io::Write for Preempt {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            if std::thread::current().name() == Some(self.1) {
                let mut s = self.state();
                s.entered += 1;
                self.0.1.notify_all();
                let mut s = self.0.1.wait_while(s, |s| s.turns == 0 && !s.open).expect("gate");
                s.turns = s.turns.saturating_sub(1);
            }
            self.2.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The writer thread preempted mid-burst, while it holds the output (#1674): a drain gets the
    /// output after that one chunk and writes the rest itself, so every chunk sent before it is
    /// out when it returns. No wall-clock bound: a zero one, and the writer thread gets one turn,
    /// once the drain has begun.
    #[test]
    fn a_drain_takes_over_from_a_writer_preempted_while_it_holds_the_output() {
        let gate = Preempt::new("test-preempted");
        let turn = gate.clone();
        let hooks = Hooks { drain_waits: Some(Box::new(move || turn.turn())), ..Hooks::default() };
        let spool = Spool::spawn("test-preempted", Box::new(gate.clone()), 1024, hooks).expect("spool").drained_inline();
        let mut want = Vec::new();
        for i in 0..512 {
            let line = format!("line {i}\n");
            spool.send(line.as_bytes());
            want.extend_from_slice(line.as_bytes());
        }
        // The writer thread is in its first write, holding the output, when the drain starts.
        gate.entered(1);
        assert!(spool.drain(Duration::ZERO), "caught up past a writer preempted holding the output");
        assert_eq!(*gate.2.0.lock().expect("buf"), want, "every chunk, in order, once");
        assert_eq!(gate.state().entered, 1, "the writer thread wrote only the chunk it held");
        gate.open();
        spool.send(b"after\n");
        want.extend_from_slice(b"after\n");
        assert!(spool.drain(Duration::ZERO));
        assert_eq!(*gate.2.0.lock().expect("buf"), want, "the writer thread takes over again");
    }

    /// A writer stuck in a write (a pipe nobody reads): `drain` gives up at its bound. An inline
    /// one (a regular file's, whose writes end) waits out the chunk the writer thread is in
    /// instead, whatever its bound, then writes the rest (#1674); nothing is written twice.
    #[test]
    fn a_drain_returns_at_its_bound_when_the_writer_is_stuck() {
        struct Stuck(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>, Shared);
        impl std::io::Write for Stuck {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let _ = self.0.send(());
                // Until the test lets go (drops the sender).
                let _ = self.1.recv();
                self.2.write(b)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let stuck = |hooks| {
            let (release, rx) = std::sync::mpsc::channel();
            let (entered_tx, entered) = std::sync::mpsc::channel();
            let out = Shared::default();
            let spool = Spool::spawn("test-stuck", Box::new(Stuck(entered_tx, rx, out.clone())), 16, hooks).expect("spool");
            for _ in 0..4 {
                spool.send(b"held\n");
            }
            // The writer thread is in its write before the drain starts: the drain can't write
            // the stuck chunk's successors ahead of it.
            entered.recv_timeout(Duration::from_secs(10)).expect("the writer took a chunk");
            (spool, release, out)
        };

        let (spool, release, out) = stuck(Hooks::default());
        let bound = Duration::from_millis(200);
        let t = Instant::now();
        assert!(!spool.drain(bound), "still behind");
        let took = t.elapsed();
        assert!(took >= bound, "waited its bound: {took:?}");
        assert!(took < Duration::from_secs(3), "and no longer: {took:?}");
        drop(release);
        assert!(spool.drain(Duration::from_secs(10)), "caught up once unstuck");
        assert_eq!(*out.0.lock().expect("buf"), b"held\n".repeat(4), "each chunk once");

        let (waits, waiting) = std::sync::mpsc::channel();
        let hooks = Hooks {
            drain_waits: Some(Box::new(move || {
                let _ = waits.send(());
            })),
            ..Hooks::default()
        };
        let (spool, release, out) = stuck(hooks);
        let spool = spool.drained_inline();
        let (done, drained) = std::sync::mpsc::channel();
        let drain = std::thread::spawn(move || done.send(spool.drain(Duration::ZERO)).expect("send"));
        waiting.recv().expect("the drain began");
        // The writer thread is still in its write, holding the output, until the test lets go.
        assert!(drained.try_recv().is_err(), "an inline drain waits for the writer's chunk");
        drop(release);
        assert!(drained.recv().expect("drained"), "caught up once the writer's chunk is out");
        drain.join().expect("drain");
        assert_eq!(*out.0.lock().expect("buf"), b"held\n".repeat(4), "each chunk once, inline");
    }

    /// A chunk is counted before the writer can take it (#933), so the writer never holds one the
    /// count is missing; a chunk the full queue drops isn't counted, so a drain still catches up.
    #[test]
    fn the_queued_count_covers_the_writers_chunk_and_skips_dropped_ones() {
        type Seen = Arc<std::sync::OnceLock<Arc<Progress>>>;
        struct Checked(Seen, std::sync::mpsc::Receiver<()>, Arc<std::sync::atomic::AtomicBool>);
        impl std::io::Write for Checked {
            fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
                let p = self.0.get().expect("progress");
                let written = *p.written.lock().expect("written");
                if p.queued.load(std::sync::atomic::Ordering::Relaxed) <= written {
                    self.2.store(true, std::sync::atomic::Ordering::Relaxed);
                }
                // Held until the test lets go (drops the sender).
                let _ = self.1.recv();
                Ok(b.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let seen: Seen = Arc::default();
        let uncounted = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (release, rx) = std::sync::mpsc::channel();
        let spool = Spool::new("test-count", Box::new(Checked(seen.clone(), rx, uncounted.clone())), 1).expect("spool");
        assert!(seen.set(spool.progress.clone()).is_ok());
        // One taken by the writer, at most one more queued; the rest dropped.
        for _ in 0..20 {
            spool.send(b"0123456789");
        }
        assert!(spool.dropped() >= 170, "the queue dropped: {}", spool.dropped());
        let queued = spool.progress.queued.load(std::sync::atomic::Ordering::Relaxed);
        assert!((1..=2).contains(&queued), "only what reached the queue is counted: {queued}");
        drop(release);
        assert!(spool.drain(Duration::from_secs(10)), "caught up: dropped chunks aren't waited for");
        assert!(!uncounted.load(std::sync::atomic::Ordering::Relaxed), "the writer held a chunk the count missed");
    }

    #[test]
    fn unnamed_ports_after_the_first_are_console_ports_too() {
        // The board's layout: console (hvc0), modem, then logcat's console (hvc1).
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let logcat = Shared::default();
        let (mut dev, _host) = Console::new(vec![
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: "modem".into(), backend: Box::new(Sink) },
            PortSpec {
                name: String::new(),
                backend: Box::new(Writer(Spool::new("test-logcat", Box::new(logcat.clone()), 64).expect("spool"))),
            },
        ]);
        assert_eq!(dev.num_queues(), 8);
        let mut q: Vec<Driver> = (0..8).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        for b in 0..8u64 {
            q[CTL_RX].push(&mem, &[(BUFS + b * 64, 64, true)]);
        }
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features: F_MULTIPORT })
            .expect("activate");
        let mut tx = RAM_BASE + 0x20_0000;
        let mut send = |q: &mut Driver, dev: &mut Console, queue: usize, bytes: &[u8]| {
            mem.write(tx, bytes).expect("tx");
            q.push(&mem, &[(tx, bytes.len() as u32, false)]);
            tx += 0x100;
            dev.notify(queue as u16);
        };
        send(&mut q[CTL_TX], &mut dev, CTL_TX, &ctl_msg(2, ctl::PORT_READY, 1, &[]));
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[CTL_RX].used_idx(&mem) < 2 {
            assert!(Instant::now() < deadline, "no reply to PORT_READY");
            std::thread::sleep(Duration::from_millis(1));
        }
        let read = |i: u16| {
            let (id, len) = q[CTL_RX].used(&mem, i);
            let mut b = vec![0u8; len as usize];
            mem.read(BUFS + u64::from(id) % 8 * 64, &mut b).expect("rx");
            b
        };
        assert_eq!(read(0), ctl_msg(2, ctl::CONSOLE_PORT, 1, &[]), "a console port, not a named one");
        assert_eq!(read(1), ctl_msg(2, ctl::PORT_OPEN, 1, &[]));
        send(&mut q[tx_queue(2)], &mut dev, tx_queue(2), b"11-23 19:35:00.000 I/ActivityManager: Start proc\n");
        while logcat.0.lock().expect("buf").is_empty() {
            assert!(Instant::now() < deadline, "logcat output never arrived");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(*logcat.0.lock().expect("buf"), b"11-23 19:35:00.000 I/ActivityManager: Start proc\n");
    }

    /// A backend that wants a tty in the guest (the UWB HAL's `/dev/hvc2`).
    struct Tty;

    impl PortBackend for Tty {
        fn guest_data(&mut self, data: &[u8]) -> Vec<u8> {
            data.to_vec()
        }
        fn console(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_named_port_can_be_a_console_port_too() {
        // Stock's order: console (hvc0), logcat (hvc1), uwb (named, hvc2), bluetooth (named).
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x40_0000).expect("ram"));
        let (mut dev, _host) = Console::new(vec![
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: "uwb".into(), backend: Box::new(Tty) },
            PortSpec { name: "bluetooth".into(), backend: Box::new(Sink) },
        ]);
        let mut q: Vec<Driver> = (0..10).map(|i| Driver::at(RAM_BASE + 0x1000 + i * 0x2000, 16)).collect();
        for b in 0..8u64 {
            q[CTL_RX].push(&mem, &[(BUFS + b * 64, 64, true)]);
        }
        let irq = Arc::new(Interrupt::new(Arc::new(TestLine::default())));
        dev.activate(Activation { mem: mem.clone(), irq, queues: q.iter().map(|d| Some(d.cfg)).collect(), features: F_MULTIPORT })
            .expect("activate");
        let mut tx = RAM_BASE + 0x20_0000;
        for port in [2, 3] {
            mem.write(tx, &ctl_msg(port, ctl::PORT_READY, 1, &[])).expect("tx");
            q[CTL_TX].push(&mem, &[(tx, 8, false)]);
            tx += 0x100;
            dev.notify(CTL_TX as u16);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while q[CTL_RX].used_idx(&mem) < 5 {
            assert!(Instant::now() < deadline, "no reply to PORT_READY");
            std::thread::sleep(Duration::from_millis(1));
        }
        let got: Vec<Vec<u8>> = (0..5)
            .map(|i| {
                let (id, len) = q[CTL_RX].used(&mem, i);
                let mut b = vec![0u8; len as usize];
                mem.read(BUFS + u64::from(id) % 8 * 64, &mut b).expect("rx");
                b
            })
            .collect();
        assert_eq!(
            got,
            [
                ctl_msg(2, ctl::CONSOLE_PORT, 1, &[]),
                ctl_msg(2, ctl::PORT_NAME, 1, b"uwb"),
                ctl_msg(2, ctl::PORT_OPEN, 1, &[]),
                ctl_msg(3, ctl::PORT_NAME, 1, b"bluetooth"),
                ctl_msg(3, ctl::PORT_OPEN, 1, &[]),
            ],
            "uwb: console then name, as QEMU's virtconsole with a name; bluetooth: a plain named port"
        );
    }

    /// A `Write` that blocks until the test opens its gate (a pipe nobody reads).
    struct Gated(Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>, Shared);

    impl std::io::Write for Gated {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            let (open, cv) = &*self.0;
            let mut g = open.lock().expect("gate");
            while !*g {
                g = cv.wait(g).expect("gate");
            }
            self.1.write(b)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn a_stuck_writer_drops_output_instead_of_blocking_the_port() {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let out = Shared::default();
        let mut port = Writer(Spool::new("test-stuck", Box::new(Gated(gate.clone(), out.clone())), 4).expect("spool"));
        // The writer thread takes one chunk and blocks on it; four more fill the queue; the
        // rest are dropped and counted. None of it waits.
        let t = Instant::now();
        for _ in 0..100 {
            assert!(port.guest_data(&[b'#'; 10]).is_empty());
        }
        assert!(t.elapsed() < Duration::from_secs(1), "guest_data blocked: {:?}", t.elapsed());
        let dropped = port.0.dropped();
        assert!([950, 960].contains(&dropped), "four queued, maybe one more taken: {dropped}");
        *gate.0.lock().expect("gate") = true;
        gate.1.notify_all();
        let kept = |b: &[u8]| b.iter().filter(|&&c| c == b'#').count() as u64;
        let deadline = Instant::now() + Duration::from_secs(5);
        while kept(&out.0.lock().expect("buf")) < 1000 - dropped {
            assert!(Instant::now() < deadline, "the queued chunks never drained");
            std::thread::sleep(Duration::from_millis(1));
        }
        // Drained: the next chunk goes through.
        port.guest_data(b"after\n");
        while !out.0.lock().expect("buf").ends_with(b"after\n") {
            assert!(Instant::now() < deadline, "the spool never drained");
            std::thread::sleep(Duration::from_millis(1));
        }
        let text = String::from_utf8(out.0.lock().expect("buf").clone()).expect("utf8");
        // Every dropped byte is noted (in one marker, or two when the drops straddled a chunk the
        // writer had already taken).
        let noted: u64 =
            text.split("[emu: ").skip(1).map(|s| s.split(' ').next().and_then(|n| n.parse::<u64>().ok()).expect("count")).sum();
        assert_eq!(noted, dropped, "{text}");
        assert_eq!(kept(text.as_bytes()), 1000 - dropped);
    }

    /// A tap reads every chunk as it's sent, while the writer is stuck and its queue drops them,
    /// and with no writer at all.
    #[test]
    fn a_tap_reads_every_chunk_however_far_the_writer_falls_behind() {
        let gate = Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let seen = Shared::default();
        let mut tapped = seen.clone();
        let tap: Tap = Box::new(move |b| tapped.write_all(b).expect("tap"));
        let spool = Spool::new("test-tap", Box::new(Gated(gate.clone(), Shared::default())), 2).expect("spool").with_tap(tap);
        let mut port = Writer(spool);
        for i in 0..50u8 {
            port.guest_data(&[i]);
            assert_eq!(seen.0.lock().expect("seen").len(), usize::from(i) + 1, "read before send returns");
        }
        assert!(port.0.dropped() >= 40, "the queue dropped: {}", port.0.dropped());
        assert_eq!(*seen.0.lock().expect("seen"), (0..50).collect::<Vec<u8>>());
        *gate.0.lock().expect("gate") = true;
        gate.1.notify_all();

        let only = Shared::default();
        let mut tapped = only.clone();
        let spool = Spool::tap_only(Box::new(move |b| tapped.write_all(b).expect("tap")));
        spool.clone().send(b"one ");
        spool.send(b"two");
        assert_eq!(*only.0.lock().expect("only"), b"one two");
        assert_eq!(spool.dropped(), 0);
    }

    #[test]
    fn control_messages_and_queue_numbers() {
        assert_eq!(ctl_msg(2, ctl::PORT_NAME, 1, b"modem"), [2, 0, 0, 0, 7, 0, 1, 0, b'm', b'o', b'd', b'e', b'm']);
        assert_eq!((rx_queue(0), tx_queue(0)), (0, 1));
        assert_eq!((rx_queue(1), tx_queue(1)), (4, 5));
        assert_eq!((rx_queue(2), tx_queue(2)), (6, 7));
        let (c, handles) = Console::new(vec![
            PortSpec { name: String::new(), backend: Box::new(Sink) },
            PortSpec { name: "modem".into(), backend: Box::new(Sink) },
        ]);
        assert_eq!(c.num_queues(), 6);
        assert_eq!(handles.len(), 2);
        let mut cfg = [0u8; 4];
        c.read_config(4, &mut cfg);
        assert_eq!(u32::from_le_bytes(cfg), 2, "max_nr_ports");
    }
}
