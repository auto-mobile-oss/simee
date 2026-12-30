//! virtio-pci transport, modern only (virtio 1.x, section 4.1): what x86 guests find at stock's
//! slots (`layout::x86`), serving the same [`VirtioDevice`]s the MMIO transport does.
//!
//! The function presents QEMU's layout for a modern virtio-pci device: vendor 1af4, device
//! `0x1040 + id`, revision 1, subsystem `1af4:id`; BAR1 (32-bit, 4 KiB) holds the MSI-X table at 0
//! and its pending bits at 0x800; BAR4 (64-bit prefetchable, 16 KiB) holds the common config at 0,
//! the ISR at 0x1000, the device config at 0x2000 and the notify area at 0x3000 (one 4-byte
//! doorbell per queue). The capability list is MSI-X, then the vendor capabilities for those four
//! and the PCI config access window, then one shared memory capability (type 8, the 24-byte
//! `virtio_pci_cap64`) per region the device has ([`VirtioDevice::shm_region`]), all in BAR2 (64-bit
//! prefetchable): the BAR sits where the regions do, so a device that maps host memory at its
//! region's guest-physical base (virtio-gpu's host-visible blobs) is mapped under the BAR. The VMM places both BARs; [`VirtioPci::regions`] says where
//! to put them on the MMIO bus. A guest that moves a BAR isn't followed.
//!
//! Interrupts: with MSI-X enabled, a used-ring interrupt sends each vector the driver gave a queue
//! and a config change the config vector, through an [`MsiSink`]; masked vectors set their pending
//! bit and send on unmask. With MSI-X off, the ISR and INTA (an [`IrqLine`], level, held until the
//! driver reads the ISR, and dropped while the command register's interrupt-disable bit is set or
//! MSI-X is on).
//!
//! The table has a vector for config changes and one per queue (`msix_vectors`), and a used-ring
//! interrupt sends only the vectors of the queues it is for: Linux then wakes the one handler with
//! work, on a CPU of its choice. A driver that shares a vector between queues gets it once.
use std::sync::{Arc, Mutex, MutexGuard};

use emu_hvf::GuestRam;
use emu_pciaddr::{MsixByte, PENDING, doorbell, msix_byte};

use super::transport::{Core, STATUS_FAILED};
use super::{ID_BLOCK, ID_NET, INT_CONFIG, INT_USED_RING, Interrupt, InterruptMessage, VirtioDevice, queue_bit};
use crate::bus::{MmioDevice, le_value, set_le};
use crate::devices::pci::{Bar, BarKind, ConfigSpace, PciConfig, PciFunction};
use crate::irq::{IrqLine, MsiSink};

/// virtio's PCI vendor ID (Red Hat / Qumranet).
pub const VENDOR_VIRTIO: u16 = 0x1af4;
/// A modern device's PCI device ID is this plus its virtio device ID.
pub const DEVICE_MODERN_BASE: u16 = 0x1040;

/// The MSI-X BAR and its size.
pub const MSIX_BAR: usize = 1;
pub const MSIX_BAR_SIZE: u64 = 0x1000;
/// The BAR with the virtio structures, and its size.
pub const CFG_BAR: usize = 4;
pub const CFG_BAR_SIZE: u64 = 0x4000;

const COMMON: u64 = 0x0000;
const ISR: u64 = 0x1000;
const DEVICE: u64 = 0x2000;
const NOTIFY: u64 = 0x3000;
/// Each structure's length in the BAR.
const REGION: u64 = 0x1000;
/// The common config's registers (virtio 1.0's layout, through `queue_device`).
const COMMON_LEN: usize = 0x38;
/// Queue `n`'s doorbell is at `NOTIFY + n * NOTIFY_MULTIPLIER` (its notify offset is `n`).
const NOTIFY_MULTIPLIER: u32 = 4;
/// The pending bits, after the table in the MSI-X BAR.
const PBA: u64 = PENDING;

/// The most MSI-X table entries: one word of pending bits.
const MSIX_MAX: usize = 64;
/// VIRTIO_MSI_NO_VECTOR: no interrupt for this source.
pub const NO_VECTOR: u16 = 0xffff;

const CAP_MSIX: u8 = 0x11;
const CAP_VENDOR: u8 = 0x09;
const CFG_COMMON: u8 = 1;
const CFG_NOTIFY: u8 = 2;
const CFG_ISR: u8 = 3;
const CFG_DEVICE: u8 = 4;
const CFG_PCI: u8 = 5;
const CFG_SHARED_MEMORY: u8 = 8;
/// The BAR holding the device's shared memory regions (QEMU's choice for virtio-gpu's hostmem).
pub const SHM_BAR: usize = 2;

/// MSI-X message control: enable and function mask.
const MSIX_ENABLE: u8 = 0x80;
const MSIX_MASKALL: u8 = 0x40;
/// Command register: INTx disable.
const COMMAND_INTX_DISABLE: u16 = 1 << 10;

/// Where the VMM put the function's BARs (guest-physical).
#[derive(Clone, Copy, Debug)]
pub struct VirtioPciBars {
    /// BAR1: the MSI-X table and pending bits, [`MSIX_BAR_SIZE`] bytes.
    pub msix: u64,
    /// BAR4: the virtio structures, [`CFG_BAR_SIZE`] bytes.
    pub cfg: u64,
}

/// The BAR (guest-physical base, size) that holds `regions` ((id, base, length)): a power of two
/// at least as large as their span, naturally aligned and containing all of them, as low as
/// possible. None when there are no (non-empty) regions.
fn shm_bar(regions: &[(u8, u64, u64)]) -> Option<(u64, u64)> {
    let live = || regions.iter().filter(|r| r.2 > 0);
    let lo = live().map(|r| r.1).min()?;
    let hi = live().map(|r| r.1.checked_add(r.2)).collect::<Option<Vec<_>>>()?.into_iter().max()?;
    let mut size = (hi - lo).next_power_of_two().max(0x1000);
    loop {
        let base = lo & !(size - 1);
        if hi <= base + size {
            return Some((base, size));
        }
        size = size.checked_mul(2)?;
    }
}

/// The PCI class stock gives each device (QEMU's choice: storage, network, other).
fn class_of(id: u32) -> u32 {
    match id {
        ID_BLOCK => 0x01_00_00,
        ID_NET => 0x02_00_00,
        _ => 0xff_00_00,
    }
}

/// The MSI-X table's size for a device with `queues` queues: a vector for config changes and one per
/// queue, or one the queues share where that is more than [`MSIX_MAX`].
fn msix_vectors(queues: usize) -> usize {
    if queues < MSIX_MAX { queues + 1 } else { 2 }
}

struct State {
    core: Core,
    device_features_sel: u32,
    driver_features_sel: u32,
    queue_sel: u16,
}

#[derive(Clone, Copy)]
struct Entry {
    addr: u64,
    data: u32,
    masked: bool,
}

impl Entry {
    /// The entry as the table shows it: address low and high, data, vector control.
    fn bytes(&self) -> [u8; 16] {
        let mut raw = [0; 16];
        raw[..8].copy_from_slice(&self.addr.to_le_bytes());
        raw[8..12].copy_from_slice(&self.data.to_le_bytes());
        raw[12] = u8::from(self.masked);
        raw
    }

    fn from_bytes(raw: [u8; 16]) -> Entry {
        let all = u128::from_le_bytes(raw);
        Entry { addr: all as u64, data: (all >> 64) as u32, masked: raw[12] & 1 != 0 }
    }
}

/// MSI-X and the vectors the driver assigned, under their own lock: a device raises from its
/// worker, or from a vCPU holding the transport's lock (a device served inline), so raising
/// never takes the transport's lock.
struct Msix {
    enabled: bool,
    function_masked: bool,
    table: Vec<Entry>,
    pending: u64,
    config_vector: u16,
    queue_vectors: Vec<u16>,
}

impl Msix {
    /// A vector the driver may give: one in the table, else none.
    fn valid(&self, v: u32) -> u16 {
        if (v as usize) < self.table.len() { v as u16 } else { NO_VECTOR }
    }

    fn forget_vectors(&mut self) {
        self.config_vector = NO_VECTOR;
        self.queue_vectors.fill(NO_VECTOR);
    }

    /// The vectors of a raise, as a set: each queue's in `queues`, and the config vector.
    fn vectors(&self, bits: u32, queues: u64) -> u64 {
        // NO_VECTOR is past the set.
        let bit = |v: u16| 1u64.checked_shl(u32::from(v)).unwrap_or(0);
        let mut set = 0;
        if bits & INT_USED_RING != 0 {
            for (q, &v) in self.queue_vectors.iter().enumerate() {
                if queues & queue_bit(q) != 0 {
                    set |= bit(v);
                }
            }
        }
        if bits & INT_CONFIG != 0 {
            set |= bit(self.config_vector);
        }
        set
    }

    /// Sends every pending vector that can go now; a masked one stays pending. It sends under the
    /// caller's lock, so none is on its way once the guest's store that masks it is done.
    fn release(&mut self, sink: &dyn MsiSink) {
        if !self.enabled || self.function_masked {
            return;
        }
        let mut left = self.pending;
        while left != 0 {
            let v = left.trailing_zeros();
            left &= left - 1;
            if let Some(e) = self.table.get(v as usize)
                && !e.masked
            {
                self.pending &= !(1 << v);
                sink.msi(e.addr, e.data);
            }
        }
    }
}

/// INTA, gated by the command register's interrupt-disable bit.
struct IntxGate {
    line: Arc<dyn IrqLine>,
    /// (level the ISR asks for, disabled, level driven)
    state: Mutex<(bool, bool, bool)>,
}

impl IntxGate {
    fn drive(&self, s: &mut (bool, bool, bool)) {
        let want = s.0 && !s.1;
        if want != s.2 {
            s.2 = want;
            self.line.set(want);
        }
    }

    fn set_disabled(&self, disabled: bool) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.1 = disabled;
        self.drive(&mut s);
    }
}

impl IrqLine for IntxGate {
    fn set(&self, level: bool) {
        let mut s = self.state.lock().unwrap_or_else(|p| p.into_inner());
        s.0 = level;
        self.drive(&mut s);
    }
}

/// Where the device's interrupts go: MSI-X vectors when enabled, else the ISR and INTA.
struct Router {
    msix: Mutex<Msix>,
    /// The ISR and the level INTA follows.
    isr: Interrupt,
    gate: Arc<IntxGate>,
    sink: Arc<dyn MsiSink>,
}

impl Router {
    fn lock(&self) -> MutexGuard<'_, Msix> {
        self.msix.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl InterruptMessage for Router {
    fn signal(&self, bits: u32, queues: u64) {
        let mut m = self.lock();
        if !m.enabled {
            drop(m);
            self.isr.raise(bits);
            return;
        }
        m.pending |= m.vectors(bits, queues);
        m.release(&*self.sink);
    }
}

/// One virtio-pci function: its config space (for the host bridge), its two BARs (for the MMIO
/// bus) and the device behind them.
pub struct VirtioPci {
    config: Mutex<ConfigSpace>,
    state: Mutex<State>,
    router: Arc<Router>,
    /// The interrupt the device raises: every raise goes to the router.
    irq: Arc<Interrupt>,
    mem: Arc<GuestRam>,
    bars: VirtioPciBars,
    msix_cap: usize,
    pci_cfg_cap: usize,
    shm_bar: Option<(u64, u64)>,
}

impl VirtioPci {
    /// `dev` behind a modern virtio-pci function whose BARs the VMM placed at `bars`; INTA drives
    /// `intx`, MSI-X messages go to `msi`.
    pub fn new(
        dev: Box<dyn VirtioDevice>,
        mem: Arc<GuestRam>,
        intx: Arc<dyn IrqLine>,
        msi: Arc<dyn MsiSink>,
        bars: VirtioPciBars,
    ) -> Arc<VirtioPci> {
        let id = dev.device_id();
        let nq = dev.num_queues();
        let regions: Vec<(u8, u64, u64)> =
            (0..=u8::MAX).filter_map(|r| dev.shm_region(r).filter(|&(_, len)| len > 0).map(|(base, len)| (r, base, len))).collect();
        let shm_bar = shm_bar(&regions);
        let mut bar_list = vec![
            (MSIX_BAR, Bar { kind: BarKind::Mem32, addr: bars.msix, size: MSIX_BAR_SIZE }),
            (CFG_BAR, Bar { kind: BarKind::Mem64Prefetch, addr: bars.cfg, size: CFG_BAR_SIZE }),
        ];
        if let Some((addr, size)) = shm_bar {
            bar_list.insert(1, (SHM_BAR, Bar { kind: BarKind::Mem64Prefetch, addr, size }));
        }
        let mut config = ConfigSpace::with_interrupt_pin(
            PciFunction { vendor: VENDOR_VIRTIO, device: DEVICE_MODERN_BASE + id as u16, class: class_of(id), bars: bar_list },
            1,
        )
        .with_revision(1)
        .with_subsystem(VENDOR_VIRTIO, id as u16);

        // MSI-X: message control (table size - 1; enable and mask writable), table and PBA.
        let mut body = Vec::new();
        body.extend_from_slice(&(msix_vectors(nq) as u16 - 1).to_le_bytes());
        body.extend_from_slice(&(MSIX_BAR as u32).to_le_bytes());
        body.extend_from_slice(&(PBA as u32 | MSIX_BAR as u32).to_le_bytes());
        let mut wmask = vec![0u8; body.len()];
        wmask[1] = MSIX_ENABLE | MSIX_MASKALL;
        let msix_cap = config.add_capability(CAP_MSIX, &body, &wmask);

        for (cfg_type, offset, extra) in
            [(CFG_COMMON, COMMON, None), (CFG_ISR, ISR, None), (CFG_DEVICE, DEVICE, None), (CFG_NOTIFY, NOTIFY, Some(NOTIFY_MULTIPLIER))]
        {
            let body = vendor_cap(cfg_type, CFG_BAR as u8, offset as u32, REGION as u32, extra);
            config.add_capability(CAP_VENDOR, &body, &vec![0; body.len()]);
        }
        // The PCI config access window: bar, offset and length are the driver's, then the data.
        let body = vendor_cap(CFG_PCI, 0, 0, 0, Some(0));
        let mut wmask = vec![0u8; body.len()];
        wmask[2] = 0xff;
        wmask[6..18].fill(0xff);
        let pci_cfg_cap = config.add_capability(CAP_VENDOR, &body, &wmask);
        if let Some((bar_base, _)) = shm_bar {
            for (region, base, len) in regions {
                let body = shm_cap(region, SHM_BAR as u8, base - bar_base, len);
                config.add_capability(CAP_VENDOR, &body, &vec![0; body.len()]);
            }
        }

        let gate = Arc::new(IntxGate { line: intx, state: Mutex::new((false, false, false)) });
        let router = Arc::new(Router {
            msix: Mutex::new(Msix {
                enabled: false,
                function_masked: false,
                table: vec![Entry { addr: 0, data: 0, masked: true }; msix_vectors(nq)],
                pending: 0,
                config_vector: NO_VECTOR,
                queue_vectors: vec![NO_VECTOR; nq],
            }),
            isr: Interrupt::new(gate.clone()),
            gate,
            sink: msi,
        });
        let irq = Arc::new(Interrupt::message(router.clone()));
        Arc::new(VirtioPci {
            config: Mutex::new(config),
            state: Mutex::new(State { core: Core::new(Some(dev)), device_features_sel: 0, driver_features_sel: 0, queue_sel: 0 }),
            router,
            irq,
            mem,
            bars,
            msix_cap,
            pci_cfg_cap,
            shm_bar,
        })
    }

    /// The function's BARs as (guest-physical base, length, device) for the MMIO bus.
    pub fn regions(self: &Arc<Self>) -> [(u64, u64, Arc<dyn MmioDevice>); 2] {
        [
            (self.bars.msix, MSIX_BAR_SIZE, Arc::new(BarRegion { f: self.clone(), bar: MSIX_BAR })),
            (self.bars.cfg, CFG_BAR_SIZE, Arc::new(BarRegion { f: self.clone(), bar: CFG_BAR })),
        ]
    }

    /// The shared memory BAR as (guest-physical base, size), if the device has regions. The device
    /// serves it itself (the host memory it maps there), so it isn't one of [`regions`](Self::regions).
    pub fn shm_bar(&self) -> Option<(u64, u64)> {
        self.shm_bar
    }

    /// How many queues the device has.
    pub fn queue_count(&self) -> usize {
        self.lock().core.queues.len()
    }

    /// Queue `queue`'s doorbell (guest-physical), for an ioeventfd.
    pub fn notify_address(&self, queue: u16) -> u64 {
        self.bars.cfg + NOTIFY + u64::from(queue) * u64::from(NOTIFY_MULTIPLIER)
    }

    /// The doorbell `queue`'s worker sleeps on, if a hypervisor may ring it itself.
    pub fn doorbell(&self, queue: u16) -> Option<Arc<super::Doorbell>> {
        self.lock().core.dev.as_ref()?.doorbell(queue)
    }

    /// The driver's notification of `queue`, arriving some other way than a store to its
    /// doorbell (an ioeventfd): the same as the store.
    pub fn queue_notify(&self, queue: u32) {
        self.lock().core.notify(queue);
    }

    /// Clears the pending bits, as a transport that loses what it holds while masked would: the
    /// planted bug of `tear`'s `virtio-pci` model.
    #[cfg(feature = "tear")]
    pub fn forget_pending(&self) {
        self.router.lock().pending = 0;
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    fn config_lock(&self) -> MutexGuard<'_, ConfigSpace> {
        self.config.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// A read of `data.len()` bytes at `offset` in BAR `bar`.
    fn bar_read(&self, bar: usize, offset: u64, data: &mut [u8]) {
        match (bar, offset) {
            (MSIX_BAR, _) => self.msix_read(offset, data),
            (CFG_BAR, COMMON..ISR) => self.common_read(offset - COMMON, data),
            (CFG_BAR, ISR..DEVICE) => {
                // Reading the ISR acknowledges it (and drops INTA).
                let isr = &self.router.isr;
                let v = if offset == ISR { isr.status() } else { 0 };
                isr.ack(v);
                set_le(data, u64::from(v));
            }
            (CFG_BAR, DEVICE..NOTIFY) => match self.lock().core.dev.as_ref() {
                Some(d) => d.read_config(offset - DEVICE, data),
                None => data.fill(0),
            },
            _ => data.fill(0),
        }
    }

    /// A write of `data` at `offset` in BAR `bar`.
    fn bar_write(&self, bar: usize, offset: u64, data: &[u8]) {
        match (bar, offset) {
            (MSIX_BAR, _) => self.msix_write(offset, data),
            (CFG_BAR, COMMON..ISR) => self.common_write(offset - COMMON, data),
            (CFG_BAR, DEVICE..NOTIFY) => {
                if let Some(d) = self.lock().core.dev.as_mut() {
                    d.write_config(offset - DEVICE, data);
                }
            }
            (CFG_BAR, NOTIFY..CFG_BAR_SIZE) => {
                let mut s = self.lock();
                if let Some(q) = doorbell(offset - NOTIFY, NOTIFY_MULTIPLIER, s.core.queues.len() as u16) {
                    s.core.notify(u32::from(q));
                }
            }
            _ => {}
        }
    }

    fn common_read(&self, offset: u64, data: &mut [u8]) {
        let s = self.lock();
        let m = self.router.lock();
        let sel = usize::from(s.queue_sel);
        let q = s.core.queues.get(sel).copied();
        let max = s.core.queue_max_size();
        let mut r = [0u8; COMMON_LEN];
        let mut put = |at: usize, bytes: &[u8]| r[at..at + bytes.len()].copy_from_slice(bytes);
        put(0x00, &s.device_features_sel.to_le_bytes());
        put(0x04, &s.core.offered_word(s.device_features_sel).to_le_bytes());
        put(0x08, &s.driver_features_sel.to_le_bytes());
        let drv = match s.driver_features_sel {
            0 => s.core.driver_features as u32,
            1 => (s.core.driver_features >> 32) as u32,
            _ => 0,
        };
        put(0x0c, &drv.to_le_bytes());
        put(0x10, &m.config_vector.to_le_bytes());
        put(0x12, &(s.core.queues.len() as u16).to_le_bytes());
        put(0x14, &[s.core.status as u8, 0]);
        put(0x16, &s.queue_sel.to_le_bytes());
        if let Some(q) = q {
            let size = if q.num == 0 { max } else { q.num as u16 };
            put(0x18, &size.to_le_bytes());
            put(0x1a, &m.queue_vectors[sel].to_le_bytes());
            put(0x1c, &u16::from(q.ready).to_le_bytes());
            put(0x1e, &s.queue_sel.to_le_bytes());
            put(0x20, &q.desc.to_le_bytes());
            put(0x28, &q.driver.to_le_bytes());
            put(0x30, &q.device.to_le_bytes());
        }
        drop((m, s));
        for (i, b) in data.iter_mut().enumerate() {
            *b = r.get(offset as usize + i).copied().unwrap_or(0);
        }
    }

    /// The driver sets the device up or takes it down: a reset that was put off
    /// ([`Core::reset`]) happens now, and the vectors go with it.
    fn forget(&self, s: &mut State) {
        if s.core.forget() {
            self.router.lock().forget_vectors();
        }
    }

    fn common_write(&self, offset: u64, data: &[u8]) {
        if data.len() == 8 {
            // A 64-bit store to a queue address: its two halves.
            self.common_write(offset, &data[..4]);
            self.common_write(offset + 4, &data[4..]);
            return;
        }
        let v = le_value(data) as u32;
        let mut s = self.lock();
        let sel = usize::from(s.queue_sel);
        match (offset, data.len()) {
            (0x00, 4) => s.device_features_sel = v,
            (0x08, 4) => s.driver_features_sel = v,
            (0x0c, 4) => {
                let sel = s.driver_features_sel;
                s.core.write_driver_features(sel, v);
            }
            (0x10, 2) => {
                self.forget(&mut s);
                let mut m = self.router.lock();
                m.config_vector = m.valid(v);
            }
            (0x14, 1) => {
                if v == 0 {
                    s.core.reset();
                    // A driver that ends without vectors writes nothing more before it frees its rings, so its reset can't
                    // wait for that. One that resumes has MSI-X back on by now.
                    if !self.router.lock().enabled {
                        s.core.forget();
                    }
                    let mut m = self.router.lock();
                    if !s.core.keeps() {
                        m.forget_vectors();
                    }
                    // What the last driver missed isn't the next one's.
                    m.pending = 0;
                    drop(m);
                    self.router.isr.ack(u32::MAX);
                } else {
                    if s.core.keeps() && v & STATUS_FAILED != 0 {
                        self.forget(&mut s);
                    }
                    s.core.write_status(v, &self.mem, &self.irq);
                }
            }
            (0x16, 2) => s.queue_sel = v as u16,
            (0x18, 2) => {
                let max = u32::from(s.core.queue_max_size());
                self.forget(&mut s);
                if let Some(q) = s.core.queue_mut(sel)
                    && !q.ready
                    && v.is_power_of_two()
                    && v <= max
                {
                    q.num = v;
                }
            }
            (0x1a, 2) => {
                self.forget(&mut s);
                // Over PCI a driver can't clear `queue_enable`. What Linux does as it takes a running queue away (it frees the
                // rings right after, as when the guest suspends) is this.
                if v == u32::from(NO_VECTOR) {
                    s.core.set_ready(sel, false);
                }
                let mut m = self.router.lock();
                let v = m.valid(v);
                if let Some(qv) = m.queue_vectors.get_mut(sel) {
                    *qv = v;
                }
            }
            (0x1c, 2) => {
                let max = u32::from(s.core.queue_max_size());
                self.forget(&mut s);
                if let Some(q) = s.core.queue_mut(sel)
                    && v == 1
                {
                    if q.num == 0 {
                        q.num = max;
                    }
                    q.ready = true;
                }
            }
            (0x20..=0x37, 4) => {
                self.forget(&mut s);
                if let Some(q) = s.core.queue_mut(sel) {
                    let field = match offset {
                        0x20 | 0x24 => &mut q.desc,
                        0x28 | 0x2c => &mut q.driver,
                        _ => &mut q.device,
                    };
                    if offset & 4 == 0 {
                        *field = (*field & !0xffff_ffff) | u64::from(v);
                    } else {
                        *field = (*field & 0xffff_ffff) | (u64::from(v) << 32);
                    }
                }
            }
            _ => {}
        }
    }

    /// The MSI-X table (16 bytes per entry: address low, high, data, vector control) and the
    /// pending bits.
    fn msix_read(&self, offset: u64, data: &mut [u8]) {
        let m = self.router.lock();
        for (i, b) in data.iter_mut().enumerate() {
            *b = match msix_byte(offset, i, m.table.len()) {
                MsixByte::Entry { entry, byte } => m.table[entry].bytes()[byte],
                MsixByte::Pending { shift } => (m.pending >> shift) as u8,
                MsixByte::Reserved => 0,
            };
        }
    }

    fn msix_write(&self, offset: u64, data: &[u8]) {
        let mut m = self.router.lock();
        let vectors = m.table.len();
        // An access is to one entry; bytes past its end are dropped.
        let MsixByte::Entry { entry, .. } = msix_byte(offset, 0, vectors) else { return };
        let mut raw = m.table[entry].bytes();
        for (i, &b) in data.iter().enumerate() {
            if let MsixByte::Entry { entry: e, byte } = msix_byte(offset, i, vectors)
                && e == entry
            {
                raw[byte] = b;
            }
        }
        m.table[entry] = Entry::from_bytes(raw);
        m.release(&*self.router.sink);
    }

    /// Does a config access of `len` bytes at `offset` touch the PCI config access window's data?
    fn touches_window(&self, offset: usize, len: usize) -> bool {
        let data = self.pci_cfg_cap + 16;
        offset < data + 4 && data < offset + len
    }

    /// The window's BAR, offset and length, as the driver set them, if they name an access.
    fn window(c: &ConfigSpace, cap: usize) -> Option<(usize, u64, usize)> {
        let mut b = [0u8; 12];
        c.read(cap + 4, &mut b);
        let bar = usize::from(b[0]);
        let offset = u64::from(u32::from_le_bytes([b[4], b[5], b[6], b[7]]));
        let len = u32::from_le_bytes([b[8], b[9], b[10], b[11]]) as usize;
        matches!(len, 1 | 2 | 4).then_some((bar, offset, len))
    }
}

/// A virtio vendor capability's body (after its ID and next pointer): length, type, BAR,
/// padding, offset, length, and `extra` (the notify multiplier, or the window's data).
fn vendor_cap(cfg_type: u8, bar: u8, offset: u32, length: u32, extra: Option<u32>) -> Vec<u8> {
    let cap_len = if extra.is_some() { 20 } else { 16 };
    let mut b = vec![cap_len, cfg_type, bar, 0, 0, 0];
    b.extend_from_slice(&offset.to_le_bytes());
    b.extend_from_slice(&length.to_le_bytes());
    if let Some(x) = extra {
        b.extend_from_slice(&x.to_le_bytes());
    }
    b
}

/// A shared memory capability, `struct virtio_pci_cap64` (virtio 1.2, 4.1.4.7): the generic
/// capability with the region's `id` where the padding starts, then the high halves of the offset
/// and length. Linux reads the high halves whatever the capability's length says.
fn shm_cap(region: u8, bar: u8, offset: u64, length: u64) -> Vec<u8> {
    let mut b = vec![24, CFG_SHARED_MEMORY, bar, region, 0, 0];
    b.extend_from_slice(&(offset as u32).to_le_bytes());
    b.extend_from_slice(&(length as u32).to_le_bytes());
    b.extend_from_slice(&((offset >> 32) as u32).to_le_bytes());
    b.extend_from_slice(&((length >> 32) as u32).to_le_bytes());
    b
}

impl PciConfig for VirtioPci {
    fn config_read(&self, offset: usize, data: &mut [u8]) {
        if self.touches_window(offset, data.len()) {
            // The window reads the BAR it names into its data field first.
            let w = Self::window(&self.config_lock(), self.pci_cfg_cap);
            if let Some((bar, off, len)) = w {
                let mut buf = [0u8; 4];
                self.bar_read(bar, off, &mut buf[..len]);
                self.config_lock().write(self.pci_cfg_cap + 16, &buf);
            }
        }
        self.config_lock().read(offset, data);
    }

    fn config_write(&self, offset: usize, data: &[u8]) {
        let mut c = self.config_lock();
        c.write(offset, data);
        let mut ctl = [0u8; 1];
        c.read(self.msix_cap + 3, &mut ctl);
        let command = c.command();
        let window = if self.touches_window(offset, data.len()) {
            Self::window(&c, self.pci_cfg_cap).map(|(bar, off, len)| {
                let mut buf = [0u8; 4];
                c.read(self.pci_cfg_cap + 16, &mut buf);
                (bar, off, buf, len)
            })
        } else {
            None
        };
        drop(c);
        // A function with MSI-X on may not use INTA, whatever the ISR still holds.
        let msix_on = ctl[0] & MSIX_ENABLE != 0;
        self.router.gate.set_disabled(msix_on || command & COMMAND_INTX_DISABLE != 0);
        let mut m = self.router.lock();
        m.enabled = msix_on;
        m.function_masked = ctl[0] & MSIX_MASKALL != 0;
        m.release(&*self.router.sink);
        drop(m);
        if let Some((bar, off, buf, len)) = window {
            self.bar_write(bar, off, &buf[..len]);
        }
    }
}

/// One of a function's BARs on the MMIO bus.
struct BarRegion {
    f: Arc<VirtioPci>,
    bar: usize,
}

impl MmioDevice for BarRegion {
    fn read(&self, offset: u64, data: &mut [u8]) {
        self.f.bar_read(self.bar, offset, data);
    }

    fn write(&self, offset: u64, data: &[u8]) {
        self.f.bar_write(self.bar, offset, data);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;
    use crate::devices::pci::PciBus;
    use crate::disk::Disk;
    use crate::irq::{TestLine, TestMsi};
    use crate::layout::x86::{RNG_SLOT, disk_slot};
    use crate::virtio::blk::Blk;
    use crate::virtio::queue::tests::{Driver, RAM_BASE};
    use crate::virtio::rng::Rng;
    use crate::virtio::transport::{F_VERSION_1, STATUS_ACKNOWLEDGE, STATUS_DRIVER, STATUS_DRIVER_OK, STATUS_FEATURES_OK};

    const APIC_MSG: u64 = 0xfee0_0000;

    struct Board {
        bus: PciBus,
        fns: Vec<(u8, Arc<VirtioPci>)>,
        intx: Arc<TestLine>,
        msi: Arc<TestMsi>,
        mem: Arc<GuestRam>,
    }

    /// Stock's bus: the bridges, a disk at 00:03.0 and virtio-rng at 00:08.0, BARs in the hole.
    fn board(disk: Option<Blk>) -> Board {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let intx = Arc::new(TestLine::default());
        let msi = Arc::new(TestMsi::default());
        let bus = PciBus::pc();
        let mut fns = Vec::new();
        let mut devs: Vec<(u8, Box<dyn VirtioDevice>)> = vec![(RNG_SLOT, Box::new(Rng::new()))];
        if let Some(b) = disk {
            devs.insert(0, (disk_slot("system").expect("slot"), Box::new(b)));
        }
        for (slot, dev) in devs {
            let base = 0xc000_0000 + u64::from(slot) * 0x10_0000;
            let f = VirtioPci::new(dev, mem.clone(), intx.clone(), msi.clone(), VirtioPciBars { msix: base, cfg: base + 0x8_0000 });
            bus.add(slot, 0, f.clone());
            fns.push((slot, f));
        }
        Board { bus, fns, intx, msi, mem }
    }

    impl Board {
        fn addr(dev: u8, reg: usize) -> u32 {
            0x8000_0000 | (u32::from(dev) << 11) | reg as u32
        }
        /// `outl(addr, 0xcf8); inl(0xcfc)`, as Linux's `pci_conf1_read`.
        fn cfg32(&self, dev: u8, reg: usize) -> u32 {
            self.bus.config_address_write(Self::addr(dev, reg & !3));
            let mut b = [0u8; 4];
            self.bus.config_data_read((reg & 3) as u8, &mut b);
            u32::from_le_bytes(b)
        }
        fn cfg8(&self, dev: u8, reg: usize) -> u8 {
            self.bus.config_address_write(Self::addr(dev, reg & !3));
            let mut b = [0u8; 1];
            self.bus.config_data_read((reg & 3) as u8, &mut b);
            b[0]
        }
        fn set32(&self, dev: u8, reg: usize, v: u32) {
            self.bus.config_address_write(Self::addr(dev, reg));
            self.bus.config_data_write(0, &v.to_le_bytes());
        }
        fn set16(&self, dev: u8, reg: usize, v: u16) {
            self.bus.config_address_write(Self::addr(dev, reg & !3));
            self.bus.config_data_write((reg & 3) as u8, &v.to_le_bytes());
        }
        fn f(&self, slot: u8) -> &Arc<VirtioPci> {
            &self.fns.iter().find(|(s, _)| *s == slot).expect("function").1
        }
    }

    /// The capability list as Linux walks it: (offset, ID, virtio cfg_type or 0).
    fn caps(b: &Board, dev: u8) -> Vec<(usize, u8, u8)> {
        assert_ne!((b.cfg32(dev, 0x04) >> 16) & 0x10, 0, "status says there's a capability list");
        let mut out = Vec::new();
        let mut at = usize::from(b.cfg8(dev, 0x34) & !3);
        while at != 0 {
            let id = b.cfg8(dev, at);
            let ty = if id == CAP_VENDOR { b.cfg8(dev, at + 3) } else { 0 };
            out.push((at, id, ty));
            at = usize::from(b.cfg8(dev, at + 1) & !3);
            assert!(out.len() < 48, "capability loop");
        }
        out
    }

    /// Linux's bus scan: every slot's vendor and device, header type and functions, class, the
    /// BARs sized by writing all ones, and the capability list.
    #[test]
    fn the_bus_enumerates_as_linux_scans_it() {
        let b = board(Some(Blk::new(test_disk("enum", 4096), "system")));
        // `pci_check_type1`: the address register reads back as written.
        b.bus.config_address_write(0x8000_0000);
        assert_eq!(b.bus.config_address_read(), 0x8000_0000);
        let mut found = Vec::new();
        for dev in 0..32u8 {
            let id = b.cfg32(dev, 0);
            if id == u32::MAX {
                continue;
            }
            let multi = b.cfg8(dev, 0x0e) & 0x80 != 0;
            found.push((dev, 0, id, b.cfg32(dev, 0x08) >> 8));
            if multi {
                for func in 1..8u8 {
                    b.bus.config_address_write(0x8000_0000 | (u32::from(dev) << 11) | (u32::from(func) << 8));
                    let mut v = [0u8; 4];
                    b.bus.config_data_read(0, &mut v);
                    assert_eq!(u32::from_le_bytes(v), u32::MAX, "00:{dev:02x}.{func} is empty");
                }
            }
        }
        assert_eq!(
            found,
            [
                (0, 0, 0x1237_8086, 0x06_00_00),
                (1, 0, 0x7000_8086, 0x06_01_00),
                (3, 0, 0x1042_1af4, 0x01_00_00),
                (8, 0, 0x1044_1af4, 0xff_00_00),
            ]
        );
        assert_eq!(b.cfg8(0, 0x08), 2, "i440FX revision");
        assert_eq!(b.cfg8(1, 0x0e), 0x80, "PIIX3 is multi-function");
        assert_eq!(b.cfg32(1, 0x60), 0x8080_8080, "PIRQ routes power on disabled");
        b.set32(1, 0x60, 0x0b0b_0a0a);
        assert_eq!(b.cfg32(1, 0x60), 0x0b0b_0a0a, "and the VMM or firmware routes them");
        assert_eq!(b.cfg32(3, 0x2c), 0x0002_1af4, "subsystem: virtio vendor, device ID");
        assert_eq!(b.cfg8(3, 0x08), 1, "modern devices are revision 1");
        assert_eq!(b.cfg8(3, 0x3d), 1, "INTA");
        // Another bus, or the enable bit clear: nothing answers.
        b.bus.config_address_write(0x8001_0000);
        let mut v = [0u8; 4];
        b.bus.config_data_read(0, &mut v);
        assert_eq!(v, [0xff; 4]);
        b.bus.config_address_write(0x0000_1800);
        b.bus.config_data_read(0, &mut v);
        assert_eq!(v, [0xff; 4]);

        // BAR sizing, as `__pci_read_base`: save, write all ones, read the mask, restore.
        let base = 0xc030_0000u32;
        let sizes: Vec<_> = (0..6)
            .map(|i| {
                let reg = 0x10 + 4 * i;
                let saved = b.cfg32(3, reg);
                b.set32(3, reg, u32::MAX);
                let mask = b.cfg32(3, reg);
                b.set32(3, reg, saved);
                (saved, mask)
            })
            .collect();
        assert_eq!(sizes[0], (0, 0), "BAR0 unused");
        assert_eq!(sizes[1], (base, 0xffff_f000), "BAR1: 32-bit, 4 KiB");
        assert_eq!(sizes[4], ((base + 0x8_0000) | 0xc, 0xffff_c00c), "BAR4: 64-bit prefetchable, 16 KiB");
        assert_eq!(sizes[5], (0, u32::MAX), "BAR4's high half");
        assert_eq!(b.cfg32(3, 0x14), base, "restored");

        // The capability list: MSI-X, then common, ISR, device, notify and the access window.
        let list = caps(&b, 3);
        let kinds: Vec<_> = list.iter().map(|&(_, id, ty)| (id, ty)).collect();
        assert_eq!(kinds, [(CAP_MSIX, 0), (9, 1), (9, 3), (9, 4), (9, 2), (9, 5)]);
        let (msix, ..) = list[0];
        assert_eq!((b.cfg32(3, msix) >> 16) & 0x7ff, 1, "table size: the config vector and the one queue's");
        assert_eq!([b.cfg32(3, msix + 4), b.cfg32(3, msix + 8)], [1, 0x801], "table at BAR1+0, PBA at BAR1+0x800");
        let at = |ty: u8| list.iter().find(|c| c.2 == ty).expect("cap").0;
        for (ty, off) in [(1, COMMON), (3, ISR), (4, DEVICE), (2, NOTIFY)] {
            let c = at(ty);
            assert_eq!(b.cfg8(3, c + 4), CFG_BAR as u8);
            assert_eq!([b.cfg32(3, c + 8), b.cfg32(3, c + 12)], [off as u32, REGION as u32]);
        }
        assert_eq!(b.cfg8(3, at(2) + 2), 20, "notify cap length");
        assert_eq!(b.cfg32(3, at(2) + 16), NOTIFY_MULTIPLIER);
        // The capabilities themselves are read-only.
        b.set32(3, at(1) + 8, 0x1234);
        assert_eq!(b.cfg32(3, at(1) + 8), COMMON as u32);
    }

    fn test_disk(name: &str, len: usize) -> Disk {
        let path = std::env::temp_dir().join(format!("emu-virtio-pci-{name}-{}", std::process::id()));
        let data: Vec<u8> = (0..len).map(|i| (i / 512) as u8 ^ 0x5a).collect();
        std::fs::write(&path, data).expect("image");
        let disk = Disk::ephemeral(&path).expect("disk");
        let _ = std::fs::remove_file(&path);
        disk
    }

    /// The driver's side of the common config, as Linux's `virtio_pci_modern` reaches it.
    struct Common<'a>(&'a Arc<VirtioPci>);

    impl Common<'_> {
        fn r(&self, off: u64, len: usize) -> u64 {
            let mut b = [0u8; 8];
            self.0.bar_read(CFG_BAR, COMMON + off, &mut b[..len]);
            u64::from_le_bytes(b)
        }
        fn w(&self, off: u64, len: usize, v: u64) {
            self.0.bar_write(CFG_BAR, COMMON + off, &v.to_le_bytes()[..len]);
        }
        fn status(&self) -> u32 {
            self.r(0x14, 1) as u32
        }
        fn set_status(&self, v: u32) {
            self.w(0x14, 1, u64::from(v));
        }
    }

    /// Programs MSI-X entry `i` and unmasks it, through BAR1.
    fn msix_entry(f: &VirtioPci, i: u64, data: u32) {
        f.bar_write(MSIX_BAR, 16 * i, &(APIC_MSG as u32).to_le_bytes());
        f.bar_write(MSIX_BAR, 16 * i + 4, &0u32.to_le_bytes());
        f.bar_write(MSIX_BAR, 16 * i + 8, &data.to_le_bytes());
        f.bar_write(MSIX_BAR, 16 * i + 12, &0u32.to_le_bytes());
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(60);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// virtio-blk over virtio-pci, as Linux brings it up: MSI-X on, reset, feature negotiation,
    /// the config vector, queue 0 (size, vector, rings, enable), DRIVER_OK; then one read
    /// request through the doorbell, completed with the queue's MSI-X message. The device is
    /// the same `Blk` the MMIO transport serves.
    #[test]
    fn a_disk_reads_over_virtio_pci_with_msix() {
        let slot = disk_slot("system").expect("slot");
        let b = board(Some(Blk::new(test_disk("read", 8 * 512), "system")));
        let f = b.f(slot).clone();
        let msix = caps(&b, slot)[0].0;
        // `pci_alloc_irq_vectors`: enable MSI-X with the function masked, program, unmask; INTx
        // off.
        b.set16(slot, msix + 2, u16::from(MSIX_ENABLE | MSIX_MASKALL) << 8 | 1);
        msix_entry(&f, 0, 0x41);
        msix_entry(&f, 1, 0x42);
        b.set16(slot, msix + 2, u16::from(MSIX_ENABLE) << 8);
        b.set16(slot, 0x04, 0x0406);

        let c = Common(&f);
        c.set_status(0);
        c.set_status(STATUS_ACKNOWLEDGE);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        c.w(0x00, 4, 0);
        let lo = c.r(0x04, 4);
        c.w(0x00, 4, 1);
        let hi = c.r(0x04, 4);
        let offered = lo | hi << 32;
        assert_ne!(offered & F_VERSION_1, 0);
        let want = F_VERSION_1 | (1 << 2) | (1 << 40); // VERSION_1, SEG_MAX, one never offered
        for sel in 0..2u64 {
            c.w(0x08, 4, sel);
            c.w(0x0c, 4, (want >> (32 * sel)) & 0xffff_ffff);
        }
        c.w(0x08, 4, 1);
        assert_eq!(c.r(0x0c, 4), 1, "the unoffered feature is dropped");
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        assert_ne!(c.status() & STATUS_FEATURES_OK, 0, "features accepted");

        c.w(0x10, 2, 0);
        assert_eq!(c.r(0x10, 2), 0, "config vector 0");
        c.w(0x10, 2, 7);
        assert_eq!(c.r(0x10, 2), u64::from(NO_VECTOR), "a vector past the table reads back as none");
        c.w(0x10, 2, 0);
        assert_eq!(c.r(0x12, 2), 1, "one queue");
        c.w(0x16, 2, 0);
        assert_eq!(c.r(0x18, 2), 256, "queue 0's maximum size");
        let mut drv = Driver::at(RAM_BASE + 0x1000, 16);
        c.w(0x18, 2, 16);
        c.w(0x1a, 2, 1);
        assert_eq!(c.r(0x1a, 2), 1, "queue vector 1");
        c.w(0x20, 8, drv.cfg.desc);
        c.w(0x28, 4, drv.cfg.avail);
        c.w(0x2c, 4, 0);
        c.w(0x30, 8, drv.cfg.used);
        assert_eq!([c.r(0x20, 8), c.r(0x28, 8), c.r(0x30, 8)], [drv.cfg.desc, drv.cfg.avail, drv.cfg.used]);
        let notify_off = c.r(0x1e, 2);
        c.w(0x1c, 2, 1);
        assert_eq!(c.r(0x1c, 2), 1);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);
        assert_eq!(c.status(), 0xf);

        // The device config: capacity in sectors.
        let mut cap = [0u8; 8];
        f.bar_read(CFG_BAR, DEVICE, &mut cap);
        assert_eq!(u64::from_le_bytes(cap), 8);

        // One read: header (type IN, sector 2), a 1 KiB buffer, the status byte.
        let (hdr, buf) = (RAM_BASE + 0x8000, RAM_BASE + 0x9000);
        let mut h = [0u8; 16];
        h[8..].copy_from_slice(&2u64.to_le_bytes());
        b.mem.write(hdr, &h).expect("header");
        b.mem.write(hdr + 16, &[0xff]).expect("status");
        drv.push(&b.mem, &[(hdr, 16, false), (buf, 1024, true), (hdr + 16, 1, true)]);
        // `vp_notify`: the queue index to its doorbell.
        f.bar_write(CFG_BAR, NOTIFY + notify_off * u64::from(NOTIFY_MULTIPLIER), &0u16.to_le_bytes());
        assert_eq!(f.notify_address(0), 0xc030_0000 + 0x8_0000 + NOTIFY);
        until("the request completes", || drv.used_idx(&b.mem) == 1);
        let mut got = vec![0u8; 1024];
        b.mem.read(buf, &mut got).expect("buffer");
        assert!(got[..512].iter().all(|&x| x == 2 ^ 0x5a) && got[512..].iter().all(|&x| x == 3 ^ 0x5a), "sectors 2 and 3");
        let mut st = [0u8; 1];
        b.mem.read(hdr + 16, &mut st).expect("status");
        assert_eq!(st, [0], "S_OK");
        until("the queue's vector fires", || !b.msi.0.lock().expect("msi").is_empty());
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x42)], "the queue's vector, not the config one");
        assert!(!b.intx.level(), "no INTx with MSI-X on");

        // A reset drops the vectors with the rest.
        c.set_status(0);
        assert_eq!([c.r(0x10, 2), c.r(0x1a, 2), c.r(0x1c, 2)], [u64::from(NO_VECTOR), u64::from(NO_VECTOR), 0]);
        assert_eq!(c.r(0x18, 2), 256, "the size is back to the maximum");
    }

    /// Brings virtio-rng up with queue 0 on `vector` and returns its driver; requests are served
    /// on the notifying thread, so interrupts arrive before the doorbell write returns.
    fn rng_up(b: &Board, vector: u16) -> Driver {
        let f = b.f(RNG_SLOT);
        let c = Common(f);
        c.set_status(0);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        c.w(0x08, 4, 1);
        c.w(0x0c, 4, 1);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        let drv = Driver::at(RAM_BASE + 0x1000, 8);
        c.w(0x16, 2, 0);
        c.w(0x18, 2, 8);
        c.w(0x1a, 2, u64::from(vector));
        c.w(0x20, 8, drv.cfg.desc);
        c.w(0x28, 8, drv.cfg.avail);
        c.w(0x30, 8, drv.cfg.used);
        c.w(0x1c, 2, 1);
        c.set_status(0xf);
        drv
    }

    fn rng_request(b: &Board, drv: &mut Driver) {
        drv.push(&b.mem, &[(RAM_BASE + 0x8000, 16, true)]);
        b.f(RNG_SLOT).bar_write(CFG_BAR, NOTIFY, &0u16.to_le_bytes());
    }

    /// A masked entry, or the whole function masked, holds its message as a pending bit and sends
    /// it on unmask, once.
    #[test]
    fn msix_masking_holds_messages_until_unmasked() {
        let b = board(None);
        let f = b.f(RNG_SLOT).clone();
        let msix = caps(&b, RNG_SLOT)[0].0;
        b.set16(RNG_SLOT, msix + 2, u16::from(MSIX_ENABLE) << 8);
        f.bar_write(MSIX_BAR, 16, &(APIC_MSG as u32).to_le_bytes());
        f.bar_write(MSIX_BAR, 24, &0x51u32.to_le_bytes());
        let mut ctl = [0u8; 4];
        f.bar_read(MSIX_BAR, 28, &mut ctl);
        assert_eq!(ctl, [1, 0, 0, 0], "entries power on masked");
        let mut drv = rng_up(&b, 1);

        rng_request(&b, &mut drv);
        assert_eq!(drv.used_idx(&b.mem), 1);
        assert!(b.msi.take().is_empty(), "masked: nothing sent");
        let mut pba = [0u8; 8];
        f.bar_read(MSIX_BAR, PBA, &mut pba);
        assert_eq!(u64::from_le_bytes(pba), 0b10, "vector 1 pending");
        f.bar_write(MSIX_BAR, 28, &0u32.to_le_bytes());
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x51)], "sent on unmask");
        f.bar_read(MSIX_BAR, PBA, &mut pba);
        assert_eq!(u64::from_le_bytes(pba), 0, "and no longer pending");

        // The function mask in the capability holds every vector the same way.
        b.set16(RNG_SLOT, msix + 2, u16::from(MSIX_ENABLE | MSIX_MASKALL) << 8);
        rng_request(&b, &mut drv);
        assert!(b.msi.take().is_empty());
        b.set16(RNG_SLOT, msix + 2, u16::from(MSIX_ENABLE) << 8);
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x51)]);
        rng_request(&b, &mut drv);
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x51)], "unmasked: sent at once");
        assert!(!b.intx.level());
    }

    /// Each queue has a vector of its own, and a raise sends only those of the queues it is for;
    /// queues the driver gave one vector get it once.
    #[test]
    fn a_raise_reaches_the_vectors_of_its_queues() {
        let b = shm_board(Vec::new());
        let f = b.f(9).clone();
        let queues = f.queue_count();
        assert_eq!(queues, 3);
        let msix = caps(&b, 9)[0].0;
        assert_eq!((b.cfg32(9, msix) >> 16) & 0x7ff, 3, "table size: config and three queues");
        b.set16(9, msix + 2, u16::from(MSIX_ENABLE) << 8);
        let c = Common(&f);
        c.w(0x10, 2, 0);
        for v in 0..4 {
            msix_entry(&f, v, 0x60 + v as u32);
        }
        let assign = |vectors: [u64; 3]| {
            for (q, v) in vectors.into_iter().enumerate() {
                c.w(0x16, 2, q as u64);
                c.w(0x1a, 2, v);
                assert_eq!(c.r(0x1a, 2), v);
            }
        };
        assign([1, 2, 3]);
        f.irq.raise_queues(queue_bit(1));
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x62)], "queue 1's alone");
        f.irq.raise_queues(queue_bit(0) | queue_bit(2));
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x61), (APIC_MSG, 0x63)]);
        f.irq.raise_queues(0);
        assert!(b.msi.take().is_empty(), "nothing to say");
        f.irq.raise(INT_CONFIG);
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x60)], "config changes have their own");

        // Masked: raised twice, sent once on unmask, and the other queues' go meanwhile.
        f.bar_write(MSIX_BAR, 16 * 2 + 12, &1u32.to_le_bytes());
        f.irq.raise_queues(queue_bit(1));
        f.irq.raise_queues(queue_bit(1) | queue_bit(2));
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x63)]);
        f.bar_write(MSIX_BAR, 16 * 2 + 12, &0u32.to_le_bytes());
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x62)]);

        assign([1, 1, u64::from(NO_VECTOR)]);
        f.irq.raise_queues(u64::MAX);
        assert_eq!(b.msi.take(), [(APIC_MSG, 0x61)], "shared: once; none given: none");
    }

    /// A reset forgets what was held while masked, and MSI-X keeps INTA down whatever the ISR says.
    #[test]
    fn a_reset_drops_pending_vectors_and_msix_silences_intx() {
        let b = shm_board(Vec::new());
        let f = b.f(9).clone();
        let msix = caps(&b, 9)[0].0;
        f.irq.raise(INT_CONFIG);
        assert!(b.intx.level(), "INTA until MSI-X is on");
        b.set16(9, msix + 2, u16::from(MSIX_ENABLE) << 8);
        assert!(!b.intx.level());
        let c = Common(&f);
        c.w(0x10, 2, 0);
        f.irq.raise(INT_CONFIG);
        c.set_status(0);
        msix_entry(&f, 0, 0x41);
        assert!(b.msi.take().is_empty(), "the reset dropped it");
        b.set16(9, msix + 2, 0);
        assert!(!b.intx.level(), "and the ISR's bit");
    }

    /// The pending word reads the same in any width: its high half, a byte of it, and nothing past it.
    #[test]
    fn pending_bits_read_in_any_width() {
        let b = board(None);
        let f = b.f(RNG_SLOT);
        f.router.lock().pending = 0x8000_0001_0000_0200;
        let read = |offset, len: usize| {
            let mut b = [0u8; 8];
            f.bar_read(MSIX_BAR, offset, &mut b[..len]);
            u64::from_le_bytes(b)
        };
        assert_eq!(read(PBA, 8), 0x8000_0001_0000_0200);
        assert_eq!([read(PBA, 4), read(PBA + 4, 4)], [0x200, 0x8000_0001], "each half");
        assert_eq!([read(PBA + 1, 1), read(PBA + 7, 1), read(PBA + 8, 4)], [2, 0x80, 0]);
    }

    #[test]
    fn the_vector_table_never_outgrows_its_pending_bits() {
        assert_eq!([msix_vectors(1), msix_vectors(63), msix_vectors(64), msix_vectors(200)], [2, 64, 2, 2]);
    }

    /// An ioeventfd delivers a doorbell off the MMIO path, maybe late: it must mean exactly what
    /// the store does, and nothing before DRIVER_OK or after a reset.
    #[test]
    fn a_doorbell_from_the_kernel_is_the_store_and_nothing_outside_driver_ok() {
        let b = board(None);
        let f = b.f(RNG_SLOT).clone();
        f.queue_notify(0);
        let mut drv = rng_up(&b, NO_VECTOR);
        drv.push(&b.mem, &[(RAM_BASE + 0x8000, 16, true)]);
        assert_eq!(drv.used_idx(&b.mem), 0, "nothing served before a doorbell");
        f.queue_notify(0);
        assert_eq!(drv.used_idx(&b.mem), 1, "served by the kernel's doorbell");
        f.queue_notify(9);
        rng_request(&b, &mut drv);
        assert_eq!(drv.used_idx(&b.mem), 2, "and by the store after it");
        drv.push(&b.mem, &[(RAM_BASE + 0x8000, 16, true)]);
        Common(&f).set_status(0);
        f.queue_notify(0);
        assert_eq!(drv.used_idx(&b.mem), 2, "a doorbell still on its way at a reset does nothing");
    }

    /// Without MSI-X: the ISR and INTA, held until the ISR read (which clears it), and dropped
    /// while the command register disables INTx.
    #[test]
    fn without_msix_interrupts_are_intx_and_the_isr() {
        let b = board(None);
        let f = b.f(RNG_SLOT).clone();
        let mut drv = rng_up(&b, NO_VECTOR);
        rng_request(&b, &mut drv);
        assert!(b.intx.level(), "INTA asserted");
        assert!(b.msi.take().is_empty());
        b.set16(RNG_SLOT, 0x04, COMMAND_INTX_DISABLE | 6);
        assert!(!b.intx.level(), "INTx disabled");
        b.set16(RNG_SLOT, 0x04, 6);
        assert!(b.intx.level(), "re-enabled while still pending");
        let mut isr = [0u8; 1];
        f.bar_read(CFG_BAR, ISR, &mut isr);
        assert_eq!(isr, [1], "a queue interrupt");
        assert!(!b.intx.level(), "the read acknowledged it");
        f.bar_read(CFG_BAR, ISR, &mut isr);
        assert_eq!(isr, [0]);
    }

    /// The PCI config access window: the driver names a BAR, offset and length, and the data
    /// field reads and writes through to it.
    #[test]
    fn the_config_access_window_reaches_the_bars() {
        let b = board(None);
        let cap = caps(&b, RNG_SLOT).iter().find(|c| c.2 == CFG_PCI).expect("window").0;
        b.set32(RNG_SLOT, cap + 4, CFG_BAR as u32);
        b.set32(RNG_SLOT, cap + 8, (COMMON + 0x12) as u32);
        b.set32(RNG_SLOT, cap + 12, 2);
        assert_eq!(b.cfg32(RNG_SLOT, cap + 16) & 0xffff, 1, "num_queues through the window");
        b.set32(RNG_SLOT, cap + 8, (COMMON + 0x14) as u32);
        b.set32(RNG_SLOT, cap + 12, 1);
        b.set32(RNG_SLOT, cap + 16, STATUS_ACKNOWLEDGE);
        assert_eq!(Common(b.f(RNG_SLOT)).status(), STATUS_ACKNOWLEDGE, "a status write through the window");
    }

    /// A guest that resumes resets a function whose driver can't suspend and sets it running again: its queues'
    /// vectors are still the driver's, and one interrupt comes for what the reset may have hidden.
    #[test]
    fn a_resuming_guest_keeps_the_vectors_and_an_ending_driver_does_not() {
        #[derive(Default)]
        struct Gpu(Arc<std::sync::atomic::AtomicU32>);
        impl VirtioDevice for Gpu {
            fn device_id(&self) -> u32 {
                16
            }
            fn features(&self) -> u64 {
                0
            }
            fn num_queues(&self) -> usize {
                1
            }
            fn read_config(&self, _offset: u64, _data: &mut [u8]) {}
            fn activate(&mut self, _act: crate::virtio::Activation) -> Result<(), String> {
                Ok(())
            }
            fn notify(&mut self, _queue: u16) {}
            fn reset(&mut self) {
                self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }
            fn keep(&mut self) -> bool {
                true
            }
        }
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let msi = Arc::new(TestMsi::default());
        let bars = VirtioPciBars { msix: 0xc000_0000, cfg: 0xc008_0000 };
        let gpu = Gpu::default();
        let told = gpu.0.clone();
        let resets = || told.load(std::sync::atomic::Ordering::SeqCst);
        let f = VirtioPci::new(Box::new(gpu), mem, Arc::new(TestLine::default()), msi.clone(), bars);
        f.config_write(f.msix_cap + 2, &(u16::from(MSIX_ENABLE) << 8).to_le_bytes());
        msix_entry(&f, 1, 0x42);
        let c = Common(&f);
        let up = |queues: bool| {
            c.set_status(0);
            c.w(0x08, 4, 1);
            c.w(0x0c, 4, F_VERSION_1 >> 32);
            c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
            if queues {
                c.w(0x10, 2, 0);
                c.w(0x16, 2, 0);
                c.w(0x1a, 2, 1);
                c.w(0x20, 8, RAM_BASE + 0x1000);
                c.w(0x1c, 2, 1);
            }
            c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);
        };
        up(true);
        let _ = msi.take();
        up(false);
        assert_eq!([c.r(0x10, 2), c.r(0x1a, 2), c.r(0x1c, 2), c.r(0x20, 8)], [0, 1, 1, RAM_BASE + 0x1000]);
        assert_eq!(msi.take().iter().map(|m| m.1).collect::<Vec<_>>(), [0x42]);
        // The driver ends: it resets and takes its vectors away.
        c.set_status(0);
        c.w(0x1a, 2, u64::from(NO_VECTOR));
        up(false);
        assert_eq!([c.r(0x10, 2), c.r(0x1a, 2)], [u64::from(NO_VECTOR); 2]);
        assert_eq!(c.r(0x1c, 2), 0, "no queue");
        assert!(msi.take().is_empty());
        // Without MSI-X (`pci=nomsi`) a driver that ends only resets.
        up(true);
        let before = resets();
        c.set_status(0);
        assert_eq!(resets(), before, "it may resume");
        up(true);
        f.config_write(f.msix_cap + 2, &0u16.to_le_bytes());
        let before = resets();
        c.set_status(0);
        assert_eq!(resets(), before + 1, "at once");
    }

    /// Linux's virtio-input driver suspends without a reset: it takes its queues' vectors away and frees the rings.
    #[test]
    fn a_running_queue_that_loses_its_vector_is_taken_down() {
        struct Input(Arc<Mutex<Vec<usize>>>);
        impl VirtioDevice for Input {
            fn device_id(&self) -> u32 {
                18
            }
            fn features(&self) -> u64 {
                0
            }
            fn num_queues(&self) -> usize {
                2
            }
            fn read_config(&self, _offset: u64, _data: &mut [u8]) {}
            fn activate(&mut self, _act: crate::virtio::Activation) -> Result<(), String> {
                Ok(())
            }
            fn notify(&mut self, _queue: u16) {}
            fn reset(&mut self) {}
            fn taken_down(&mut self, queue: usize) {
                self.0.lock().expect("lock").push(queue);
            }
        }
        let down = Arc::new(Mutex::new(Vec::new()));
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let bars = VirtioPciBars { msix: 0xc000_0000, cfg: 0xc008_0000 };
        let msi = Arc::new(TestMsi::default());
        let f = VirtioPci::new(Box::new(Input(down.clone())), mem, Arc::new(TestLine::default()), msi, bars);
        let c = Common(&f);
        let vector = |queue, v: u16| {
            c.w(0x16, 2, queue);
            c.w(0x1a, 2, u64::from(v));
        };
        c.w(0x08, 4, 1);
        c.w(0x0c, 4, F_VERSION_1 >> 32);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        // Queue 1 stays unused.
        vector(0, NO_VECTOR);
        c.w(0x20, 8, RAM_BASE + 0x1000);
        c.w(0x1c, 2, 1);
        vector(0, 1);
        c.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);
        vector(0, 2);
        assert!(down.lock().expect("lock").is_empty(), "another vector is no end");
        vector(1, NO_VECTOR);
        vector(0, NO_VECTOR);
        vector(0, NO_VECTOR);
        assert_eq!(*down.lock().expect("lock"), [0], "once, and only the one in use");
        c.w(0x16, 2, 0);
        assert_eq!(c.r(0x1c, 2), 0);
    }

    /// A device with nothing but shared memory regions.
    struct ShmDev(Vec<(u8, u64, u64)>);

    impl VirtioDevice for ShmDev {
        fn device_id(&self) -> u32 {
            16
        }
        fn features(&self) -> u64 {
            0
        }
        fn num_queues(&self) -> usize {
            3
        }
        fn read_config(&self, _offset: u64, _data: &mut [u8]) {}
        fn activate(&mut self, _act: crate::virtio::Activation) -> Result<(), String> {
            Ok(())
        }
        fn notify(&mut self, _queue: u16) {}
        fn reset(&mut self) {}
        fn shm_region(&self, id: u8) -> Option<(u64, u64)> {
            self.0.iter().find(|r| r.0 == id).map(|r| (r.1, r.2))
        }
    }

    /// Graphics' boot: the function is built, BAR and all, before a renderer still initializing hands
    /// over the GPU, which it does only once the guest runs.
    #[test]
    fn a_device_that_comes_later_does_not_hold_up_its_function() {
        use crate::virtio::deferred::{Deferred, Hooks};
        let (_tx, rx) = std::sync::mpsc::sync_channel(1);
        let gpu = Deferred::new(16, 0, 1, 256, rx, Hooks::default()).with_shm(1, (0x8_0000_0000, 1 << 28));
        let (done, built) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
            let bars = VirtioPciBars { msix: 0xc000_0000, cfg: 0xc008_0000 };
            let f = VirtioPci::new(Box::new(gpu), mem, Arc::new(TestLine::default()), Arc::new(TestMsi::default()), bars);
            let _ = done.send(f.shm_bar());
        });
        assert_eq!(built.recv_timeout(std::time::Duration::from_secs(10)), Ok(Some((0x8_0000_0000, 1 << 28))));
    }

    fn shm_board(regions: Vec<(u8, u64, u64)>) -> Board {
        let mem = Arc::new(GuestRam::new(RAM_BASE, 0x10_0000).expect("ram"));
        let (intx, msi) = (Arc::new(TestLine::default()), Arc::new(TestMsi::default()));
        let bus = PciBus::pc();
        let f = VirtioPci::new(
            Box::new(ShmDev(regions)),
            mem.clone(),
            intx.clone(),
            msi.clone(),
            VirtioPciBars { msix: 0xc000_0000, cfg: 0xc008_0000 },
        );
        bus.add(9, 0, f.clone());
        Board { bus, fns: vec![(9, f)], intx, msi, mem }
    }

    #[test]
    fn the_shm_bar_is_the_smallest_aligned_power_of_two_holding_every_region() {
        assert_eq!(shm_bar(&[]), None);
        assert_eq!(shm_bar(&[(1, 0x9000_0000, 0)]), None, "an empty region needs no BAR");
        assert_eq!(shm_bar(&[(1, 0x8_0000_0000, 1 << 28)]), Some((0x8_0000_0000, 1 << 28)));
        // Not a power of two: rounded up.
        assert_eq!(shm_bar(&[(1, 0x1_0000_0000, 3 << 20)]), Some((0x1_0000_0000, 4 << 20)));
        // Two regions: the BAR starts at the lower and covers the higher.
        assert_eq!(shm_bar(&[(0, 0x10_0000, 0x1000), (1, 0x10_0000 + 0x3000, 0x1000)]), Some((0x10_0000, 0x4000)));
        // A base not aligned to its size moves the BAR down, doubling it if the region no longer fits.
        let (base, size) = shm_bar(&[(1, 0x1000_1000, 0x1000_0000)]).expect("bar");
        assert!(base.is_multiple_of(size) && base <= 0x1000_1000 && 0x1000_1000 + 0x1000_0000 <= base + size);
        assert_eq!(size, 1 << 30);
    }

    #[test]
    fn a_device_without_regions_has_no_shm_bar_or_capability() {
        let b = board(None);
        assert_eq!(b.f(RNG_SLOT).shm_bar(), None);
        assert!(caps(&b, RNG_SLOT).iter().all(|c| c.2 != CFG_SHARED_MEMORY));
        assert_eq!(b.cfg32(RNG_SLOT, 0x18), 0, "BAR2 stays unused");
    }

    /// Linux's `virtio_pci_find_shm_cap` and `vp_get_shm_region`: the capability with the region's
    /// `id`, then its BAR, offset and length, the high halves read whatever the length says.
    #[test]
    fn a_driver_finds_each_region_through_the_type_8_capability() {
        let gpu_base = 0x8_0000_0000u64;
        let b = shm_board(vec![(1, gpu_base, 256 << 20), (3, gpu_base + (256 << 20), 0x1_0000_0000 + 0x1000)]);
        assert_eq!(b.f(9).shm_bar(), Some((gpu_base, 1 << 33)));
        let found: Vec<_> = caps(&b, 9).into_iter().filter(|c| c.2 == CFG_SHARED_MEMORY).collect();
        assert_eq!(found.len(), 2);
        let mut regions = Vec::new();
        for (at, _, _) in found {
            assert_eq!(b.cfg8(9, at + 2), 24, "cap_len: virtio_pci_cap64");
            let (bar, id) = (b.cfg8(9, at + 4), b.cfg8(9, at + 5));
            let lo = |r: usize| u64::from(b.cfg32(9, at + r));
            regions.push((id, bar, lo(8) | lo(16) << 32, lo(12) | lo(20) << 32));
        }
        assert_eq!(regions, [(1, 2, 0, 256 << 20), (3, 2, 256 << 20, 0x1_0000_0000 + 0x1000)]);
        // BAR2 is 64-bit prefetchable, 8 GiB, at the region's base; BAR3 is its high half.
        assert_eq!(b.cfg32(9, 0x18), (gpu_base as u32) | 0xc);
        assert_eq!(b.cfg32(9, 0x1c), (gpu_base >> 32) as u32);
        b.set32(9, 0x18, u32::MAX);
        b.set32(9, 0x1c, u32::MAX);
        assert_eq!((b.cfg32(9, 0x18), b.cfg32(9, 0x1c)), (0x0000_000c, 0xffff_fffe), "8 GiB");
        // Writing the high half back places the BAR where the guest said.
        b.set32(9, 0x18, 0x4000_0000);
        b.set32(9, 0x1c, 2);
        assert_eq!(b.cfg32(9, 0x1c), 2);
    }
}
