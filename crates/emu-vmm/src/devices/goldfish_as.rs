//! Goldfish address space device (PCI 607d:f153): carves a large guest-physical area into
//! blocks for host-shared memory. Gralloc's host memory allocator requires it.
//!
//! The area BAR is backed by one lazily committed host mapping, so "allocating host memory" for
//! a block needs no work: pages cost nothing until the guest touches them. Pings run per-handle
//! contexts; the first ping on a handle selects its type (`metadata`).
//!
//! Who frees a block depends on who placed it. The guest's driver placed the ones it asked for with
//! `ALLOCATE_BLOCK`, and gives each back when the file that asked closes, however its process died.
//! Blocks a shared-slots handle asked for are the host's: the driver only destroys the handle
//! ("Do not unalloc shared blocks as they are host-owned") and they go with it, as in stock's
//! `~AddressSpaceSharedSlotsHostMemoryAllocatorContext`. The ranchu gralloc counts on that:
//! a buffer is a handle's file with one block, never freed by a ping, only by the file's last close.
//!
//! Every block reads as zero when it's handed out, like stock's freshly allocated host memory,
//! without the vCPU that asked for it clearing megabytes under the device lock. Free space is
//! either *clean* (never handed out, or cleared since) or *dirty* (freed with the guest's data
//! still in it). Allocations take clean space; a background thread clears dirty space in chunks
//! with the lock released. Only when no clean extent fits does an allocation clear memory
//! itself, still with the lock released. Both kinds are indexed by size: a lookup is a best fit
//! in O(log n), not a scan. The thread gives runs of 1 MiB or more back to the host
//! ([`GuestRam::discard`]: fresh zero pages for both the host and the guest) and zeroes what's
//! left with plain stores, so freed gralloc buffers stop costing host memory. Allocations that
//! clear for themselves zero in place: that memory goes straight back into use.
//!
//! A block can be freed while a host thread still copies into it for a process that was killed. The
//! thread has it pinned ([`Pin`]), so it is held back, neither cleared nor handed out, until the
//! thread is done. A copy can also be asked for before the free and look its address up after it, so
//! every freed block is held back for `FREED_WAIT`, where a lookup in that time still finds it to
//! pin. The clearing thread ends the delay; an allocation with no other space to take ends it early.
//!
//! On API 34 and older the guest maps Vulkan memory through a block: it allocates one and has the
//! renderer put the memory there ([`Blocks::cover`]). The guest then sees the renderer's pages in
//! place of the area's, until the renderer takes them back or the block is freed. The free is what
//! counts: 37.3.10 frees the memory without a word and waits for the device to run what it registered
//! for the block's address ([`Blocks::on_uncovered`]), so the block is nobody else's before that ran.
use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emu_hvf::{DISCARD_GRANULE, GuestRam, HostRange};

use crate::bus::{MmioDevice, le_value, set_le};

pub const VENDOR: u16 = 0x607d;
pub const DEVICE: u16 = 0xf153;
/// The register BAR's size.
pub const REGS_SIZE: u64 = 0x1000;

const REG_COMMAND: u64 = 0;
const REG_STATUS: u64 = 4;
const REG_GUEST_PAGE_SIZE: u64 = 8;
const REG_BLOCK_SIZE_LOW: u64 = 12;
const REG_BLOCK_SIZE_HIGH: u64 = 16;
const REG_BLOCK_OFFSET_LOW: u64 = 20;
const REG_BLOCK_OFFSET_HIGH: u64 = 24;
const REG_PING: u64 = 28;
const REG_PING_INFO_ADDR_LOW: u64 = 32;
const REG_PING_INFO_ADDR_HIGH: u64 = 36;
const REG_HANDLE: u64 = 40;
const REG_PHYS_START_LOW: u64 = 44;
const REG_PHYS_START_HIGH: u64 = 48;
const REG_PING_WITH_DATA: u64 = 52;

const CMD_ALLOCATE_BLOCK: u32 = 1;
const CMD_DEALLOCATE_BLOCK: u32 = 2;
const CMD_GEN_HANDLE: u32 = 3;
const CMD_DESTROY_HANDLE: u32 = 4;
const CMD_TELL_PING_INFO_ADDR: u32 = 5;

/// Context types a handle can take (first ping's `metadata`).
mod ctx {
    pub const HOST_MEMORY_ALLOCATOR: u64 = 5;
    pub const SHARED_SLOTS_HOST_MEMORY_ALLOCATOR: u64 = 6;
}

/// Host memory allocator commands (ping `metadata` on an allocator handle).
mod hma {
    pub const ALLOCATE: u64 = 1;
    pub const UNALLOCATE: u64 = 2;
    pub const CHECK_SHARED_SLOTS: u64 = 3;
}

/// The guest's page size until it says otherwise.
const PAGE_SIZE: u64 = 4096;

/// Bytes cleared per trip through the lock: an allocation that waits on one stalls for a
/// fraction of a millisecond, not for a whole freed buffer.
const CLEAR_CHUNK: u64 = 2 << 20;

/// How long allocations with no other space to hope for wait for blocks held back, all of them
/// together until one is released. A copy takes milliseconds, but a render thread may keep its pin
/// until its guest's next request, which can need the vCPU that waits here.
const HELD_WAIT: Duration = Duration::from_secs(1);

/// How long a freed block is held back for copies asked for before the free, unless an allocation
/// needs the space. The renderer looks a copy's address up only when it decodes the command, after
/// everything queued before it. A lookup within this time finds the block; a later one may find
/// nothing there, or the block's next owner, which the copy then writes into. The time is a choice, not
/// a measurement. Meanwhile allocations take other space, so host memory peaks higher by at most what
/// the guest frees in this time.
const FREED_WAIT: Duration = Duration::from_millis(100);

/// Freed runs at least this long go back to the host instead of being zeroed in place.
const DISCARD_MIN: u64 = 1 << 20;

/// Makes `[off, off + len)` of the area read as zero. Long runs give their whole host pages back
/// ([`GuestRam::discard`]) and zero only the partial pages at the ends; anything shorter, or a
/// discard that fails, is zeroed in place. Only for free space: the guest must not be using it.
/// False when the run must never be handed out again: the discard left it unmapped from the
/// guest ([`emu_hvf::Error::GuestHole`]), so a buffer there would be unreachable.
#[cfg(test)]
fn clear(area: &GuestRam, off: u64, len: u64) -> bool {
    clear_with(area, off, len, GuestRam::discard)
}

/// How freed runs go back to the host: [`GuestRam::discard`], or a stand-in in tests.
type Discard = fn(&GuestRam, u64, u64) -> emu_hvf::Result<u64>;

/// How the guest comes to see other memory in place of the area's, and the area's again:
/// [`GuestRam::cover`] and [`GuestRam::uncover`], or a stand-in in tests.
#[derive(Clone, Copy)]
struct View {
    cover: fn(&GuestRam, u64, HostRange) -> emu_hvf::Result<u64>,
    uncover: fn(&GuestRam, u64, usize) -> emu_hvf::Result<u64>,
}

const VIEW: View = View { cover: GuestRam::cover, uncover: GuestRam::uncover };

/// Told the guest-physical address of a block whose cover went with it ([`Blocks::on_uncovered`]).
type OnUncovered = Box<dyn Fn(u64) + Send + Sync>;

fn clear_with(area: &GuestRam, off: u64, len: u64, discard: Discard) -> bool {
    let (start, end) = (area.base() + off, area.base() + off + len);
    if len >= DISCARD_MIN {
        let (lo, hi) = (start.next_multiple_of(DISCARD_GRANULE), end / DISCARD_GRANULE * DISCARD_GRANULE);
        if hi > lo {
            match discard(area, lo, hi - lo) {
                Ok(_) => {
                    let _ = area.zero(start, (lo - start) as usize);
                    let _ = area.zero(hi, (end - hi) as usize);
                    return true;
                }
                Err(e @ emu_hvf::Error::GuestHole { .. }) => {
                    eprintln!("emu: address space: leaking {len:#x} bytes at offset {off:#x}: {e}");
                    return false;
                }
                Err(_) => {}
            }
        }
    }
    let _ = area.zero(start, len as usize);
    true
}

/// Free extents of one kind, indexed by offset (to merge neighbors) and by size (best fit).
/// Adjacent extents are always merged, so no two touch.
#[derive(Default)]
struct Extents {
    by_off: BTreeMap<u64, u64>,
    by_size: BTreeSet<(u64, u64)>,
}

impl Extents {
    fn add(&mut self, off: u64, len: u64) {
        self.by_off.insert(off, len);
        self.by_size.insert((len, off));
    }

    fn remove(&mut self, off: u64) -> Option<u64> {
        let len = self.by_off.remove(&off)?;
        self.by_size.remove(&(len, off));
        Some(len)
    }

    /// Frees `[off, off + len)`, merging it with its neighbors.
    fn insert(&mut self, off: u64, len: u64) {
        let (mut start, mut size) = (off, len);
        if let Some((&prev, &plen)) = self.by_off.range(..off).next_back()
            && prev + plen == off
        {
            self.remove(prev);
            start = prev;
            size += plen;
        }
        if let Some(next) = self.remove(off + len) {
            size += next;
        }
        self.add(start, size);
    }

    /// Takes `size` bytes from the front of the smallest extent that holds them (the lowest
    /// among equals). Best fit reuses holes before splitting the large untouched tail.
    fn take(&mut self, size: u64) -> Option<u64> {
        let &(len, off) = self.by_size.range((size, 0)..).next()?;
        self.take_at(off, len, size);
        Some(off)
    }

    /// Takes up to `max` bytes from the front of the lowest extent.
    fn take_front(&mut self, max: u64) -> Option<(u64, u64)> {
        let (&off, &len) = self.by_off.first_key_value()?;
        let n = len.min(max);
        self.take_at(off, len, n);
        Some((off, n))
    }

    fn take_at(&mut self, off: u64, len: u64, n: u64) {
        self.remove(off);
        if len > n {
            // The rest keeps the extent's far end, which touched nothing of this kind.
            self.add(off + n, len - n);
        }
    }

    fn is_empty(&self) -> bool {
        self.by_off.is_empty()
    }
}

/// A block handed out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Block {
    size: u64,
    /// The shared-slots handle it goes with; `None` for one the guest's driver frees itself.
    owner: Option<u32>,
    /// Host threads using its memory, and one more while it is in [`State::recent`].
    pins: u32,
    /// How many bytes from its start the guest sees the renderer's memory in; 0 for a block of the
    /// area's own.
    covered: u64,
    /// The renderer has mapped memory here at some time, so it is told when the block is freed.
    mapped: bool,
}

#[derive(Default)]
struct State {
    regs: HashMap<u64, u32>,
    page_size: u64,
    /// Blocks handed out, by offset.
    used: BTreeMap<u64, Block>,
    /// Freed blocks held back, by offset: dirty once the last pin drops.
    held: BTreeMap<u64, Block>,
    /// Those freed less than `freed_wait` ago, oldest first: when that ends, and the block's offset.
    /// Being here is a pin of its own.
    recent: VecDeque<(Instant, u64)>,
    /// [`FREED_WAIT`].
    freed_wait: Duration,
    /// How long allocations wait for blocks a host thread has pinned ([`HELD_WAIT`]).
    held_wait: Duration,
    /// When they give up: set by the first that waits, cleared when the last host thread lets go of a
    /// freed block. A pin that stays costs one wait, not one for each allocation.
    held_until: Option<Instant>,
    /// Free and reading as zero: never handed out, or cleared since it was freed.
    clean: Extents,
    /// Freed with the guest's data still in it, waiting to be cleared.
    dirty: Extents,
    /// Bytes taken out of `dirty` that someone is clearing with the lock released.
    clearing: u64,
    next_handle: u32,
    /// handle → (ping info guest address, context type once set)
    handles: HashMap<u32, (u64, Option<u64>)>,
    /// Allocations that found no room.
    refused: u64,
    /// Resets so far: an allocation that waited through one gives up.
    resets: u64,
    /// Allocations waiting for a chunk someone else is clearing, or for a block held back.
    #[cfg(test)]
    waiting: usize,
    stop: bool,
}

impl State {
    fn hand_out(&mut self, off: u64, size: u64, owner: Option<u32>) {
        self.used.insert(off, Block { size, owner, pins: 0, covered: 0, mapped: false });
    }

    /// The block that holds `off`, in use or held back, and where it starts.
    fn block_at(&mut self, off: u64) -> Option<(u64, &mut Block)> {
        [&mut self.used, &mut self.held].into_iter().find_map(|blocks| {
            let (&at, b) = blocks.range_mut(..=off).next_back()?;
            (off < at + b.size).then_some((at, b))
        })
    }

    /// Takes a pin off the block that starts at `block`. True when it was the last of a freed one,
    /// which is dirty now.
    fn unpin(&mut self, block: u64) -> bool {
        let Some((_, b)) = self.block_at(block) else { return false };
        b.pins -= 1;
        if b.pins > 0 {
            return false;
        }
        let Some(b) = self.held.remove(&block) else { return false };
        self.dirty.insert(block, b.size);
        true
    }

    /// Ends the delay of the block freed longest ago, which is dirty now unless a host thread has it
    /// pinned. False when there is none.
    fn end_oldest_delay(&mut self) -> bool {
        let Some((_, block)) = self.recent.pop_front() else { return false };
        self.unpin(block);
        true
    }

    /// Whether `size` bytes might fit with every block held back released.
    fn held_makes_room(&self, size: u64) -> bool {
        let held: u64 = self.held.values().map(|b| b.size).sum();
        held > 0 && self.clean.by_off.values().sum::<u64>() + held >= size
    }

    /// Ends the delays that are over by `now`, and says how long the next one has left.
    fn end_delays(&mut self, now: Instant) -> Option<Duration> {
        while let Some(&(until, _)) = self.recent.front() {
            if until > now {
                return Some(until - now);
            }
            self.end_oldest_delay();
        }
        None
    }
}

type Guard<'a> = MutexGuard<'a, State>;

/// What the device, its MMIO exits and its clearing thread share.
struct Shared {
    state: Mutex<State>,
    area: Arc<GuestRam>,
    /// Wakes the clearing thread: a block was freed or let go, or it's time to stop.
    work: Condvar,
    /// Wakes allocations waiting for a chunk someone else is clearing, or for a block held back: one
    /// was cleared, let go or freed.
    cleared: Condvar,
    discard: Discard,
    view: View,
    on_uncovered: Mutex<Option<Arc<OnUncovered>>>,
}

impl Shared {
    fn lock(&self) -> Guard<'_> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Has the guest see the area's own memory in the block at `off` again. When that fails, nobody
    /// gets the block again: false.
    fn uncover(&self, off: u64, b: &mut Block) -> bool {
        let len = std::mem::take(&mut b.covered);
        if len == 0 {
            return true;
        }
        let done = (self.view.uncover)(&self.area, self.area.base() + off, len as usize);
        if let Err(e) = &done {
            eprintln!("emu: address space: leaking {:#x} bytes at offset {off:#x}: {e}", b.size);
        }
        done.is_ok()
    }

    /// Clears one chunk of dirty space with the lock released; returns with it held again.
    fn clear_chunk<'a>(&'a self, mut s: Guard<'a>) -> Guard<'a> {
        let Some((off, len)) = s.dirty.take_front(CLEAR_CHUNK) else { return s };
        s.clearing += len;
        drop(s);
        let reusable = clear_with(&self.area, off, len, self.discard);
        let mut s = self.lock();
        s.clearing -= len;
        // A run the guest can no longer reach stays out of the allocator for good.
        if reusable {
            s.clean.insert(off, len);
        }
        self.cleared.notify_all();
        s
    }

    /// The clearing thread: ends the delays of freed blocks and turns dirty space clean until the
    /// device goes away.
    fn clear_loop(&self) {
        let mut s = self.lock();
        while !s.stop {
            let next = s.end_delays(Instant::now());
            s = if !s.dirty.is_empty() {
                self.clear_chunk(s)
            } else if let Some(left) = next {
                self.work.wait_timeout(s, left).unwrap_or_else(PoisonError::into_inner).0
            } else {
                self.work.wait(s).unwrap_or_else(PoisonError::into_inner)
            };
        }
    }
}

/// This process's devices, for a host service that is given the area alone.
static DEVICES: Mutex<Vec<Weak<Shared>>> = Mutex::new(Vec::new());

/// The blocks of one device, for a host thread that writes into the guest's buffers.
///
/// A block can be freed, and be another process's, while the thread still works for the one that
/// had it (killed, say): it takes a [`Claim`] or a [`Pin`] when it is asked, and the block stays out
/// of anyone's hands until that drops.
#[derive(Clone)]
pub struct Blocks(Arc<Shared>);

impl Blocks {
    /// The blocks of the device that carves up `area`.
    pub fn of(area: &Arc<GuestRam>) -> Option<Blocks> {
        let devices = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
        devices.iter().filter_map(Weak::upgrade).find(|s| Arc::ptr_eq(&s.area, area)).map(Blocks)
    }

    /// The `len` bytes at `at`, an offset in the area or a guest-physical address; `None` when they
    /// aren't inside one block in use, or the guest sees the renderer's memory in it.
    pub fn claim(&self, at: u64, len: usize) -> Option<Claim> {
        let off = at.checked_sub(self.0.area.base()).unwrap_or(at);
        let end = off.checked_add(len as u64)?;
        let mut s = self.0.lock();
        let (&block, b) = s.used.range_mut(..=off).next_back()?;
        if end > block + b.size || b.covered > 0 {
            return None;
        }
        b.pins += 1;
        drop(s);
        Some(Claim { pin: Pin { shared: self.0.clone(), block }, off, len })
    }

    /// Has the guest see `host`, memory of the renderer, in the block that starts at the
    /// guest-physical address `gpa`: what `vkMapMemory` needs of the device. The guest chose the
    /// address and may have chosen the length, so both are checked against the blocks in use. Memory
    /// put there before goes. The renderer's threads call this while the vCPUs run.
    pub fn cover(&self, gpa: u64, host: HostRange) -> Result<(), String> {
        let off = gpa.checked_sub(self.0.area.base()).ok_or("the address isn't in the address space device's area")?;
        let mut s = self.0.lock();
        if s.stop {
            return Err("the device is gone".into());
        }
        let b = s.used.get_mut(&off).ok_or("no block in use starts there")?;
        // From here the renderer may have something registered for this address.
        b.mapped = true;
        // Blocks are whole pages of the VM's, so the last page of `host` fits too.
        if host.len() as u64 > b.size {
            return Err(format!("the block has {:#x} bytes", b.size));
        }
        let whole = self.0.uncover(off, b);
        let done = if whole { (self.0.view.cover)(&self.0.area, gpa, host) } else { return self.lose(s, off) };
        match done {
            Ok(len) => b.covered = len,
            Err(emu_hvf::Error::GuestHole { .. }) => return self.lose(s, off),
            Err(e) => return Err(e.to_string()),
        }
        Ok(())
    }

    /// The block at `off` can't be used again: the guest no longer sees the area's memory there. Its
    /// own free finds no block.
    fn lose(&self, mut s: Guard<'_>, off: u64) -> Result<(), String> {
        s.used.remove(&off);
        Err("the VM left nothing there".into())
    }

    /// The renderer takes its memory back out of the block at `gpa`, which stays the guest's. Nothing
    /// to do for one that has been freed: the memory went with it.
    pub fn uncover(&self, gpa: u64) {
        let Some(off) = gpa.checked_sub(self.0.area.base()) else { return };
        let mut s = self.0.lock();
        if let Some(b) = s.used.get_mut(&off)
            && !self.0.uncover(off, b)
        {
            let _ = self.lose(s, off);
        }
    }

    /// Has `told` hear the guest-physical address of each block the renderer mapped memory into, once
    /// it is freed and the guest no longer sees that memory. No lock is held, and nobody else has the
    /// block until it returns. `None`: nobody hears.
    pub fn on_uncovered(&self, told: Option<OnUncovered>) {
        *self.0.on_uncovered.lock().unwrap_or_else(PoisonError::into_inner) = told.map(Arc::new);
    }

    /// How many blocks the guest sees the renderer's memory in, and how many bytes.
    pub fn covered(&self) -> (usize, u64) {
        let s = self.0.lock();
        s.used.values().filter(|b| b.covered > 0).fold((0, 0), |(n, len), b| (n + 1, len + b.covered))
    }

    /// Pins the block that holds the guest-physical address `gpa`, one already held back included.
    /// `None` when there is no block.
    pub fn pin(&self, gpa: u64) -> Option<Pin> {
        let off = gpa.checked_sub(self.0.area.base())?;
        let mut s = self.0.lock();
        let (block, b) = s.block_at(off)?;
        b.pins += 1;
        drop(s);
        Some(Pin { shared: self.0.clone(), block })
    }

    /// Whether the guest sees the renderer's memory in the block that holds `gpa`.
    fn is_covered(&self, gpa: u64) -> bool {
        let Some(off) = gpa.checked_sub(self.0.area.base()) else { return false };
        self.0.lock().block_at(off).is_some_and(|(_, b)| b.covered > 0)
    }
}

/// The host memory at guest-physical `gpa`, in guest RAM or in the address-space area, for the
/// renderer (`emu_gfxstream::DmaTranslator`). In the area it comes with a [`Pin`] on its block. An
/// address in no block has nothing to pin, and is translated all the same.
///
/// The area's own memory in a block that shows the renderer's isn't the guest's to see, so nobody gets
/// it. The renderer uses a null pointer as it is, so it gets empty memory for this one use instead. It
/// copies as much as the guest says, so there is as much as the area has from there, and after it
/// memory nobody can access ([`GuestRam::guarded`]).
pub fn dma_addr(ram: Option<&Arc<GuestRam>>, area: Option<&Arc<GuestRam>>, gpa: u64) -> Option<emu_gfxstream::DmaAddr> {
    if let Some(host) = ram.and_then(|m| m.host_range(gpa, 1)) {
        return Some(emu_gfxstream::DmaAddr { host, hold: None });
    }
    let area = area?;
    let host = area.host_range(gpa, 1)?;
    let blocks = Blocks::of(area);
    if blocks.as_ref().is_some_and(|b| b.is_covered(gpa)) {
        let base = gpa & !(emu_hvf::DISCARD_GRANULE - 1);
        let empty = GuestRam::guarded(base, area.end() - base).ok()?;
        let host = empty.host_range(gpa, 1)?;
        return Some(emu_gfxstream::DmaAddr { host, hold: Some(Box::new(empty)) });
    }
    let pin = blocks.and_then(|b| b.pin(gpa));
    Some(emu_gfxstream::DmaAddr { host, hold: pin.map(|p| Box::new(p) as _) })
}

/// Keeps a block's memory from being cleared and handed out again, freed or not. Dropping it takes
/// the device's lock.
pub struct Pin {
    shared: Arc<Shared>,
    /// Where the block starts. Nothing else can start there while this lives.
    block: u64,
}

impl Drop for Pin {
    fn drop(&mut self) {
        let mut s = self.shared.lock();
        let freed = s.unpin(self.block);
        // Only its delay still holds it: no host thread does.
        let delayed = || s.held.get(&self.block).is_some_and(|b| b.pins == 1) && s.recent.iter().any(|&(_, block)| block == self.block);
        if freed || delayed() {
            s.held_until = None;
        }
        drop(s);
        if freed {
            self.shared.work.notify_one();
            self.shared.cleared.notify_all();
        }
    }
}

/// Part of a block, pinned.
pub struct Claim {
    pin: Pin,
    off: u64,
    len: usize,
}

impl Claim {
    /// Writes `data` at the start of what was claimed. False, with nothing written, when it is longer
    /// than the claim, or when the guest sees the renderer's memory in the block by now. What a block
    /// freed meanwhile gets is cleared before anyone else has it.
    pub fn write(&self, data: &[u8]) -> bool {
        let area = &self.pin.shared.area;
        let covered = self.pin.shared.lock().block_at(self.off).is_some_and(|(_, b)| b.covered > 0);
        data.len() <= self.len && !covered && area.write(area.base() + self.off, data).is_ok()
    }
}

pub struct GoldfishAddressSpace {
    shared: Arc<Shared>,
    mem: Arc<GuestRam>,
    /// The clearing thread. Without it (it failed to start) allocations clear what they need.
    clearer: Option<JoinHandle<()>>,
}

impl GoldfishAddressSpace {
    pub fn new(mem: Arc<GuestRam>, area: Arc<GuestRam>) -> GoldfishAddressSpace {
        Self::build(mem, area, true)
    }

    fn build(mem: Arc<GuestRam>, area: Arc<GuestRam>, clearer: bool) -> GoldfishAddressSpace {
        Self::build_with(mem, area, clearer, GuestRam::discard, VIEW)
    }

    fn build_with(mem: Arc<GuestRam>, area: Arc<GuestRam>, clearer: bool, discard: Discard, view: View) -> GoldfishAddressSpace {
        let mut st = State { page_size: PAGE_SIZE, next_handle: 1, freed_wait: FREED_WAIT, held_wait: HELD_WAIT, ..Default::default() };
        // The whole area starts untouched, so it all reads as zero.
        st.clean.insert(0, area.len());
        let shared = Arc::new(Shared {
            state: Mutex::new(st),
            area,
            work: Condvar::new(),
            cleared: Condvar::new(),
            discard,
            view,
            on_uncovered: Mutex::default(),
        });
        {
            let mut devices = DEVICES.lock().unwrap_or_else(PoisonError::into_inner);
            devices.retain(|d| d.strong_count() > 0);
            devices.push(Arc::downgrade(&shared));
        }
        let clearer = clearer
            .then(|| {
                let sh = shared.clone();
                std::thread::Builder::new()
                    .name("addrspace-clear".into())
                    .spawn(move || {
                        // Housekeeping: an allocation that finds nothing cleared zeroes for itself,
                        // so the guest never waits on this thread.
                        emu_hvf::host::set_qos(emu_hvf::host::Qos::Utility);
                        sh.clear_loop()
                    })
                    .ok()
            })
            .flatten();
        GoldfishAddressSpace { shared, mem, clearer }
    }

    /// The machine's reset: the guest that held the handles and blocks is gone, and its next boot
    /// asks for its own. Handle numbers go on, so one from before never names a new handle.
    pub fn reset(&self) {
        let mut s = self.shared.lock();
        s.resets += 1;
        s.handles.clear();
        s.regs.clear();
        s.page_size = PAGE_SIZE;
        let all: Vec<u64> = s.used.keys().copied().collect();
        self.release(s, &all);
    }

    /// Ends the delay of every freed block, then waits until no freed space is left to clear.
    #[cfg(test)]
    fn settle(&self) {
        let mut s = self.shared.lock();
        while s.end_oldest_delay() {}
        self.shared.work.notify_one();
        while !s.dirty.is_empty() || s.clearing > 0 {
            s = if self.clearer.is_some() {
                self.shared.cleared.wait(s).unwrap_or_else(PoisonError::into_inner)
            } else {
                self.shared.clear_chunk(s)
            };
        }
    }

    fn area(&self) -> &GuestRam {
        &self.shared.area
    }

    fn reg(s: &State, r: u64) -> u32 {
        s.regs.get(&r).copied().unwrap_or(0)
    }

    fn reg64(s: &State, lo: u64, hi: u64) -> u64 {
        u64::from(Self::reg(s, lo)) | (u64::from(Self::reg(s, hi)) << 32)
    }

    fn set64(s: &mut State, lo: u64, hi: u64, v: u64) {
        s.regs.insert(lo, v as u32);
        s.regs.insert(hi, (v >> 32) as u32);
    }

    /// Hands out `size` bytes, rounded up to pages of the guest's and of the VM's (which the renderer's
    /// memory may have to replace), that read as zero: `(offset, size)`.
    /// Takes clean space when any fits. Otherwise it clears a dirty extent itself, or helps clear
    /// until merged space fits, always with the lock released. With nothing to clear it ends the delay
    /// of freed blocks, oldest first, and then waits a while for the ones still pinned; it does neither
    /// when all of them wouldn't make room. The block is `owner`'s. A reset while it is at that ends it
    /// with nothing: nobody is left to free the block.
    fn allocate<'a>(&'a self, mut s: Guard<'a>, size: u64, owner: Option<u32>) -> (Guard<'a>, Option<(u64, u64)>) {
        let whole = size.max(1).checked_next_multiple_of(s.page_size).and_then(|n| n.checked_next_multiple_of(self.area().granule()));
        let Some(size) = whole else { return (s, None) };
        let resets = s.resets;
        while s.resets == resets {
            if let Some(off) = s.clean.take(size) {
                s.hand_out(off, size, owner);
                return (s, Some((off, size)));
            }
            if let Some(off) = s.dirty.take(size) {
                drop(s);
                let _ = self.area().zero(self.area().base() + off, size as usize);
                // In use only once cleared: until then nobody can free it and have it handed out.
                let mut s = self.shared.lock();
                if s.resets != resets {
                    s.clean.insert(off, size);
                    return (s, None);
                }
                s.hand_out(off, size, owner);
                return (s, Some((off, size)));
            }
            s = if !s.dirty.is_empty() {
                self.shared.clear_chunk(s)
            } else if s.clearing > 0 {
                #[cfg(test)]
                {
                    s.waiting += 1;
                }
                self.shared.cleared.wait(s).unwrap_or_else(PoisonError::into_inner)
            } else if s.held_makes_room(size) && s.end_oldest_delay() {
                s
            } else if let Some(left) = Self::held_wait_left(&mut s, size) {
                #[cfg(test)]
                {
                    s.waiting += 1;
                }
                self.shared.cleared.wait_timeout(s, left).unwrap_or_else(PoisonError::into_inner).0
            } else {
                Self::refuse(&mut s, size);
                return (s, None);
            };
        }
        (s, None)
    }

    /// How much longer an allocation of `size` bytes waits for the blocks held back, all of them pinned
    /// by host threads once the delays have ended. `None` when it wouldn't fit with all of them
    /// released, or when the time for it has passed.
    fn held_wait_left(s: &mut State, size: u64) -> Option<Duration> {
        if !s.held_makes_room(size) {
            return None;
        }
        let now = Instant::now();
        let until = *s.held_until.get_or_insert(now + s.held_wait);
        until.checked_duration_since(now).filter(|left| !left.is_zero())
    }

    /// Notes an allocation of `size` bytes that found no room, and what holds the area: the first,
    /// then ever more rarely. The guest's own words for it ("hostMalloc failed") say neither.
    fn refuse(s: &mut State, size: u64) {
        s.refused += 1;
        if s.refused.is_power_of_two() {
            let bytes: u64 = s.used.values().chain(s.held.values()).map(|b| b.size).sum();
            eprintln!(
                "emu: address space: no room for {size:#x} bytes: {} blocks and {} freed ones held back for the renderer or camera hold {} MiB, {} handles are open ({} refused so far)",
                s.used.len(),
                s.held.len(),
                bytes >> 20,
                s.handles.len(),
                s.refused
            );
        }
    }

    /// Frees `owner`'s block at `off`; false when it has none there.
    fn deallocate(&self, s: Guard<'_>, off: u64, owner: Option<u32>) -> bool {
        let ours = s.used.get(&off).is_some_and(|b| b.owner == owner);
        if ours {
            self.release(s, &[off]);
        }
        ours
    }

    /// Frees the blocks in use at `offs`. Each is held back for a while, longer if it is pinned; then
    /// the clearing thread clears it before it's handed out again. The thread waits with no end only
    /// while no block is in its delay, so only the first one wakes it, after unlocking (it would
    /// otherwise wake just to wait for the lock). An allocation waiting for space can take one now.
    ///
    /// The renderer's memory goes first, and the renderer hears of it before anyone else can have the
    /// block: a pin holds that until then.
    fn release(&self, mut s: Guard<'_>, offs: &[u64]) {
        let idle = s.recent.is_empty();
        let until = Instant::now() + s.freed_wait;
        let mut uncovered = Vec::new();
        for &off in offs {
            if let Some(mut b) = s.used.remove(&off) {
                let kept = self.shared.uncover(off, &mut b);
                if b.mapped {
                    b.pins += 1;
                    uncovered.push(Pin { shared: self.shared.clone(), block: off });
                }
                if !kept {
                    // Nobody gets it again, so there is nothing to hold back.
                    continue;
                }
                b.pins += 1;
                s.held.insert(off, b);
                s.recent.push_back((until, off));
            }
        }
        let wake = idle && !s.recent.is_empty();
        drop(s);
        if wake {
            self.shared.work.notify_one();
        }
        self.shared.cleared.notify_all();
        if !uncovered.is_empty() {
            let told = self.shared.on_uncovered.lock().unwrap_or_else(PoisonError::into_inner).clone();
            for pin in uncovered {
                if let Some(told) = &told {
                    told(self.area().base() + pin.block);
                }
            }
        }
    }

    /// Forgets handle `h` and frees the blocks that are its own.
    fn destroy(&self, mut s: Guard<'_>, h: u32) {
        // Only a shared-slots handle owns blocks; the rest needn't look for any.
        if let Some((_, Some(ctx::SHARED_SLOTS_HOST_MEMORY_ALLOCATOR))) = s.handles.remove(&h) {
            let own: Vec<u64> = s.used.iter().filter(|(_, b)| b.owner == Some(h)).map(|(&off, _)| off).collect();
            self.release(s, &own);
        }
    }

    fn command<'a>(&'a self, mut s: Guard<'a>, cmd: u32) -> (Guard<'a>, u32) {
        let status = match cmd {
            CMD_ALLOCATE_BLOCK => {
                let size = Self::reg64(&s, REG_BLOCK_SIZE_LOW, REG_BLOCK_SIZE_HIGH);
                let got;
                (s, got) = self.allocate(s, size, None);
                match got {
                    Some((off, size)) => {
                        Self::set64(&mut s, REG_BLOCK_OFFSET_LOW, REG_BLOCK_OFFSET_HIGH, off);
                        Self::set64(&mut s, REG_BLOCK_SIZE_LOW, REG_BLOCK_SIZE_HIGH, size);
                        0
                    }
                    None => 12, // ENOMEM
                }
            }
            CMD_DEALLOCATE_BLOCK => {
                let off = Self::reg64(&s, REG_BLOCK_OFFSET_LOW, REG_BLOCK_OFFSET_HIGH);
                let freed = self.deallocate(s, off, None);
                s = self.shared.lock();
                if freed { 0 } else { 22 }
            }
            CMD_GEN_HANDLE => {
                let h = s.next_handle;
                s.next_handle += 1;
                s.handles.insert(h, (0, None));
                s.regs.insert(REG_HANDLE, h);
                0
            }
            CMD_DESTROY_HANDLE => {
                let h = Self::reg(&s, REG_HANDLE);
                self.destroy(s, h);
                s = self.shared.lock();
                0
            }
            CMD_TELL_PING_INFO_ADDR => {
                let h = Self::reg(&s, REG_HANDLE);
                let addr = Self::reg64(&s, REG_PING_INFO_ADDR_LOW, REG_PING_INFO_ADDR_HIGH);
                if let Some(e) = s.handles.get_mut(&h) {
                    e.0 = addr;
                }
                0
            }
            _ => 22, // EINVAL
        };
        (s, status)
    }

    /// Ping info layout: offset u64 (guest phys), size u64, metadata u64, version u32,
    /// wait_fd u32, wait_flags u32, direction u32, data_size u64.
    fn ping<'a>(&'a self, mut s: Guard<'a>, handle: u32) {
        let Some(&(addr, kind)) = s.handles.get(&handle) else { return };
        if addr == 0 {
            return;
        }
        let metadata_addr = addr + 16;
        let metadata = self.mem.read_u64(metadata_addr).unwrap_or(u64::MAX);
        let result: u64 = match kind {
            None => {
                // First ping: choose the context type.
                if let Some(e) = s.handles.get_mut(&handle) {
                    e.1 = Some(metadata);
                }
                0
            }
            // Shared slots: the host picks the place. Allocate returns the block's offset in
            // the area (phys_addr) and its page-rounded size; the guest maps it from there.
            Some(ctx::SHARED_SLOTS_HOST_MEMORY_ALLOCATOR) => match metadata {
                hma::ALLOCATE => {
                    let size = self.mem.read_u64(addr + 8).unwrap_or(0);
                    let (s, got) = self.allocate(s, size, Some(handle));
                    match got {
                        // Destroyed by another vCPU while this one waited for room: nothing is left
                        // to free the block later.
                        Some((off, _)) if !s.handles.contains_key(&handle) => {
                            self.deallocate(s, off, Some(handle));
                            u64::MAX
                        }
                        Some((off, size)) => {
                            let _ = self.mem.write(addr, &off.to_le_bytes());
                            let _ = self.mem.write(addr + 8, &size.to_le_bytes());
                            0
                        }
                        None => u64::MAX,
                    }
                }
                hma::UNALLOCATE => {
                    // Offsets are area-relative; accept an absolute address too.
                    let at = self.mem.read_u64(addr).unwrap_or(u64::MAX);
                    let off = if at >= self.area().base() { at - self.area().base() } else { at };
                    if self.deallocate(s, off, Some(handle)) { 0 } else { u64::MAX }
                }
                hma::CHECK_SHARED_SLOTS => 0,
                _ => u64::MAX,
            },
            Some(ctx::HOST_MEMORY_ALLOCATOR) => {
                let phys = self.mem.read_u64(addr).unwrap_or(0);
                let size = self.mem.read_u64(addr + 8).unwrap_or(0);
                let area = self.area();
                let inside = phys >= area.base() && phys.saturating_add(size) <= area.end();
                match metadata {
                    // The guest names a block it allocated; fresh host memory reads as zero like
                    // stock's. The guest could have written there since, so clear it, with the
                    // lock released.
                    hma::ALLOCATE if inside => {
                        drop(s);
                        let _ = area.zero(phys, size as usize);
                        0
                    }
                    hma::UNALLOCATE if inside => 0,
                    _ => u64::MAX,
                }
            }
            // Other context types (graphics ASG, sensors, power...) aren't provided over this
            // transport; virtio-gpu carries graphics.
            Some(_) => u64::MAX,
        };
        let _ = self.mem.write(metadata_addr, &result.to_le_bytes());
    }
}

impl Drop for GoldfishAddressSpace {
    /// The renderer outlives the device: its memory goes, it hears that the blocks are gone, and it gets
    /// no block after that.
    fn drop(&mut self) {
        let mut s = self.shared.lock();
        s.stop = true;
        let all: Vec<u64> = s.used.keys().copied().collect();
        self.release(s, &all);
        self.shared.work.notify_all();
        if let Some(t) = self.clearer.take() {
            let _ = t.join();
        }
    }
}

impl MmioDevice for GoldfishAddressSpace {
    fn read(&self, offset: u64, data: &mut [u8]) {
        let s = self.shared.lock();
        set_le(data, u64::from(Self::reg(&s, offset)));
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let v = le_value(data) as u32;
        let mut s = self.shared.lock();
        match offset {
            REG_COMMAND => {
                let (mut s, status) = self.command(s, v);
                s.regs.insert(REG_STATUS, status);
            }
            REG_PING | REG_PING_WITH_DATA => self.ping(s, v),
            REG_GUEST_PAGE_SIZE => {
                s.page_size = u64::from(v.max(4096));
                s.regs.insert(offset, v);
            }
            REG_PHYS_START_LOW | REG_PHYS_START_HIGH => {
                s.regs.insert(offset, v);
            }
            _ => {
                s.regs.insert(offset, v);
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc;

    use emu_gfxstream::fake;

    use super::*;
    use crate::ram_reports::Reports;

    const RAM: u64 = 0x4000_0000;
    const AREA: u64 = 0x8_0000_0000;

    fn wr(d: &GoldfishAddressSpace, r: u64, v: u32) {
        d.write(r, &v.to_le_bytes());
    }

    fn rd(d: &GoldfishAddressSpace, r: u64) -> u32 {
        let mut b = [0u8; 4];
        d.read(r, &mut b);
        u32::from_le_bytes(b)
    }

    #[test]
    fn blocks_handles_and_allocator_pings() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        wr(&d, REG_BLOCK_SIZE_LOW, 5000);
        wr(&d, REG_COMMAND, CMD_ALLOCATE_BLOCK);
        assert_eq!(rd(&d, REG_STATUS), 0);
        assert_eq!(rd(&d, REG_BLOCK_OFFSET_LOW), 0);
        assert_eq!(rd(&d, REG_BLOCK_SIZE_LOW), 8192, "rounded to pages");
        wr(&d, REG_BLOCK_SIZE_LOW, 4096);
        wr(&d, REG_COMMAND, CMD_ALLOCATE_BLOCK);
        assert_eq!(rd(&d, REG_BLOCK_OFFSET_LOW), 8192);
        wr(&d, REG_BLOCK_OFFSET_LOW, 0);
        wr(&d, REG_COMMAND, CMD_DEALLOCATE_BLOCK);
        assert_eq!(rd(&d, REG_STATUS), 0);
        wr(&d, REG_COMMAND, CMD_DEALLOCATE_BLOCK);
        assert_ne!(rd(&d, REG_STATUS), 0, "double free");

        wr(&d, REG_COMMAND, CMD_GEN_HANDLE);
        let h = rd(&d, REG_HANDLE);
        let ping = RAM + 0x1000;
        wr(&d, REG_PING_INFO_ADDR_LOW, ping as u32);
        wr(&d, REG_PING_INFO_ADDR_HIGH, (ping >> 32) as u32);
        wr(&d, REG_COMMAND, CMD_TELL_PING_INFO_ADDR);
        assert_eq!(rd(&d, REG_PING_INFO_ADDR_LOW), ping as u32, "driver reads it back");
        // Select the host memory allocator context.
        mem.write(ping + 16, &ctx::HOST_MEMORY_ALLOCATOR.to_le_bytes()).expect("w");
        wr(&d, REG_PING, h);
        assert_eq!(mem.read_u64(ping + 16).expect("r"), 0);
        // Allocate host memory at a block inside the area.
        area.write(AREA + 8192, &[0xaa; 16]).expect("w");
        mem.write(ping, &(AREA + 8192).to_le_bytes()).expect("w");
        mem.write(ping + 8, &4096u64.to_le_bytes()).expect("w");
        mem.write(ping + 16, &hma::ALLOCATE.to_le_bytes()).expect("w");
        wr(&d, REG_PING, h);
        assert_eq!(mem.read_u64(ping + 16).expect("r"), 0);
        assert_eq!(area.read_u32(AREA + 8192).expect("r"), 0, "fresh memory is zeroed");
    }

    #[test]
    fn shared_slots_allocator_picks_offsets() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        wr(&d, REG_COMMAND, CMD_GEN_HANDLE);
        let h = rd(&d, REG_HANDLE);
        let ping = RAM + 0x2000;
        wr(&d, REG_PING_INFO_ADDR_LOW, ping as u32);
        wr(&d, REG_COMMAND, CMD_TELL_PING_INFO_ADDR);
        let call = |metadata: u64, phys: u64, size: u64| {
            mem.write(ping, &phys.to_le_bytes()).expect("w");
            mem.write(ping + 8, &size.to_le_bytes()).expect("w");
            mem.write(ping + 16, &metadata.to_le_bytes()).expect("w");
            wr(&d, REG_PING, h);
            (mem.read_u64(ping).expect("r"), mem.read_u64(ping + 8).expect("r"), mem.read_u64(ping + 16).expect("r"))
        };
        assert_eq!(call(ctx::SHARED_SLOTS_HOST_MEMORY_ALLOCATOR, 0, 0).2, 0);
        assert_eq!(call(hma::CHECK_SHARED_SLOTS, 0, 0).2, 0);
        assert_eq!(call(hma::ALLOCATE, 0, 100), (0, 4096, 0), "offset 0, one page");
        area.write(AREA, &[0xaa; 8]).expect("w");
        assert_eq!(call(hma::UNALLOCATE, 0, 0).2, 0);
        d.settle();
        assert_eq!(call(hma::ALLOCATE, 0, 100), (0, 4096, 0), "the same page again");
        assert_eq!(area.read_u32(AREA).expect("r"), 0, "zeroed");
        assert_eq!(call(hma::ALLOCATE, 0, 5000), (4096, 8192, 0));
        assert_eq!(call(hma::UNALLOCATE, 0, 0).2, 0);
        assert_eq!(call(hma::UNALLOCATE, AREA + 4096, 0).2, 0, "absolute address");
        assert_eq!(call(hma::UNALLOCATE, 0, 0).2, u64::MAX, "double free");
    }

    /// A shared-slots allocator handle whose ping info lives at `ping`.
    struct Slots<'a> {
        d: &'a GoldfishAddressSpace,
        mem: &'a GuestRam,
        h: u32,
        ping: u64,
    }

    impl Slots<'_> {
        fn open<'a>(d: &'a GoldfishAddressSpace, mem: &'a GuestRam, ping: u64) -> Slots<'a> {
            wr(d, REG_COMMAND, CMD_GEN_HANDLE);
            let h = rd(d, REG_HANDLE);
            wr(d, REG_PING_INFO_ADDR_LOW, ping as u32);
            wr(d, REG_PING_INFO_ADDR_HIGH, (ping >> 32) as u32);
            wr(d, REG_COMMAND, CMD_TELL_PING_INFO_ADDR);
            let s = Slots { d, mem, h, ping };
            assert_eq!(s.call(ctx::SHARED_SLOTS_HOST_MEMORY_ALLOCATOR, 0, 0).2, 0);
            s
        }

        fn call(&self, metadata: u64, phys: u64, size: u64) -> (u64, u64, u64) {
            let (mem, ping) = (self.mem, self.ping);
            mem.write(ping, &phys.to_le_bytes()).expect("w");
            mem.write(ping + 8, &size.to_le_bytes()).expect("w");
            mem.write(ping + 16, &metadata.to_le_bytes()).expect("w");
            wr(self.d, REG_PING, self.h);
            (mem.read_u64(ping).expect("r"), mem.read_u64(ping + 8).expect("r"), mem.read_u64(ping + 16).expect("r"))
        }

        fn alloc(&self, size: u64) -> Option<(u64, u64)> {
            let (off, size, r) = self.call(hma::ALLOCATE, 0, size);
            (r == 0).then_some((off, size))
        }

        fn free(&self, off: u64) -> bool {
            self.call(hma::UNALLOCATE, off, 0).2 == 0
        }
    }

    #[test]
    fn a_block_cleared_for_an_allocation_and_the_answer_are_reported() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 4 << 20).expect("area"));
        let d = GoldfishAddressSpace::build(mem.clone(), area.clone(), false);
        let s = Slots::open(&d, &mem, RAM + 0x2000);
        assert_eq!(s.alloc(area.len()), Some((0, area.len())));
        area.write(AREA, &vec![0xaa; 4 << 20]).expect("w");
        assert!(s.free(0));
        mem.write(s.ping + 8, &5000u64.to_le_bytes()).expect("w");
        mem.write(s.ping + 16, &hma::ALLOCATE.to_le_bytes()).expect("w");
        let (answer, block) = (Reports::watch(&mem, &[s.ping + 16]), Reports::watch(&area, &[]));
        wr(&d, REG_PING, s.h);
        block.wrote(&[AREA, AREA + 0x1ff8]);
        answer.completed(1, &[s.ping + 8, s.ping + 16]);
        // The clearing thread's way: pages given back to the host, and the ends zeroed.
        assert!(clear(&area, 0x20_1000, 0x1f_e000));
        block.wrote(&[AREA + 0x20_1000, AREA + 0x30_0000, AREA + 0x3f_eff8]);
    }

    pub(crate) fn block(d: &GoldfishAddressSpace, size: u64) -> Option<u64> {
        wr(d, REG_BLOCK_SIZE_LOW, size as u32);
        wr(d, REG_BLOCK_SIZE_HIGH, (size >> 32) as u32);
        wr(d, REG_COMMAND, CMD_ALLOCATE_BLOCK);
        (rd(d, REG_STATUS) == 0).then(|| u64::from(rd(d, REG_BLOCK_OFFSET_LOW)) | (u64::from(rd(d, REG_BLOCK_OFFSET_HIGH)) << 32))
    }

    pub(crate) fn unblock(d: &GoldfishAddressSpace, off: u64) -> bool {
        wr(d, REG_BLOCK_OFFSET_LOW, off as u32);
        wr(d, REG_BLOCK_OFFSET_HIGH, (off >> 32) as u32);
        wr(d, REG_COMMAND, CMD_DEALLOCATE_BLOCK);
        rd(d, REG_STATUS) == 0
    }

    /// Allocates, fills and frees `n` blocks of `size`, then lets the clearing thread finish:
    /// returns the area's resident bytes with the blocks full and after they were cleared. Unix
    /// only: `GuestRam::resident` has no Windows reading yet.
    #[cfg(unix)]
    fn churn(clearer: bool, n: u64, size: u64) -> (u64, u64, Arc<GuestRam>) {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, n * size + (1 << 20)).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), clearer);
        let blocks: Vec<u64> = (0..n).map(|_| block(&d, size).expect("block")).collect();
        for &off in &blocks {
            area.write(AREA + off, &vec![0x5a; size as usize]).expect("fill");
        }
        let full = area.resident(AREA, area.len()).expect("resident");
        for &off in &blocks {
            assert!(unblock(&d, off));
        }
        d.settle();
        let cleared = area.resident(AREA, area.len()).expect("resident");
        (full, cleared, area)
    }

    #[cfg(unix)]
    #[test]
    fn freed_runs_go_back_to_the_host() {
        // 16 gralloc-sized 4 MiB buffers, freed: the clearer releases their pages.
        let (full, cleared, area) = churn(true, 16, 4 << 20);
        assert!(full >= 64 << 20, "filled blocks are resident: {full}");
        assert_eq!(cleared, 0, "cleared runs went back to the host");
        assert!(reads_zero(&area, 0, 64 << 20), "and read as zero");
    }

    #[cfg(unix)]
    #[test]
    fn short_runs_and_partial_pages_are_zeroed_in_place() {
        // One freed run shorter than DISCARD_MIN: zeroed with stores, so its pages stay.
        let (full, cleared, area) = churn(true, 1, 0x8_0000);
        assert!(full >= 0x8_0000);
        assert_eq!(cleared, full, "nothing discarded");
        assert!(reads_zero(&area, 0, 0x8_0000));
        // A long run that starts and ends inside host pages: those partial pages are zeroed and
        // stay resident, the whole pages between go back.
        let a = GuestRam::new(AREA, 4 << 20).expect("area");
        a.write(AREA, &vec![0x77; 4 << 20]).expect("fill");
        clear(&a, 0x1000, (2 << 20) + 0x1000);
        // Measured before reading the run back, which commits pages again.
        let resident = a.resident(AREA, 4 << 20).expect("resident");
        assert!(resident <= (2 << 20) + 2 * DISCARD_GRANULE, "inner pages released: {resident:#x}");
        assert!(reads_zero(&a, 0x1000, (2 << 20) + 0x1000));
        let mut edge = [0u8; 2];
        a.read(AREA + 0xfff, &mut edge[..1]).expect("r");
        a.read(AREA + (2 << 20) + 0x2000, &mut edge[1..]).expect("r");
        assert_eq!(edge, [0x77, 0x77], "bytes outside the run untouched");
    }

    #[test]
    fn a_run_left_unmapped_from_the_guest_is_never_reused() {
        let a = GuestRam::new(AREA, 4 << 20).expect("area");
        a.write(AREA, &vec![0x77; 4 << 20]).expect("fill");
        fn hole(_: &GuestRam, ipa: u64, len: u64) -> emu_hvf::Result<u64> {
            Err(emu_hvf::Error::GuestHole { ipa, len: len as usize, code: -1 })
        }
        fn other(_: &GuestRam, _: u64, _: u64) -> emu_hvf::Result<u64> {
            Err(emu_hvf::Error::Mmap(0))
        }
        assert!(!clear_with(&a, 0, 2 << 20, hole), "leaked");
        assert!(clear_with(&a, 2 << 20, 2 << 20, other), "any other failure: zeroed in place");
        assert!(reads_zero(&a, 2 << 20, 2 << 20));
        // In the device: the clearing thread leaves the run out of the allocator for good.
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 4 << 20).expect("area"));
        let d = GoldfishAddressSpace::build_with(mem, area, true, hole, VIEW);
        let off = block(&d, 2 << 20).expect("block");
        assert_eq!(off, 0);
        assert!(unblock(&d, off));
        d.settle();
        let s = d.shared.lock();
        assert_eq!(s.clean.by_off, BTreeMap::from([(2 << 20, 2 << 20)]), "only the untouched half");
        assert!(s.dirty.is_empty() && s.clearing == 0);
        drop(s);
        assert_eq!(block(&d, 3 << 20), None, "the hole is never handed out");
        assert_eq!(block(&d, 2 << 20), Some(2 << 20));
    }

    thread_local! {
        /// What the guest sees in place of the area's memory, by address: the host address and length.
        static SEEN: std::cell::RefCell<BTreeMap<u64, (usize, u64)>> = const { std::cell::RefCell::new(BTreeMap::new()) };
    }

    /// Stands in for the VM: it covers what it is told to in [`SEEN`].
    const SEES: View = View {
        cover: |_, gpa, host| {
            let len = (host.len() as u64).next_multiple_of(0x1000);
            let before = SEEN.with_borrow_mut(|s| s.insert(gpa, (host.as_ptr() as usize, len)));
            assert_eq!(before, None, "covered twice");
            Ok(len)
        },
        uncover: |_, gpa, len| {
            let (_, had) = SEEN.with_borrow_mut(|s| s.remove(&gpa)).expect("covered");
            assert_eq!(had, len as u64);
            Ok(had)
        },
    };

    fn seen() -> Vec<(u64, u64)> {
        SEEN.with_borrow(|s| s.iter().map(|(&gpa, &(_, len))| (gpa, len)).collect())
    }

    /// A device whose VM is [`SEES`], its blocks, memory as the renderer's, and what it was told.
    fn covering(view: View) -> (GoldfishAddressSpace, Blocks, Arc<GuestRam>, mpsc::Receiver<u64>) {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::build_with(mem, area.clone(), false, GuestRam::discard, view);
        let blocks = Blocks::of(&area).expect("the device");
        let (tx, rx) = mpsc::channel();
        blocks.on_uncovered(Some(Box::new(move |gpa| {
            let _ = tx.send(gpa);
        })));
        (d, blocks, Arc::new(GuestRam::new(0, 0x10_0000).expect("the renderer's")), rx)
    }

    #[test]
    fn a_block_shows_the_renderers_memory_until_either_side_takes_it_back() {
        let (d, blocks, theirs, told) = covering(SEES);
        let (one, two) = (block(&d, 0x4000).expect("one"), block(&d, 0x4000).expect("two"));
        let host = |len| theirs.host_range(0, len).expect("range");
        blocks.cover(AREA + one, host(0x4000)).expect("cover");
        blocks.cover(AREA + two, host(0x1800)).expect("cover");
        assert_eq!(seen(), [(AREA + one, 0x4000), (AREA + two, 0x2000)]);
        assert_eq!(blocks.covered(), (2, 0x6000));
        // Other memory at the same block: what was there goes first.
        blocks.cover(AREA + one, host(0x1000)).expect("again");
        assert_eq!(seen(), [(AREA + one, 0x1000), (AREA + two, 0x2000)]);
        // The renderer unmaps: the block stays the guest's.
        blocks.uncover(AREA + one);
        blocks.uncover(AREA + one);
        assert_eq!(seen(), [(AREA + two, 0x2000)]);
        assert!(told.try_recv().is_err(), "nothing was freed");
        // The guest frees: the renderer hears of both, also of the one it had unmapped.
        assert!(unblock(&d, one) && unblock(&d, two));
        assert_eq!(seen(), []);
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [AREA + one, AREA + two]);
        blocks.uncover(AREA + two);
        d.settle();
        // The next owner's blocks are as any other's.
        assert_eq!(block(&d, 0x8000), Some(one));
        assert_eq!(blocks.covered(), (0, 0));
        assert!(unblock(&d, one));
        assert!(told.try_recv().is_err(), "the renderer had nothing in that one");
    }

    #[test]
    fn only_whole_blocks_in_use_are_covered() {
        let (d, blocks, theirs, told) = covering(SEES);
        let off = block(&d, 0x4000).expect("block");
        let host = |len| theirs.host_range(0, len).expect("range");
        for (gpa, len, why) in [
            (AREA - 0x1000, 0x1000, "below the area"),
            (0, 0x1000, "far below it"),
            (AREA + 0x10_0000, 0x1000, "past its end"),
            (u64::MAX - 0xfff, 0x1000, "the last page there is"),
            (AREA + off + 0x4000, 0x1000, "free space"),
            (AREA + off + 0x1000, 0x1000, "inside a block"),
            (AREA + off, 0x4001, "longer than the block"),
        ] {
            assert!(blocks.cover(gpa, host(len)).is_err(), "{why}");
            blocks.uncover(gpa);
        }
        assert_eq!(seen(), []);
        // Refused, but the renderer may have registered something for the block all the same.
        assert!(unblock(&d, off));
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [AREA + off]);
        assert!(blocks.cover(AREA + off, host(0x1000)).is_err(), "freed");
    }

    #[test]
    fn a_freed_block_is_nobodys_until_the_renderer_has_heard() {
        let (d, blocks, theirs, _) = covering(SEES);
        d.shared.lock().freed_wait = Duration::ZERO;
        let off = block(&d, 0x10_0000).expect("the whole area");
        blocks.cover(AREA + off, theirs.host_range(0, 0x1000).expect("range")).expect("cover");
        let shared = d.shared.clone();
        let (tx, rx) = mpsc::channel();
        blocks.on_uncovered(Some(Box::new(move |_| {
            // Where 37.3.10 unmaps: the lock is free, and the block is still held back.
            let mut s = shared.lock();
            while s.end_oldest_delay() {}
            let _ = tx.send((s.held.len(), s.dirty.is_empty()));
            drop(s);
            Blocks(shared.clone()).uncover(AREA);
        })));
        assert!(unblock(&d, off));
        assert_eq!(rx.try_recv(), Ok((1, true)));
        assert_eq!(block(&d, 0x10_0000), Some(off), "and then it is free");
    }

    #[test]
    fn a_reset_and_the_devices_end_take_the_renderers_memory_out() {
        let (d, blocks, theirs, told) = covering(SEES);
        let host = theirs.host_range(0, 0x1000).expect("range");
        for _ in 0..2 {
            let (a, b) = (block(&d, 0x1000).expect("a"), block(&d, 0x1000).expect("b"));
            blocks.cover(AREA + a, host).expect("cover");
            d.reset();
            assert_eq!(seen(), []);
            assert_eq!(told.try_iter().collect::<Vec<_>>(), [AREA + a], "not the one it never had: {b:#x}");
        }
        let last = block(&d, 0x1000).expect("last");
        blocks.cover(AREA + last, host).expect("cover");
        drop(d);
        assert_eq!(seen(), []);
        assert_eq!(told.try_iter().collect::<Vec<_>>(), [AREA + last]);
        assert!(blocks.cover(AREA + last, host).is_err(), "no block is left");
    }

    #[test]
    fn a_map_that_comes_after_the_device_is_refused() {
        let (d, blocks, theirs, _) = covering(SEES);
        let host = theirs.host_range(0, 0x1000).expect("range");
        // One the renderer never had, so the device's end has nothing to take out.
        let off = block(&d, 0x1000).expect("block");
        drop(d);
        assert!(blocks.0.lock().used.is_empty());
        assert_eq!(blocks.cover(AREA + off, host), Err("the device is gone".into()));
        assert_eq!(seen(), []);
    }

    #[test]
    fn nobody_reaches_the_memory_behind_the_renderers() {
        let (d, blocks, theirs, _) = covering(SEES);
        let area = d.shared.area.clone();
        let host = theirs.host_range(0, 0x1000).expect("range");
        let (off, other) = (block(&d, 0x4000).expect("block"), block(&d, 0x4000).expect("other"));
        let early = blocks.claim(off, 16).expect("the area's own so far");
        assert!(early.write(&[1; 16]));
        blocks.cover(AREA + off, host).expect("cover");
        assert!(!early.write(&[2; 16]), "covered since");
        assert!(blocks.claim(off, 16).is_none() && blocks.claim(off + 0x3000, 16).is_none(), "nor past what is covered");
        assert!(blocks.claim(other, 16).is_some());
        // The renderer gets empty memory instead, as much as the area has from there, and other memory
        // each time.
        for at in [AREA + off, AREA + off + 0x3010] {
            let a = dma_addr(None, Some(&area), at).expect("not null");
            let hidden = area.host_range(at, 1).expect("range");
            assert_ne!(a.host.as_ptr(), hidden.as_ptr());
            let empty = a.hold.as_ref().and_then(|h| h.downcast_ref::<GuestRam>()).expect("its own memory");
            let left = (area.end() - at) as usize;
            assert_eq!(empty.host_range(at, left).expect("to the area's end").as_ptr(), a.host.as_ptr());
            assert!(empty.host_range(at, left + 1).is_none(), "the guard");
            let mut last = [1; 4];
            empty.read(area.end() - 4, &mut last).expect("read");
            assert_eq!(last, [0; 4]);
        }
        let a = dma_addr(None, Some(&area), AREA + other).expect("mapped");
        assert_eq!(a.host.as_ptr(), area.host_range(AREA + other, 1).expect("range").as_ptr());
        let mut now = [0; 16];
        area.read(AREA + off, &mut now).expect("read");
        assert_eq!(now, [1; 16]);
        // Once the renderer has taken its memory back, the block is as before.
        blocks.uncover(AREA + off);
        assert!(early.write(&[3; 16]) && blocks.claim(off, 16).is_some());
    }

    #[test]
    fn a_block_the_vm_lost_is_never_reused() {
        fn hole(_: &GuestRam, ipa: u64, len: usize) -> emu_hvf::Result<u64> {
            Err(emu_hvf::Error::GuestHole { ipa, len, code: -1 })
        }
        let lost = |d: &GoldfishAddressSpace| {
            d.settle();
            let s = d.shared.lock();
            (s.clean.by_off.values().sum::<u64>(), s.held.len(), s.used.len())
        };
        // Its memory can't be taken out when it is freed.
        let (d, blocks, theirs, told) = covering(View { cover: |_, _, h| Ok(h.len() as u64), uncover: hole });
        let host = theirs.host_range(0, 0x1000).expect("range");
        let off = block(&d, 0x1000).expect("block");
        blocks.cover(AREA + off, host).expect("cover");
        assert!(unblock(&d, off));
        assert_eq!(told.try_iter().count(), 1);
        assert_eq!(lost(&d), (0xf_f000, 0, 0));
        // Nor put in.
        let (d, blocks, _, _) = covering(View { cover: |a, gpa, h| hole(a, gpa, h.len()), uncover: hole });
        let off = block(&d, 0x1000).expect("block");
        assert!(blocks.cover(AREA + off, host).is_err());
        assert!(!unblock(&d, off), "the guest's free finds nothing");
        assert_eq!(lost(&d), (0xf_f000, 0, 0));
    }

    /// Before/after numbers: host memory a freed 64 MiB of gralloc buffers keeps, zeroed in place
    /// (the old clearer) or cleared with `clear`.
    #[test]
    #[ignore = "bench: prints numbers"]
    fn clear_cost() {
        for (name, discard) in [("zero in place", false), ("clear (discard)", true)] {
            let a = GuestRam::new(AREA, 64 << 20).expect("area");
            a.write(AREA, &vec![0x5a; 64 << 20]).expect("fill");
            let t = std::time::Instant::now();
            for off in (0..64u64 << 20).step_by(CLEAR_CHUNK as usize) {
                if discard {
                    clear(&a, off, CLEAR_CHUNK);
                } else {
                    a.zero(AREA + off, CLEAR_CHUNK as usize).expect("zero");
                }
            }
            let took = t.elapsed();
            let resident = a.resident(AREA, 64 << 20).expect("resident");
            println!("{name}: 64 MiB in {took:?}, {} MiB still resident", resident >> 20);
        }
    }

    fn reads_zero(area: &GuestRam, off: u64, len: u64) -> bool {
        let mut b = vec![0xff; len as usize];
        area.read(area.base() + off, &mut b).expect("r");
        b.iter().all(|&x| x == 0)
    }

    #[test]
    fn extents_take_the_best_fit_and_merge_neighbors() {
        let mut e = Extents::default();
        e.insert(0x8000, 0x2000);
        e.insert(0x3000, 0x3000);
        e.insert(0x1000, 0x1000);
        e.insert(0x7000 - 0x7000, 0x1000);
        assert_eq!(e.by_off, BTreeMap::from([(0, 0x2000), (0x3000, 0x3000), (0x8000, 0x2000)]), "merged on the right");
        e.insert(0x2000, 0x1000);
        assert_eq!(e.by_off, BTreeMap::from([(0, 0x6000), (0x8000, 0x2000)]), "merged on both sides");
        assert_eq!(e.take(0x1000), Some(0x8000), "the smallest extent that fits");
        assert_eq!(e.take(0x1000), Some(0x9000), "exact fit");
        assert_eq!(e.take(0x7000), None);
        e.insert(0x8000, 0x2000);
        assert_eq!(e.take(0x2000), Some(0x8000), "the lowest of equals");
        assert_eq!(e.take(0x6000), Some(0));
        assert!(e.is_empty() && e.by_size.is_empty());
        e.insert(0x4000, 0x5000);
        assert_eq!(e.take_front(0x2000), Some((0x4000, 0x2000)));
        assert_eq!(e.take_front(0x10000), Some((0x6000, 0x3000)), "what's left");
        assert_eq!(e.take_front(1), None);
        assert!(e.by_size.is_empty(), "both indexes agree");
    }

    #[test]
    fn reused_blocks_read_as_zero() {
        // With the clearing thread racing the allocation, and without it (the allocation
        // clears the dirty block itself).
        for clearer in [false, true] {
            let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
            let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
            let d = GoldfishAddressSpace::build(mem.clone(), area.clone(), clearer);
            let a = Slots::open(&d, &mem, RAM + 0x1000);
            for round in 0..3u8 {
                let (off, size) = a.alloc(0x10_0000).expect("the whole area");
                assert_eq!((off, size), (0, 0x10_0000));
                assert!(reads_zero(&area, off, size), "round {round}, clearer {clearer}");
                area.write(AREA + off, &vec![0xa0 | round; size as usize]).expect("w");
                assert!(a.free(off));
            }
            // Block commands share the space and the guarantee.
            let off = block(&d, 0x8_0000).expect("block");
            assert!(reads_zero(&area, off, 0x8_0000), "clearer {clearer}");
            d.settle();
            let s = d.shared.lock();
            assert!(s.dirty.is_empty() && s.clearing == 0);
            assert_eq!(s.clean.by_off, BTreeMap::from([(0x8_0000, 0x8_0000)]));
        }
    }

    #[test]
    fn allocation_clears_and_merges_when_nothing_fits() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), false);
        assert_eq!(block(&d, 0x2000), Some(0));
        area.write(AREA, &[0xaa; 0x2000]).expect("w");
        assert!(unblock(&d, 0));
        assert!(!unblock(&d, 0), "double free");
        // Clean [0x2000, 0x4000) and dirty [0, 0x2000): neither holds three pages, both do.
        assert_eq!(block(&d, 0x3000), Some(0));
        assert!(reads_zero(&area, 0, 0x3000));
        assert!(d.shared.lock().dirty.is_empty(), "cleared while merging");
        assert_eq!(block(&d, 0x2000), None, "one page left");
        assert_eq!(block(&d, 0x1000), Some(0x3000));
    }

    #[test]
    fn allocation_waits_for_a_chunk_being_cleared() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), false);
        assert_eq!(block(&d, 0x4000), Some(0));
        area.write(AREA, &[0xaa; 0x4000]).expect("w");
        assert!(unblock(&d, 0));
        // Stand in for the clearing thread halfway through the only free chunk.
        let (off, len) = {
            let mut s = d.shared.lock();
            assert!(s.end_oldest_delay());
            let chunk = s.dirty.take_front(CLEAR_CHUNK).expect("dirty");
            s.clearing += chunk.1;
            chunk
        };
        std::thread::scope(|sc| {
            sc.spawn(|| {
                until_waiting(&d);
                area.zero(AREA + off, len as usize).expect("zero");
                let mut s = d.shared.lock();
                s.clearing -= len;
                s.clean.insert(off, len);
                d.shared.cleared.notify_all();
            });
            assert_eq!(block(&d, 0x4000), Some(0), "waited for the chunk");
        });
        assert!(reads_zero(&area, 0, 0x4000));
        assert!(unblock(&d, 0));
        d.settle();
        assert_eq!(block(&d, 0x8000), None, "larger than the area, with nothing left to clear");
    }

    #[test]
    fn registers_handles_and_unknown_requests() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area);
        wr(&d, REG_GUEST_PAGE_SIZE, 0x4000);
        assert_eq!(rd(&d, REG_GUEST_PAGE_SIZE), 0x4000);
        assert_eq!(block(&d, 1), Some(0));
        assert_eq!(rd(&d, REG_BLOCK_SIZE_LOW), 0x4000, "rounded to the guest's pages");
        wr(&d, REG_PHYS_START_LOW, 0x1234);
        assert_eq!(rd(&d, REG_PHYS_START_LOW), 0x1234);
        wr(&d, REG_COMMAND, 99);
        assert_eq!(rd(&d, REG_STATUS), 22, "unknown command");
        // A handle with no ping info ignores pings.
        wr(&d, REG_COMMAND, CMD_GEN_HANDLE);
        wr(&d, REG_PING, rd(&d, REG_HANDLE));
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        assert_eq!(a.call(42, 0, 0).2, u64::MAX, "unknown allocator command");
        let b = Slots::open(&d, &mem, RAM + 0x2000);
        let other = |s: &Slots, ctx: u64, metadata: u64| {
            wr(s.d, REG_HANDLE, s.h);
            wr(s.d, REG_COMMAND, CMD_DESTROY_HANDLE);
            wr(s.d, REG_COMMAND, CMD_GEN_HANDLE);
            let s = Slots { h: rd(s.d, REG_HANDLE), ..*s };
            wr(s.d, REG_PING_INFO_ADDR_LOW, s.ping as u32);
            wr(s.d, REG_PING_INFO_ADDR_HIGH, 0);
            wr(s.d, REG_COMMAND, CMD_TELL_PING_INFO_ADDR);
            assert_eq!(s.call(ctx, 0, 0).2, 0);
            s.call(metadata, AREA, 0x1000).2
        };
        assert_eq!(other(&b, 1, hma::ALLOCATE), u64::MAX, "graphics and other contexts aren't served here");
        assert_eq!(other(&b, ctx::HOST_MEMORY_ALLOCATOR, hma::UNALLOCATE), 0);
        assert_eq!(other(&b, ctx::HOST_MEMORY_ALLOCATOR, 42), u64::MAX);
        // Destroyed handles ignore pings: the result slot keeps what the guest wrote.
        wr(&d, REG_HANDLE, a.h);
        wr(&d, REG_COMMAND, CMD_DESTROY_HANDLE);
        assert_eq!(a.call(hma::ALLOCATE, 0, 0x1000).2, hma::ALLOCATE);
    }

    #[test]
    fn best_fit_reuses_holes_before_untouched_space() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        // 64 blocks of 1, 2, 3, 4 pages...: 160 pages, back to back.
        let blocks: Vec<(u64, u64)> = (0..64u64).map(|i| a.alloc((i % 4 + 1) * 0x1000).expect("alloc")).collect();
        for w in blocks.windows(2) {
            assert_eq!(w[0].0 + w[0].1, w[1].0, "packed, no overlap");
        }
        let end = blocks[63].0 + blocks[63].1;
        assert_eq!(end, 160 * 0x1000);
        for &(off, size) in blocks.iter().step_by(2) {
            area.write(AREA + off, &vec![0x55; size as usize]).expect("w");
            assert!(a.free(off));
        }
        d.settle();
        // Holes of one and three pages between live blocks.
        assert_eq!(a.alloc(0x1000), Some((0, 0x1000)), "the first one-page hole");
        assert_eq!(a.alloc(0x3000), Some((0x3000, 0x3000)), "the first three-page hole");
        assert_eq!(a.alloc(0x4000), Some((end, 0x4000)), "no hole fits: the untouched tail");
        for &(off, size) in &[(0, 0x1000), (0x3000, 0x3000)] {
            assert!(reads_zero(&area, off, size));
        }
        // Everything back: one clean extent again, and the whole area fits.
        for &(off, _) in blocks.iter().skip(1).step_by(2) {
            assert!(a.free(off));
        }
        for off in [0, 0x3000, end] {
            assert!(a.free(off));
        }
        d.settle();
        assert_eq!(d.shared.lock().clean.by_off, BTreeMap::from([(0, 0x10_0000)]));
        assert_eq!(a.alloc(0x10_0000), Some((0, 0x10_0000)));
        assert!(reads_zero(&area, 0, 0x10_0000));
    }

    /// What the guest's driver does when a file of the device closes, its process killed or not
    /// (`as_release`): the handle goes, then the blocks it had asked for with `ALLOCATE_BLOCK`.
    fn close(d: &GoldfishAddressSpace, h: u32, blocks: &[u64]) {
        wr(d, REG_HANDLE, h);
        wr(d, REG_COMMAND, CMD_DESTROY_HANDLE);
        assert_eq!(rd(d, REG_STATUS), 0);
        for &off in blocks {
            assert!(unblock(d, off));
        }
    }

    /// Everything the guest took is back: no handle or block in use, one free extent, all of the area.
    fn untouched(d: &GoldfishAddressSpace) {
        d.settle();
        let s = d.shared.lock();
        assert!(s.handles.is_empty() && s.used.is_empty(), "{} handles, {:?}", s.handles.len(), s.used);
        assert!(s.held.is_empty() && s.recent.is_empty());
        assert!(s.dirty.is_empty() && s.dirty.by_size.is_empty() && s.clearing == 0);
        assert_eq!(s.clean.by_off, BTreeMap::from([(0, d.area().len())]));
        assert_eq!(s.clean.by_size, BTreeSet::from([(d.area().len(), 0)]));
        assert_eq!(s.refused, 0);
    }

    /// A round of the soak that filled the 16 GiB area in about 4,610 (#4823): an app starts, its
    /// buffers are allocated, and it is killed. One buffer is the whole 720x1280 screen for the CPU
    /// and nine hold only their metadata, each a shared-slots file never freed by a ping; the app's
    /// mapper has a block of its own, which the kernel frees when it dies before doing so.
    #[test]
    fn killed_processes_leave_nothing_behind() {
        const SCREEN: u64 = 720 * 1280 * 4;
        const ROUNDS: u64 = 2000;
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        // Room for three rounds.
        let area = Arc::new(GuestRam::new(AREA, 12 << 20).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        for round in 0..ROUNDS {
            let buffers: Vec<Slots> = (0..10).map(|i| Slots::open(&d, &mem, RAM + 0x1000 * (i + 1))).collect();
            for (i, b) in buffers.iter().enumerate() {
                let image = if i == 0 { SCREEN } else { 0 };
                let (off, _) = b.alloc(image + 0x400).unwrap_or_else(|| panic!("round {round}: no room for buffer {i}"));
                area.write(AREA + off + image, &[0x5a; 0x400]).expect("metadata");
            }
            wr(&d, REG_COMMAND, CMD_GEN_HANDLE);
            let mapper = rd(&d, REG_HANDLE);
            let probe = block(&d, 256).unwrap_or_else(|| panic!("round {round}: hostMalloc failed"));
            // Files close in the order of their descriptors, or of whoever held the last one.
            if round % 2 == 0 {
                close(&d, mapper, &[probe]);
                buffers.iter().for_each(|b| close(&d, b.h, &[]));
            } else {
                buffers.iter().rev().for_each(|b| close(&d, b.h, &[]));
                close(&d, mapper, &[probe]);
            }
            if round % 200 == 0 {
                untouched(&d);
            }
        }
        untouched(&d);
    }

    #[test]
    fn a_handle_frees_its_own_blocks_only() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        let (a, b) = (Slots::open(&d, &mem, RAM + 0x1000), Slots::open(&d, &mem, RAM + 0x2000));
        let mine = [a.alloc(0x1000), a.alloc(0x3000), a.alloc(0x1000)].map(|x| x.expect("a").0);
        let (theirs, _) = b.alloc(0x2000).expect("b");
        let driver = block(&d, 0x1000).expect("the driver's");
        area.write(AREA + theirs, &[0x77; 16]).expect("w");
        assert!(!b.free(mine[0]) && !a.free(driver), "another's block");
        assert!(!unblock(&d, mine[0]), "the host's to free");
        assert!(a.free(mine[1]), "one freed before the handle goes");
        close(&d, a.h, &[]);
        d.settle();
        assert_eq!(d.shared.lock().used.keys().copied().collect::<Vec<_>>(), [theirs, driver]);
        assert_eq!(area.read_u32(AREA + theirs).expect("r"), 0x7777_7777, "and kept its data");
        close(&d, a.h, &[]);
        close(&d, b.h, &[driver]);
        untouched(&d);
    }

    #[test]
    fn a_handle_destroyed_while_its_allocation_waits_keeps_nothing() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem.clone(), area, false);
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        assert_eq!(a.alloc(0x4000), Some((0, 0x4000)));
        assert!(a.free(0));
        let got = while_waiting(&d, || a.alloc(0x4000), || close(&d, a.h, &[]));
        assert_eq!(got, None);
        untouched(&d);
    }

    #[test]
    fn a_reset_takes_every_handle_and_block() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        wr(&d, REG_GUEST_PAGE_SIZE, 0x4000);
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        for off in [a.alloc(0x4000).expect("a").0, block(&d, 0x8000).expect("the driver's")] {
            area.write(AREA + off, &[0x77; 16]).expect("w");
        }
        d.reset();
        untouched(&d);
        assert_eq!(rd(&d, REG_GUEST_PAGE_SIZE), 0);
        assert_eq!(a.call(hma::ALLOCATE, 0, 0x1000).2, hma::ALLOCATE, "the old handle is no one's");
        // The next boot's.
        let b = Slots::open(&d, &mem, RAM + 0x1000);
        assert_ne!(b.h, a.h);
        assert_eq!(b.alloc(0x10_0000), Some((0, 0x10_0000)));
        assert!(reads_zero(&area, 0, 0x10_0000));
    }

    #[test]
    fn an_allocation_waiting_through_a_reset_gets_nothing() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem.clone(), area, false);
        // A handle's, and the driver's, which no handle would free.
        for slots in [true, false] {
            let a = Slots::open(&d, &mem, RAM + 0x1000);
            assert_eq!(a.alloc(0x4000), Some((0, 0x4000)));
            assert!(a.free(0));
            let ask = || if slots { a.alloc(0x4000).map(|b| b.0) } else { block(&d, 0x4000) };
            assert_eq!(while_waiting(&d, ask, || d.reset()), None);
            untouched(&d);
        }
    }

    /// Runs `event` while `allocate` waits for the only free space, which is being cleared; then the
    /// clearing ends.
    fn while_waiting<T: Send>(d: &GoldfishAddressSpace, allocate: impl FnOnce() -> T + Send, event: impl FnOnce()) -> T {
        let (off, len) = {
            let mut s = d.shared.lock();
            assert!(s.end_oldest_delay());
            let chunk = s.dirty.take_front(CLEAR_CHUNK).expect("dirty");
            assert!(s.dirty.is_empty() && s.clean.is_empty());
            s.clearing += chunk.1;
            chunk
        };
        std::thread::scope(|sc| {
            let waiting = sc.spawn(allocate);
            until_waiting(d);
            event();
            let mut s = d.shared.lock();
            s.clearing -= len;
            s.clean.insert(off, len);
            d.shared.cleared.notify_all();
            drop(s);
            waiting.join().expect("allocate")
        })
    }

    /// Returns once an allocation waits (it holds the lock until it does), and forgets it.
    fn until_waiting(d: &GoldfishAddressSpace) {
        while std::mem::take(&mut d.shared.lock().waiting) == 0 {
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_claim_keeps_its_block_from_the_next_owner() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 4 << 20).expect("area"));
        let d = GoldfishAddressSpace::new(mem, area.clone());
        let blocks = Blocks::of(&area).expect("the area's device");
        let other = Arc::new(GuestRam::new(AREA, 0x4000).expect("another area"));
        assert!(Blocks::of(&other).is_none());
        let size = 1 << 20;
        let off = block(&d, size).expect("block");
        let c = blocks.claim(off + 0x1000, size as usize - 0x1000).expect("the rest of the block");
        assert!(blocks.claim(off + 0x1000, size as usize).is_none(), "past its end");
        assert!(blocks.claim(off + size, 1).is_none() && blocks.claim(u64::MAX, 1).is_none(), "no block there");
        assert!(blocks.claim(AREA + off, 16).is_some_and(|c| c.write(&[1; 16])), "a guest-physical address");
        assert!(c.write(&vec![0x5a; size as usize - 0x1000]));
        assert_eq!(area.read_u32(AREA + size - 4).expect("r"), 0x5a5a_5a5a);
        assert!(!c.write(&vec![0; size as usize]), "longer than the claim");
        assert!(unblock(&d, off));
        assert!(blocks.claim(off, 16).is_none(), "freed");
        d.settle();
        let next = block(&d, size).expect("room elsewhere");
        assert_ne!(next, off);
        assert!(c.write(&[0x77; 16]));
        assert!(reads_zero(&area, next, size));
        drop(c);
        d.settle();
        assert_eq!(block(&d, size), Some(off), "the same place, another block");
        assert!(reads_zero(&area, off, size));
    }

    /// How a render thread ends its use of an address.
    #[derive(Clone, Copy, Debug)]
    enum Done {
        Unlocks,
        AsksAgain,
        Exits,
    }

    /// A readback that outlives its app: the block is freed, by the app's death or a reset, while a
    /// render thread copies into it, or (`late`) before the thread has looked up where. The one test
    /// here that sets the process's translator.
    #[test]
    fn a_freed_block_is_not_reused_while_the_renderer_copies_into_it() {
        const SIZE: u64 = 0x2000;
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        // Room for two.
        let area = Arc::new(GuestRam::new(AREA, 2 * SIZE).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        d.shared.lock().freed_wait = Duration::from_secs(600);
        let (ram, blocks) = (mem.clone(), area.clone());
        fake::set_dma_translator(Some(Box::new(move |gpa| dma_addr(Some(&ram), Some(&blocks), gpa))));
        for (reset, late) in [(false, false), (true, false), (false, true), (true, true)] {
            for done in [Done::Unlocks, Done::AsksAgain, Done::Exits] {
                let app = Slots::open(&d, &mem, RAM + 0x1000);
                assert_eq!(app.alloc(SIZE), Some((0, SIZE)));
                std::thread::scope(|sc| {
                    let ((step, steps), (go, wait)) = (mpsc::channel(), mpsc::channel());
                    let render = sc.spawn(move || {
                        let gpa = AREA + 0x1010;
                        if late {
                            wait.recv().expect("freed");
                        }
                        step.send(fake::dma_host_addr(gpa).addr()).expect("step");
                        wait.recv().expect("freed");
                        match done {
                            Done::Unlocks => fake::dma_done(gpa),
                            Done::AsksAgain => assert!(!fake::dma_host_addr(RAM).is_null()),
                            Done::Exits => return,
                        }
                        step.send(0).expect("step");
                        // Alive until the block is seen to be free: that isn't the thread's end.
                        wait.recv().expect("seen");
                    });
                    let free = || if reset { d.reset() } else { close(&d, app.h, &[]) };
                    if late {
                        free();
                        go.send(()).expect("go");
                    }
                    let at = steps.recv().expect("an address");
                    assert_eq!(at, area.host_range(AREA + 0x1010, 1).expect("range").as_ptr().addr());
                    if !late {
                        free();
                    }
                    d.settle();
                    let case = format!("reset {reset}, late {late}, {done:?}");
                    assert_eq!(block(&d, SIZE), Some(SIZE), "{case}: not the block being written");
                    // The rest of the copy.
                    area.write(AREA + 0x1010, &[0x5a; 0x800]).expect("copy");
                    assert!(reads_zero(&area, SIZE, SIZE), "{case}");
                    go.send(()).expect("go");
                    if let Done::Exits = done {
                        render.join().expect("render thread");
                        assert_eq!(block(&d, SIZE), Some(0), "{case}");
                    } else {
                        steps.recv().expect("done");
                        assert_eq!(block(&d, SIZE), Some(0), "{case}");
                        go.send(()).expect("go");
                    }
                    assert!(reads_zero(&area, 0, SIZE), "{case}: cleared after the copy");
                });
                assert!(unblock(&d, 0) && unblock(&d, SIZE));
                untouched(&d);
            }
        }
        fake::set_dma_translator(None);
    }

    #[test]
    fn a_freed_block_goes_to_a_new_owner_early_only_when_nothing_else_fits() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        // With the clearing thread, which must leave them alone, and without it.
        for clearer in [false, true] {
            area.zero(AREA, 0x4000).expect("zero");
            let d = GoldfishAddressSpace::build(mem.clone(), area.clone(), clearer);
            {
                // Longer than the test: nothing here may wait for the delay.
                let mut s = d.shared.lock();
                (s.freed_wait, s.held_wait) = (Duration::from_secs(600), Duration::ZERO);
            }
            let hold = |gpa| dma_addr(None, Some(&area), gpa).expect("mapped").hold;
            for off in [0, 0x1000, 0x2000] {
                assert_eq!(block(&d, 0x1000), Some(off));
                area.write(AREA + off, &[0xaa; 0x1000]).expect("w");
            }
            for off in [0x1000, 0, 0x2000] {
                assert!(unblock(&d, off));
            }
            // A new owner gets other space while there is some, so a late copy finds its block.
            assert_eq!(block(&d, 0x1000), Some(0x3000), "clearer {clearer}");
            let late = hold(AREA).expect("still a block to pin");
            area.write(AREA, &[0x5a; 0x1000]).expect("the copy");
            assert!(reads_zero(&area, 0x3000, 0x1000));
            // A full area: the one freed first, then the one no copy has pinned, and never that one.
            assert_eq!(block(&d, 0x1000), Some(0x1000));
            assert_eq!(block(&d, 0x1000), Some(0x2000));
            assert!(reads_zero(&area, 0x1000, 0x2000), "clearer {clearer}");
            assert_eq!(block(&d, 0x1000), None);
            drop(late);
            assert_eq!(block(&d, 0x1000), Some(0));
            assert!(reads_zero(&area, 0, 0x1000));
        }
    }

    #[test]
    fn an_allocation_waiting_for_a_pin_takes_a_block_freed_meanwhile() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem.clone(), area.clone(), false);
        {
            let mut s = d.shared.lock();
            (s.freed_wait, s.held_wait) = (Duration::from_secs(600), Duration::from_secs(600));
        }
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        assert_eq!((a.alloc(0x2000), a.alloc(0x2000)), (Some((0, 0x2000)), Some((0x2000, 0x2000))));
        let _pin = Blocks::of(&area).and_then(|b| b.pin(AREA)).expect("pinned");
        assert!(a.free(0));
        std::thread::scope(|sc| {
            let waiting = sc.spawn(|| block(&d, 0x2000));
            until_waiting(&d);
            assert!(a.free(0x2000));
            assert_eq!(waiting.join().expect("allocate"), Some(0x2000));
        });
    }

    #[test]
    fn a_freed_block_is_cleared_once_its_delay_is_over() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::new(mem, area.clone());
        d.shared.lock().freed_wait = Duration::from_millis(2);
        for _ in 0..3 {
            assert_eq!(block(&d, 0x2000), Some(0), "the same place again");
            area.write(AREA, &[0xaa; 0x2000]).expect("w");
            let freed = Instant::now();
            assert!(unblock(&d, 0));
            // Nothing but the clearing thread's own timeout ends it.
            let mut s = d.shared.lock();
            while s.clean.by_off != BTreeMap::from([(0, 0x4000)]) {
                s = d.shared.cleared.wait(s).expect("cleared");
            }
            assert!(freed.elapsed() >= s.freed_wait);
            assert!(s.held.is_empty() && s.recent.is_empty());
            drop(s);
            assert!(reads_zero(&area, 0, 0x2000));
        }
    }

    #[test]
    fn a_block_is_held_until_its_last_pin_drops() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        let hold = |gpa| dma_addr(Some(&mem), Some(&area), gpa).expect("mapped").hold;
        assert_eq!(block(&d, 0x2000), Some(0));
        assert!(hold(RAM).is_none(), "guest RAM");
        assert!(hold(AREA + 0x2000).is_none(), "no block there");
        assert!(dma_addr(Some(&mem), Some(&area), AREA + 0x4000).is_none(), "past the area");
        drop(hold(AREA));
        let first = hold(AREA).expect("pinned");
        assert!(unblock(&d, 0) && !unblock(&d, 0));
        let second = hold(AREA + 0x1fff).expect("one held back can be pinned again");
        drop(first);
        d.settle();
        assert_eq!(d.shared.lock().held.len(), 1);
        drop(second);
        untouched(&d);
    }

    #[test]
    fn allocations_wait_for_held_blocks_once_until_one_is_released() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), false);
        let blocks = Blocks::of(&area).expect("the area's device");
        let hold = || {
            assert_eq!(block(&d, 0x4000), Some(0));
            let pin = blocks.pin(AREA).expect("pinned");
            area.write(AREA, &[0xaa; 0x4000]).expect("w");
            assert!(unblock(&d, 0));
            pin
        };
        let waits = || std::mem::take(&mut d.shared.lock().waiting);
        let stuck = hold();
        d.shared.lock().held_wait = Duration::from_millis(10);
        assert_eq!(block(&d, 0x4000), None, "refused in the end");
        assert_ne!(waits(), 0);
        for _ in 0..3 {
            assert_eq!(block(&d, 0x1000), None);
        }
        assert_eq!(waits(), 0, "the next ones are refused at once");
        drop(stuck);
        // Released, so a wait is worth it again.
        let pin = hold();
        d.shared.lock().held_wait = Duration::from_secs(600);
        std::thread::scope(|sc| {
            let waiting = sc.spawn(|| block(&d, 0x4000));
            until_waiting(&d);
            drop(pin);
            assert_eq!(waiting.join().expect("allocate"), Some(0), "woken by the pin");
        });
        assert!(reads_zero(&area, 0, 0x4000));
    }

    #[test]
    fn an_allocation_that_held_blocks_would_not_make_room_for_is_refused_at_once() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), false);
        assert_eq!((block(&d, 0x1000), block(&d, 0x2000)), (Some(0), Some(0x1000)));
        let _pin = Blocks::of(&area).and_then(|b| b.pin(AREA)).expect("pinned");
        assert!(unblock(&d, 0));
        // One page held and one free.
        assert_eq!(block(&d, 0x3000), None);
        let s = d.shared.lock();
        assert_eq!((s.waiting, s.held_until), (0, None));
        assert_eq!(s.recent.len(), 1, "and no delay ended for it");
    }

    #[test]
    fn a_pin_dropped_during_the_delay_makes_a_wait_worth_it_again() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x4000).expect("area"));
        let d = GoldfishAddressSpace::build(mem, area.clone(), false);
        {
            let mut s = d.shared.lock();
            (s.freed_wait, s.held_wait) = (Duration::from_secs(600), Duration::ZERO);
        }
        let blocks = Blocks::of(&area).expect("the area's device");
        assert_eq!((block(&d, 0x2000), block(&d, 0x2000)), (Some(0), Some(0x2000)));
        let _stuck = blocks.pin(AREA).expect("pinned");
        assert!(unblock(&d, 0));
        assert_eq!(block(&d, 0x2000), None, "waited in vain");
        let (first, second) = (blocks.pin(AREA + 0x2000), blocks.pin(AREA + 0x2000));
        assert!(first.is_some() && second.is_some());
        assert!(unblock(&d, 0x2000));
        drop(first);
        assert!(d.shared.lock().held_until.is_some(), "still pinned");
        drop(second);
        let s = d.shared.lock();
        assert_eq!((s.held_until, s.recent.len()), (None, 1), "only its delay holds it");
    }

    #[test]
    fn oversized_requests_fail_cleanly() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 0x10_0000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area);
        assert_eq!(block(&d, u64::MAX), None, "page rounding would overflow");
        let a = Slots::open(&d, &mem, RAM + 0x1000);
        assert_eq!(a.alloc(u64::MAX), None);
        assert_eq!(a.alloc(0x10_0001), None, "larger than the area");
        assert_eq!(a.alloc(0x10_0000), Some((0, 0x10_0000)), "nothing leaked");
    }

    #[test]
    fn concurrent_allocate_and_free_never_overlap() {
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 16 << 20).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        let live = Mutex::new(BTreeMap::<u64, u64>::new());
        // Opening a handle is a sequence over shared registers, which the guest driver runs
        // under its own lock; pings are single writes and race freely.
        let registers = Mutex::new(());
        std::thread::scope(|sc| {
            for t in 0..4u64 {
                let (d, mem, area, live, registers) = (&d, &mem, &area, &live, &registers);
                sc.spawn(move || {
                    let a = {
                        let _g = registers.lock().expect("registers");
                        Slots::open(d, mem, RAM + 0x1000 * (t + 1))
                    };
                    let mut held = std::collections::VecDeque::new();
                    for i in 0..300u64 {
                        let (off, size) = a.alloc(((i * 7 + t) % 8 + 1) * 0x2000).expect("alloc");
                        assert!(reads_zero(area, off, size), "thread {t} round {i}: fresh block at {off:#x}");
                        {
                            let mut l = live.lock().expect("live");
                            if let Some((&o, &s)) = l.range(..off + size).next_back() {
                                assert!(o + s <= off, "{off:#x}+{size:#x} overlaps {o:#x}+{s:#x}");
                            }
                            l.insert(off, size);
                        }
                        area.write(AREA + off, &vec![t as u8 + 1; size as usize]).expect("w");
                        held.push_back((off, size));
                        if held.len() > 3 {
                            let (off, size) = held.pop_front().expect("held");
                            let mut b = vec![0; size as usize];
                            area.read(AREA + off, &mut b).expect("r");
                            assert!(b.iter().all(|&x| x == t as u8 + 1), "block {off:#x} changed while held");
                            live.lock().expect("live").remove(&off);
                            assert!(a.free(off));
                        }
                    }
                });
            }
        });
        d.settle();
        let s = d.shared.lock();
        assert_eq!(s.used.len(), 12, "each thread still holds three");
        let free: u64 = s.clean.by_off.values().sum();
        assert_eq!(free + s.used.values().map(|b| b.size).sum::<u64>(), area.len(), "no space lost");
    }

    fn median(mut v: Vec<f64>) -> f64 {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    }

    /// Shared-slot ALLOCATE latency (the vCPU exit) for a 1080x2400 RGBA buffer, and lookup cost
    /// with 2048 holes in front of the first fit.
    ///     cargo test --release -p simee-emu-vmm allocate_cost -- --ignored --nocapture
    #[test]
    #[ignore = "benchmark"]
    fn allocate_cost() {
        use std::time::Instant;
        let buf = 1080 * 2400 * 4;
        let mem = Arc::new(GuestRam::new(RAM, 0x10_0000).expect("ram"));
        let area = Arc::new(GuestRam::new(AREA, 256 << 20).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        wr(&d, REG_COMMAND, CMD_GEN_HANDLE);
        let h = rd(&d, REG_HANDLE);
        let ping = RAM + 0x2000;
        wr(&d, REG_PING_INFO_ADDR_LOW, ping as u32);
        wr(&d, REG_COMMAND, CMD_TELL_PING_INFO_ADDR);
        let call = |metadata: u64, phys: u64, size: u64| {
            mem.write(ping, &phys.to_le_bytes()).expect("w");
            mem.write(ping + 8, &size.to_le_bytes()).expect("w");
            mem.write(ping + 16, &metadata.to_le_bytes()).expect("w");
            let t = Instant::now();
            wr(&d, REG_PING, h);
            let us = t.elapsed().as_secs_f64() * 1e6;
            assert_eq!(mem.read_u64(ping + 16).expect("r"), 0);
            (mem.read_u64(ping).expect("r"), us)
        };
        call(ctx::SHARED_SLOTS_HOST_MEMORY_ALLOCATOR, 0, 0);
        // First touch: the block's pages have never been committed.
        let (mut fresh, mut reuse, mut free) = (vec![], vec![], vec![]);
        for _ in 0..9 {
            let (off, us) = call(hma::ALLOCATE, 0, buf);
            fresh.push(us);
            // Steady state: the guest draws into it, frees it, and allocates the same size again.
            area.write(AREA + off, &vec![0x5a; buf as usize]).expect("w");
            free.push(call(hma::UNALLOCATE, off, 0).1);
            d.settle();
            let (off, us) = call(hma::ALLOCATE, 0, buf);
            reuse.push(us);
            area.write(AREA + off, &vec![0x5a; buf as usize]).expect("w");
            call(hma::UNALLOCATE, off, 0);
            d.settle();
            // Leave the touched pages behind and start the next round on untouched ones.
            let (keep, _) = call(hma::ALLOCATE, 0, 2 * buf);
            assert!(keep < area.len());
        }
        println!("allocate 1080x2400x4, untouched pages: {:.1} us", median(fresh));
        println!("allocate 1080x2400x4, reused block:    {:.1} us", median(reuse));
        println!("unallocate 1080x2400x4:                 {:.1} us", median(free));

        // Worst case: freed and asked for again at once with no clean space that fits, so the
        // allocation clears (or waits for) the dirty block itself.
        let area = Arc::new(GuestRam::new(AREA, buf.div_ceil(0x4000) * 0x4000).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area.clone());
        let a = Slots::open(&d, &mem, RAM + 0x3000);
        let mut lag = vec![];
        for _ in 0..9 {
            let (off, size) = a.alloc(buf).expect("alloc");
            area.write(AREA + off, &vec![0x5a; size as usize]).expect("w");
            assert!(a.free(off));
            let t = Instant::now();
            let (off, size) = a.alloc(buf).expect("realloc");
            lag.push(t.elapsed().as_secs_f64() * 1e6);
            assert!(reads_zero(&area, off, size));
            assert!(a.free(off));
            d.settle();
        }
        println!("allocate 1080x2400x4, nothing clean:   {:.1} us", median(lag));

        // Fragmentation: 2048 one-page holes, then two-page requests.
        let area = Arc::new(GuestRam::new(AREA, 256 << 20).expect("area"));
        let d = GoldfishAddressSpace::new(mem.clone(), area);
        let blocks: Vec<u64> = (0..4096)
            .map(|_| {
                wr(&d, REG_BLOCK_SIZE_LOW, 4096);
                wr(&d, REG_BLOCK_SIZE_HIGH, 0);
                wr(&d, REG_COMMAND, CMD_ALLOCATE_BLOCK);
                u64::from(rd(&d, REG_BLOCK_OFFSET_LOW))
            })
            .collect();
        for off in blocks.iter().step_by(2) {
            wr(&d, REG_BLOCK_OFFSET_LOW, *off as u32);
            wr(&d, REG_COMMAND, CMD_DEALLOCATE_BLOCK);
        }
        d.settle();
        let mut holes = vec![];
        for _ in 0..15 {
            wr(&d, REG_BLOCK_SIZE_LOW, 8192);
            let t = Instant::now();
            wr(&d, REG_COMMAND, CMD_ALLOCATE_BLOCK);
            holes.push(t.elapsed().as_secs_f64() * 1e6);
            assert_eq!(rd(&d, REG_STATUS), 0);
        }
        println!("allocate block past 2048 holes:         {:.2} us", median(holes));
    }
}
