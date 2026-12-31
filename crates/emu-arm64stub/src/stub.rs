//! The supervisor's side: guest RAM as a file, a stub process, its events and replies, and its mappings.
//!
//! Everything read from a mailbox is hostile. Nothing here indexes, allocates or addresses by it without a check, and
//! every wait has a limit.

use std::arch::asm;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};
use std::time::{Duration, Instant};

use crate::layout::{self, mailbox, request};
use crate::regs::Regs;
use crate::{asm, elf, filter};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The stub process ended.
    Died(ExitStatus),
    Timeout,
    /// A mapping the stub can't have, or that the kernel refused.
    Refused,
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Died(s) => write!(f, "the stub ended: {s}"),
            Error::Timeout => write!(f, "the stub did not answer in time"),
            Error::Refused => write!(f, "a mapping was refused"),
        }
    }
}

impl std::error::Error for Error {}

fn check(r: libc::c_long) -> io::Result<libc::c_long> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

pub fn page_size() -> u64 {
    // SAFETY: a plain query.
    unsafe { libc::sysconf(libc::_SC_PAGESIZE) as u64 }
}

/// A shared mapping of a whole memory file.
struct Shared {
    at: *mut u8,
    len: usize,
}

// SAFETY: a mapping is the process's, not a thread's. Its words are reached through atomics, and its other bytes only
// by copies, of memory that stub processes write at any time anyway.
unsafe impl Send for Shared {}
// SAFETY: as above.
unsafe impl Sync for Shared {}

impl Shared {
    fn new(fd: RawFd, len: usize) -> io::Result<Self> {
        // SAFETY: a new mapping at an address the kernel chooses.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd, 0) };
        if at == libc::MAP_FAILED {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { at: at.cast(), len })
    }

    fn at(&self, offset: u64, len: u64) -> *mut u8 {
        assert!(offset.checked_add(len).is_some_and(|end| end <= self.len as u64), "outside the mapping");
        // SAFETY: inside the mapping, as just checked.
        unsafe { self.at.add(offset as usize) }
    }

    fn word32(&self, offset: u64) -> &AtomicU32 {
        let at = self.at(offset, 4);
        assert!(offset.is_multiple_of(4));
        // SAFETY: aligned, inside a mapping that lives as long as `self`; only atomics and volatile copies reach it.
        unsafe { AtomicU32::from_ptr(at.cast()) }
    }

    fn word(&self, offset: u64) -> &AtomicU64 {
        let at = self.at(offset, 8);
        assert!(offset.is_multiple_of(8));
        // SAFETY: as `word32`.
        unsafe { AtomicU64::from_ptr(at.cast()) }
    }

    fn write(&self, offset: u64, data: &[u8]) {
        let at = self.at(offset, data.len() as u64);
        // SAFETY: inside the mapping; a slice of ours can't overlap a mapping only we made.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), at, data.len()) };
    }

    fn read(&self, offset: u64, data: &mut [u8]) {
        let at = self.at(offset, data.len() as u64);
        // SAFETY: as `write`. A stub may be writing: the bytes are then any bytes, which is what they are anyway.
        unsafe { std::ptr::copy_nonoverlapping(at, data.as_mut_ptr(), data.len()) };
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made, with no borrow of it left.
        unsafe { libc::munmap(self.at.cast(), self.len) };
    }
}

fn memfd(name: &std::ffi::CStr, len: u64) -> io::Result<OwnedFd> {
    // SAFETY: a name the kernel copies.
    let fd = unsafe { libc::memfd_create(name.as_ptr(), libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
    check(fd.into())?;
    // SAFETY: a descriptor the kernel just made.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let fd = above_standard(fd)?;
    // SAFETY: the file just made.
    check(unsafe { libc::ftruncate(fd.as_raw_fd(), len as i64) }.into())?;
    Ok(fd)
}

/// The same file at a descriptor a child's standard streams won't replace.
fn above_standard(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > 2 {
        return Ok(fd);
    }
    // SAFETY: a command with an integer argument.
    let new = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
    check(new.into())?;
    // SAFETY: a descriptor the kernel just made.
    Ok(unsafe { OwnedFd::from_raw_fd(new) })
}

/// Sealed, so that nothing can take pages from under the supervisor's mapping.
fn seal(fd: &OwnedFd) -> io::Result<()> {
    let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
    // SAFETY: a command with an integer argument.
    check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) }.into()).map(drop)
}

/// Guest RAM: one memory file that the supervisor maps whole and stubs map page by page.
pub struct Ram {
    fd: OwnedFd,
    map: Shared,
}

impl Ram {
    pub fn new(len: u64) -> io::Result<Self> {
        let fd = memfd(c"simee-guest-ram", len)?;
        seal(&fd)?;
        let map = Shared::new(fd.as_raw_fd(), len as usize)?;
        Ok(Self { fd, map })
    }

    pub fn len(&self) -> u64 {
        self.map.len as u64
    }

    pub fn is_empty(&self) -> bool {
        self.map.len == 0
    }

    /// The memory file, for another mapping of it.
    pub fn fd(&self) -> BorrowedFd<'_> {
        self.fd.as_fd()
    }

    /// Makes the instructions at `offset` what a stub fetches, after the supervisor or a device
    /// wrote them: the data cache is cleaned and the instruction cache invalidated by this
    /// mapping's addresses. Panics outside the RAM.
    pub fn sync_code(&self, offset: u64, len: u64) {
        let start = self.map.at(offset, len).addr();
        let ctr: u64;
        // SAFETY: a register user code may read.
        unsafe { asm!("mrs {0}, ctr_el0", out(reg) ctr, options(nostack, nomem)) };
        let lines = |line: usize| (start & !(line - 1)..start + len as usize).step_by(line);
        // IDC: the data cache needs no cleaning; DIC: the instruction cache no invalidation.
        if ctr & (1 << 28) == 0 {
            for at in lines(4 << ((ctr >> 16) & 15)) {
                // SAFETY: cleaning a line of a live mapping of ours changes no contents.
                unsafe { asm!("dc cvau, {0}", in(reg) at, options(nostack)) };
            }
        }
        // SAFETY: a barrier.
        unsafe { asm!("dsb ish", options(nostack)) };
        if ctr & (1 << 29) == 0 {
            for at in lines(4 << (ctr & 15)) {
                // SAFETY: as above, for the instruction cache.
                unsafe { asm!("ic ivau, {0}", in(reg) at, options(nostack)) };
            }
        }
        // SAFETY: barriers.
        unsafe { asm!("dsb ish", "isb", options(nostack)) };
    }

    /// Panics outside the RAM: offsets are the supervisor's own.
    pub fn write(&self, offset: u64, data: &[u8]) {
        self.map.write(offset, data);
    }

    pub fn read(&self, offset: u64, data: &mut [u8]) {
        self.map.read(offset, data);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub vcpus: u64,
    pub base: u64,
    /// Loads of a word before sleeping, on both sides: `u64::MAX` spins, 0 sleeps at once.
    pub spin: u64,
    /// The stub's threads run with their pointer authentication keys off: for a guest that is told
    /// of no pointer authentication, whose signed returns must then be no-ops. Its `fork` needs no
    /// [`Stub::fork`] then, as no key is left to keep.
    pub no_pac: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self { vcpus: 1, base: layout::BASE_HIGH, spin: 20_000, no_pac: false }
    }
}

/// Why a thread stopped. All of it came through the mailbox: a hostile guest can make any of it up.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub signal: i32,
    pub code: i32,
    /// The faulting address, or the address after a trapped `svc`.
    pub address: u64,
    /// The number of a trapped system call.
    pub syscall: u32,
    /// The thread ran SVE or SME instructions since it was resumed. Those registers are not in `regs` and are gone: a
    /// guest is told of neither ([`crate::regs::guest_hwcaps`]), so its kernel should treat this as an undefined
    /// instruction. Not seen for a thread that stopped at a system call, which discards them anyway.
    pub sve: bool,
    pub regs: Regs,
}

#[derive(Clone, Copy, Default)]
struct Vcpu {
    seen: u32,
    tid: i32,
}

/// The stub's process: the supervisor's child either way.
enum Process {
    Spawned(Child),
    /// Made by the parent stub's forker. `pid` is 0 until the new process has said it.
    Forked {
        pid: i32,
        ended: Option<ExitStatus>,
    },
}

impl Process {
    fn id(&self) -> u32 {
        match self {
            Process::Spawned(child) => child.id(),
            Process::Forked { pid, .. } => *pid as u32,
        }
    }

    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        match self {
            Process::Spawned(child) => child.try_wait(),
            Process::Forked { pid, ended } => {
                if ended.is_none() && *pid > 0 {
                    let mut status = 0;
                    // SAFETY: a status in a local.
                    let r = check(unsafe { libc::waitpid(*pid, &mut status, libc::WNOHANG | libc::__WALL) }.into())?;
                    if r > 0 {
                        *ended = Some(ExitStatus::from_raw(status));
                    }
                }
                Ok(*ended)
            }
        }
    }

    fn end(&mut self) {
        match self {
            Process::Spawned(child) => {
                let _ = child.kill();
                let _ = child.wait();
            }
            // Never 0, which would be the supervisor's whole process group.
            Process::Forked { pid, ended } if *pid > 0 && ended.is_none() => {
                let mut status = 0;
                // SAFETY: a child not yet waited for, so the number is still its own.
                unsafe {
                    libc::kill(*pid, libc::SIGKILL);
                    libc::waitpid(*pid, &mut status, libc::__WALL);
                }
            }
            Process::Forked { .. } => {}
        }
    }
}

/// What a new stub process needs from the supervisor: its mailboxes, its acknowledgement and its socket.
struct Link {
    channel: Shared,
    channel_fd: OwnedFd,
    ack: File,
    /// The supervisor's end of the socket, and the stub's.
    control: OwnedFd,
    theirs: OwnedFd,
}

impl Link {
    fn new(config: Config, task_top: u64) -> io::Result<Self> {
        let channel_fd = memfd(c"simee-stub-channel", 2 * layout::SHARED_LEN)?;
        seal(&channel_fd)?;
        let channel = Shared::new(channel_fd.as_raw_fd(), 2 * layout::SHARED_LEN as usize)?;
        fill(&channel, config, task_top);
        // SAFETY: flags only.
        let ack = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        check(ack.into())?;
        // SAFETY: a descriptor the kernel just made.
        let ack = File::from(above_standard(unsafe { OwnedFd::from_raw_fd(ack) })?);
        let mut pair = [0; 2];
        // SAFETY: two descriptors written to a local of two.
        check(unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC, 0, pair.as_mut_ptr()) }.into())?;
        // SAFETY: descriptors the kernel just made.
        let (control, theirs) = unsafe { (OwnedFd::from_raw_fd(pair[0]), OwnedFd::from_raw_fd(pair[1])) };
        Ok(Self { channel, channel_fd, ack, control: above_standard(control)?, theirs: above_standard(theirs)? })
    }
}

/// Writes the request page: the stub's constants and its filters.
fn fill(channel: &Shared, config: Config, task_top: u64) {
    let Config { vcpus, base, spin, no_pac } = config;
    let at = base + layout::REQUEST;
    let put = |offset: u64, value: u64| channel.word(offset).store(value, Ordering::Relaxed);
    // SAFETY: a plain query.
    let hwcap2 = unsafe { libc::getauxval(libc::AT_HWCAP2) };
    let feature = |bit: u64, feature: u64| if hwcap2 & (1 << bit) != 0 { feature } else { 0 };
    put(request::VCPUS, vcpus);
    put(request::TASK_TOP, task_top);
    put(request::SPIN, spin);
    // SAFETY: a plain query. HWCAP_PACA: without it there is no key to turn off.
    let paca = unsafe { libc::getauxval(libc::AT_HWCAP) } & (1 << 30) != 0;
    let pac_off = if no_pac && paca { layout::FEATURE_NO_PAC } else { 0 };
    put(request::FEATURES, feature(23, layout::FEATURE_SME) | feature(48, layout::FEATURE_FPMR) | pac_off);
    put(request::ACK_OK, 1);
    put(request::ACK_FAIL, 1 << 32);
    put(request::ALL_SIGNALS, u64::MAX);
    put(request::NO_SIGNALS, 0);
    let (handler, restorer) = asm::handler();
    const SA_SIGINFO_ONSTACK_RESTORER: u64 = 4 | 0x0800_0000 | 0x0400_0000;
    for (i, v) in [base + handler, SA_SIGINFO_ONSTACK_RESTORER, base + restorer, u64::MAX].into_iter().enumerate() {
        put(request::SIGACTION + 8 * i as u64, v);
    }
    for i in 0..vcpus {
        let stack = base + layout::STACKS + (i << layout::SLOT_SHIFT) + layout::STACK_GAP;
        for (j, v) in [stack, 0, layout::STACK_LEN].into_iter().enumerate() {
            put(request::SIGSTACKS + 24 * i + 8 * j as u64, v);
        }
    }
    let sites = asm::sites();
    for (prog, table, program) in [
        (request::GUEST_PROG, request::GUEST_FILTER, filter::guest(base, vcpus, sites)),
        (request::MAPPER_PROG, request::MAPPER_FILTER, filter::mapper(base, task_top)),
        (request::FORKER_PROG, request::FORKER_FILTER, filter::forker(base, task_top, vcpus, sites)),
    ] {
        assert!(program.len() as u64 * 8 <= request::FILTER_MAX);
        put(prog, program.len() as u64);
        put(prog + 8, at + table);
        for (i, x) in program.iter().enumerate() {
            let word = u64::from(x.code) | u64::from(x.jt) << 16 | u64::from(x.jf) << 24 | u64::from(x.k) << 32;
            put(table + 8 * i as u64, word);
        }
    }
}

/// Sends one byte with three descriptors.
fn send(socket: &OwnedFd, fds: [RawFd; 3]) -> io::Result<()> {
    let byte = 0u8;
    let mut iov = libc::iovec { iov_base: (&raw const byte).cast_mut().cast(), iov_len: 1 };
    let mut control = [0u64; 4];
    // SAFETY: a `msghdr` is integers and pointers, for which zero is a value.
    let mut message: libc::msghdr = unsafe { std::mem::zeroed() };
    message.msg_iov = &raw mut iov;
    message.msg_iovlen = 1;
    message.msg_control = control.as_mut_ptr().cast();
    message.msg_controllen = size_of_val(&control) as _;
    // SAFETY: the control buffer is aligned and holds one header with three descriptors (`CMSG_SPACE(12)` is 32), and
    // every pointer of the message is to a local that outlives the call.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(12) as _;
        std::ptr::copy_nonoverlapping(fds.as_ptr(), libc::CMSG_DATA(header).cast::<RawFd>(), 3);
        check(libc::sendmsg(socket.as_raw_fd(), &message, libc::MSG_NOSIGNAL | libc::MSG_DONTWAIT) as _).map(drop)
    }
}

/// `SIGUSR1` to a stub's thread ([`Stub::thread`]).
pub fn kick(pid: u32, tid: i32) -> io::Result<()> {
    // SAFETY: integers only. `tgkill` reaches `tid` only while it is a thread of `pid`.
    check(unsafe { libc::syscall(libc::SYS_tgkill, pid as i32, tid, libc::SIGUSR1) }).map(drop)
}

/// `CNTVCT_EL0`, the counter a stub's guest code reads with no trap.
pub fn counter() -> u64 {
    let value;
    // SAFETY: a register user code may read. The barrier keeps it in program order.
    unsafe { asm!("isb", "mrs {0}, cntvct_el0", out(reg) value, options(nostack)) };
    value
}

/// `CNTFRQ_EL0`: [`counter`]'s ticks a second.
pub fn counter_frequency() -> u64 {
    let value;
    // SAFETY: a register user code may read.
    unsafe { asm!("mrs {0}, cntfrq_el0", out(reg) value, options(nostack, nomem)) };
    value
}

pub struct Stub {
    process: Process,
    channel: Shared,
    ack: File,
    control: OwnedFd,
    config: Config,
    task_top: u64,
    vcpus: Vec<Vcpu>,
    mapper_seq: u32,
}

/// The end of the host's user addresses: the largest power of two below which the last pages can be mapped.
pub fn task_top() -> u64 {
    for bits in [52, 48, 47, 42, 39] {
        let len = 0x1_0000u64;
        let want = (1u64 << bits) - 2 * len;
        let flags = libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_FIXED_NOREPLACE;
        // SAFETY: NOREPLACE maps nothing over what is there.
        let at = unsafe { libc::mmap(want as *mut libc::c_void, len as usize, libc::PROT_NONE, flags, -1, 0) };
        if at != libc::MAP_FAILED {
            // SAFETY: the mapping just made.
            unsafe { libc::munmap(at, len as usize) };
            return 1 << bits;
        }
        if io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
            return 1 << bits;
        }
    }
    1 << 36
}

impl Stub {
    /// A stub over `ram`, each of its vCPU threads stopped at its first event (a `SIGTRAP`) and waiting for
    /// registers. The stub dies with the thread that calls this.
    pub fn spawn(ram: &Ram, config: Config) -> Result<Self, Error> {
        let Config { vcpus, base, .. } = config;
        let task_top = task_top();
        if vcpus == 0 || vcpus > layout::VCPUS_MAX || !base.is_multiple_of(1 << 32) || base + (1 << 32) >= task_top {
            return Err(Error::Refused);
        }
        let Link { channel, channel_fd, ack, control, theirs } = Link::new(config, task_top)?;
        // The stub's first message, waiting for it when it starts.
        send(&control, [ram.fd.as_raw_fd(), ack.as_raw_fd(), channel_fd.as_raw_fd()])?;
        drop(channel_fd);

        let file = memfd(c"simee-stub", 0)?;
        let mut file = File::from(file);
        file.write_all(&elf::stub_file(asm::stub_code(), base))?;
        let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
        command.env_clear().stdin(Stdio::from(theirs)).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: between fork and exec, only system calls over values made before.
        unsafe {
            command.pre_exec(|| {
                check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL).into())?;
                let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                check(libc::setrlimit(libc::RLIMIT_CORE, &none).into())?;
                // Besides the standard three, nothing reaches the stub. CLOSE_RANGE_CLOEXEC.
                check(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32))?;
                Ok(())
            });
        }
        let child = command.spawn()?;
        // With the command goes the last of the supervisor's hold on the stub's end of the socket.
        drop(command);
        let process = Process::Spawned(child);
        let mut stub =
            Stub { process, channel, ack, control, config, task_top, vcpus: vec![Vcpu::default(); vcpus as usize], mapper_seq: 0 };
        stub.acked(Duration::from_secs(10))?;
        stub.started()?;
        Ok(stub)
    }

    /// Waits for each vCPU thread's first event.
    fn started(&mut self) -> Result<(), Error> {
        for i in 0..self.vcpus.len() {
            let e = self.wait(i, Duration::from_secs(10))?;
            if e.signal != libc::SIGTRAP {
                return Err(Error::Refused);
            }
            // Read before the thread runs guest code, which can write its mailbox.
            self.vcpus[i].tid = self.channel.word32(self.mailbox(i) + mailbox::TID).load(Ordering::Relaxed) as i32;
        }
        Ok(())
    }

    /// A copy of this stub, for a guest's `fork`: the same pointer authentication keys and the same guest mappings, with
    /// mailboxes, mapper and acknowledgement of its own, its threads stopped at their first event as after
    /// [`Stub::spawn`]. Changing a mapping of one no longer changes the other; the pages are guest RAM in both, so
    /// copying on write is the guest kernel's to arrange, with [`Stub::protect`] in each. The new stub does not depend
    /// on this one living, and dies with the thread that spawned the first of them.
    pub fn fork(&mut self) -> Result<Self, Error> {
        let Link { channel, channel_fd, ack, control, theirs } = Link::new(self.config, self.task_top)?;
        send(&self.control, [channel_fd.as_raw_fd(), ack.as_raw_fd(), theirs.as_raw_fd()])?;
        drop((channel_fd, theirs));
        let process = Process::Forked { pid: 0, ended: None };
        let (config, task_top) = (self.config, self.task_top);
        let vcpus = vec![Vcpu::default(); config.vcpus as usize];
        let mut child = Stub { process, channel, ack, control, config, task_top, vcpus, mapper_seq: 0 };
        let start = Instant::now();
        loop {
            let mut fds = [
                libc::pollfd { fd: child.ack.as_raw_fd(), events: libc::POLLIN, revents: 0 },
                // No events asked for: a hang-up is reported anyway, and says the new process is gone.
                libc::pollfd { fd: child.control.as_raw_fd(), events: 0, revents: 0 },
            ];
            // SAFETY: two entries of a local.
            unsafe { libc::poll(fds.as_mut_ptr(), 2, 5) };
            if fds[0].revents & libc::POLLIN != 0 {
                child.acked(Duration::from_secs(1))?;
                break;
            }
            self.alive()?;
            if fds[1].revents & (libc::POLLHUP | libc::POLLERR) != 0 || start.elapsed() > Duration::from_secs(10) {
                return Err(Error::Refused);
            }
        }
        // Written before the new process had any thread that runs guest code.
        let pid = child.channel.word32(layout::SHARED_LEN + mailbox::PID).load(Ordering::Acquire) as i32;
        if pid <= 0 || pid as u32 == self.pid() {
            return Err(Error::Refused);
        }
        child.process = Process::Forked { pid, ended: None };
        child.started()?;
        Ok(child)
    }

    pub fn pid(&self) -> u32 {
        self.process.id()
    }

    pub fn base(&self) -> u64 {
        self.config.base
    }

    pub fn task_top(&self) -> u64 {
        self.task_top
    }

    fn mailbox(&self, vcpu: usize) -> u64 {
        layout::SHARED_LEN + ((vcpu as u64) << layout::MAILBOX_SHIFT)
    }

    fn alive(&mut self) -> Result<(), Error> {
        match self.process.try_wait()? {
            Some(status) => Err(Error::Died(status)),
            None => Ok(()),
        }
    }

    /// The next event of a vCPU's thread.
    pub fn wait(&mut self, vcpu: usize, limit: Duration) -> Result<Event, Error> {
        let at = self.mailbox(vcpu);
        let start = Instant::now();
        let mut spins = 0u64;
        let seen = self.vcpus[vcpu].seen;
        let sequence = loop {
            let now = self.channel.word32(at + mailbox::EVENT).load(Ordering::Acquire);
            if now != seen {
                break now;
            }
            spins += 1;
            if spins < self.config.spin {
                std::hint::spin_loop();
                if !spins.is_multiple_of(1 << 14) {
                    continue;
                }
            } else {
                let sleeping = self.channel.word32(at + mailbox::SLEEPING);
                sleeping.store(1, Ordering::SeqCst);
                fence(Ordering::SeqCst);
                let left = limit.saturating_sub(start.elapsed()).min(Duration::from_millis(5));
                futex_wait(self.channel.word32(at + mailbox::EVENT), seen, left);
                self.channel.word32(at + mailbox::SLEEPING).store(0, Ordering::SeqCst);
                if self.channel.word32(at + mailbox::EVENT).load(Ordering::Acquire) != seen {
                    continue;
                }
            }
            self.alive()?;
            if start.elapsed() > limit {
                return Err(Error::Timeout);
            }
        };
        self.vcpus[vcpu].seen = sequence;
        let word = |o| self.channel.word32(at + o).load(Ordering::Relaxed);
        let mut regs = Regs::default();
        let long = |o| self.channel.word(at + o).load(Ordering::Relaxed);
        let mut raw = [0u64; 35];
        for (i, r) in raw.iter_mut().enumerate() {
            *r = long(mailbox::REGS + 8 * i as u64);
        }
        let status = long(mailbox::FPSR);
        (regs.fpsr, regs.fpcr) = (status as u32, (status >> 32) as u32);
        for (i, half) in regs.v.as_flattened_mut().iter_mut().enumerate() {
            *half = long(mailbox::VREGS + 8 * i as u64);
        }
        regs.x.copy_from_slice(&raw[..31]);
        (regs.sp, regs.pc, regs.pstate, regs.tpidr) = (raw[31], raw[32], raw[33], raw[34]);
        Ok(Event {
            signal: word(mailbox::SIGNAL) as i32,
            code: word(mailbox::CODE) as i32,
            address: self.channel.word(at + mailbox::ADDRESS).load(Ordering::Relaxed),
            syscall: word(mailbox::SYSCALL),
            sve: word(mailbox::SVE) != 0,
            regs,
        })
    }

    /// Lets the thread go on with `regs`.
    pub fn resume(&mut self, vcpu: usize, regs: &Regs) {
        let at = self.mailbox(vcpu);
        let raw = regs.x.iter().chain([&regs.sp, &regs.pc, &regs.pstate, &regs.tpidr]);
        for (i, r) in raw.enumerate() {
            self.channel.word(at + mailbox::REGS + 8 * i as u64).store(*r, Ordering::Relaxed);
        }
        let status = u64::from(regs.fpsr) | u64::from(regs.fpcr) << 32;
        self.channel.word(at + mailbox::FPSR).store(status, Ordering::Relaxed);
        for (i, half) in regs.v.as_flattened().iter().enumerate() {
            self.channel.word(at + mailbox::VREGS + 8 * i as u64).store(*half, Ordering::Relaxed);
        }
        let reply = self.channel.word32(at + mailbox::REPLY);
        reply.store(self.vcpus[vcpu].seen, Ordering::Release);
        if self.config.spin != u64::MAX {
            futex_wake(reply);
        }
    }

    /// Waits for the mapper's acknowledgement, which only it can give: the guest's filter has no `write`.
    fn acked(&mut self, limit: Duration) -> Result<(), Error> {
        let start = Instant::now();
        let mut spins = 0u64;
        loop {
            let mut value = 0u64;
            // SAFETY: eight bytes of a local, from an eventfd.
            let n = unsafe { libc::read(self.ack.as_raw_fd(), (&raw mut value).cast(), 8) };
            if n == 8 {
                return if value == 1 { Ok(()) } else { Err(Error::Refused) };
            }
            spins += 1;
            if spins >= self.config.spin.min(1 << 14) {
                if self.config.spin < u64::MAX {
                    let mut poll = libc::pollfd { fd: self.ack.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                    // SAFETY: one entry of a local.
                    unsafe { libc::poll(&mut poll, 1, 5) };
                }
                self.alive()?;
                if start.elapsed() > limit {
                    return Err(Error::Timeout);
                }
                if self.config.spin == u64::MAX {
                    spins = 0;
                }
            }
        }
    }

    fn mapper(&mut self, op: u32, addr: u64, len: u64, prot: u64, offset: u64) -> Result<(), Error> {
        for (at, v) in
            [(request::OP, u64::from(op)), (request::ADDR, addr), (request::LEN, len), (request::PROT, prot), (request::OFFSET, offset)]
        {
            self.channel.word(at).store(v, Ordering::Relaxed);
        }
        self.mapper_seq = self.mapper_seq.wrapping_add(1);
        let seq = self.channel.word32(request::MAPPER_SEQ);
        seq.store(self.mapper_seq, Ordering::Release);
        if self.config.spin != u64::MAX {
            futex_wake(seq);
        }
        self.acked(Duration::from_secs(10))
    }

    fn mappable(&self, addr: u64, len: u64) -> Result<(), Error> {
        let ok = layout::mappable(self.config.base, self.task_top, page_size(), addr, len);
        if ok { Ok(()) } else { Err(Error::Refused) }
    }

    /// Maps `len` bytes of guest RAM from `offset` at `addr`.
    pub fn map(&mut self, addr: u64, len: u64, prot: u64, offset: u64) -> Result<(), Error> {
        self.mappable(addr, len)?;
        self.mapper(filter::SYS_MMAP, addr, len, prot & 7, offset)
    }

    pub fn protect(&mut self, addr: u64, len: u64, prot: u64) -> Result<(), Error> {
        self.mappable(addr, len)?;
        self.mapper(filter::SYS_MPROTECT, addr, len, prot & 7, 0)
    }

    pub fn unmap(&mut self, addr: u64, len: u64) -> Result<(), Error> {
        self.mappable(addr, len)?;
        self.mapper(filter::SYS_MUNMAP, addr, len, 0, 0)
    }

    /// A mapper request with none of the supervisor's own checks, for testing the mapper's filter.
    #[doc(hidden)]
    pub fn unchecked_request(&mut self, op: u32, addr: u64, len: u64, prot: u64) -> Result<(), Error> {
        self.mapper(op, addr, len, prot, 0)
    }

    /// The process and thread of a vCPU, for [`kick`] from another thread while this value lives.
    pub fn thread(&self, vcpu: usize) -> (u32, i32) {
        (self.pid(), self.vcpus[vcpu].tid)
    }

    /// Interrupts a running thread: its next event is `SIGUSR1`. A guest can block the signal (with a forged signal
    /// frame); [`Stub::unblock`] then undoes that.
    pub fn kick(&mut self, vcpu: usize) -> io::Result<()> {
        let (pid, tid) = self.thread(vcpu);
        kick(pid, tid)
    }

    /// Clears a thread's signal mask with `ptrace`, which no mask stops, and lets it go.
    pub fn unblock(&mut self, vcpu: usize) -> io::Result<()> {
        let tid = self.vcpus[vcpu].tid;
        let none = 0u64;
        // SAFETY: requests with integer arguments, and one that reads eight bytes of a local.
        unsafe {
            check(libc::ptrace(libc::PTRACE_SEIZE, tid, 0, 0))?;
            check(libc::ptrace(libc::PTRACE_INTERRUPT, tid, 0, 0))?;
            let mut status = 0;
            check(libc::waitpid(tid, &mut status, libc::__WALL).into())?;
            const PTRACE_SETSIGMASK: libc::c_uint = 0x420b;
            check(libc::ptrace(PTRACE_SETSIGMASK as _, tid, 8usize, &raw const none))?;
            check(libc::ptrace(libc::PTRACE_DETACH, tid, 0, 0))?;
        }
        Ok(())
    }

    /// The signal that ended the stub, waiting for it at most `limit`.
    pub fn end(&mut self, limit: Duration) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < limit {
            if let Ok(Some(status)) = self.process.try_wait() {
                return status.signal();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.process.end();
    }
}

fn futex_wait(word: &AtomicU32, value: u32, limit: Duration) {
    let time = libc::timespec { tv_sec: limit.as_secs() as i64, tv_nsec: i64::from(limit.subsec_nanos()) };
    // SAFETY: the word and the timeout outlive the call.
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAIT, value, &raw const time) };
}

fn futex_wake(word: &AtomicU32) {
    // SAFETY: the word outlives the call.
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE, 1) };
}
