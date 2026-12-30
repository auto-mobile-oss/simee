//! A kernel small enough to run a static program: it keeps the guest's page table, fills pages into the stub when
//! they fault, and answers the system calls a static glibc program makes. The answers are its own; the host's kernel
//! never sees the guest's calls.

use std::collections::BTreeMap;
use std::time::Duration;

use crate::elf;
use crate::regs::{Regs, guest_hwcaps};
use crate::stub::{Config, Error, Ram, Stub, page_size};

const RAM: u64 = 64 << 20;
const STACK_TOP: u64 = 0x7f_0000_0000;
const STACK_LEN: u64 = 1 << 20;
const MMAP_BASE: u64 = 0x10_0000_0000;
const LIMIT: Duration = Duration::from_secs(10);
/// The answer of `getpid`, which tells the program's output apart from anything the host would say.
pub const PID: u64 = 4242;

const READ: u64 = 1;
const WRITE: u64 = 2;
const EXEC: u64 = 4;

struct Page {
    offset: u64,
    prot: u64,
}

/// A guest address space: its page table and the RAM its pages come from.
struct Space {
    ram: Ram,
    page: u64,
    used: u64,
    pages: BTreeMap<u64, Page>,
}

impl Space {
    fn map(&mut self, addr: u64, len: u64, prot: u64) -> Option<()> {
        let end = addr.checked_add(len)?.checked_next_multiple_of(self.page)?;
        let mut at = addr - addr % self.page;
        while at < end {
            if let Some(p) = self.pages.get_mut(&at) {
                p.prot |= prot;
            } else {
                if self.used + self.page > self.ram.len() {
                    return None;
                }
                self.pages.insert(at, Page { offset: self.used, prot });
                self.used += self.page;
            }
            at += self.page;
        }
        Some(())
    }

    /// Copies to or from the guest, within pages it has.
    fn each(&self, addr: u64, len: usize, mut f: impl FnMut(u64, usize, usize)) -> Option<()> {
        let mut done = 0;
        while done < len {
            let at = addr.checked_add(done as u64)?;
            let in_page = (at % self.page) as usize;
            let p = self.pages.get(&(at - in_page as u64))?;
            let n = (self.page as usize - in_page).min(len - done);
            f(p.offset + in_page as u64, done, n);
            done += n;
        }
        Some(())
    }

    fn write(&self, addr: u64, data: &[u8]) -> Option<()> {
        self.each(addr, data.len(), |offset, done, n| self.ram.write(offset, &data[done..done + n]))
    }

    fn read(&self, addr: u64, len: u64) -> Option<Vec<u8>> {
        if len > RAM {
            return None;
        }
        let mut out = vec![0; len as usize];
        self.each(addr, out.len(), |offset, done, n| self.ram.read(offset, &mut out[done..done + n]))?;
        Some(out)
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub output: Vec<u8>,
    pub status: u64,
    /// How often each system call was made.
    pub calls: BTreeMap<u32, u64>,
    pub faults: u64,
}

#[derive(Debug)]
pub enum RunError {
    Stub(Error),
    /// Not a static arm64 executable, or one that doesn't fit.
    Program,
    /// The guest did something this kernel ends it for.
    Guest {
        signal: i32,
        address: u64,
        pc: u64,
    },
}

impl From<Error> for RunError {
    fn from(e: Error) -> Self {
        RunError::Stub(e)
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Stub(e) => write!(f, "{e}"),
            RunError::Program => write!(f, "not a static arm64 executable that fits"),
            RunError::Guest { signal, address, pc } => write!(f, "signal {signal} at {address:#x}, pc {pc:#x}"),
        }
    }
}

impl std::error::Error for RunError {}

fn hwcap() -> (u64, u64) {
    // SAFETY: plain queries.
    let (hwcap, hwcap2) = unsafe { (libc::getauxval(libc::AT_HWCAP), libc::getauxval(libc::AT_HWCAP2)) };
    guest_hwcaps(hwcap, hwcap2)
}

/// The stack a Linux program starts with: `argc`, `argv`, no environment, and the auxiliary vector.
fn stack(space: &mut Space, args: &[&str], program: &elf::Program) -> Option<u64> {
    space.map(STACK_TOP - STACK_LEN, STACK_LEN, READ | WRITE)?;
    let mut at = STACK_TOP - 16;
    let random = at;
    space.write(random, b"not very random!")?;
    let mut pointers = Vec::new();
    for a in args {
        at = at.checked_sub(a.len() as u64 + 1)?;
        space.write(at, a.as_bytes())?;
        space.write(at + a.len() as u64, &[0])?;
        pointers.push(at);
    }
    let (hwcap, hwcap2) = hwcap();
    let mut words = vec![args.len() as u64];
    words.extend(pointers);
    words.extend([0, 0]);
    for (key, value) in [
        (3, program.headers.0),
        (4, 56),
        (5, program.headers.1),
        (6, space.page),
        (9, program.entry),
        (16, hwcap),
        (26, hwcap2),
        (23, 0),
        (25, random),
        (0, 0),
    ] {
        words.extend([key, value]);
    }
    at = (at - 8 * words.len() as u64) & !15;
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    space.write(at, &bytes)?;
    Some(at)
}

/// Runs a static program in a new stub until it exits.
pub fn run(file: &[u8], args: &[&str], config: Config) -> Result<Outcome, RunError> {
    let program = elf::program(file).ok_or(RunError::Program)?;
    let page = page_size();
    let mut space = Space { ram: Ram::new(RAM).map_err(Error::from)?, page, used: 0, pages: BTreeMap::new() };
    let mut brk = 0;
    for s in &program.segments {
        space.map(s.addr, s.size, s.prot).ok_or(RunError::Program)?;
        space.write(s.addr, s.data).ok_or(RunError::Program)?;
        brk = brk.max((s.addr + s.size).next_multiple_of(page));
    }
    let sp = stack(&mut space, args, &program).ok_or(RunError::Program)?;
    let mut stub = Stub::spawn(&space.ram, config)?;
    let mut regs = Regs { pc: program.entry, sp, ..Regs::default() };
    stub.resume(0, &regs);
    let mut out = Outcome::default();
    let mut mmap_next = MMAP_BASE;
    let brk_start = brk;
    let mut mapped = std::collections::BTreeSet::new();
    loop {
        let e = stub.wait(0, LIMIT)?;
        regs = e.regs;
        let fault = RunError::Guest { signal: e.signal, address: e.address, pc: regs.pc };
        // The program was told of no SVE, so running one is an instruction its CPU doesn't have.
        if e.sve {
            return Err(RunError::Guest { signal: libc::SIGILL, address: e.address, pc: regs.pc });
        }
        match e.signal {
            libc::SIGSEGV => {
                let at = e.address - e.address % page;
                let Some(p) = space.pages.get(&at) else { return Err(fault) };
                if !mapped.insert(at) {
                    return Err(fault);
                }
                stub.map(at, page, p.prot, p.offset)?;
                out.faults += 1;
            }
            libc::SIGSYS => {
                let nr = regs.x[8] as u32;
                *out.calls.entry(nr).or_default() += 1;
                let [a0, a1, a2, a3] = [regs.x[0], regs.x[1], regs.x[2], regs.x[3]];
                let fail = |errno: i32| (-i64::from(errno)) as u64;
                regs.x[0] = match i64::from(nr) {
                    libc::SYS_write => match space.read(a1, a2) {
                        Some(data) if a0 == 1 || a0 == 2 => {
                            out.output.extend_from_slice(&data);
                            a2
                        }
                        _ => fail(libc::EFAULT),
                    },
                    libc::SYS_exit | libc::SYS_exit_group => {
                        out.status = a0;
                        return Ok(out);
                    }
                    libc::SYS_brk => {
                        if a0 >= brk_start && a0 - brk_start < RAM && a0 > brk {
                            if space.map(brk, a0 - brk, READ | WRITE).is_some() {
                                brk = a0;
                            }
                        } else if a0 >= brk_start && a0 < brk {
                            brk = a0;
                        }
                        brk
                    }
                    libc::SYS_mmap => {
                        let fixed = a3 & libc::MAP_FIXED as u64 != 0;
                        let at = if fixed { a0 } else { mmap_next };
                        match space.map(at, a1, a2 & (READ | WRITE | EXEC)) {
                            Some(()) if a3 & libc::MAP_ANONYMOUS as u64 != 0 => {
                                if !fixed {
                                    mmap_next += a1.next_multiple_of(page) + page;
                                }
                                at
                            }
                            _ => fail(libc::ENOMEM),
                        }
                    }
                    libc::SYS_mprotect => {
                        let end = a0.saturating_add(a1);
                        let pages: Vec<u64> = space.pages.range(a0..end).map(|(k, _)| *k).collect();
                        for at in pages {
                            if let Some(p) = space.pages.get_mut(&at) {
                                p.prot = a2 & (READ | WRITE | EXEC);
                            }
                            if mapped.remove(&at) {
                                stub.unmap(at, page)?;
                            }
                        }
                        0
                    }
                    libc::SYS_munmap => {
                        let end = a0.saturating_add(a1);
                        let pages: Vec<u64> = space.pages.range(a0..end).map(|(k, _)| *k).collect();
                        for at in pages {
                            space.pages.remove(&at);
                            if mapped.remove(&at) {
                                stub.unmap(at, page)?;
                            }
                        }
                        0
                    }
                    libc::SYS_getpid => PID,
                    libc::SYS_getppid => 1,
                    libc::SYS_gettid | libc::SYS_set_tid_address => PID,
                    libc::SYS_set_robust_list | libc::SYS_rt_sigaction | libc::SYS_rt_sigprocmask | libc::SYS_madvise | libc::SYS_futex => {
                        0
                    }
                    _ => fail(libc::ENOSYS),
                };
            }
            _ => return Err(fault),
        }
        stub.resume(0, &regs);
    }
}
