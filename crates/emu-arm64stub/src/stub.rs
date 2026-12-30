//! The supervisor's side: guest RAM as a file, a stub process, its events and replies, and its mappings.
//!
//! Everything read from a mailbox is hostile. Nothing here indexes, allocates or addresses by it without a check, and
//! every wait has a limit.

use std::fs::File;
use std::io::{self, Write as _};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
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
}

impl Default for Config {
    fn default() -> Self {
        Self { vcpus: 1, base: layout::BASE_HIGH, spin: 20_000 }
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
    pub regs: Regs,
}

#[derive(Clone, Copy, Default)]
struct Vcpu {
    seen: u32,
    tid: i32,
}

pub struct Stub {
    child: Child,
    channel: Shared,
    ack: File,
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
        let Config { vcpus, base, spin } = config;
        let task_top = task_top();
        if vcpus == 0 || vcpus > layout::VCPUS_MAX || !base.is_multiple_of(1 << 32) || base + (1 << 32) >= task_top {
            return Err(Error::Refused);
        }
        let channel_fd = memfd(c"simee-stub-channel", 2 * layout::SHARED_LEN)?;
        seal(&channel_fd)?;
        let channel = Shared::new(channel_fd.as_raw_fd(), 2 * layout::SHARED_LEN as usize)?;
        // SAFETY: flags only.
        let ack = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        check(ack.into())?;
        // SAFETY: a descriptor the kernel just made.
        let ack = File::from(above_standard(unsafe { OwnedFd::from_raw_fd(ack) })?);
        let fds = [ram.fd.as_raw_fd(), ack.as_raw_fd()];

        let at = base + layout::REQUEST;
        let put = |offset: u64, value: u64| channel.word(offset).store(value, Ordering::Relaxed);
        put(request::VCPUS, vcpus);
        put(request::TASK_TOP, task_top);
        put(request::SPIN, spin);
        put(request::RAM_FD, fds[0] as u64);
        put(request::ACK_FD, fds[1] as u64);
        put(request::ACK_OK, 1);
        put(request::ACK_FAIL, 1 << 32);
        put(request::ALL_SIGNALS, u64::MAX);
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
        for (prog, table, program) in [
            (request::GUEST_PROG, request::GUEST_FILTER, filter::guest(base, vcpus, asm::sites())),
            (request::MAPPER_PROG, request::MAPPER_FILTER, filter::mapper(base, task_top, fds[0] as u64, fds[1] as u64)),
        ] {
            assert!(program.len() as u64 * 8 <= request::FILTER_MAX);
            put(prog, program.len() as u64);
            put(prog + 8, at + table);
            for (i, x) in program.iter().enumerate() {
                let word = u64::from(x.code) | u64::from(x.jt) << 16 | u64::from(x.jf) << 24 | u64::from(x.k) << 32;
                put(table + 8 * i as u64, word);
            }
        }

        let file = memfd(c"simee-stub", 0)?;
        let mut file = File::from(file);
        file.write_all(&elf::stub_file(asm::stub_code(), base))?;
        let mut command = Command::new(format!("/proc/self/fd/{}", file.as_raw_fd()));
        // The channel is the stub's standard input, which it closes once it has mapped it.
        command.env_clear().stdin(Stdio::from(channel_fd)).stdout(Stdio::null()).stderr(Stdio::null());
        // SAFETY: between fork and exec, only system calls over values made before.
        unsafe {
            command.pre_exec(move || {
                check(libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL).into())?;
                let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
                check(libc::setrlimit(libc::RLIMIT_CORE, &none).into())?;
                // Besides the standard three, nothing but these descriptors reaches the stub. CLOSE_RANGE_CLOEXEC.
                check(libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32))?;
                for fd in fds {
                    check(libc::fcntl(fd, libc::F_SETFD, 0).into())?;
                }
                Ok(())
            });
        }
        let child = command.spawn()?;
        let mut stub = Stub { child, channel, ack, config, task_top, vcpus: vec![Vcpu::default(); vcpus as usize], mapper_seq: 0 };
        stub.acked(Duration::from_secs(10))?;
        for i in 0..vcpus as usize {
            let e = stub.wait(i, Duration::from_secs(10))?;
            if e.signal != libc::SIGTRAP {
                return Err(Error::Refused);
            }
            // Read before the thread runs guest code, which can write its mailbox.
            stub.vcpus[i].tid = stub.channel.word32(stub.mailbox(i) + mailbox::TID).load(Ordering::Relaxed) as i32;
        }
        Ok(stub)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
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
        match self.child.try_wait()? {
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
                futex_wait(self.channel.word32(at + mailbox::EVENT), seen, Duration::from_millis(5));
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
        let mut raw = [0u64; 35];
        for (i, r) in raw.iter_mut().enumerate() {
            *r = self.channel.word(at + mailbox::REGS + 8 * i as u64).load(Ordering::Relaxed);
        }
        regs.x.copy_from_slice(&raw[..31]);
        (regs.sp, regs.pc, regs.pstate, regs.tpidr) = (raw[31], raw[32], raw[33], raw[34]);
        Ok(Event {
            signal: word(mailbox::SIGNAL) as i32,
            code: word(mailbox::CODE) as i32,
            address: self.channel.word(at + mailbox::ADDRESS).load(Ordering::Relaxed),
            syscall: word(mailbox::SYSCALL),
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

    /// Interrupts a running thread: its next event is `SIGUSR1`. A guest can block the signal (with a forged signal
    /// frame); [`Stub::unblock`] then undoes that.
    pub fn kick(&mut self, vcpu: usize) -> io::Result<()> {
        let tid = self.vcpus[vcpu].tid;
        // SAFETY: integers only.
        check(unsafe { libc::syscall(libc::SYS_tgkill, self.child.id() as i32, tid, libc::SIGUSR1) }).map(drop)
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
            if let Ok(Some(status)) = self.child.try_wait() {
                return status.signal();
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        None
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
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
