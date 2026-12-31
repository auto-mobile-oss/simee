//! The native arm64 stub's trapped-thread protocol (simee#6234) as data, with no system calls and
//! no dependencies.
//!
//! `emu-arm64stub`'s `stub` traces each vCPU thread of a stub process. It makes the system calls and
//! hands what they answer to this crate: the words a thread puts in its mailbox as it starts, what
//! `waitpid` reports, the words of a stop's `siginfo_t` and registers, and the addresses of a mapping
//! the guest's page tables ask for. Charon and Aeneas translate this crate to Lean, and `verify/`
//! proves, for every input:
//!
//! - no function panics or overflows;
//! - a mailbox is inside the second half of the channel, one page for each of [`VCPUS_MAX`] vCPUs;
//! - a thread or process number is accepted only when positive, and a forked process's only when it
//!   is not its parent's;
//! - a [`Thread`] takes each stop once, may be resumed only while in a stop that was taken, and once
//!   [`Thread::Gone`] stays so whatever is reported;
//! - [`trapped`] reads a system call's number and the PC after it only for [`SIGSYS`];
//! - [`Requests`] takes another mapping request only while every one so far was answered;
//! - [`given_up`] names a process to end only by a forked process's number, and says there is none
//!   to wait for only after a hang-up;
//! - [`el0_pstate`] leaves no exception level and no interrupt mask;
//! - a mapping [`mappable`] allows is whole pages, ends below the stub's region or starts above it,
//!   and ends inside the host's user addresses.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified crate"):
//! no traits of our own, no closures, no iterators. `scripts/verify.sh` fails when a change here
//! leaves the Lean model stale or a proof broken.
#![no_std]
// Aeneas has no model of `is_multiple_of`.
#![allow(clippy::manual_is_multiple_of)]

/// The most vCPU threads a stub has.
pub const VCPUS_MAX: u64 = 8;
/// The bytes of each half of a stub's channel: the request page's half, then the mailboxes'.
pub const SHARED_LEN: u64 = 0x1_0000;
/// The base-2 logarithm of a mailbox's bytes.
pub const MAILBOX_SHIFT: u32 = 12;
/// The most one mapping request covers.
pub const MAP_MAX: u64 = 0x20_0000;
/// The bytes from the stub region's base to the first address above it a guest can have.
pub const WINDOW: u64 = 0x1_0000_0000;
/// The signal of a trapped system call.
pub const SIGSYS: i32 = 31;
/// The bits of `pstate` a guest's user code owns: N, Z, C and V, and `DIT`, `SSBS`, `BTYPE` and `TCO`.
pub const PSTATE_USER: u64 = 0xf000_0000 | (1 << 24) | (1 << 12) | (3 << 10) | (1 << 25);

/// Where vCPU `vcpu`'s mailbox is in the channel; `None` past the last vCPU.
pub fn mailbox_at(vcpu: u64) -> Option<u64> {
    if vcpu >= VCPUS_MAX {
        return None;
    }
    Some(SHARED_LEN + (vcpu << MAILBOX_SHIFT))
}

/// Whether a mailbox's ready word says the thread is filtered and waits to be traced.
pub fn ready(word: u32) -> bool {
    word != 0
}

/// The thread number a mailbox's word names: positive, or `None`.
pub fn thread_id(word: u32) -> Option<i32> {
    if word == 0 || word > 0x7fff_ffff {
        return None;
    }
    Some(word as i32)
}

/// The process number a forked stub's word names: positive and not `parent`'s, or `None`.
pub fn forked_id(word: u32, parent: u32) -> Option<i32> {
    if word == parent {
        return None;
    }
    thread_id(word)
}

/// What a read of the mapper's acknowledgement says: `read` is what `read` returned and `value` what
/// it wrote. `None` until all eight bytes came; then whether the request worked.
pub fn acknowledged(read: i64, value: u64) -> Option<bool> {
    if read != 8 {
        return None;
    }
    Some(value == 1)
}

/// Whether a stub takes another mapping request. An acknowledgement does not say which request it
/// answers, so one that was not heard in time would be read as the next one's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Requests {
    /// Every request so far was answered.
    #[default]
    Open,
    /// One was not: the stub is to be ended.
    Over,
}

impl Requests {
    pub fn may_ask(self) -> bool {
        match self {
            Requests::Open => true,
            Requests::Over => false,
        }
    }

    /// After a request: `answer` is what [`acknowledged`] said of it, and `None` when the wait for
    /// it was given up.
    pub fn answered(self, answer: Option<bool>) -> Requests {
        match self {
            Requests::Open => match answer {
                Some(_) => Requests::Open,
                None => Requests::Over,
            },
            Requests::Over => Requests::Over,
        }
    }
}

/// What to do next about the process of a fork that was given up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GivenUp {
    /// It has said its number: end it and wait for it.
    End(i32),
    /// No process is left that could say one.
    NoProcess,
    /// One may still say its number.
    Look,
}

/// `word` is the new process's word for its number, `parent` the forking stub's number, and
/// `hung_up` whether every holder of the other end of the new process's socket was gone before
/// `word` was read.
pub fn given_up(word: u32, parent: u32, hung_up: bool) -> GivenUp {
    match forked_id(word, parent) {
        Some(pid) => GivenUp::End(pid),
        None => {
            if hung_up {
                GivenUp::NoProcess
            } else {
                GivenUp::Look
            }
        }
    }
}

/// `WIFSTOPPED`: whether a `waitpid` status is a stop rather than an end.
pub fn is_stop(status: i32) -> bool {
    (status as u32) & 0xff == 0x7f
}

/// `WSTOPSIG`: the signal of a stop.
pub fn stop_signal(status: i32) -> i32 {
    (((status as u32) >> 8) & 0xff) as i32
}

/// The `ptrace` event of a stop: 0 when a signal made it.
pub fn stop_event(status: i32) -> u32 {
    (status as u32) >> 16
}

/// What `waitpid(tid, WNOHANG)` answered of a traced thread.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Report {
    /// Nothing new.
    Nothing,
    /// A status of the thread's.
    Status(i32),
    /// The call failed: there is no such thread to wait for.
    Failed,
}

/// The [`Report`] of a `waitpid` for `tid` that returned `result` and wrote `status`.
pub fn report(result: i32, tid: i32, status: i32) -> Report {
    if result < 0 {
        return Report::Failed;
    }
    if result == tid {
        return Report::Status(status);
    }
    Report::Nothing
}

/// A vCPU's thread as its supervisor knows it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Thread {
    /// Not traced: not seized yet, or heard to have ended.
    #[default]
    Gone,
    /// Traced, and not known to be in a stop.
    Running,
    /// In a stop the supervisor has taken: its registers may be read and written.
    Stopped,
    /// In a stop with this signal that the supervisor has not taken yet.
    Unread(i32),
}

/// What [`Thread::heard`] makes of a report.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Heard {
    pub thread: Thread,
    /// The stop is none of the guest's (a group stop): let the thread go on (`PTRACE_CONT`).
    pub go_on: bool,
}

/// What [`Thread::take`] takes.
// Aeneas has no model of `Option`'s `Debug` or `PartialEq`, so this derives neither.
#[derive(Clone, Copy)]
pub struct Taken {
    pub thread: Thread,
    /// The signal of the stop that was not taken before.
    pub signal: Option<i32>,
}

impl Thread {
    /// Whether the supervisor traces the thread, and so has to wait for it.
    pub fn traced(self) -> bool {
        match self {
            Thread::Gone => false,
            Thread::Running | Thread::Stopped | Thread::Unread(_) => true,
        }
    }

    /// After `PTRACE_SEIZE`.
    pub fn seized(self) -> Thread {
        match self {
            Thread::Gone => Thread::Running,
            Thread::Running | Thread::Stopped | Thread::Unread(_) => self,
        }
    }

    /// After the first status of a thread just seized and interrupted. That stop is the supervisor's
    /// own, with no signal of the guest's to take; a status that is no stop is the thread's end.
    pub fn first_stop(self, status: i32) -> Thread {
        match self {
            Thread::Running => {
                if is_stop(status) {
                    Thread::Stopped
                } else {
                    Thread::Gone
                }
            }
            Thread::Gone | Thread::Stopped | Thread::Unread(_) => self,
        }
    }

    /// What a later report makes of the thread.
    pub fn heard(self, report: Report) -> Heard {
        let same = Heard { thread: self, go_on: false };
        let gone = Heard { thread: Thread::Gone, go_on: false };
        match self {
            Thread::Gone => same,
            Thread::Running | Thread::Stopped | Thread::Unread(_) => match report {
                Report::Nothing => same,
                Report::Failed => gone,
                Report::Status(status) => {
                    if !is_stop(status) {
                        gone
                    } else if stop_event(status) == 0 {
                        Heard { thread: Thread::Unread(stop_signal(status)), go_on: false }
                    } else {
                        Heard { thread: self, go_on: true }
                    }
                }
            },
        }
    }

    /// Takes the stop not taken yet, if there is one.
    pub fn take(self) -> Taken {
        match self {
            Thread::Unread(signal) => Taken { thread: Thread::Stopped, signal: Some(signal) },
            Thread::Gone | Thread::Running | Thread::Stopped => Taken { thread: self, signal: None },
        }
    }

    /// Whether the thread may be given registers and let go on.
    pub fn may_resume(self) -> bool {
        match self {
            Thread::Stopped => true,
            Thread::Gone | Thread::Running | Thread::Unread(_) => false,
        }
    }

    /// After a `PTRACE_CONT` that worked.
    pub fn resumed(self) -> Thread {
        match self {
            Thread::Stopped => Thread::Running,
            Thread::Gone | Thread::Running | Thread::Unread(_) => self,
        }
    }
}

/// What a stop says, from its signal, its `siginfo_t` and its general registers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Trapped {
    pub signal: i32,
    pub code: i32,
    /// The faulting address, or the address after a trapped `svc`.
    pub address: u64,
    /// The number of a trapped system call, and 0 for any other stop.
    pub syscall: u32,
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
}

/// Decodes a stop. `info` is its `siginfo_t` as words: signal and errno, the code, then at 16 bytes
/// the fault's or call's address and at 24 the call's number. `general` is `NT_PRSTATUS`: `x0` to
/// `x30`, SP, PC and `pstate`. For [`SIGSYS`] the PC is the address after the `svc`, which the kernel
/// may have set back in the registers for a call it takes to be restarted.
pub fn trapped(signal: i32, info: &[u64; 16], general: &[u64; 34]) -> Trapped {
    let call = signal == SIGSYS;
    let syscall = if call { info[3] as u32 } else { 0 };
    let pc = if call { info[2] } else { general[32] };
    Trapped { signal, code: info[1] as i32, address: info[2], syscall, sp: general[31], pc, pstate: general[33] }
}

/// `pstate` as the guest's kernel sees it as the saved state of EL0: the bits user code owns, so no
/// exception level and no interrupt mask.
pub const fn el0_pstate(pstate: u64) -> u64 {
    pstate & PSTATE_USER
}

/// Whether the second word of `user_sve_header` (`max_vl` and `flags`) says the thread holds SVE
/// state: flag 1.
pub fn holds_sve(header: u64) -> bool {
    (header >> 32) & 1 != 0
}

/// `FPSR` and `FPCR`, the two halves of the word after the vector registers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VectorStatus {
    pub fpsr: u32,
    pub fpcr: u32,
}

/// The status registers in that word.
pub fn vector_status(word: u64) -> VectorStatus {
    VectorStatus { fpsr: word as u32, fpcr: (word >> 32) as u32 }
}

/// The word that holds these status registers.
pub fn vector_word(status: VectorStatus) -> u64 {
    status.fpsr as u64 | (status.fpcr as u64) << 32
}

/// Whether a guest mapping of `len` bytes at `addr` is one the mapper does, with the stub's region at
/// `base` and the host's user addresses ending at `task_top`: whole pages of `page` bytes, at most
/// [`MAP_MAX`], and either at least [`MAP_MAX`] below the region or from [`WINDOW`] above its base to
/// at least [`MAP_MAX`] below `task_top`.
pub fn mappable(base: u64, task_top: u64, page: u64, addr: u64, len: u64) -> bool {
    if page == 0 || addr % page != 0 || len % page != 0 || len == 0 || len > MAP_MAX {
        return false;
    }
    if base >= MAP_MAX && addr <= base - MAP_MAX {
        return true;
    }
    if base > u64::MAX - WINDOW || task_top < MAP_MAX {
        return false;
    }
    addr >= base + WINDOW && addr <= task_top - MAP_MAX
}

#[cfg(test)]
mod tests;
