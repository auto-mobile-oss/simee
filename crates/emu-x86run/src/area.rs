//! One vCPU's area: the pages GS points at in translated code, and what fills and empties them.
//!
//! The area is mapped eight times, once for each *view*. A view is the shared pages (state, the kernel's
//! tables) followed by one process's own tables, so changing process changes GS base and nothing else.
//! `emu_x86gen::area` has the layout, [`second`](crate::second) the larger table behind the small ones.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use emu_x86cache::{Block, PageId};
use emu_x86cpu::{CodeMode, CpuState, Segment, efer, offset, rflags, seg};
use emu_x86dec::{Feature, Model};
use emu_x86gen::{Key, Tally, area};
use emu_x86math::{empty_tag, tlb_offset};
use emu_x86walk::physical;
use emu_x86walk::tlb::{Entry, Flush};

use crate::code::Mark;
use crate::held::{CodePages, JUMPS_IN_LINE, Owners, page_size};
use crate::second::{PAGE_MASK, SPACES, Second, WAYS, flag, set_of, turn_of};
use crate::sys::{self, Mapping, PAGE, memfd};
use crate::{Doorbell, Error, HostPage, Memory, RESERVED_REQUESTS, Serialized, enter, fault};

const VIEWS: usize = 8;
const _: () = assert!(size_of::<Owners>() == VIEWS * size_of::<u16>());
/// The host's return stack, between two pages nobody can access.
const RETURNS: usize = 64 << 10;

/// In the request word: something is in [`Orders`].
const ORDERS: u32 = 1 << 31;
/// In the request word: come out of translated code once.
const COME_OUT: u32 = 1 << 30;
const _: () = assert!(ORDERS | COME_OUT == RESERVED_REQUESTS);

/// The runtime's own fields, from `area::RUNTIME` on. `enter`'s stubs name them.
pub(crate) mod own {
    use super::area::RUNTIME;
    /// rsp of the Rust code that entered.
    pub const HOST_RSP: usize = RUNTIME;
    /// rsp in translated code, while out of it.
    pub const RETURN_SP: usize = RUNTIME + 0x08;
    pub const HOST_MXCSR: usize = RUNTIME + 0x10;
    /// Which stub it left through: `enter::reason`.
    pub const REASON: usize = RUNTIME + 0x14;
    /// r10 and r11 as they were at the stub.
    pub const R10: usize = RUNTIME + 0x18;
    pub const R11: usize = RUNTIME + 0x20;
    /// The host's flags, as `area::SAVED_FLAGS` has them: at the stub, and to go in with.
    pub const FLAGS: usize = RUNTIME + 0x28;
    /// The return address of the call that reached the stub, or where a fault was.
    pub const SITE: usize = RUNTIME + 0x30;
    pub const SECOND: usize = RUNTIME + 0x38;
    /// The current PCID's space.
    pub const SPACE: usize = RUNTIME + 0x40;
    /// Four words the stubs save registers in.
    pub const SAVE: usize = RUNTIME + 0x48;
    pub const ENTER_AT: usize = RUNTIME + 0x68;
    /// How often a TLB check failed.
    pub const MISSES: usize = RUNTIME + 0x70;
    /// The number of the host's exception.
    pub const TRAP: usize = RUNTIME + 0x78;
    /// What the second table's set of a lower half address is turned by, 128 bytes a set.
    pub const TURN: usize = RUNTIME + 0x80;
    /// Whether the CPU has the guest's x87 registers: on the way in, for a block that had them before, and on the way out, when
    /// they are stored in `X87_IMAGE`. 4 bytes.
    pub const X87: usize = RUNTIME + 0x88;
    /// Whether XRSTOR may put the x87 registers in their initial state. 4 bytes.
    pub const X87_TRACKED: usize = RUNTIME + 0x8c;
    /// The host's x87 control word, when the CPU has the guest's. 2 bytes.
    pub const HOST_CW: usize = RUNTIME + 0x90;
    /// The flags that SYSCALL leaves on.
    pub const SYSCALL_KEEPS: usize = RUNTIME + 0x98;
    /// The first half of CS and of SS after it, and after a 64-bit SYSRET.
    pub const SYSCALL_CS: usize = RUNTIME + 0xa0;
    pub const SYSRET_CS: usize = RUNTIME + 0xb0;
    /// The miss stub has put something in `area::BOTH_TLB`. A byte, of 4 that are cleared.
    pub const BOTH: usize = RUNTIME + 0xc0;
    /// Seven words that the stubs for `rep movs` and `repe cmps` keep registers in.
    pub const KEEP: usize = RUNTIME + 0xc8;
    const _: () = assert!(BOTH + 4 <= KEEP && KEEP + 7 * 8 <= X87_IMAGE);
    /// An FXSAVE image, for its x87 part, and an XSAVE area whose header says that everything is in its initial state.
    pub const X87_IMAGE: usize = 0xa00;
    pub const X87_INITIAL: usize = X87_IMAGE + X87_SIZE;
    pub const X87_SIZE: usize = 576;
}

/// What other threads can reach of an area.
#[derive(Debug)]
pub(crate) struct Pages {
    /// The views, one after the other.
    space: Mapping,
    orders: Mutex<Orders>,
    /// The vCPU waits on the request word, or is about to.
    asleep: AtomicBool,
    /// The stamp of the code memory whose code the vCPU is running, or 0. This and the next are `code`'s, for hosts
    /// without `membarrier`.
    pub running: AtomicU64,
    pub serialized: AtomicU32,
}

/// A vCPU that waits or is offline carries out no order, while the others may write code without end. To take one page's tags
/// is to look at all 4,096 entries of the second table, so from some number on it is cheaper to take every page's, too.
const MOST_FRAMES: usize = 64;

/// How many supervisor entries that aren't global are taken out of the kernel's first table one by one. For more, as with a guest
/// that has no global pages, it is emptied.
const MOST_LOCALS: u32 = 64;

/// What other threads want done to the tables, by the thread that owns them.
#[derive(Debug, Default)]
struct Orders {
    /// Physical pages whose write tags go, [`MOST_FRAMES`] at most.
    frames: Vec<u64>,
    /// There were more: every write tag goes.
    all: bool,
    /// The jump caches and the return stack go.
    forget: bool,
}

/// What other threads may do to a vCPU.
#[derive(Clone, Debug)]
pub struct Remote {
    pages: Arc<Pages>,
}

impl Remote {
    /// Sets bits in the request word and wakes the vCPU if it waits. [`RESERVED_REQUESTS`] aren't for use here.
    ///
    /// What the caller stored before is seen by the vCPU after [`Area::take_requests`] returns the bits.
    pub fn request(&self, bits: u32) {
        assert!(bits & RESERVED_REQUESTS == 0, "request bits {bits:#x} are the runtime's");
        let bell = self.pages.bell();
        bell.set(bits);
        if bell.is_asleep() {
            // SAFETY: wakes waiters on a word that lives as long as `pages`.
            unsafe { libc::syscall(libc::SYS_futex, bell.word.as_ptr(), libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG, 1) };
        }
    }

    /// Takes away the vCPU's write tags for the physical page at `frame`, or for every page when it is behind with many.
    ///
    /// The vCPU does it itself, before it next runs translated code or at its next poll, so this returns at once. What
    /// the design's section 4 asks holds all the same. The caller marks the page as watched, calls this,
    /// and waits until the vCPU has been outside or has polled (`Grace`, with its own `request`):
    ///
    /// - It was seen inside, so it has polled since: it left through [`Area::run`], which carried out this order before
    ///   it returned, or before it went on.
    /// - It was seen outside. Its next `run` loads the request word after it said that it goes in. Both
    ///   sides are SeqCst, so that load sees the bit set here, and the tag is gone before a store can use
    ///   it, even one that [`Area::insert`] added after this call from an older look at the watched lines.
    pub fn clear_write_tags(&self, frame: u64) {
        self.order(|o| {
            if o.all || o.frames.contains(&frame) {
                return;
            }
            if o.frames.len() == MOST_FRAMES {
                (o.frames, o.all) = (Vec::new(), true);
            } else {
                o.frames.push(frame);
            }
        });
    }

    /// Has the vCPU drop its jump caches and its stack of return addresses, which lead into blocks without a
    /// link the cache knows. When it is done, as for [`Remote::clear_write_tags`].
    pub fn forget(&self) {
        self.order(|o| o.forget = true);
    }

    fn order(&self, add: impl FnOnce(&mut Orders)) {
        add(&mut self.pages.orders.lock().unwrap_or_else(PoisonError::into_inner));
        // After the order is in: whoever takes the bit finds it.
        self.pages.word().fetch_or(ORDERS, Ordering::SeqCst);
    }
}

impl Pages {
    pub(crate) fn new() -> Result<Pages, Error> {
        let os = |e| Error::Os("mapping a vCPU's area", e);
        let own = area::LEN - area::USER;
        let file = memfd(c"simee-vcpu", 0, area::USER + VIEWS * own).map_err(os)?;
        let mut space = Mapping::reserve(VIEWS * area::LEN)?;
        let rw = libc::PROT_READ | libc::PROT_WRITE;
        for view in 0..VIEWS {
            space.place(view * area::LEN, &file, 0, area::USER, rw).map_err(os)?;
            space.place(view * area::LEN + area::USER, &file, area::USER + view * own, own, rw).map_err(os)?;
        }
        space.not_for_children();
        Ok(Pages {
            space,
            orders: Mutex::default(),
            asleep: AtomicBool::new(false),
            running: AtomicU64::new(0),
            serialized: AtomicU32::new(0),
        })
    }

    fn view(&self, i: usize) -> *mut u8 {
        assert!(i < VIEWS);
        self.space.ptr().wrapping_add(i * area::LEN)
    }

    fn bell(&self) -> Doorbell<'_> {
        Doorbell { word: self.word(), asleep: &self.asleep, silent: RESERVED_REQUESTS }
    }

    /// The request word, always at its address in the first view: a private futex is known by its address.
    fn word(&self) -> &AtomicU32 {
        // SAFETY: 4 aligned bytes of the shared pages, mapped as long as `self`. Everybody uses them atomically;
        // translated code only reads them.
        unsafe { AtomicU32::from_ptr(self.view(0).add(area::REQUEST).cast()) }
    }

    /// Has the vCPU leave translated code if it is in it.
    pub fn come_out(&self) {
        self.word().fetch_or(COME_OUT, Ordering::SeqCst);
    }
}

#[derive(Debug)]
struct View {
    /// When it was last made current.
    used: u64,
    code: CodePages,
}

/// Where [`Area::resume`] goes on.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Resume {
    /// The call's return address.
    pub site: u64,
    /// `CodeMemory::begun` for it.
    pub begun: u32,
    /// The block had called [`area::stub::X87`].
    pub x87: bool,
}

/// One vCPU's area and its views. Belongs to one thread at a time, except through [`Area::remote`]; a thread may have several.
///
/// What it asks of the program, besides the code it is given:
///
/// - GS base is this crate's on every thread that runs one: x86-64 Linux leaves it to the program, whose C library
///   uses FS. It is set when it isn't right and never put back. Code that sets it too has nothing to fear from this but
///   its own value's loss; where only a system call can read GS base (`HWCAP2_FSGSBASE` is missing), it has to put back what it found.
/// - The handlers of SIGSEGV and SIGFPE are installed by the first [`Area::new`]. A library that installs its own later has to
///   pass on what isn't its own, as this does, or the guest's faults end the program.
/// - A handler of any other signal has to be installed with `SA_ONSTACK`, or the signal blocked on the threads that run
///   an area: it would run on the return stack, which has 64 KiB at most.
/// - A child made by `fork` doesn't get the area's memory and must not touch it.
pub(crate) mod gone {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    pub const NAMES: [&str; 12] = [
        "no jump: never there in this address space",
        "no jump: there under another mode",
        "no jump: dropped: another address took its place",
        "no jump: dropped: an order to forget blocks",
        "no jump: dropped: its view went to another process",
        "no jump: dropped: the kernel's pages that aren't global",
        "no jump: dropped: all TLBs flushed",
        "no jump: dropped: all but global flushed",
        "no jump: dropped: its PCID flushed",
        "no jump: dropped: one page invalidated",
        "no jump: dropped: its page got another number",
        "no jump: dropped: the code was replaced",
    ];
    pub static EVENTS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    pub static JUMPS: [AtomicU64; 12] = [const { AtomicU64::new(0) }; 12];
    pub static ASKED: AtomicU64 = AtomicU64::new(0);
    pub fn print() {
        for (i, name) in NAMES.iter().enumerate() {
            eprintln!("emu: gone: {:>10} times {:>10} jumps {name}", EVENTS[i].load(Relaxed), JUMPS[i].load(Relaxed));
        }
    }
}

/// TEMPORARY: what views were handed over, and what other ways to choose one would have done with the same changes of process.
#[derive(Debug)]
pub(crate) struct Handed {
    /// Of an owner that has no space any more, of one that has while a dead or unused view was there, and of one while none was.
    kinds: [[u64; 4]; 4],
    /// What a live process's lost view held, by its space.
    lost: std::collections::HashMap<u16, [u64; 4]>,
    /// Those whose process ran again under the same space.
    back: [u64; 4],
    others: [Shadow; 4],
}

#[derive(Debug)]
struct Shadow {
    owners: Vec<u16>,
    used: Vec<u64>,
    dead_first: bool,
    view: usize,
    clock: u64,
    handed: u64,
    live: u64,
    had: std::collections::HashSet<u16>,
    back: u64,
}

impl Shadow {
    fn new(views: usize, dead_first: bool) -> Shadow {
        let had = std::collections::HashSet::new();
        Shadow { owners: vec![0; views], used: vec![0; views], dead_first, view: 0, clock: 0, handed: 0, live: 0, had, back: 0 }
    }

    fn select(&mut self, space: u16, spaces: &[u16]) {
        self.clock += 1;
        let view = self.owners.iter().position(|o| *o == space).unwrap_or_else(|| {
            let live = |view: usize| self.owners[view] != 0 && spaces.contains(&self.owners[view]);
            let view = (0..self.owners.len()).min_by_key(|v| (self.dead_first && live(*v), self.used[*v])).expect("views");
            self.handed += 1;
            self.live += u64::from(live(view));
            self.back += u64::from(self.had.contains(&space));
            self.owners[view] = space;
            view
        });
        self.had.insert(space);
        self.view = view;
        self.used[view] = self.clock;
    }

    /// The view of `old`, the current one, is `new`'s now.
    fn renew(&mut self, old: u16, new: u16) {
        self.clock += 1;
        if let Some(view) = self.owners.iter().position(|o| *o == old) {
            self.owners[view] = new;
            self.used[view] = self.clock;
        }
        self.had.insert(new);
    }

    fn clear(&mut self, space: u16) {
        self.owners.fill(0);
        self.had.clear();
        self.clock += 1;
        self.owners[self.view] = space;
        self.used[self.view] = self.clock;
        self.had.insert(space);
    }
}

impl Handed {
    fn new() -> Handed {
        let others = [Shadow::new(VIEWS, false), Shadow::new(VIEWS, true), Shadow::new(16, false), Shadow::new(16, true)];
        Handed { kinds: [[0; 4]; 4], lost: std::collections::HashMap::new(), back: [0; 4], others }
    }

    fn print(&self) {
        for (k, name) in ["never used", "dead", "live, a dead or unused one was there", "live, none was dead"].iter().enumerate() {
            let [n, jumps, tlb, both] = self.kinds[k];
            eprintln!("emu: handed: {n:>8} views {jumps:>9} jumps {tlb:>9} user entries {both:>9} of both: {name}");
        }
        let [n, jumps, tlb, both] = self.back;
        eprintln!("emu: handed: {n:>8} views {jumps:>9} jumps {tlb:>9} user entries {both:>9} of both: live, and it ran again");
        for s in &self.others {
            let way = if s.dead_first { "dead first" } else { "oldest first" };
            let (n, handed, live, back) = (s.owners.len(), s.handed, s.live, s.back);
            eprintln!("emu: handed: replayed: {n:>2} views, {way}: {handed} handed over, {live} live, {back} ran again without");
        }
    }
}

#[derive(Debug)]
pub struct Area {
    cause: u8,
    jump_of: [u64; VIEWS],
    fate: std::collections::HashMap<(u64, u64), u8>,
    handed: Handed,
    pub(crate) pages: Arc<Pages>,
    second: Second,
    /// The return stack with its guard pages: `here` has the addresses.
    _returns: Mapping,
    views: [View; VIEWS],
    owners: Owners,
    view: usize,
    clock: u64,
    /// The space each PCID's entries are cached under; 0 when it has none.
    spaces: Box<[u16; 4096]>,
    next_space: u16,
    pcid: u16,
    kernel: CodePages,
    /// See [`Area::views_with_both`].
    both: u32,
    /// The [`Memory`] the entries' host pages come from; 0 before there are any.
    memory: u64,
    pub(crate) resume: Option<Resume>,
    /// What [`Area::learn_calls`] last went by.
    calls: Option<[u64; 6]>,
    pub(crate) here: Box<fault::Here>,
    /// The stamp of the [`CodeMemory`](crate::CodeMemory) it ran from last, or 0.
    pub(crate) code: u64,
    pub(crate) mark: Mark,
}

// SAFETY: the raw pointers in `here` are to memory `pages` and `returns` own, which moves with the area. Only the
// owner's thread follows them. No register of the guest's stays in a thread's between runs.
unsafe impl Send for Area {}

/// [`emu_x86math::tlb_mask`] of the size the area has. A test compares the two.
const TLB_MASK: u32 = (area::TLB_ENTRIES - 1) * emu_x86math::ENTRY;

impl Area {
    /// For blocks that were generated for a guest that is offered `offered`. An error on a host that lacks some of it: most of
    /// the guest's SSE, SHA and AES instructions are in them as they are.
    pub fn new(offered: &Model) -> Result<Area, Error> {
        Self::on(offered, sys::has, sys::tracks_x87())
    }

    /// [`Area::new`] as it is on a CPU where FNINIT has to put the x87 registers in their initial state, for the tests.
    #[doc(hidden)]
    pub fn new_without_xrstor(offered: &Model) -> Result<Area, Error> {
        Self::on(offered, sys::has, false)
    }

    fn on(offered: &Model, has: impl Fn(Feature) -> bool, tracks_x87: bool) -> Result<Area, Error> {
        sys::can_run(offered, has)?;
        fault::install()?;
        let pages = Arc::new(Pages::new()?);
        let second = Second::new()?;
        // [guard][the stack][guard][the page a kept entry that holds nothing leads to]
        let mut returns = Mapping::zeroed(RETURNS + 3 * PAGE)?;
        returns.guard(0, PAGE)?;
        returns.guard(PAGE + RETURNS, 2 * PAGE)?;
        returns.not_for_children();
        let view = |_| View { used: 0, code: CodePages::new() };
        let stack = returns.ptr() as usize + PAGE;
        let here = fault::Here {
            state: pages.view(0),
            low: stack - PAGE..stack,
            top: stack + RETURNS - 16,
            code: 0..0,
            kept: stack + RETURNS + PAGE,
        };
        let mut area = Area {
            pages,
            second,
            _returns: returns,
            views: std::array::from_fn(view),
            owners: Owners::default(),
            cause: 0,
            jump_of: [0; VIEWS],
            fate: std::collections::HashMap::new(),
            handed: Handed::new(),
            view: 0,
            clock: 0,
            spaces: Box::new([0; 4096]),
            next_space: 1,
            pcid: 0,
            kernel: CodePages::new(),
            both: (1 << VIEWS) - 1,
            memory: 0,
            resume: None,
            calls: None,
            here: Box::new(here),
            code: 0,
            mark: Mark::new(),
        };
        // SAFETY: the state's place in the area, which nothing refers to yet.
        unsafe { area.base().add(area::STATE).cast::<CpuState>().write(CpuState::reset(true)) };
        for (at, stub) in enter::stubs() {
            area.put(at, stub as u64);
        }
        area.put(own::SECOND, area.second.ptr() as u64);
        area.put32(own::X87_TRACKED, tracks_x87.into());
        area.hold_interrupt(true);
        // What a `ret` with no call left finds, again and again: the stub puts rsp back.
        // SAFETY: a word near the end of the return stack.
        unsafe { (area.here.top as *mut u64).write(enter::underflow() as u64) };
        area.reset_returns();
        // The jump caches hold zeros, which are an address in entry 0.
        for table in std::iter::once(None).chain((0..VIEWS).map(Some)) {
            area.clear_jump_table(table);
        }
        area.clear_tables();
        Ok(area)
    }

    pub fn remote(&self) -> Remote {
        Remote { pages: self.pages.clone() }
    }

    /// The registers, all exact.
    pub fn registers(&self) -> &CpuState {
        // SAFETY: `new` put a state there, and only `&mut self` methods or translated code, which they enter, write it.
        unsafe { &*self.base().add(area::STATE).cast() }
    }

    /// [`Area::registers`] to change.
    ///
    /// Forgets where [`Area::resume`] would go on: the vCPU goes on at RIP.
    pub fn registers_mut(&mut self) -> &mut CpuState {
        self.resume = None;
        // SAFETY: as in `registers`, and `&mut self` keeps every other reference away.
        unsafe { &mut *self.base().add(area::STATE).cast() }
    }

    /// The same as [`Area::registers_mut`].
    pub fn state(&mut self) -> &mut CpuState {
        self.registers_mut()
    }

    /// The current view. Rust uses the addresses translated code does: L1 caches that guess a line's way from its
    /// linear address (AMD's since Zen) would have to move lines between two names of one page.
    pub(crate) fn base(&self) -> *mut u8 {
        self.pages.view(self.view)
    }

    pub(crate) fn put(&mut self, at: usize, value: u64) {
        self.put_in(self.view, at, value);
    }

    fn put_in(&mut self, view: usize, at: usize, value: u64) {
        assert!(at.is_multiple_of(8) && at < area::LEN);
        // SAFETY: 8 aligned bytes of the area, which only this thread uses, but for the request word: no caller
        // passes its offset.
        unsafe { self.pages.view(view).add(at).cast::<u64>().write(value) }
    }

    pub(crate) fn get(&self, at: usize) -> u64 {
        assert!(at.is_multiple_of(8) && at < area::LEN);
        // SAFETY: as in `put_in`.
        unsafe { self.base().add(at).cast::<u64>().read() }
    }

    /// [`Area::get`] for a field of 4 bytes. A load that is wider than the store before it waits until that is in the cache.
    pub(crate) fn get32(&self, at: usize) -> u32 {
        assert!(at.is_multiple_of(4) && at < area::LEN);
        // SAFETY: as in `put_in`, 4 bytes.
        unsafe { self.base().add(at).cast::<u32>().read() }
    }

    pub(crate) fn put32(&mut self, at: usize, value: u32) {
        assert!(at.is_multiple_of(4) && at < area::LEN && at != area::REQUEST);
        // SAFETY: as in `put_in`, 4 bytes.
        unsafe { self.base().add(at).cast::<u32>().write(value) }
    }

    /// The FXSAVE image the way out stores the x87 registers in.
    pub(crate) fn x87_image(&mut self) -> &mut [u8; 512] {
        // SAFETY: 512 bytes of the runtime's own part of the area, which nothing else refers to.
        unsafe { &mut *self.base().add(own::X87_IMAGE).cast() }
    }

    /// The flags at `at`, in the form of `area::SAVED_FLAGS`.
    pub(crate) fn get_flags(&self, at: usize) -> u16 {
        const { assert!(own::FLAGS.is_multiple_of(2) && area::SAVED_FLAGS.is_multiple_of(2)) };
        assert!(at == own::FLAGS || at == area::SAVED_FLAGS);
        // SAFETY: as in `put_in`, 2 bytes.
        unsafe { self.base().add(at).cast::<u16>().read() }
    }

    // ---- requests

    /// Whether [`Area::take_requests`] would return any. For a vCPU that goes from one interpreted instruction to the
    /// next: translated code polls.
    pub fn has_requests(&self) -> bool {
        self.pages.word().load(Ordering::Relaxed) & !RESERVED_REQUESTS != 0
    }

    /// Takes the bits of the request word that others set, and clears them.
    pub fn take_requests(&mut self) -> u32 {
        // What was written before the request is seen after this.
        self.pages.bell().take()
    }

    /// Waits until a request bit is set or `until`.
    pub fn wait(&mut self, until: Option<Instant>) {
        let bell = self.pages.bell();
        bell.lie_down();
        // The runtime's own bits don't end the wait, and setting one doesn't wake: a vCPU that waits
        // is outside translated code, and looks for orders on its way in.
        while let Some(seen) = bell.look() {
            let left = until.map(|u| u.saturating_duration_since(Instant::now()));
            if left.is_some_and(|l| l.is_zero()) {
                break;
            }
            let time = left
                .map(|l| libc::timespec { tv_sec: l.as_secs().try_into().unwrap_or(libc::time_t::MAX), tv_nsec: l.subsec_nanos().into() });
            let time = time.as_ref().map_or(std::ptr::null(), std::ptr::from_ref);
            // Sleeps only if the word still holds `seen`. Every way back, a signal's included, goes round again.
            // SAFETY: a wait on a live word, with a time that outlives the call or none.
            unsafe { libc::syscall(libc::SYS_futex, bell.word.as_ptr(), libc::FUTEX_WAIT | libc::FUTEX_PRIVATE_FLAG, seen, time) };
        }
        bell.get_up();
    }

    /// Before translated code runs: does what others left to do. True when somebody wants the vCPU for
    /// something else.
    pub(crate) fn obey(&mut self, memory: &Memory) -> bool {
        // After the vCPU said that it goes in, and SeqCst as that is: see `Remote::clear_write_tags`.
        let word = self.pages.word().load(Ordering::SeqCst);
        if word & RESERVED_REQUESTS != 0 {
            // The bit first, then the orders: one that arrives in between sets it again.
            self.pages.word().fetch_and(!RESERVED_REQUESTS, Ordering::SeqCst);
            let orders = std::mem::take(&mut *self.pages.orders.lock().unwrap_or_else(PoisonError::into_inner));
            if orders.all {
                self.take_all_write_tags();
            }
            for frame in orders.frames {
                self.take_write_tags(frame);
            }
            if orders.forget {
                self.because(3);
                self.clear_jumps();
                self.reset_returns();
                // Links were taken away, which the CPU may have fetched. After the order was taken: it is stored after they were.
                self.mark.wanted = true;
            }
        }
        self.adopt(memory.stamp());
        word & !RESERVED_REQUESTS != 0
    }

    // ---- the TLBs

    /// Makes `pcid`'s view current: what a write to CR3 does, after the flush it asks for.
    pub fn select(&mut self, pcid: u16) {
        assert!(pcid < 4096, "a PCID has 12 bits");
        let changed = pcid != self.pcid;
        self.pcid = pcid;
        self.resume = None;
        let space = self.space(pcid);
        self.put_space(space);
        self.clock += 1;
        // The process's stack page is in the shared part.
        self.empty_kept(1);
        if changed {
            self.hide_local_kernel();
        }
        let view = match self.owners.having(space) {
            own if own != 0 => own.trailing_zeros() as usize,
            _ => {
                let (oldest, _) = self.views.iter().enumerate().min_by_key(|(_, v)| v.used).expect("eight views");
                self.because(4);
                self.count_handed(oldest, space);
                self.clear_view(oldest);
                self.owners.0[oldest] = space;
                oldest
            }
        };
        self.views[view].used = self.clock;
        self.handed.others.iter_mut().for_each(|s| s.select(space, &self.spaces[..]));
        // For the view it is about.
        self.views_with_both();
        self.view = view;
        enter::set_gs(self.base());
    }

    /// Takes supervisor entries that aren't global out of the kernel's tables, which every view shares.
    fn hide_local_kernel(&mut self) {
        // They stay in the second table, under their own process's space.
        if self.second.local > MOST_LOCALS {
            self.clear_tlb(self.view, area::KERNEL_TLB);
            self.empty_kept(0);
        } else {
            let mut from = 0;
            while let Some(i) = self.second.locals.next(from) {
                if let Some(slot) = self.second.get(i) {
                    self.drop_first(self.view, area::KERNEL_TLB, slot.va());
                    self.drop_kept(slot.va());
                }
                from = i + 1;
            }
        }
        if self.kernel.local {
            self.because(5);
            self.clear_code(None);
        }
    }

    /// The space `pcid`'s entries are under, a new one if it has none.
    fn space(&mut self, pcid: u16) -> u16 {
        let pcid = usize::from(pcid);
        if self.spaces[pcid] == 0 {
            if self.next_space == SPACES {
                // All were used: old entries under a number would come back to life with it.
                self.clear_tables();
            }
            // Clearing gave one to the current PCID.
            if self.spaces[pcid] == 0 {
                self.spaces[pcid] = self.next_space;
                self.next_space += 1;
            }
        }
        self.spaces[pcid]
    }

    /// Caches the 4 KiB piece that `va` is in of the page a walk found for it. It gets a write tag only when
    /// `writable`: the page may be written by every access that may read it, its dirty bit is set, and
    /// it holds no translated code. An entry that is there already is replaced.
    ///
    /// Which code may use it follows from `entry.page.user`; CR0.WP has no part, so while it is 0 the
    /// interpreter makes the kernel's writes to pages that are read-only.
    pub fn insert(&mut self, va: u64, entry: Entry, host: HostPage, writable: bool) {
        self.adopt(host.stamp);
        let space = self.space(entry.pcid);
        let set = set_of(va, space);
        // Any that would answer for the same address goes: two would leave the choice to chance.
        for i in set * WAYS..(set + 1) * WAYS {
            if self
                .second
                .get(i)
                .is_some_and(|s| s.va() == va & PAGE_MASK && (entry.page.global || s.has(flag::GLOBAL) || s.space() == space))
            {
                self.drop_second(i);
            }
        }
        let slot = self.second.victim(set);
        self.drop_second(slot);
        let mut flags = flags_of(entry);
        if writable {
            flags |= flag::WRITABLE;
        }
        self.second.put(slot, va, space, host.address as u64, flags, physical(entry.page, va));
    }

    /// Drops what `what` says from both tables, the kept entries, the page numbers and the jump caches
    /// (`emu_x86walk::tlb::drops`), and sometimes more, as the manuals allow.
    pub fn flush(&mut self, what: Flush) {
        match what {
            Flush::Nothing => {}
            Flush::All => {
                self.because(6);
                self.clear_tables();
            }
            Flush::NotGlobal => {
                self.because(7);
                self.drop_locals(|_| true);
                self.spaces.fill(0);
                if self.kernel.local {
                    self.clear_code(None);
                }
                self.renew_view();
            }
            Flush::Pcid(pcid) => {
                self.because(8);
                let space = std::mem::take(&mut self.spaces[usize::from(pcid) % 4096]);
                if space != 0 {
                    self.drop_locals(|s| s.space() == space);
                }
                if pcid == self.pcid {
                    if self.kernel.local {
                        self.clear_code(None);
                    }
                    self.renew_view();
                }
            }
            Flush::Page { va, pcid } => self.drop_page(va, pcid, true),
            Flush::PageNotGlobal { va, pcid } => self.drop_page(va, pcid, false),
        }
    }

    /// TEMPORARY: `view` goes to `space` from whoever had it.
    fn count_handed(&mut self, view: usize, space: u16) {
        let live = |own: u16| own != 0 && self.spaces.contains(&own);
        let own = self.owners.0[view];
        let kind = match (own, live(own)) {
            (0, _) => 0,
            (_, false) => 1,
            _ if self.owners.0.iter().any(|o| !live(*o)) => 2,
            _ => 3,
        };
        let first = |table: usize| {
            let entry = emu_x86math::ENTRY as usize;
            let holds = |i: &usize| {
                // SAFETY: an entry's read tag, in a view of the area that only this thread uses.
                let tag = unsafe { self.pages.view(view).add(table + i * entry).cast::<u64>().read() };
                tlb_offset(tag, TLB_MASK) as usize == i * entry
            };
            (0..area::TLB_ENTRIES as usize).filter(holds).count() as u64
        };
        let both = if self.both >> view & 1 != 0 { first(area::BOTH_TLB) } else { 0 };
        let jumps = (0..area::JUMPS).filter(|i| {
            // SAFETY: as above, an entry's address in the view's jump cache.
            let va = unsafe { self.pages.view(view).add(area::USER_JUMPS + i * 16).cast::<u64>().read() };
            area::jump_offset(va) == i * 16
        });
        let held = [1, jumps.count() as u64, first(area::USER_TLB), both];
        let add = |to: &mut [u64; 4], held: [u64; 4]| to.iter_mut().zip(held).for_each(|(to, n)| *to += n);
        add(&mut self.handed.kinds[kind], held);
        if kind > 1 {
            self.handed.lost.insert(own, held);
        }
        if let Some(held) = self.handed.lost.remove(&space) {
            add(&mut self.handed.back, held);
        }
        if self.handed.others[0].handed.is_multiple_of(1024) {
            self.handed.print();
        }
    }

    fn put_space(&mut self, space: u16) {
        self.put(own::SPACE, space.into());
        self.put(own::TURN, (turn_of(space) * WAYS * 32) as u64);
    }

    /// Gives the current PCID, whose space was taken, a new one and an empty view.
    fn renew_view(&mut self) {
        let space = self.space(self.pcid);
        self.put_space(space);
        let old = self.owners.0[self.view];
        if old == 0 {
            self.handed.lost.clear();
        }
        self.handed.others.iter_mut().for_each(|s| if old == 0 { s.clear(space) } else { s.renew(old, space) });
        self.clear_view(self.view);
        self.clock += 1;
        self.owners.0[self.view] = space;
        self.views[self.view].used = self.clock;
        self.empty_kept(1);
    }

    fn drop_page(&mut self, va: u64, pcid: u16, global: bool) {
        self.because(9);
        // 0 is no entry's space, so a PCID without one leaves the global entries.
        let space = self.spaces[usize::from(pcid) % 4096];
        let goes = |s: &crate::second::Slot| s.answers(va, space) && (global || !s.has(flag::GLOBAL));
        for i in self.second.candidates(va, space) {
            if self.second.get(i).is_some_and(|s| goes(&s)) {
                self.drop_second(i);
            }
        }
        // The page numbers have no space of their own: a view's is its own, and the kernel's are the current one's.
        self.drop_code(None, va, pcid == self.pcid, global);
        let owners = if space != 0 { self.owners.having(space) } else { 0 };
        for view in 0..VIEWS {
            self.drop_code(Some(view), va, owners >> view & 1 != 0, global);
        }
    }

    /// Drops the supervisor entries that aren't global and that `goes` says.
    fn drop_locals(&mut self, goes: impl Fn(&crate::second::Slot) -> bool) {
        let mut from = 0;
        while let Some(i) = self.second.locals.next(from) {
            if self.second.get(i).is_some_and(|s| goes(&s)) {
                self.drop_second(i);
            }
            from = i + 1;
        }
    }

    /// Empties slot `i` of the second table and what the first tables and kept entries copied from it.
    fn drop_second(&mut self, i: usize) {
        let Some(slot) = self.second.get(i) else { return };
        self.second.remove(i);
        self.drop_copies(slot);
    }

    fn drop_copies(&mut self, slot: crate::second::Slot) {
        let va = slot.va();
        // A view has nothing of another space than its own but what is global.
        let mut views = if slot.has(flag::GLOBAL) { (1 << VIEWS) - 1 } else { self.owners.having(slot.space()) };
        let mut both = self.views_with_both() & views;
        while both != 0 {
            self.drop_first(both.trailing_zeros() as usize, area::BOTH_TLB, va);
            both &= both - 1;
        }
        if slot.has(flag::KERNEL) {
            self.drop_first(self.view, area::KERNEL_TLB, va);
        } else {
            while views != 0 {
                self.drop_first(views.trailing_zeros() as usize, area::USER_TLB, va);
                views &= views - 1;
            }
        }
        self.drop_kept(va);
    }

    fn drop_kept(&mut self, va: u64) {
        for which in 0..2 {
            if self.get(area::STACK_ENTRY[which]) == va {
                self.empty_kept(which);
            }
        }
    }

    /// Empties `va`'s slot in a first table if it holds `va`'s page.
    fn drop_first(&mut self, view: usize, table: usize, va: u64) {
        let offset = tlb_offset(va, TLB_MASK);
        let at = table + offset as usize;
        // SAFETY: an entry's read tag, in a view of the area that only this thread uses.
        let tag = unsafe { self.pages.view(view).add(at).cast::<u64>().read() };
        if tag == va {
            let empty = empty_tag(offset / emu_x86math::ENTRY);
            self.put_in(view, at, empty);
            self.put_in(view, at + 8, empty);
        }
    }

    fn take_all_write_tags(&mut self) {
        self.second.make_all_read_only();
        // What was copied from it comes back from there.
        self.clear_tlb(self.view, area::KERNEL_TLB);
        for view in 0..VIEWS {
            self.clear_tlb(view, area::USER_TLB);
            self.clear_both(view);
        }
        for which in 0..2 {
            self.empty_kept(which);
        }
    }

    fn take_write_tags(&mut self, frame: u64) {
        let mut from = 0;
        while let Some(i) = self.second.writable(frame, from) {
            if let Some(slot) = self.second.get(i) {
                self.second.make_read_only(i);
                self.drop_copies(slot);
            }
            from = i + 1;
        }
    }

    /// Forgets every entry that has another memory's host pages.
    fn adopt(&mut self, memory: u64) {
        if self.memory != memory {
            if self.memory != 0 {
                self.clear_tables();
            }
            self.memory = memory;
        }
    }

    /// Everything: both tables, kept entries, page numbers and jump caches, of every PCID.
    fn clear_tables(&mut self) {
        self.second.clear();
        self.clear_tlb(self.view, area::KERNEL_TLB);
        self.clear_code(None);
        self.empty_kept(0);
        self.spaces.fill(0);
        self.next_space = 1;
        self.owners = Owners::default();
        self.renew_view();
    }

    fn clear_view(&mut self, view: usize) {
        self.clear_tlb(view, area::USER_TLB);
        self.clear_both(view);
        self.clear_code(Some(view));
    }

    /// The views whose [`area::BOTH_TLB`] has entries, a bit each. The miss stub notes only that it filled the current one's.
    fn views_with_both(&mut self) -> u32 {
        if self.get32(own::BOTH) != 0 {
            self.put32(own::BOTH, 0);
            self.both |= 1 << self.view;
        }
        self.both
    }

    fn clear_both(&mut self, view: usize) {
        if self.views_with_both() & 1 << view != 0 {
            self.clear_tlb(view, area::BOTH_TLB);
            self.both &= !(1 << view);
        }
    }

    fn clear_tlb(&mut self, view: usize, table: usize) {
        self.zero(view, table, area::TLB_ENTRIES as usize * emu_x86math::ENTRY as usize);
        self.put_in(view, table, empty_tag(0));
        self.put_in(view, table + 8, empty_tag(0));
    }

    fn zero(&mut self, view: usize, at: usize, len: usize) {
        assert!(at >= area::KERNEL_TLB && at + len <= area::LEN);
        // SAFETY: one of the tables, which only this thread uses.
        unsafe { std::ptr::write_bytes(self.pages.view(view).add(at), 0, len) }
    }

    fn empty_kept(&mut self, which: usize) {
        let at = area::STACK_ENTRY[which];
        self.put(at, area::KEPT_EMPTY);
        self.put(at + 8, area::KEPT_EMPTY);
        self.put(at + 16, self.here.kept as u64);
    }

    // ---- page numbers and jump caches. `None` is the kernel's tables, `Some` a view's.

    fn code_pages(&mut self, table: Option<usize>) -> &mut CodePages {
        match table {
            None => &mut self.kernel,
            Some(view) => &mut self.views[view].code,
        }
    }

    /// The view to reach a table through, and where its page numbers and jump cache are.
    fn code_tables(&self, table: Option<usize>) -> (usize, usize, usize) {
        match table {
            None => (self.view, area::KERNEL_PAGES, area::KERNEL_JUMPS),
            Some(view) => (view, area::USER_PAGES, area::USER_JUMPS),
        }
    }

    fn table_for(&self, mode: CodeMode) -> Option<usize> {
        (mode.cpl() == 3).then_some(self.view)
    }

    /// Notes that the page of `key.pc` holds code numbered `id` in the current process. `entry` is what a
    /// walk for the fetch found.
    pub fn set_page(&mut self, key: &Key, entry: Entry, id: PageId) {
        assert!(id.0 != 0, "0 is no page's number");
        let table = self.table_for(key.mode);
        let page = key.pc & PAGE_MASK;
        let slot = area::page_offset(page) / 4;
        let flags = flags_of(entry);
        let old = self.code_pages(table).at(slot).page;
        if old == page | flags && self.page_number(table, slot) == id.0 {
            return;
        }
        if old != 0 {
            // A jump cache entry stays only while its page has the number and the kind it was made under: they are how it is found
            // again, they say which invalidation drops it, and another number is another page's code.
            self.because(10);
            self.drop_jumps(table, slot);
        }
        self.code_pages(table).put(slot, page | flags);
        self.put_page_number(table, slot, id.0);
    }

    fn page_number(&self, table: Option<usize>, slot: usize) -> u32 {
        let (view, pages, _) = self.code_tables(table);
        assert!(slot < area::PAGES);
        // SAFETY: as in `put_page_number`.
        unsafe { self.pages.view(view).add(pages + 4 * slot).cast::<u32>().read() }
    }

    fn put_page_number(&mut self, table: Option<usize>, slot: usize, id: u32) {
        let (view, pages, _) = self.code_tables(table);
        assert!(slot < area::PAGES);
        // SAFETY: 4 aligned bytes in the table of page numbers, which only this thread uses.
        unsafe { self.pages.view(view).add(pages + 4 * slot).cast::<u32>().write(id) }
    }

    /// Has indirect jumps to `key.pc` in `key.mode` go to `block`, of the code memory the area ran from last. Only once its page
    /// has a number ([`Area::set_page`]); without one, or before the area ran, nothing is stored.
    ///
    /// Panics when the block isn't in that code memory.
    pub fn set_jump(&mut self, key: &Key, block: Block) {
        if self.code == 0 {
            return;
        }
        assert!((block.entry as usize) < self.here.code.len(), "a block outside the cache");
        let table = self.table_for(key.mode);
        if !self.code_pages(table).note_jump(key.pc) {
            return;
        }
        self.mark.found(block.id);
        let (view, _, jumps) = self.code_tables(table);
        let at = jumps + area::jump_offset(key.pc);
        // SAFETY: as in `jump`.
        let old = unsafe { self.pages.view(view).add(at).cast::<u64>().read() };
        let of = if table.is_none() { 0 } else { self.registers().cr3 & !0xfff & !(1 << 63) };
        if old != 0 && old != key.pc && area::jump_offset(old) == at - jumps {
            self.cause = 2;
            self.lost(table, old);
        }
        if let Some(view) = table {
            self.jump_of[view] = of;
        }
        self.fate.insert((of, key.pc), 1);
        self.put_in(view, at, key.pc);
        self.put_in(view, at + 8, u64::from(key.mode.0) | u64::from(block.entry) << 32);
    }

    /// The entry of the block that the jump cache has for `va` in `mode`: an offset in the code memory.
    pub(crate) fn jump(&self, va: u64, mode: CodeMode) -> Option<u32> {
        let (view, _, jumps) = self.code_tables(self.table_for(mode));
        let at = jumps + area::jump_offset(va);
        // SAFETY: the 16 bytes of an entry, in a view of the area that only this thread uses.
        let [tag, block] = unsafe { self.pages.view(view).add(at).cast::<[u64; 2]>().read() };
        (tag == va && block as u32 == mode.0).then_some((block >> 32) as u32)
    }

    fn because(&mut self, cause: u8) {
        self.cause = cause;
        gone::EVENTS[usize::from(cause)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    fn lost(&mut self, table: Option<usize>, va: u64) {
        let of = table.map_or(0, |view| self.jump_of[view]);
        self.fate.insert((of, va), self.cause);
        gone::JUMPS[usize::from(self.cause)].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Why the jump cache has no block for `va` in `mode`, for a count.
    pub fn why_no_jump(&self, va: u64, mode: CodeMode) -> &'static str {
        let of = if mode.cpl() == 3 { self.registers().cr3 & !0xfff & !(1 << 63) } else { 0 };
        if gone::ASKED.fetch_add(1, std::sync::atomic::Ordering::Relaxed) & 0xf_ffff == 0xf_ffff {
            gone::print();
        }
        gone::NAMES[usize::from(self.fate.get(&(of, va)).copied().unwrap_or(0))]
    }

    /// Drops the numbers of the pages `va` is in the same guest page as.
    fn drop_code(&mut self, table: Option<usize>, va: u64, mine: bool, global: bool) {
        for slot in self.code_pages(table).candidates(va, mine, global) {
            let entry = self.code_pages(table).at(slot).page;
            let goes = entry != 0
                && (entry ^ va) & !emu_x86walk::offset_mask(page_size(entry)) & PAGE_MASK == 0
                && if entry & flag::GLOBAL != 0 { global } else { mine };
            if goes {
                self.drop_jumps(table, slot);
                self.code_pages(table).remove(slot);
                self.put_page_number(table, slot, 0);
            }
        }
    }

    /// Drops the jumps to addresses in the page that is in `slot`.
    fn drop_jumps(&mut self, table: Option<usize>, slot: usize) {
        let was = self.code_pages(table).without_jumps(slot);
        let (view, _, jumps) = self.code_tables(table);
        for line in was.lines() {
            for entry in (line..).step_by(16).take(JUMPS_IN_LINE) {
                // SAFETY: an entry's address, in a view of the area that only this thread uses.
                let va = unsafe { self.pages.view(view).add(jumps + entry).cast::<u64>().read() };
                if (va ^ was.page) & PAGE_MASK == 0 {
                    self.lost(table, va);
                    self.put_in(view, jumps + entry, empty_jump(entry / 16));
                }
            }
        }
    }

    /// Empties a jump cache: the lines that have something.
    fn clear_jump_table(&mut self, table: Option<usize>) {
        let (view, _, jumps) = self.code_tables(table);
        let mut from = 0;
        while let Some(slot) = self.code_pages(table).next(from) {
            for line in self.code_pages(table).without_jumps(slot).lines() {
                for entry in (line..).step_by(16).take(JUMPS_IN_LINE) {
                    // SAFETY: as in `drop_jumps`.
                    let va = unsafe { self.pages.view(view).add(jumps + entry).cast::<u64>().read() };
                    if va != 0 && area::jump_offset(va) == entry {
                        self.lost(table, va);
                    }
                }
                self.zero(view, jumps + line, 16 * JUMPS_IN_LINE);
            }
            from = slot + 1;
        }
        self.put_in(view, jumps, empty_jump(0));
    }

    /// Every jump cache: the kernel's and each view's.
    fn clear_jumps(&mut self) {
        for table in std::iter::once(None).chain((0..VIEWS).map(Some)) {
            self.clear_jump_table(table);
        }
    }

    /// Forgets all that leads into the code the area ran before: jump caches, page numbers, return addresses and where a miss
    /// was.
    pub(crate) fn forget_code(&mut self) {
        self.because(11);
        for table in std::iter::once(None).chain((0..VIEWS).map(Some)) {
            self.clear_code(table);
        }
        self.reset_returns();
        self.resume = None;
    }

    /// A table's page numbers and jump cache.
    fn clear_code(&mut self, table: Option<usize>) {
        self.clear_jump_table(table);
        let mut from = 0;
        while let Some(slot) = self.code_pages(table).next(from) {
            self.code_pages(table).remove(slot);
            self.put_page_number(table, slot, 0);
            from = slot + 1;
        }
        self.code_pages(table).emptied();
    }

    /// Empties the stack of return addresses: a `ret` then looks its target up.
    pub fn reset_returns(&mut self) {
        self.put(own::RETURN_SP, self.here.top as u64);
    }

    /// Whether an interrupt waits for RFLAGS.IF: then the interpreter runs the STI or SYSRET that sets it. Until this is first called
    /// one may.
    pub fn hold_interrupt(&mut self, waits: bool) {
        self.put(area::HELD_FLAGS, rflags::TF | rflags::AC | if waits { rflags::IF } else { 0 });
    }

    /// Works out what SYSCALL and SYSRET do, when a register that decides it has changed (SDM 2B, SYSCALL and SYSRET).
    pub(crate) fn learn_calls(&mut self) {
        let s = self.registers();
        let from = [s.msr.efer, s.msr.star, s.msr.lstar, s.msr.sfmask, s.cr0, s.cr4];
        if self.calls == Some(from) {
            return;
        }
        let there = s.in_long_mode() && s.msr.efer & efer::SCE != 0;
        // The mode is the one without RFLAGS.AC. SYSRET looks for that itself.
        let enters = there && s.msr.sfmask & rflags::AC != 0 && (s.msr.lstar as i64) << 16 >> 16 == s.msr.lstar as i64;
        let keeps = rflags::DEFINED & !(rflags::RF | s.msr.sfmask);
        // SYSCALL takes STAR's RPL out of CS alone.
        let (kernel, user) = ((s.msr.star >> 32) as u16, (s.msr.star >> 48) as u16 | 3);
        let mut then = s.clone();
        then.rflags &= !rflags::AC;
        for (on, mode, at, code, stack) in [
            (enters, area::SYSCALL_MODE, own::SYSCALL_CS, kernel & !3, kernel.wrapping_add(8)),
            (there, area::SYSRET_MODE, own::SYSRET_CS, user.wrapping_add(16), user.wrapping_add(8)),
        ] {
            // CS's RPL is the CPL.
            let flat = |selector: u16, attrs: u16| Segment { selector, attrs: attrs | (code & 3) << 5, limit: u32::MAX, base: 0 };
            // 64-bit code, and data that may be written.
            (then.seg[seg::CS], then.seg[seg::SS]) = (flat(code, 0xa09b), flat(stack, 0xc093));
            self.put(mode, if on { then.code_mode().0.into() } else { 0 });
            for (at, n) in [(at, seg::CS), (at + 8, seg::SS)] {
                let s = &then.seg[n];
                self.put(at, u64::from(s.selector) | u64::from(s.attrs) << 16 | u64::from(s.limit) << 32);
            }
        }
        self.put(own::SYSCALL_KEEPS, keeps);
        self.calls = Some(from);
    }

    /// How often a TLB check of translated code failed.
    pub fn misses(&self) -> u64 {
        self.get(own::MISSES)
    }

    /// How often its CPU serialized before it went into translated code.
    pub fn serialized(&self) -> Serialized {
        self.mark.done
    }

    /// What blocks counted of `what` (`emu_x86gen::HostCpu::count`).
    pub fn tally(&self, what: Tally) -> u64 {
        self.get(area::TALLY + 8 * what as usize)
    }

    /// Pushes a return address on the return stack, as a `call` in translated code would.
    pub(crate) fn push_return(&mut self, address: u64) {
        let mut sp = self.get(own::RETURN_SP) as usize - 8;
        if self.here.low.contains(&sp) {
            sp = self.here.top - 8;
        }
        assert!(sp >= self.here.low.end && sp < self.here.top, "the return stack's pointer is outside it");
        // SAFETY: a word inside the return stack, as just checked, below everything that is in use.
        unsafe { (sp as *mut u64).write(address) };
        self.put(own::RETURN_SP, sp as u64);
    }

    /// The return stack's addresses, for the tests.
    #[doc(hidden)]
    pub fn returns_left(&self) -> usize {
        (self.here.top - self.get(own::RETURN_SP) as usize) / 8
    }
}

/// An address that never looks at entry `i` of a jump cache. A zeroed table is empty but for entry 0, as with
/// `emu_x86math::empty_tag`.
fn empty_jump(i: usize) -> u64 {
    const ELSEWHERE: u64 = 0x10;
    const _: () = assert!(area::jump_offset(0) == 0 && area::jump_offset(ELSEWHERE) != 0);
    if i == 0 { ELSEWHERE } else { 0 }
}

fn flags_of(entry: Entry) -> u64 {
    let page = &entry.page;
    let whose = if page.user { flag::USER } else { flag::KERNEL };
    let size = match page.size {
        emu_x86walk::Size::Small => 0,
        emu_x86walk::Size::Large => flag::LARGE,
        emu_x86walk::Size::Huge => flag::HUGE,
    };
    whose | size | if page.global { flag::GLOBAL } else { 0 }
}

const _: () = assert!(own::X87_INITIAL + own::X87_SIZE <= area::TALLY && area::TALLY + 8 * Tally::ALL.len() <= area::KERNEL_TLB);
const _: () = assert!(own::X87_IMAGE.is_multiple_of(64) && offset::FPU.is_multiple_of(16));

#[cfg(test)]
mod model;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Vector;

    #[test]
    fn the_first_tables_are_the_size_the_proved_arithmetic_is_for() {
        assert_eq!(emu_x86math::tlb_mask(area::TLB_ENTRIES), Some(TLB_MASK));
    }

    #[test]
    fn views_share_the_state_and_the_kernels_tables() {
        let area = Area::new(&Model::ANDROID).expect("an area");
        // SAFETY: words of the area's tables, which no code uses.
        unsafe {
            for view in 0..VIEWS {
                area.pages.view(view).add(area::KERNEL_TLB + 64).cast::<u64>().write(view as u64 + 1);
                area.pages.view(view).add(area::USER_TLB + 64).cast::<u64>().write(view as u64 + 1);
            }
            for view in 0..VIEWS {
                assert_eq!(area.pages.view(view).add(area::KERNEL_TLB + 64).cast::<u64>().read(), VIEWS as u64);
                assert_eq!(area.pages.view(view).add(area::USER_TLB + 64).cast::<u64>().read(), view as u64 + 1);
            }
        }
    }

    /// Neither an area nor the stubs start where the guest would be offered what the host's CPU doesn't have.
    #[test]
    fn a_host_that_lacks_what_the_guest_is_offered_is_an_error() {
        use Feature as F;
        let start = |offered: &Model, lacks: Option<F>| {
            let has = |f| Some(f) != lacks;
            let (area, vector) = (Area::on(offered, has, false).map(|_| ()), Vector::on(offered, has).map(|_| ()));
            assert_eq!(area.is_ok(), vector.is_ok(), "{lacks:?}");
            area
        };
        for f in [F::SSE3, F::SSSE3, F::SSE4_1, F::SSE4_2, F::POPCNT, F::CMPXCHG16B] {
            let Err(Error::Unavailable(why)) = start(&Model::ANDROID, Some(f)) else { panic!("{f:?} isn't asked for") };
            assert!(why.contains(&format!("{f:?}")), "{why}");
        }
        for f in [F::SHA, F::AES] {
            assert!(start(&Model::ANDROID, Some(f)).is_ok());
            assert!(matches!(start(&Model::ANDROID_SHA_AES, Some(f)), Err(Error::Unavailable(_))), "{f:?}");
        }
        for f in [F::RDRAND, F::RDSEED] {
            assert!(start(&Model::ANDROID_SHA_AES, Some(f)).is_ok());
            assert!(matches!(start(&Model::ANDROID_SHA_AES.with(&[f]), Some(f)), Err(Error::Unavailable(_))), "{f:?}");
        }
        assert!(start(&Model::ANDROID_ALL, None).is_ok());
    }

    /// Of a vCPU that never runs.
    #[test]
    fn orders_do_not_pile_up() {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        let memory = Memory::new(Arc::new(emu_hvf::GuestRam::new(0, 1 << 20).expect("RAM")));
        let remote = area.remote();
        let waiting = |area: &Area| {
            let orders = area.pages.orders.lock().expect("the orders");
            (orders.frames.len(), orders.all)
        };
        for _ in 0..1000 {
            remote.clear_write_tags(0x5000);
        }
        assert_eq!(waiting(&area), (1, false), "the same page again");
        for frame in 0..100_000 {
            remote.clear_write_tags(frame << 12);
            assert!(waiting(&area).0 <= MOST_FRAMES);
        }
        assert_eq!(waiting(&area), (0, true));
        assert!(!area.obey(&memory));
        assert_eq!(waiting(&area), (0, false));
    }

    #[test]
    fn spaces_run_out_and_start_over() {
        let mut area = Area::new(&Model::ANDROID).expect("an area");
        for i in 0..20_000u32 {
            let pcid = (i % 3) as u16;
            area.select(pcid);
            area.flush(Flush::Pcid(pcid));
            let space = area.spaces[usize::from(pcid)];
            assert!((1..SPACES).contains(&space));
            assert_eq!(area.get(own::SPACE), space.into());
            assert_eq!(area.owners.0[area.view], space);
            let same = area.spaces.iter().filter(|s| **s == space).count();
            assert_eq!(same, 1, "two PCIDs with one space");
        }
    }
}
