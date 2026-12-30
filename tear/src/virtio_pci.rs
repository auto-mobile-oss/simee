//! `virtio-pci`: the virtio-pci transport (`emu_vmm::virtio::pci::VirtioPci`,
//! `crates/emu-vmm/src/virtio/pci.rs`) as a driver and a device use it, in any order (#4818).
//!
//! The device is a fake with three queues that raises when an action says so; everything between it
//! and the driver is the real transport: the common config, the MSI-X capability, table and pending
//! bits, the ISR and INTA. A reference keeps what the driver set and what it is owed, and after each
//! action the messages sent, the pending bits, INTA's level and the doorbells the device got must be
//! the reference's. No threads: a replay is exact. Real devices stop their workers in `reset`, so
//! the fake never raises after one; what a worker does to guest memory then is each device's own.
//!
//! Actions: `DriverOk` (negotiation to DRIVER_OK), `Ready { q }`, `Vector { q, v }` and
//! `ConfigVector { v }` (4 is no entry's, so none), `Raise { queues }`, `ConfigChange`,
//! `Doorbell { q, kernel }` (a store, or an ioeventfd's), `Enable`, `MaskAll`, `Mask { v }`,
//! `Rewrite { v }` (masked, a new address and data in 4-byte stores, then as it was),
//! `IntxDisable`, `ReadIsr`, `Reset`.
//!
//! `--plant-bug` (`lost-while-masked`): a raise that finds its vector masked is forgotten.
//!
//! Invariants: `delivery`: a raise sends each of its queues' vectors once, with the entry's whole
//! address and data, at once or on unmask, and nothing else is ever sent; `pending`: the pending
//! bits are the vectors held; `intx`: INTA is up exactly while the ISR holds a bit, INTx is allowed
//! and MSI-X is off; `doorbell`: a doorbell reaches the device exactly when it is active.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use emu_vmm::bus::MmioDevice;
use emu_vmm::devices::pci::PciConfig;
use emu_vmm::irq::{IrqLine, MsiSink};
use emu_vmm::virtio::pci::{NO_VECTOR, VirtioPci, VirtioPciBars};
use emu_vmm::virtio::{Activation, INT_CONFIG, INT_USED_RING, Interrupt, VirtioDevice, queue_bit};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};

const BUG: &str = "lost-while-masked";
const QUEUES: usize = 3;
/// One for config changes and one per queue.
const VECTORS: usize = QUEUES + 1;
const PBA: u64 = 0x800;
const NOTIFY: u64 = 0x3000;
const ISR: u64 = 0x1000;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Act {
    DriverOk,
    Ready { q: u16 },
    Vector { q: u16, v: u16 },
    ConfigVector { v: u16 },
    Raise { queues: u8 },
    ConfigChange,
    Doorbell { q: u16, kernel: bool },
    Enable { on: bool },
    MaskAll { on: bool },
    Mask { v: u16, on: bool },
    Rewrite { v: u16 },
    IntxDisable { on: bool },
    ReadIsr,
    Reset,
}

#[derive(Default)]
struct Line(AtomicBool);

impl IrqLine for Line {
    fn set(&self, level: bool) {
        self.0.store(level, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct Messages(Mutex<Vec<(u64, u32)>>);

impl MsiSink for Messages {
    fn msi(&self, addr: u64, data: u32) {
        self.0.lock().expect("messages").push((addr, data));
    }
}

/// What the fake device was given and told.
#[derive(Default)]
struct Seen {
    irq: Option<Arc<Interrupt>>,
    doorbells: Vec<u16>,
}

struct Device(Arc<Mutex<Seen>>);

impl VirtioDevice for Device {
    fn device_id(&self) -> u32 {
        4
    }
    fn features(&self) -> u64 {
        0
    }
    fn num_queues(&self) -> usize {
        QUEUES
    }
    fn read_config(&self, _offset: u64, _data: &mut [u8]) {}
    fn activate(&mut self, act: Activation) -> Result<(), String> {
        self.0.lock().expect("seen").irq = Some(act.irq);
        Ok(())
    }
    fn notify(&mut self, queue: u16) {
        self.0.lock().expect("seen").doorbells.push(queue);
    }
    fn reset(&mut self) {
        self.0.lock().expect("seen").irq = None;
    }
}

#[derive(Clone, Copy)]
struct Entry {
    addr: u64,
    data: u32,
    masked: bool,
}

/// What the driver set and is owed.
struct Reference {
    entries: [Entry; VECTORS],
    enabled: bool,
    mask_all: bool,
    config_vector: u16,
    vectors: [u16; QUEUES],
    ready: [bool; QUEUES],
    active: bool,
    held: [bool; VECTORS],
    isr: u32,
    intx_disabled: bool,
}

pub struct Function {
    f: Arc<VirtioPci>,
    msix_bar: Arc<dyn MmioDevice>,
    cfg_bar: Arc<dyn MmioDevice>,
    msix_cap: usize,
    line: Arc<Line>,
    sent: Arc<Messages>,
    seen: Arc<Mutex<Seen>>,
    r: Reference,
    /// Numbers each rewrite, so no two entries' contents are alike.
    writes: u32,
    planted: bool,
}

impl Function {
    fn new(planted: bool) -> Result<Function, Failure> {
        let mem = emu_hvf::GuestRam::new(0, 0x1_0000).map_err(|e| Failure::assert("setup", format!("guest RAM: {e}")))?;
        let (line, sent, seen) = (Arc::new(Line::default()), Arc::new(Messages::default()), Arc::new(Mutex::new(Seen::default())));
        let bars = VirtioPciBars { msix: 0xc000_0000, cfg: 0xc008_0000 };
        let f = VirtioPci::new(Box::new(Device(seen.clone())), Arc::new(mem), line.clone(), sent.clone(), bars);
        let [(_, _, msix_bar), (_, _, cfg_bar)] = f.regions();
        let mut cap = [0u8; 1];
        f.config_read(0x34, &mut cap);
        loop {
            let mut head = [0u8; 2];
            f.config_read(usize::from(cap[0]), &mut head);
            if head[0] == 0x11 {
                break;
            }
            if head[1] == 0 {
                return Err(Failure::assert("setup", "no MSI-X capability"));
            }
            cap[0] = head[1];
        }
        let r = Reference {
            entries: [Entry { addr: 0, data: 0, masked: true }; VECTORS],
            enabled: false,
            mask_all: false,
            config_vector: NO_VECTOR,
            vectors: [NO_VECTOR; QUEUES],
            ready: [false; QUEUES],
            active: false,
            held: [false; VECTORS],
            isr: 0,
            intx_disabled: false,
        };
        Ok(Function { f, msix_bar, cfg_bar, msix_cap: usize::from(cap[0]), line, sent, seen, r, writes: 0, planted })
    }

    fn common(&self, offset: u64, bytes: &[u8]) {
        self.cfg_bar.write(offset, bytes);
    }

    fn select(&self, q: u16) {
        self.common(0x16, &q.to_le_bytes());
    }

    fn control(&self) {
        let c = u16::from(self.r.enabled) << 15 | u16::from(self.r.mask_all) << 14;
        self.f.config_write(self.msix_cap + 2, &c.to_le_bytes());
    }

    fn mask(&self, v: u16, on: bool) {
        self.msix_bar.write(u64::from(v) * 16 + 12, &u32::from(on).to_le_bytes());
    }

    /// Carries `action` out on the function and in the reference; returns the doorbells due.
    fn step(&mut self, action: &Act) -> Vec<u16> {
        let mut bells = Vec::new();
        match *action {
            Act::DriverOk => {
                self.common(0x14, &[1 | 2]);
                self.common(0x08, &1u32.to_le_bytes());
                self.common(0x0c, &1u32.to_le_bytes());
                self.common(0x14, &[1 | 2 | 8]);
                self.common(0x14, &[1 | 2 | 8 | 4]);
                if !self.r.active {
                    self.r.active = true;
                    bells.extend((0..QUEUES as u16).filter(|&q| self.r.ready[usize::from(q)]));
                }
            }
            Act::Ready { q } => {
                self.select(q);
                self.common(0x1c, &1u16.to_le_bytes());
                self.r.ready[usize::from(q)] = true;
            }
            Act::Vector { q, v } => {
                self.select(q);
                self.common(0x1a, &v.to_le_bytes());
                self.r.vectors[usize::from(q)] = if usize::from(v) < VECTORS { v } else { NO_VECTOR };
            }
            Act::ConfigVector { v } => {
                self.common(0x10, &v.to_le_bytes());
                self.r.config_vector = if usize::from(v) < VECTORS { v } else { NO_VECTOR };
            }
            Act::Raise { queues } => {
                let irq = self.seen.lock().expect("seen").irq.clone();
                if let Some(irq) = irq {
                    irq.raise_queues((0..QUEUES).filter(|q| queues & (1 << q) != 0).fold(0, |set, q| set | queue_bit(q)));
                    self.raised(INT_USED_RING, queues);
                }
            }
            Act::ConfigChange => {
                let irq = self.seen.lock().expect("seen").irq.clone();
                if let Some(irq) = irq {
                    irq.raise(INT_CONFIG);
                    self.raised(INT_CONFIG, 0);
                }
            }
            Act::Doorbell { q, kernel } => {
                if kernel {
                    self.f.queue_notify(u32::from(q));
                } else {
                    self.cfg_bar.write(NOTIFY + 4 * u64::from(q), &q.to_le_bytes());
                }
                if self.r.active {
                    bells.push(q);
                }
            }
            Act::Enable { on } => {
                self.r.enabled = on;
                self.control();
            }
            Act::MaskAll { on } => {
                self.r.mask_all = on;
                self.control();
            }
            Act::Mask { v, on } => {
                self.r.entries[usize::from(v)].masked = on;
                self.mask(v, on);
            }
            Act::Rewrite { v } => {
                self.writes += 1;
                let (addr, data) = (0xfee0_0000 | u64::from(self.writes) << 32 | u64::from(self.writes) << 12, 0x4000 + self.writes);
                self.mask(v, true);
                let at = u64::from(v) * 16;
                self.msix_bar.write(at, &(addr as u32).to_le_bytes());
                self.msix_bar.write(at + 4, &((addr >> 32) as u32).to_le_bytes());
                self.msix_bar.write(at + 8, &data.to_le_bytes());
                let e = &mut self.r.entries[usize::from(v)];
                (e.addr, e.data) = (addr, data);
                let masked = e.masked;
                self.mask(v, masked);
            }
            Act::IntxDisable { on } => {
                self.r.intx_disabled = on;
                self.f.config_write(4, &(0x0006 | u16::from(on) << 10).to_le_bytes());
            }
            Act::ReadIsr => {
                self.cfg_bar.read(ISR, &mut [0u8; 1]);
                self.r.isr = 0;
            }
            Act::Reset => {
                self.common(0x14, &[0]);
                let r = &mut self.r;
                (r.config_vector, r.vectors, r.ready) = (NO_VECTOR, [NO_VECTOR; QUEUES], [false; QUEUES]);
                (r.active, r.held, r.isr) = (false, [false; VECTORS], 0);
            }
        }
        bells
    }

    fn raised(&mut self, bits: u32, queues: u8) {
        let r = &mut self.r;
        if !r.enabled {
            if bits != INT_USED_RING || queues != 0 {
                r.isr |= bits;
            }
            return;
        }
        let mine = (0..QUEUES).filter(|q| bits & INT_USED_RING != 0 && queues & (1 << q) != 0).map(|q| r.vectors[q]);
        let config = (bits & INT_CONFIG != 0).then_some(r.config_vector);
        for v in mine.chain(config).collect::<Vec<_>>() {
            if let Some(h) = r.held.get_mut(usize::from(v)) {
                *h = true;
            }
        }
        if self.planted && (r.mask_all || r.entries.iter().zip(r.held).any(|(e, h)| h && e.masked)) {
            self.f.forget_pending();
        }
    }

    /// What the reference sends now: the held vectors nothing masks.
    fn due(&mut self) -> Vec<(u64, u32)> {
        let r = &mut self.r;
        if !r.enabled || r.mask_all {
            return Vec::new();
        }
        let go = r.entries.iter().zip(&mut r.held).filter(|(e, h)| !e.masked && **h);
        go.map(|(e, h)| {
            *h = false;
            (e.addr, e.data)
        })
        .collect()
    }

    fn check(&mut self, bells: Vec<u16>) -> Result<(), Failure> {
        let due = self.due();
        let sent = std::mem::take(&mut *self.sent.0.lock().expect("messages"));
        if sent != due {
            return Err(Failure::assert("delivery", format!("sent {sent:x?}, the driver was due {due:x?}")));
        }
        let mut pba = [0u8; 8];
        self.msix_bar.read(PBA, &mut pba);
        let held = self.r.held.iter().enumerate().fold(0u64, |set, (v, &h)| set | u64::from(h) << v);
        if u64::from_le_bytes(pba) != held {
            return Err(Failure::assert("pending", format!("pending bits {:#b}, held {held:#b}", u64::from_le_bytes(pba))));
        }
        let (level, want) = (self.line.0.load(Ordering::SeqCst), self.r.isr != 0 && !self.r.intx_disabled && !self.r.enabled);
        if level != want {
            return Err(Failure::assert("intx", format!("INTA is {level}, expected {want} (ISR {:#b})", self.r.isr)));
        }
        let got = std::mem::take(&mut self.seen.lock().expect("seen").doorbells);
        if got != bells {
            return Err(Failure::assert("doorbell", format!("the device got {got:?}, due {bells:?}")));
        }
        Ok(())
    }
}

pub struct FunctionHost;

impl Host for FunctionHost {
    type App = Function;
    type Action = Act;
    type Reply = Value;
    type Snap = Value;

    fn open(&self, ctx: &HostCtx) -> Result<Function, Failure> {
        Function::new(ctx.bug.as_deref() == Some(BUG))
    }

    fn act(&self, t: &mut Function, action: Act, _ctx: &HostCtx) -> Result<Value, Failure> {
        let bells = t.step(&action);
        t.check(bells)?;
        Ok(json!({ "held": t.r.held }))
    }

    fn observe(&self, t: &Function, _ctx: &HostCtx) -> Option<Value> {
        Some(json!({ "enabled": t.r.enabled, "active": t.r.active, "held": t.r.held, "isr": t.r.isr }))
    }
}

pub struct VirtioPciTest;

impl Test for VirtioPciTest {
    type State = ();
    type Action = Act;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "virtio-pci".into(),
            description: Some(
                "emu_vmm::virtio::pci::VirtioPci: MSI-X, INTx, doorbells and resets in any order, against a reference".into(),
            ),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            hosts: vec!["function".into()],
            ..TestInfo::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("function", FunctionHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<Act>> {
        let mut c = vec![
            Choice::exact(Act::DriverOk).weight(6),
            Choice::exact(Act::ConfigChange).weight(3),
            Choice::exact(Act::ReadIsr).weight(2),
            Choice::exact(Act::Reset),
            Choice::exact(Act::Enable { on: true }).weight(5),
            Choice::exact(Act::MaskAll { on: false }).weight(2),
        ];
        c.push(Choice::exact(Act::Enable { on: false }));
        c.push(Choice::exact(Act::MaskAll { on: true }));
        for on in [false, true] {
            c.push(Choice::exact(Act::IntxDisable { on }));
        }
        for queues in 1..1 << QUEUES {
            c.push(Choice::exact(Act::Raise { queues }).weight(2));
        }
        for q in 0..QUEUES as u16 {
            c.push(Choice::exact(Act::Ready { q }));
            // Its own, the one queue 0 has, and none.
            for v in [q + 1, 1, VECTORS as u16] {
                c.push(Choice::exact(Act::Vector { q, v }));
            }
            for kernel in [false, true] {
                c.push(Choice::exact(Act::Doorbell { q, kernel }));
            }
        }
        for v in 0..VECTORS as u16 {
            c.push(Choice::exact(Act::Rewrite { v }));
            c.push(Choice::exact(Act::Mask { v, on: false }).weight(2));
            c.push(Choice::exact(Act::Mask { v, on: true }));
        }
        c.push(Choice::exact(Act::ConfigVector { v: 0 }).weight(2));
        c.push(Choice::exact(Act::ConfigVector { v: 1 }));
        c
    }

    fn act(&self, w: &mut World<'_, ()>, action: Act) -> Result<(), Failure> {
        w.send("function", action);
        Ok(())
    }

    fn reply(&self, _w: &mut World<'_, ()>, _sent: &Sent, _reply: Value) -> Result<(), Failure> {
        Ok(())
    }
}
