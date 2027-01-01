//! The supervisor's side: guest RAM as a file, a stub process, its events and replies, and its mappings.
//!
//! A stub's vCPU threads are traced for as long as they live (`PTRACE_SEIZE`, with `PTRACE_O_EXITKILL`). Guest code
//! can't make a system call (its filter traps all) or end a stop, and everything the supervisor learns of a thread that
//! ran guest code is the kernel's word: the stop from `waitpid`, the signal from `PTRACE_GETSIGINFO` and the registers
//! from `PTRACE_GETREGSET`. It reads no memory such a thread can write. The mailboxes carry only what a thread says as
//! it starts, before any guest code runs in its process. Every wait has a limit. A stub that leaves a mapping request
//! unanswered at its limit is ended and takes no other, as a late acknowledgement would read as the next one's. A fork
//! that is given up ends its new process.
//!
//! `ptrace` requests come from one thread: the one that made the stub is the one that can wait for and resume it.

use std::arch::asm;
use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsFd as _, AsRawFd, BorrowedFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::process::{CommandExt as _, ExitStatusExt as _};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emu_stubproto::{GivenUp, Requests, Thread, VectorStatus};

use crate::layout::{self, mailbox, request};
use crate::regs::{Regs, el0_pstate};
use crate::{asm, elf, filter};

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// The stub process ended.
    Died(ExitStatus),
    Timeout,
    /// A mapping the stub can't have, or that the kernel refused.
    Refused,
    /// The stub was ended when it left an earlier request unanswered.
    Ended,
    /// A wait was ended early by its [`Wake`], with the thread still running.
    Woken,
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
            Error::Ended => write!(f, "the stub was ended for not answering"),
            Error::Woken => write!(f, "the wait was woken"),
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
    /// Looks before sleeping, by the supervisor and the stub's mapper: `u64::MAX` spins, 0 sleeps at once.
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

/// Why a thread stopped, as the kernel reports it. The registers are the guest's own and hostile.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub signal: i32,
    pub code: i32,
    /// The faulting address, or the address after a trapped `svc`.
    pub address: u64,
    /// The number of a trapped system call.
    pub syscall: u32,
    /// The thread holds SVE state. Those registers are not in `regs` and are gone: a
    /// guest is told of neither ([`crate::regs::guest_hwcaps`]), so its kernel should treat this as an undefined
    /// instruction. Not seen for a thread that stopped at a system call, which discards them anyway.
    pub sve: bool,
    pub regs: Regs,
}

#[derive(Clone, Copy, Default)]
struct Vcpu {
    tid: i32,
    /// Traced or not, and in a stop or not.
    thread: Thread,
    /// What the thread's vector registers and `TPIDR_EL0` were at its last stop, so that a resume with the same ones
    /// writes neither.
    v: [[u64; 2]; 32],
    status: VectorStatus,
    tpidr: u64,
}

/// How long a wait that has stopped spinning gives up its CPU between looks before it sleeps between them.
const YIELDING: Duration = Duration::from_millis(2);

/// How long [`Stub::salvage`] waits for a running thread to stop.
const SALVAGE: Duration = Duration::from_millis(200);

/// How long a fork that is given up looks for the new process's number, to end it and wait for it.
const GIVEN_UP: Duration = Duration::from_secs(1);

const NT_PRSTATUS: usize = 1;
const NT_PRFPREG: usize = 2;
const NT_ARM_TLS: usize = 0x401;
const NT_ARM_SVE: usize = 0x405;
const NT_ARM_FPMR: usize = 0x40e;

/// `PTRACE_GETREGSET` or `PTRACE_SETREGSET` of a stopped thread into or from `data`.
fn regset(request: libc::c_uint, tid: i32, set: usize, data: &mut [u64]) -> io::Result<()> {
    let mut iov = libc::iovec { iov_base: data.as_mut_ptr().cast(), iov_len: size_of_val(data) };
    // SAFETY: the kernel reads or writes at most `iov_len` bytes of the borrowed slice.
    check(unsafe { libc::ptrace(request as _, tid, set, &raw mut iov) }).map(drop)
}

fn hwcaps() -> (u64, u64) {
    // SAFETY: plain queries.
    unsafe { (libc::getauxval(libc::AT_HWCAP), libc::getauxval(libc::AT_HWCAP2)) }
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

    fn kill(&mut self) {
        match self {
            Process::Spawned(child) => {
                let _ = child.kill();
            }
            // Never 0, which would be the supervisor's whole process group.
            Process::Forked { pid, ended } if *pid > 0 && ended.is_none() => {
                // SAFETY: a child not yet waited for, so the number is still its own.
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            Process::Forked { .. } => {}
        }
    }

    /// After [`Process::kill`], and after every thread the supervisor traces has been waited for: the kernel does not
    /// report the process's end before that.
    fn reap(&mut self) {
        match self {
            Process::Spawned(child) => {
                let _ = child.wait();
            }
            Process::Forked { pid, ended } if *pid > 0 && ended.is_none() => {
                let mut status = 0;
                // SAFETY: a status in a local.
                unsafe { libc::waitpid(*pid, &mut status, libc::__WALL) };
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
    put(request::VCPUS, vcpus);
    put(request::TASK_TOP, task_top);
    put(request::SPIN, spin);
    // HWCAP_PACA: without it there is no key to turn off.
    let paca = hwcaps().0 & (1 << 30) != 0;
    let pac_off = if no_pac && paca { layout::FEATURE_NO_PAC } else { 0 };
    put(request::FEATURES, pac_off);
    put(request::ACK_OK, 1);
    put(request::ACK_FAIL, 1 << 32);
    put(request::ALL_SIGNALS, u64::MAX);
    put(request::NO_SIGNALS, 0);
    for (prog, table, program) in [
        (request::GUEST_PROG, request::GUEST_FILTER, filter::guest()),
        (request::MAPPER_PROG, request::MAPPER_FILTER, filter::mapper(base, task_top)),
        (request::FORKER_PROG, request::FORKER_FILTER, filter::forker(base, task_top)),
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

/// Where [`Stub::spawn`]'s time goes, in nanoseconds over every call, for measuring.
#[derive(Default)]
pub struct SpawnTimes {
    /// The links, the stub's file and its command; `fork` and `exec` in the host's kernel; the stub's first acknowledgement;
    /// and tracing its threads.
    pub made: AtomicU64,
    pub forked: AtomicU64,
    pub ran: AtomicU64,
    pub started: AtomicU64,
}

pub static SPAWN: SpawnTimes =
    SpawnTimes { made: AtomicU64::new(0), forked: AtomicU64::new(0), ran: AtomicU64::new(0), started: AtomicU64::new(0) };

fn spent(into: &AtomicU64, since: &mut Instant) {
    into.fetch_add(u64::try_from(since.elapsed().as_nanos()).unwrap_or(u64::MAX), Ordering::Relaxed);
    *since = Instant::now();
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
    requests: Requests,
    /// The stop of a running thread that [`Stub::salvage`] made before it ended the stub, for each vCPU.
    salvaged: Vec<Option<Event>>,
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
        // HWCAP2_SME: nothing here ends a thread's streaming mode or its ZA array before the next guest thread.
        if hwcaps().1 & (1 << 23) != 0 {
            return Err(Error::Refused);
        }
        let mut began = Instant::now();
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
        spent(&SPAWN.made, &mut began);
        let child = command.spawn()?;
        spent(&SPAWN.forked, &mut began);
        // With the command goes the last of the supervisor's hold on the stub's end of the socket.
        drop(command);
        let process = Process::Spawned(child);
        let vcpus = vec![Vcpu::default(); vcpus as usize];
        let mut stub = Stub {
            process,
            channel,
            ack,
            control,
            config,
            task_top,
            vcpus,
            mapper_seq: 0,
            requests: Requests::default(),
            salvaged: Vec::new(),
        };
        stub.acked(Duration::from_secs(10))?;
        spent(&SPAWN.ran, &mut began);
        stub.started()?;
        spent(&SPAWN.started, &mut began);
        Ok(stub)
    }

    /// Waits for each vCPU thread to say it is ready, then traces and stops it.
    fn started(&mut self) -> Result<(), Error> {
        for i in 0..self.vcpus.len() {
            let at = self.mailbox(i);
            let start = Instant::now();
            // No thread of this process has run guest code yet: what the mailbox says is the stub's own code.
            while !emu_stubproto::ready(self.channel.word32(at + mailbox::READY).load(Ordering::Acquire)) {
                self.alive()?;
                if start.elapsed() > Duration::from_secs(10) {
                    return Err(Error::Timeout);
                }
                std::thread::yield_now();
            }
            let word = self.channel.word32(at + mailbox::TID).load(Ordering::Relaxed);
            let Some(tid) = emu_stubproto::thread_id(word) else { return Err(Error::Refused) };
            const PTRACE_O_EXITKILL: usize = 0x10_0000;
            // SAFETY: a request with integer arguments.
            check(unsafe { libc::ptrace(libc::PTRACE_SEIZE, tid, 0, PTRACE_O_EXITKILL) })?;
            self.vcpus[i] = Vcpu { tid, thread: Thread::default().seized(), ..Vcpu::default() };
            // SAFETY: a request with no pointers.
            check(unsafe { libc::ptrace(libc::PTRACE_INTERRUPT, tid, 0, 0) })?;
            let mut status = 0;
            loop {
                // SAFETY: a status in a local.
                let r = unsafe { libc::waitpid(tid, &mut status, libc::__WALL | libc::WNOHANG) };
                check(r.into())?;
                if r == tid {
                    break;
                }
                if start.elapsed() > Duration::from_secs(10) {
                    return Err(Error::Timeout);
                }
                std::thread::yield_now();
            }
            self.vcpus[i].thread = self.vcpus[i].thread.first_stop(status);
            if !self.vcpus[i].thread.may_resume() {
                return Err(Error::Refused);
            }
            let mut general = [0; 34];
            regset(libc::PTRACE_GETREGSET, tid, NT_PRSTATUS, &mut general)?;
            // Read once so that the first resume knows what the thread has.
            self.read_rest(i)?;
        }
        Ok(())
    }

    /// A copy of this stub, for a guest's `fork`: the same pointer authentication keys and the same guest mappings, with
    /// mailboxes, mapper and acknowledgement of its own, its threads stopped at their first event as after
    /// [`Stub::spawn`]. Changing a mapping of one no longer changes the other; the pages are guest RAM in both, so
    /// copying on write is the guest kernel's to arrange, with [`Stub::protect`] in each. The new stub does not depend
    /// on this one living, and dies with the thread that spawned the first of them.
    pub fn fork(&mut self) -> Result<Self, Error> {
        let mut child = self.ask_fork()?;
        match self.new_process(&mut child) {
            Ok(pid) => child.process = Process::Forked { pid, ended: None },
            Err(e) => {
                child.give_up(self.pid());
                return Err(e);
            }
        }
        child.started()?;
        Ok(child)
    }

    /// Sends the forker what a new process needs. The stub returned has no process ID yet.
    fn ask_fork(&mut self) -> Result<Self, Error> {
        let Link { channel, channel_fd, ack, control, theirs } = Link::new(self.config, self.task_top)?;
        send(&self.control, [channel_fd.as_raw_fd(), ack.as_raw_fd(), theirs.as_raw_fd()])?;
        drop((channel_fd, theirs));
        let process = Process::Forked { pid: 0, ended: None };
        let (config, task_top) = (self.config, self.task_top);
        let vcpus = vec![Vcpu::default(); config.vcpus as usize];
        Ok(Stub {
            process,
            channel,
            ack,
            control,
            config,
            task_top,
            vcpus,
            mapper_seq: 0,
            requests: Requests::default(),
            salvaged: Vec::new(),
        })
    }

    /// Waits for the new process's first acknowledgement, and reads its ID.
    fn new_process(&mut self, child: &mut Stub) -> Result<i32, Error> {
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
        emu_stubproto::forked_id(child.pid_word(), self.pid()).ok_or(Error::Refused)
    }

    /// Written before a new process has any thread, and none of them runs guest code until it is traced.
    fn pid_word(&self) -> u32 {
        self.channel.word32(self.mailbox(0) + mailbox::PID).load(Ordering::Acquire)
    }

    /// Ends the new process of a fork that is given up, and says which it waited for. Closing this end for writing
    /// makes the new forker end its process when it first reads its socket, however late that is, whoever else holds a
    /// copy of the descriptor. A process that says its ID within [`GIVEN_UP`] is also killed and waited for; one later
    /// than that ends by itself and is waited for by nobody.
    fn give_up(self, parent: u32) -> Option<i32> {
        // SAFETY: a socket of ours.
        unsafe { libc::shutdown(self.control.as_raw_fd(), libc::SHUT_WR) };
        let start = Instant::now();
        loop {
            // No events asked for: only a hang-up is reported. It is looked for before the word is read.
            let mut fd = libc::pollfd { fd: self.control.as_raw_fd(), events: 0, revents: 0 };
            // SAFETY: one entry of a local.
            unsafe { libc::poll(&mut fd, 1, 1) };
            let hung_up = fd.revents & (libc::POLLHUP | libc::POLLERR) != 0;
            match emu_stubproto::given_up(self.pid_word(), parent, hung_up) {
                GivenUp::End(pid) => {
                    let mut process = Process::Forked { pid, ended: None };
                    process.kill();
                    process.reap();
                    return Some(pid);
                }
                GivenUp::NoProcess => return None,
                GivenUp::Look if start.elapsed() >= GIVEN_UP => return None,
                GivenUp::Look => {}
            }
        }
    }

    /// A fork given up as soon as it is asked for, for testing what becomes of its process.
    #[doc(hidden)]
    pub fn fork_given_up(&mut self) -> Result<Option<i32>, Error> {
        let child = self.ask_fork()?;
        Ok(child.give_up(self.pid()))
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
        emu_stubproto::mailbox_at(vcpu as u64).expect("a vCPU the stub has")
    }

    /// What the kernel has to say of a traced thread: a stop, kept for [`Stub::wait`], or its end.
    fn poll(&mut self, vcpu: usize) {
        let v = &mut self.vcpus[vcpu];
        if !v.thread.traced() {
            return;
        }
        let mut status = 0;
        // SAFETY: a status in a local.
        let r = unsafe { libc::waitpid(v.tid, &mut status, libc::__WALL | libc::WNOHANG) };
        let heard = v.thread.heard(emu_stubproto::report(r, v.tid, status));
        v.thread = heard.thread;
        if heard.go_on {
            // SAFETY: a request with integer arguments.
            unsafe { libc::ptrace(libc::PTRACE_CONT, v.tid, 0, 0) };
        }
    }

    /// Polls every thread, without which the process's own end is not reported.
    fn poll_all(&mut self) {
        for i in 0..self.vcpus.len() {
            self.poll(i);
        }
    }

    fn alive(&mut self) -> Result<(), Error> {
        self.poll_all();
        match self.process.try_wait()? {
            Some(status) => Err(Error::Died(status)),
            None => Ok(()),
        }
    }

    /// The next stop of a vCPU's thread. Only the kernel can make one.
    pub fn wait(&mut self, vcpu: usize, limit: Duration) -> Result<Event, Error> {
        self.wait_woken(vcpu, limit, None)
    }

    /// [`Stub::wait`], ended early with [`Error::Woken`] by a [`Wake::post`] after `wake` gave the mark: the thread
    /// runs on, and the caller may wait again, as after a timeout. A stop that is there is the answer before a wake.
    pub fn wait_woken(&mut self, vcpu: usize, limit: Duration, wake: Option<(&Wake, u32)>) -> Result<Event, Error> {
        let start = Instant::now();
        let mut spins = 0u64;
        let mut nap = Duration::from_micros(1);
        loop {
            self.poll(vcpu);
            let taken = self.vcpus[vcpu].thread.take();
            self.vcpus[vcpu].thread = taken.thread;
            if let Some(signal) = taken.signal {
                return self.event(vcpu, signal);
            }
            spins = spins.saturating_add(1);
            if spins < self.config.spin {
                std::hint::spin_loop();
                if !spins.is_multiple_of(1 << 8) {
                    continue;
                }
            } else if start.elapsed() < YIELDING {
                // A stop wakes nothing to sleep on with a limit, and a short sleep here takes a timer tick.
                std::thread::yield_now();
            } else {
                let nap_for = nap.min(limit.saturating_sub(start.elapsed()));
                match wake {
                    // Sleeps on the word: a post changes it first, so a post since the look above ends the sleep at once.
                    Some((word, mark)) => word.sleep(mark, nap_for),
                    None => std::thread::sleep(nap_for),
                }
                nap = (nap * 2).min(Duration::from_millis(1));
            }
            self.alive()?;
            if wake.is_some_and(|(word, mark)| word.mark() != mark) && self.vcpus[vcpu].thread.take().signal.is_none() {
                return Err(Error::Woken);
            }
            if start.elapsed() > limit && self.vcpus[vcpu].thread.take().signal.is_none() {
                return Err(Error::Timeout);
            }
        }
    }

    fn event(&mut self, vcpu: usize, signal: i32) -> Result<Event, Error> {
        let tid = self.vcpus[vcpu].tid;
        let mut info = [0u64; 16];
        // SAFETY: the kernel writes one `siginfo_t`, 128 bytes, into a local of that size.
        check(unsafe { libc::ptrace(libc::PTRACE_GETSIGINFO, tid, 0, info.as_mut_ptr()) })?;
        let mut general = [0u64; 34];
        regset(libc::PTRACE_GETREGSET, tid, NT_PRSTATUS, &mut general)?;
        let sve = self.read_rest(vcpu)?;
        let v = &self.vcpus[vcpu];
        let mut regs = Regs { v: v.v, tpidr: v.tpidr, ..Regs::default() };
        (regs.fpsr, regs.fpcr) = (v.status.fpsr, v.status.fpcr);
        regs.x.copy_from_slice(&general[..31]);
        let t = emu_stubproto::trapped(signal, &info, &general);
        (regs.sp, regs.pc, regs.pstate) = (t.sp, t.pc, t.pstate);
        Ok(Event { signal: t.signal, code: t.code, address: t.address, syscall: t.syscall, sve, regs })
    }

    /// Reads a stopped thread's vector registers and `TPIDR_EL0`, and says whether it holds SVE state.
    fn read_rest(&mut self, vcpu: usize) -> Result<bool, Error> {
        let tid = self.vcpus[vcpu].tid;
        // `struct user_fpsimd_state`: V0 to V31, FPSR, FPCR and padding.
        let mut vector = [0u64; 66];
        regset(libc::PTRACE_GETREGSET, tid, NT_PRFPREG, &mut vector)?;
        let mut tls = [0u64];
        regset(libc::PTRACE_GETREGSET, tid, NT_ARM_TLS, &mut tls)?;
        let v = &mut self.vcpus[vcpu];
        v.v.as_flattened_mut().copy_from_slice(&vector[..64]);
        v.status = emu_stubproto::vector_status(vector[64]);
        v.tpidr = tls[0];
        if hwcaps().0 & (1 << 22) == 0 {
            return Ok(false);
        }
        // `struct user_sve_header`: size, max_size, vl, max_vl, flags. Flag 1: the payload is SVE's, not FP and SIMD's.
        let mut header = [0u64; 2];
        regset(libc::PTRACE_GETREGSET, tid, NT_ARM_SVE, &mut header)?;
        Ok(emu_stubproto::holds_sve(header[1]))
    }

    /// Writes a stopped thread's registers.
    fn load(&mut self, vcpu: usize, regs: &Regs) -> io::Result<()> {
        let v = self.vcpus[vcpu];
        let (hwcap, hwcap2) = hwcaps();
        let mut general = [0u64; 34];
        general[..31].copy_from_slice(&regs.x);
        general[31..].copy_from_slice(&[regs.sp, regs.pc, el0_pstate(regs.pstate)]);
        regset(libc::PTRACE_SETREGSET, v.tid, NT_PRSTATUS, &mut general)?;
        // Writing these clears what SVE has beyond them, so a host with SVE has them written every time.
        let status = VectorStatus { fpsr: regs.fpsr, fpcr: regs.fpcr };
        if hwcap & (1 << 22) != 0 || regs.v != v.v || status != v.status {
            let mut vector = [0u64; 66];
            vector[..64].copy_from_slice(regs.v.as_flattened());
            vector[64] = emu_stubproto::vector_word(status);
            regset(libc::PTRACE_SETREGSET, v.tid, NT_PRFPREG, &mut vector)?;
        }
        if regs.tpidr != v.tpidr {
            regset(libc::PTRACE_SETREGSET, v.tid, NT_ARM_TLS, &mut [regs.tpidr])?;
        }
        // HWCAP2_FPMR: a register a guest is not told of.
        if hwcap2 & (1 << 48) != 0 {
            regset(libc::PTRACE_SETREGSET, v.tid, NT_ARM_FPMR, &mut [0])?;
        }
        Ok(())
    }

    /// Lets the thread that [`Stub::wait`] stopped go on with `regs`. A thread that can't be given them ends the stub,
    /// as the next wait says.
    pub fn resume(&mut self, vcpu: usize, regs: &Regs) {
        let v = self.vcpus[vcpu];
        let done = v.thread.may_resume()
            && self.load(vcpu, regs).is_ok()
            // The signal that stopped it is not delivered: it was the supervisor's to hear of.
            // SAFETY: a request with integer arguments.
            && check(unsafe { libc::ptrace(libc::PTRACE_CONT, v.tid, 0, 0) }).is_ok();
        if done {
            self.vcpus[vcpu].thread = v.thread.resumed();
        } else {
            self.process.kill();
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
            if let Some(worked) = emu_stubproto::acknowledged(n as i64, value) {
                return if worked { Ok(()) } else { Err(Error::Refused) };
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
        if !self.requests.may_ask() {
            return Err(Error::Ended);
        }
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
        let result = self.acked(Duration::from_secs(10));
        let answer = match result {
            Ok(()) => Some(true),
            Err(Error::Refused) => Some(false),
            Err(_) => None,
        };
        self.requests = self.requests.answered(answer);
        if !self.requests.may_ask() {
            self.salvage();
            self.process.kill();
        }
        result
    }

    /// Stops each thread that is running, for the registers it stopped with: a stub that is about to be ended for a request
    /// it did not answer was not the guest's doing, so the code goes on in the interpreter from where the thread was
    /// (see [`Stub::salvaged`]), not from where it was last resumed. A thread that can't be stopped in time is lost.
    fn salvage(&mut self) {
        for i in 0..self.vcpus.len() {
            let v = self.vcpus[i];
            if !v.thread.traced() || v.thread.may_resume() {
                continue;
            }
            if kick(self.pid(), v.tid).is_err() {
                continue;
            }
            if let Ok(event) = self.wait(i, SALVAGE) {
                self.salvaged.resize(self.vcpus.len(), None);
                self.salvaged[i] = Some(event);
            }
        }
    }

    /// The stop of vCPU `vcpu`'s running thread that [`Stub::salvage`] made when a request the stub didn't answer ended it.
    pub fn salvaged(&mut self, vcpu: usize) -> Option<Event> {
        self.salvaged.get_mut(vcpu).and_then(Option::take)
    }

    /// Ends the stub's process at once and waits for it: no thread of it runs guest code once this returns. Whether
    /// it did end in `limit`.
    pub fn kill(&mut self, limit: Duration) -> bool {
        self.process.kill();
        let start = Instant::now();
        loop {
            self.poll_all();
            if let Ok(Some(_)) = self.process.try_wait() {
                return true;
            }
            if start.elapsed() >= limit {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whether a mapping request went unanswered, which ended the stub.
    pub fn ended(&self) -> bool {
        !self.requests.may_ask()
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

    /// Interrupts a running thread: its next event is `SIGUSR1`. The thread is traced, so no signal mask or handler of
    /// its own decides that.
    pub fn kick(&mut self, vcpu: usize) -> io::Result<()> {
        let (pid, tid) = self.thread(vcpu);
        kick(pid, tid)
    }

    /// The signal that ended the stub, waiting for it at most `limit`.
    pub fn end(&mut self, limit: Duration) -> Option<i32> {
        let start = Instant::now();
        while start.elapsed() < limit {
            self.poll_all();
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
        self.process.kill();
        for v in &self.vcpus {
            if v.thread.traced() {
                let mut status = 0;
                // SAFETY: a status in a local. The thread was killed, so each wait ends.
                while unsafe { libc::waitpid(v.tid, &mut status, libc::__WALL) } == v.tid && emu_stubproto::is_stop(status) {}
            }
        }
        self.process.reap();
    }
}

/// A word by which another thread ends a [`Stub::wait_woken`] early, without stopping the thread that waits for.
#[derive(Default)]
pub struct Wake(AtomicU32);

impl Wake {
    /// The mark to give a wait: a post after it ends that wait.
    pub fn mark(&self) -> u32 {
        self.0.load(Ordering::SeqCst)
    }

    /// Ends the wait of whoever took an earlier mark, or the next that takes one before this.
    pub fn post(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
        futex_wake(&self.0);
    }

    /// Sleeps at most `limit`, unless the word is no longer `mark`.
    fn sleep(&self, mark: u32, limit: Duration) {
        let timeout = libc::timespec { tv_sec: limit.as_secs() as libc::time_t, tv_nsec: i64::from(limit.subsec_nanos()) };
        // SAFETY: the word and the timeout outlive the call; the futex reads the word and the timeout only.
        unsafe { libc::syscall(libc::SYS_futex, self.0.as_ptr(), libc::FUTEX_WAIT, mark, &raw const timeout) };
    }
}

fn futex_wake(word: &AtomicU32) {
    // SAFETY: the word outlives the call.
    unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), libc::FUTEX_WAKE, 1) };
}

#[cfg(test)]
mod tests {
    /// What `emu-stubproto` states of the host, held to `libc`'s word for it.
    #[test]
    fn the_protocols_numbers_are_the_hosts() {
        assert_eq!(emu_stubproto::SIGSYS, libc::SIGSYS);
        for status in (0..=0xffff).flat_map(|low| [low, low | 128 << 16]) {
            assert_eq!(emu_stubproto::is_stop(status), libc::WIFSTOPPED(status), "{status:#x}");
            if libc::WIFSTOPPED(status) {
                assert_eq!(emu_stubproto::stop_signal(status), libc::WSTOPSIG(status), "{status:#x}");
            }
        }
    }
}
