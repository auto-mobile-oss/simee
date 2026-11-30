//! virtio-balloon (virtio 1.x, section 5.5): free page reporting, inflate and deflate, and the
//! guest's memory statistics.
//!
//! With `VIRTIO_BALLOON_F_REPORTING` the guest's page reporting (Linux `page_reporting`) hands
//! the device runs of pages that have stayed free (2 MiB and up on a 4 KiB-page arm64 kernel) and
//! waits for them to come back on the used ring before it reuses them. The device gives each run's
//! host pages back ([`Release`], [`GuestRam::discard`] in a machine), so an idle guest's free
//! memory leaves the host's footprint and reads as zeroes when the guest touches it again.
//!
//! Inflate and deflate give an explicit target ([`Control::set_target`]); the guest also deflates
//! on its own under memory pressure (`VIRTIO_BALLOON_F_DEFLATE_ON_OOM`). Page poisoning isn't
//! offered: a guest that poisons or zeroes freed pages turns reporting off itself (Linux
//! `virtballoon_validate`), since zeroes would fail its poison check.
//!
//! Not on the stock board: emu adds it only on request (`-balloon`), in a slot the stock board
//! leaves empty (`layout::slots::BALLOON`). The device tree describes every slot either way.
//!
//! Requests are served on the vCPU thread that notifies, with the transport lock held. Linux
//! reports up to 32 entries per request, each of up to 4 MiB on a 4 KiB-page kernel (about
//! 128 MiB, a few to ~10 ms of `discard`) and up to 32 MiB on a 16 KiB-page kernel (up to 1 GiB,
//! tens of ms). The guest only reports pages that stayed free for seconds, so this lands on an
//! idle guest; if a measured stall shows up during settle, move the releases to a worker thread
//! (`docs/android.md`, "Performance notes").
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use super::queue::Queue;
use super::{Activation, ID_BALLOON, INT_CONFIG, INT_USED_RING, Interrupt, VirtioDevice};
use emu_hvf::{DISCARD_GRANULE, GuestRam};

pub const F_MUST_TELL_HOST: u64 = 1 << 0;
pub const F_STATS_VQ: u64 = 1 << 1;
pub const F_DEFLATE_ON_OOM: u64 = 1 << 2;
pub const F_FREE_PAGE_HINT: u64 = 1 << 3;
pub const F_PAGE_POISON: u64 = 1 << 4;
pub const F_REPORTING: u64 = 1 << 5;

/// Inflate and deflate name pages by 4 KiB frame number, whatever the guest's page size.
pub const PFN_SHIFT: u32 = 12;
const PFN_SIZE: u64 = 1 << PFN_SHIFT;
/// Frames per host discard granule (4 on Apple silicon's 16 KiB pages).
const PFNS_PER_GRANULE: u32 = (DISCARD_GRANULE / PFN_SIZE) as u32;
const FULL_GRANULE: u8 = ((1u16 << PFNS_PER_GRANULE) - 1) as u8;
/// Linux sends at most 256 frame numbers per inflate or deflate buffer; more is malformed.
const MAX_PFNS: usize = 256;
/// Statistics entries read per buffer (Linux sends about a dozen).
const MAX_STATS: usize = 64;
const STAT_SIZE: usize = 10;

/// Statistic tags (`VIRTIO_BALLOON_S_*`). Memory values are bytes.
pub mod stat {
    pub const SWAP_IN: u16 = 0;
    pub const SWAP_OUT: u16 = 1;
    pub const MAJOR_FAULTS: u16 = 2;
    pub const MINOR_FAULTS: u16 = 3;
    pub const MEMFREE: u16 = 4;
    pub const MEMTOT: u16 = 5;
    pub const AVAIL: u16 = 6;
    pub const CACHES: u16 = 7;
}

/// Gives the host pages behind a guest range back to the host; returns the bytes released.
/// Afterwards the range must read as zeroes from the guest.
pub trait Release: Send {
    fn release(&self, mem: &GuestRam, addr: u64, len: u64) -> Result<u64, String>;
}

/// [`GuestRam::discard`]: replaces the range's host pages (and, for VM-mapped RAM, the guest's
/// view of them) with fresh zero-fill-on-demand memory.
pub struct Discard;

impl Release for Discard {
    fn release(&self, mem: &GuestRam, addr: u64, len: u64) -> Result<u64, String> {
        mem.discard(addr, len).map_err(|e| e.to_string())
    }
}

/// Whether guest `[addr, addr + len)` is a non-empty range inside `mem`. A reported range that
/// isn't is refused, never released.
pub fn in_ram(mem: &GuestRam, addr: u64, len: u64) -> bool {
    len > 0 && addr >= mem.base() && addr.checked_add(len).is_some_and(|end| end <= mem.end())
}

/// What the balloon has done, and the guest's latest statistics.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// Whether a driver has the device running.
    pub active: bool,
    /// Whether the driver accepted free page reporting.
    pub reporting: bool,
    /// The target the host set, in 4 KiB pages.
    pub target_pages: u32,
    /// The pages the driver says the balloon holds (its `actual`).
    pub actual_pages: u32,
    /// Bytes the guest reported free since the device started.
    pub reported_bytes: u64,
    /// Bytes of host memory given back (reported plus inflated, whole granules only).
    pub released_bytes: u64,
    /// Descriptors or frame numbers refused: outside guest RAM, empty, or a buffer too long.
    pub refused: u64,
    /// Releases that failed on the host (the range stays as it was).
    pub release_errors: u64,
    /// The guest's last statistics as (tag, value), in the order it sent them.
    pub stats: Vec<(u16, u64)>,
    /// How many times the guest has sent statistics: it changes when a fresh set arrives.
    pub stats_updates: u64,
}

impl Snapshot {
    pub fn stat(&self, tag: u16) -> Option<u64> {
        self.stats.iter().find(|(t, _)| *t == tag).map(|(_, v)| *v)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Inflate,
    Deflate,
    Stats,
    Report,
}

/// Queue roles in index order for the negotiated features: absent queues take no index
/// (Linux `virtio_find_vqs` skips them), so reporting is queue 2 without the stats queue.
fn roles(features: u64) -> Vec<Role> {
    let mut r = vec![Role::Inflate, Role::Deflate];
    if features & F_STATS_VQ != 0 {
        r.push(Role::Stats);
    }
    if features & F_REPORTING != 0 {
        r.push(Role::Report);
    }
    r
}

struct Active {
    mem: Arc<GuestRam>,
    irq: Arc<Interrupt>,
    /// Indexed like the transport's queues; `None` for one the driver left disabled.
    queues: Vec<(Role, Option<Queue>)>,
    /// The stats buffer the device holds until it wants fresh statistics.
    stats_head: Option<u16>,
    /// Inflated frames of granules not yet wholly inflated: granule address -> frame bits.
    partial: HashMap<u64, u8>,
}

#[derive(Default)]
struct Shared {
    snap: Snapshot,
    active: Option<Active>,
}

/// The host's handle on a balloon: set a target, read what it did, ask for fresh statistics.
#[derive(Default)]
pub struct Control {
    shared: Mutex<Shared>,
}

impl Control {
    fn lock(&self) -> MutexGuard<'_, Shared> {
        self.shared.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().snap.clone()
    }

    /// Asks the guest to hold `pages` 4 KiB pages in the balloon (0 lets them all go).
    pub fn set_target(&self, pages: u32) {
        let mut s = self.lock();
        s.snap.target_pages = pages;
        if let Some(a) = &s.active {
            a.irq.raise(INT_CONFIG);
        }
    }

    /// Returns the held statistics buffer, so the guest sends fresh statistics; false when the
    /// device holds none (no stats queue, or a request is already out).
    pub fn request_stats(&self) -> bool {
        let mut s = self.lock();
        let Some(a) = s.active.as_mut() else { return false };
        let Some(head) = a.stats_head.take() else { return false };
        let Some((_, Some(q))) = a.queues.iter_mut().find(|(r, _)| *r == Role::Stats) else { return false };
        if q.add_used(&a.mem, head, 0).is_err() {
            return false;
        }
        if q.should_notify(&a.mem) {
            a.irq.raise(INT_USED_RING);
        }
        true
    }
}

pub struct Balloon {
    control: Arc<Control>,
    release: Box<dyn Release>,
}

impl Balloon {
    /// A balloon that gives pages back with [`GuestRam::discard`].
    pub fn new(control: Arc<Control>) -> Balloon {
        Balloon::with_release(control, Box::new(Discard))
    }

    pub fn with_release(control: Arc<Control>, release: Box<dyn Release>) -> Balloon {
        Balloon { control, release }
    }
}

impl VirtioDevice for Balloon {
    fn device_id(&self) -> u32 {
        ID_BALLOON
    }

    fn features(&self) -> u64 {
        F_STATS_VQ | F_DEFLATE_ON_OOM | F_REPORTING
    }

    /// Inflate, deflate, stats and reporting (free page hinting isn't offered).
    fn num_queues(&self) -> usize {
        4
    }

    /// `struct virtio_balloon_config`: num_pages, actual, free_page_hint_cmd_id, poison_val.
    fn read_config(&self, offset: u64, data: &mut [u8]) {
        let snap = &self.control.lock().snap;
        let mut cfg = [0u8; 16];
        cfg[0..4].copy_from_slice(&snap.target_pages.to_le_bytes());
        cfg[4..8].copy_from_slice(&snap.actual_pages.to_le_bytes());
        data.fill(0);
        let start = (offset as usize).min(cfg.len());
        let n = data.len().min(cfg.len() - start);
        data[..n].copy_from_slice(&cfg[start..start + n]);
    }

    /// The driver writes `actual` (bytes 4..8) as it inflates and deflates; nothing else.
    fn write_config(&mut self, offset: u64, data: &[u8]) {
        let mut s = self.control.lock();
        let mut actual = s.snap.actual_pages.to_le_bytes();
        for (i, b) in data.iter().enumerate() {
            if let Some(slot) = (offset as usize + i).checked_sub(4).and_then(|j| actual.get_mut(j)) {
                *slot = *b;
            }
        }
        s.snap.actual_pages = u32::from_le_bytes(actual);
    }

    fn activate(&mut self, act: Activation) -> Result<(), String> {
        let roles = roles(act.features);
        let queues = roles
            .iter()
            .zip(act.queues.iter().copied().chain(std::iter::repeat(None)))
            .map(|(r, cfg)| (*r, cfg.map(|c| Queue::new(c, false))))
            .collect();
        let mut s = self.control.lock();
        s.snap.active = true;
        s.snap.reporting = act.features & F_REPORTING != 0;
        eprintln!(
            "emu: balloon: on (free page reporting {}, stats {})",
            if s.snap.reporting { "on" } else { "off" },
            if act.features & F_STATS_VQ != 0 { "on" } else { "off" }
        );
        let n = roles.len() as u16; // at most four
        s.active = Some(Active { mem: act.mem, irq: act.irq, queues, stats_head: None, partial: HashMap::new() });
        drop(s);
        // Linux queues its first statistics and kicks the stats queue in probe, before DRIVER_OK,
        // and the transport ignores notifies until then: serve what each queue holds already, or
        // the device never holds a stats buffer to return and the guest never sends stats (#914).
        for q in 0..n {
            self.notify(q);
        }
        Ok(())
    }

    fn notify(&mut self, queue: u16) {
        let mut guard = self.control.lock();
        let Shared { snap, active } = &mut *guard;
        let Some(a) = active.as_mut() else { return };
        let Some((role, Some(q))) = a.queues.get_mut(queue as usize) else { return };
        let (role, mem) = (*role, &*a.mem);
        let mut used = false;
        while let Ok(Some(chain)) = q.pop(mem) {
            match role {
                Role::Report => {
                    for d in &chain.descs {
                        let len = u64::from(d.len);
                        if !in_ram(mem, d.addr, len) {
                            snap.refused += 1;
                            continue;
                        }
                        snap.reported_bytes += len;
                        release(&*self.release, mem, d.addr, len, snap);
                    }
                }
                Role::Inflate | Role::Deflate => {
                    let total: usize = chain.readable().map(|d| d.len as usize).sum();
                    match chain.read_all(mem, MAX_PFNS * 4) {
                        Ok(bytes) if total <= MAX_PFNS * 4 => {
                            let pfns = bytes.as_chunks::<4>().0.iter().map(|b| u64::from(u32::from_le_bytes(*b)));
                            if role == Role::Inflate {
                                inflate(&*self.release, mem, &mut a.partial, pfns, snap);
                            } else {
                                for pfn in pfns {
                                    let addr = pfn << PFN_SHIFT;
                                    let granule = addr & !(DISCARD_GRANULE - 1);
                                    if let Some(bits) = a.partial.get_mut(&granule) {
                                        *bits &= !(1 << ((addr - granule) >> PFN_SHIFT));
                                        if *bits == 0 {
                                            a.partial.remove(&granule);
                                        }
                                    }
                                }
                            }
                        }
                        _ => snap.refused += 1,
                    }
                }
                Role::Stats => {
                    if let Ok(bytes) = chain.read_all(mem, MAX_STATS * STAT_SIZE) {
                        snap.stats = bytes
                            .as_chunks::<STAT_SIZE>()
                            .0
                            .iter()
                            .map(|e| (u16::from_le_bytes([e[0], e[1]]), u64::from_le_bytes(e[2..10].try_into().unwrap_or_default())))
                            .collect();
                        snap.stats_updates += 1;
                    }
                    // Held until the host asks for fresh statistics; one the driver replaced
                    // goes back now.
                    if let Some(old) = a.stats_head.replace(chain.head) {
                        let _ = q.add_used(mem, old, 0);
                        used = true;
                    }
                    continue;
                }
            }
            let _ = q.add_used(mem, chain.head, 0);
            used = true;
        }
        if used && q.should_notify(mem) {
            a.irq.raise(INT_USED_RING);
        }
    }

    fn reset(&mut self) {
        let mut s = self.control.lock();
        s.active = None;
        s.snap.active = false;
        s.snap.reporting = false;
        s.snap.actual_pages = 0;
    }
}

fn release(r: &dyn Release, mem: &GuestRam, addr: u64, len: u64, snap: &mut Snapshot) {
    match r.release(mem, addr, len) {
        Ok(n) => snap.released_bytes += n,
        Err(e) => {
            snap.release_errors += 1;
            if snap.release_errors == 1 {
                eprintln!("emu: balloon: giving back {len:#x} bytes at {addr:#x} failed: {e}");
            }
        }
    }
}

/// Records inflated frames and releases every granule that is now wholly inflated, merged into
/// runs. A granule only partly inflated keeps its pages until its other frames arrive.
fn inflate(r: &dyn Release, mem: &GuestRam, partial: &mut HashMap<u64, u8>, pfns: impl Iterator<Item = u64>, snap: &mut Snapshot) {
    let mut full = Vec::new();
    for pfn in pfns {
        let addr = pfn.checked_shl(PFN_SHIFT).filter(|a| a >> PFN_SHIFT == pfn).unwrap_or(u64::MAX);
        if !in_ram(mem, addr, PFN_SIZE) {
            snap.refused += 1;
            continue;
        }
        let granule = addr & !(DISCARD_GRANULE - 1);
        let bits = partial.entry(granule).or_default();
        *bits |= 1 << ((addr - granule) >> PFN_SHIFT);
        if *bits == FULL_GRANULE {
            partial.remove(&granule);
            full.push(granule);
        }
    }
    full.sort_unstable();
    let mut i = 0;
    while i < full.len() {
        let start = full[i];
        let mut end = start + DISCARD_GRANULE;
        i += 1;
        while full.get(i) == Some(&end) {
            end += DISCARD_GRANULE;
            i += 1;
        }
        release(r, mem, start, end - start, snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::TestLine;
    use crate::virtio::queue::QueueConfig;
    use crate::virtio::queue::tests::{Driver, RAM_BASE};

    const RAM: u64 = 0x80_0000;

    /// Records each range it's asked to release, and releases it for real.
    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<Vec<(u64, u64)>>>);

    impl Release for Fake {
        fn release(&self, mem: &GuestRam, addr: u64, len: u64) -> Result<u64, String> {
            self.0.lock().expect("fake").push((addr, len));
            Discard.release(mem, addr, len)
        }
    }

    impl Fake {
        fn calls(&self) -> Vec<(u64, u64)> {
            self.0.lock().expect("fake").clone()
        }
    }

    struct Rig {
        mem: Arc<GuestRam>,
        line: Arc<TestLine>,
        control: Arc<Control>,
        fake: Fake,
        dev: Balloon,
        drivers: Vec<Driver>,
    }

    /// A balloon activated with `features`, one queue laid out per role.
    fn rig(features: u64) -> Rig {
        rig_after(features, |_, _| {})
    }

    /// [`rig`], with `before` run on the guest's RAM and queues before the device is activated
    /// (what a driver does between setting the queues up and DRIVER_OK).
    fn rig_after(features: u64, before: impl FnOnce(&GuestRam, &mut [Driver])) -> Rig {
        let mem = Arc::new(GuestRam::new(RAM_BASE, RAM).expect("ram"));
        let line = Arc::new(TestLine::default());
        let control = Arc::new(Control::default());
        let fake = Fake::default();
        let mut dev = Balloon::with_release(control.clone(), Box::new(fake.clone()));
        let mut drivers: Vec<Driver> = (0..roles(features).len()).map(|i| Driver::at(RAM_BASE + 0x1000 + i as u64 * 0x1000, 8)).collect();
        before(&mem, &mut drivers);
        let queues: Vec<Option<QueueConfig>> = drivers.iter().map(|d| Some(d.cfg)).collect();
        dev.activate(Activation { mem: mem.clone(), irq: Arc::new(Interrupt::new(line.clone())), queues, features }).expect("activate");
        Rig { mem, line, control, fake, dev, drivers }
    }

    /// `entries` as the guest lays out `struct virtio_balloon_stat`s: a le16 tag, a le64 value.
    fn stat_bytes(entries: &[(u16, u64)]) -> Vec<u8> {
        entries.iter().flat_map(|(t, v)| t.to_le_bytes().into_iter().chain(v.to_le_bytes())).collect()
    }

    const ALL: u64 = F_STATS_VQ | F_DEFLATE_ON_OOM | F_REPORTING;
    const INFLATE: u16 = 0;
    const DEFLATE: u16 = 1;
    const STATS: u16 = 2;
    const REPORT: u16 = 3;

    #[test]
    fn identifies_as_a_balloon_offering_reporting_stats_and_deflate_on_oom() {
        let dev = Balloon::new(Arc::default());
        assert_eq!((dev.device_id(), dev.num_queues()), (5, 4));
        assert_eq!(dev.features(), F_STATS_VQ | F_DEFLATE_ON_OOM | F_REPORTING);
        assert_eq!(dev.features() & (F_PAGE_POISON | F_FREE_PAGE_HINT | F_MUST_TELL_HOST), 0);
    }

    #[test]
    fn queue_indices_follow_the_negotiated_features() {
        assert_eq!(roles(ALL), [Role::Inflate, Role::Deflate, Role::Stats, Role::Report]);
        assert_eq!(roles(F_REPORTING), [Role::Inflate, Role::Deflate, Role::Report], "no stats queue: reporting is queue 2");
        assert_eq!(roles(0), [Role::Inflate, Role::Deflate]);
    }

    #[test]
    fn a_reported_range_is_released_and_reads_zero_after() {
        let mut r = rig(ALL);
        let run = RAM_BASE + 0x20_0000;
        r.mem.write(run, &[0xab; 64]).expect("dirty");
        r.drivers[REPORT as usize].push(&r.mem, &[(run, 0x20_0000, true), (run + 0x40_0000, 0x20_0000, true)]);
        r.dev.notify(REPORT);
        assert_eq!(r.fake.calls(), [(run, 0x20_0000), (run + 0x40_0000, 0x20_0000)]);
        let snap = r.control.snapshot();
        assert_eq!((snap.reported_bytes, snap.released_bytes, snap.refused), (0x40_0000, 0x40_0000, 0));
        let mut back = [0xffu8; 64];
        r.mem.read(run, &mut back).expect("read");
        assert!(back.iter().all(|&b| b == 0), "the guest gets zeroes when it reuses the pages");
        let d = &r.drivers[REPORT as usize];
        assert_eq!((d.used_idx(&r.mem), d.used(&r.mem, 0)), (1, (0, 0)), "returned, nothing written");
        assert!(r.line.level());
    }

    #[test]
    fn ranges_outside_guest_ram_are_refused_and_the_rest_released() {
        let mut r = rig(ALL);
        let end = RAM_BASE + RAM;
        let good = RAM_BASE + 0x40_0000;
        r.drivers[REPORT as usize].push(
            &r.mem,
            &[
                (RAM_BASE - 0x20_0000, 0x20_0000, true), // below RAM
                (end - 0x10_0000, 0x20_0000, true),      // runs past the end
                (u64::MAX - 0xfff, 0x2000, true),        // wraps around
                (good, 0, true),                         // empty
                (good, 0x20_0000, true),
            ],
        );
        r.dev.notify(REPORT);
        assert_eq!(r.fake.calls(), [(good, 0x20_0000)], "only the range inside RAM reaches the host");
        let snap = r.control.snapshot();
        assert_eq!((snap.refused, snap.reported_bytes), (4, 0x20_0000));
        assert_eq!(r.drivers[REPORT as usize].used_idx(&r.mem), 1, "the chain still goes back, so the guest isn't stuck");
    }

    #[test]
    fn a_chain_whose_indirect_table_lies_outside_ram_is_refused() {
        let mut r = rig(ALL);
        let d = &r.drivers[REPORT as usize];
        let mut desc = [0u8; 16];
        desc[..8].copy_from_slice(&(RAM_BASE + RAM).to_le_bytes()); // the table: past the end
        desc[8..12].copy_from_slice(&32u32.to_le_bytes());
        desc[12..14].copy_from_slice(&crate::virtio::queue::DESC_F_INDIRECT.to_le_bytes());
        r.mem.write(d.cfg.desc, &desc).expect("desc");
        r.mem.write_u16(d.cfg.avail + 4, 0).expect("ring");
        r.mem.write_u16(d.cfg.avail + 2, 1).expect("idx");
        r.dev.notify(REPORT);
        assert!(r.fake.calls().is_empty(), "nothing released for a chain the queue can't read");
        assert_eq!(r.control.snapshot().released_bytes, 0);
    }

    #[test]
    fn inflate_releases_whole_granules_and_waits_for_partial_ones() {
        let mut r = rig(ALL);
        let pfn0 = (RAM_BASE + 0x10_0000) >> PFN_SHIFT;
        // Two whole adjacent granules (8 frames, out of order), one frame of a third, and one
        // frame outside RAM.
        let mut pfns: Vec<u32> = (0..8).rev().map(|i| (pfn0 + i) as u32).collect();
        pfns.push((pfn0 + 12) as u32);
        pfns.push(((RAM_BASE + RAM) >> PFN_SHIFT) as u32);
        let buf = RAM_BASE + 0x8000;
        let bytes: Vec<u8> = pfns.iter().flat_map(|p| p.to_le_bytes()).collect();
        r.mem.write(buf, &bytes).expect("pfns");
        r.drivers[INFLATE as usize].push(&r.mem, &[(buf, bytes.len() as u32, false)]);
        r.dev.notify(INFLATE);
        let base = pfn0 << PFN_SHIFT;
        assert_eq!(r.fake.calls(), [(base, 2 * DISCARD_GRANULE)], "one run for the two whole granules");
        assert_eq!(r.control.snapshot().refused, 1);
        // The third granule's other frames arrive in a later request.
        let rest: Vec<u8> = (13..16).flat_map(|i| ((pfn0 + i) as u32).to_le_bytes()).collect();
        r.mem.write(buf, &rest).expect("pfns");
        r.drivers[INFLATE as usize].push(&r.mem, &[(buf, rest.len() as u32, false)]);
        r.dev.notify(INFLATE);
        assert_eq!(r.fake.calls()[1], (base + 3 * DISCARD_GRANULE, DISCARD_GRANULE));
        assert_eq!(r.drivers[INFLATE as usize].used_idx(&r.mem), 2);
    }

    #[test]
    fn deflate_forgets_partly_inflated_granules() {
        let mut r = rig(ALL);
        let pfn0 = (RAM_BASE + 0x10_0000) >> PFN_SHIFT;
        let buf = RAM_BASE + 0x8000;
        let send = |r: &mut Rig, q: u16, pfns: &[u64]| {
            let bytes: Vec<u8> = pfns.iter().flat_map(|p| (*p as u32).to_le_bytes()).collect();
            r.mem.write(buf, &bytes).expect("pfns");
            r.drivers[q as usize].push(&r.mem, &[(buf, bytes.len() as u32, false)]);
            r.dev.notify(q);
        };
        send(&mut r, INFLATE, &[pfn0, pfn0 + 1, pfn0 + 2]);
        send(&mut r, DEFLATE, &[pfn0 + 1]);
        // The guest has frame 1 back: completing the granule's other frames must not release it.
        send(&mut r, INFLATE, &[pfn0 + 3]);
        assert!(r.fake.calls().is_empty(), "{:?}", r.fake.calls());
        assert_eq!(r.drivers[DEFLATE as usize].used_idx(&r.mem), 1);
    }

    #[test]
    fn an_oversized_inflate_buffer_is_refused() {
        let mut r = rig(ALL);
        let buf = RAM_BASE + 0x10_0000;
        r.drivers[INFLATE as usize].push(&r.mem, &[(buf, (MAX_PFNS as u32 + 1) * 4, false)]);
        r.dev.notify(INFLATE);
        assert!(r.fake.calls().is_empty());
        assert_eq!((r.control.snapshot().refused, r.drivers[INFLATE as usize].used_idx(&r.mem)), (1, 1));
    }

    #[test]
    fn stats_are_recorded_and_the_buffer_held_until_requested() {
        let mut r = rig(ALL);
        let buf = RAM_BASE + 0x8000;
        let entries = [(stat::MEMFREE, 512u64 << 20), (stat::MEMTOT, 2u64 << 30)];
        let bytes: Vec<u8> = entries.iter().flat_map(|(t, v)| t.to_le_bytes().into_iter().chain(v.to_le_bytes())).collect();
        r.mem.write(buf, &bytes).expect("stats");
        r.drivers[STATS as usize].push(&r.mem, &[(buf, bytes.len() as u32, false)]);
        r.dev.notify(STATS);
        let snap = r.control.snapshot();
        assert_eq!((snap.stat(stat::MEMFREE), snap.stat(stat::MEMTOT), snap.stat(stat::AVAIL)), (Some(512 << 20), Some(2 << 30), None));
        assert_eq!(snap.stats_updates, 1);
        assert_eq!(r.drivers[STATS as usize].used_idx(&r.mem), 0, "held");
        assert!(r.control.request_stats());
        assert_eq!(r.drivers[STATS as usize].used_idx(&r.mem), 1, "returned for fresh statistics");
        assert!(!r.control.request_stats(), "nothing held until the guest sends again");
        r.drivers[STATS as usize].push(&r.mem, &[(buf, bytes.len() as u32, false)]);
        r.dev.notify(STATS);
        assert_eq!(r.control.snapshot().stats_updates, 2, "a fresh set counts");
    }

    /// Linux primes the stats queue with its first statistics and kicks it in probe, before it
    /// sets DRIVER_OK: the transport drops that notify, so activation must pick the buffer up or
    /// the guest never sends statistics again (#914: guest stats stayed null on API 36).
    #[test]
    fn stats_queued_before_driver_ok_are_read_at_activation_and_held() {
        let buf = RAM_BASE + 0x8000;
        let entries = [(stat::MEMFREE, 125u64 << 20), (stat::MEMTOT, 2_022_008u64 << 10), (stat::AVAIL, 900u64 << 20)];
        let bytes = stat_bytes(&entries);
        let mut r = rig_after(ALL, |mem, drivers| {
            mem.write(buf, &bytes).expect("stats");
            drivers[STATS as usize].push(mem, &[(buf, bytes.len() as u32, false)]);
        });
        let snap = r.control.snapshot();
        assert_eq!(snap.stats_updates, 1, "the primed buffer is read when the device starts");
        assert_eq!(
            (snap.stat(stat::MEMTOT), snap.stat(stat::MEMFREE), snap.stat(stat::AVAIL)),
            (Some(2_022_008 << 10), Some(125 << 20), Some(900 << 20))
        );
        assert_eq!(r.drivers[STATS as usize].used_idx(&r.mem), 0, "held for the host's first request");
        assert!(r.control.request_stats(), "the host can ask for fresh statistics");
        assert_eq!(r.drivers[STATS as usize].used_idx(&r.mem), 1);
        // The guest refreshes and queues the buffer again: a fresh set.
        let fresh = stat_bytes(&[(stat::MEMFREE, 100u64 << 20), (stat::MEMTOT, 2_022_008u64 << 10)]);
        r.mem.write(buf, &fresh).expect("stats");
        r.drivers[STATS as usize].push(&r.mem, &[(buf, fresh.len() as u32, false)]);
        r.dev.notify(STATS);
        let snap = r.control.snapshot();
        assert_eq!((snap.stats_updates, snap.stat(stat::MEMFREE)), (2, Some(100 << 20)));
    }

    /// Activation drains what every queue already holds, not only the stats queue: a report
    /// queued before DRIVER_OK is served (and returned) too.
    #[test]
    fn a_report_queued_before_driver_ok_is_served_at_activation() {
        let run = RAM_BASE + 0x20_0000;
        let r = rig_after(ALL, |mem, drivers| {
            drivers[REPORT as usize].push(mem, &[(run, 0x20_0000, true)]);
        });
        assert_eq!(r.fake.calls(), [(run, 0x20_0000)]);
        assert_eq!(r.drivers[REPORT as usize].used_idx(&r.mem), 1);
        assert_eq!(r.drivers[STATS as usize].used_idx(&r.mem), 0, "an empty queue gives nothing back");
        assert!(!r.control.request_stats(), "no stats buffer was queued, so none is held");
    }

    #[test]
    fn config_carries_the_target_and_the_drivers_actual() {
        let mut r = rig(ALL);
        r.line.0.store(false, std::sync::atomic::Ordering::SeqCst);
        r.control.set_target(1000);
        let mut cfg = [0u8; 8];
        r.dev.read_config(0, &mut cfg);
        assert_eq!(u32::from_le_bytes(cfg[..4].try_into().expect("4")), 1000);
        assert!(r.line.level(), "a config change interrupts");
        r.dev.write_config(4, &640u32.to_le_bytes());
        r.dev.write_config(0, &7u32.to_le_bytes()); // num_pages is the device's: ignored
        let mut actual = [0u8; 4];
        r.dev.read_config(4, &mut actual);
        assert_eq!(u32::from_le_bytes(actual), 640);
        let snap = r.control.snapshot();
        assert_eq!((snap.target_pages, snap.actual_pages, snap.active, snap.reporting), (1000, 640, true, true));
        let mut past = [0xffu8; 4];
        r.dev.read_config(16, &mut past);
        assert_eq!(past, [0; 4], "past the config space reads zero");
    }

    #[test]
    fn a_reset_device_serves_nothing() {
        let mut r = rig(ALL);
        r.dev.reset();
        r.drivers[REPORT as usize].push(&r.mem, &[(RAM_BASE + 0x20_0000, 0x20_0000, true)]);
        r.dev.notify(REPORT);
        assert!(r.fake.calls().is_empty());
        assert!(!r.control.snapshot().active);
        assert!(!r.control.request_stats());
    }

    #[test]
    fn without_reporting_negotiated_queue_3_is_nothing() {
        let mut r = rig(F_STATS_VQ);
        r.dev.notify(REPORT);
        assert!(!r.control.snapshot().reporting);
        assert!(r.fake.calls().is_empty());
    }

    /// The machine's release: real discard on host memory, granule-rounded inward.
    #[test]
    fn discard_releases_whole_granules_of_a_report() {
        let mem = GuestRam::new(RAM_BASE, RAM).expect("ram");
        mem.write(RAM_BASE + 0x10_0000, &vec![0x5a; 0x10_0000]).expect("dirty");
        assert_eq!(Discard.release(&mem, RAM_BASE + 0x10_0000 + 0x1000, 0x8000).expect("discard"), DISCARD_GRANULE);
        assert!(Discard.release(&mem, RAM_BASE + RAM - 0x1000, 0x2000).is_err(), "past the end");
    }
}
