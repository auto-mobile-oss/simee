//! The host's CPU as an [`Executor`]: the words in a page of code, run with `asm!` on a mapping of
//! its own that has the image's memory and permissions, with the signals a refused instruction or
//! a refused access sends caught and turned into an [`Outcome`].
//!
//! Linux says what happened in the signal's `ucontext` (an `esr_context` record in its reserved
//! area) and macOS in `__es`; where either is missing the signal and its code are all there is.

use std::cell::Cell;
use std::ffi::{c_int, c_void};

use simee_emu_a64diff::{Access, DATA, Executor, Image, MEMORY, Outcome, Refusal, Run, State, refusal};

use super::Code;

/// What the handler saw.
#[derive(Clone, Copy, Debug)]
struct Signal {
    number: c_int,
    code: c_int,
    /// `ESR_EL1`, if the kernel says.
    esr: Option<u32>,
    address: u64,
}

thread_local! {
    static SIGNAL: Cell<Option<Signal>> = const { Cell::new(None) };
    /// Where the handler sends the thread: the `ret` after the words.
    static RESUME: Cell<u64> = const { Cell::new(0) };
}

#[cfg(target_os = "linux")]
fn syndrome(context: *mut libc::ucontext_t) -> (Option<u32>, u64) {
    // SAFETY: the kernel hands the handler the interrupted thread's `ucontext_t`; its sigcontext
    // is the fields before `__reserved`, which holds records of a magic and a size from offset
    // 288 (the kernel's own layout, which libc leaves out), ended by a zero magic.
    unsafe {
        let far = (*context).uc_mcontext.fault_address;
        let reserved = std::ptr::addr_of!((*context).uc_mcontext).cast::<u8>().add(288);
        let (mut at, mut esr) = (0usize, None);
        while at < 4096 - 8 {
            let magic = reserved.add(at).cast::<u32>().read();
            let size = reserved.add(at + 4).cast::<u32>().read() as usize;
            if magic == 0 || size < 8 {
                break;
            }
            // ESR_MAGIC: the record is the header and the 64-bit syndrome.
            if magic == 0x4553_5201 {
                esr = Some(reserved.add(at + 8).cast::<u64>().read() as u32);
                break;
            }
            at += size;
        }
        (esr, far)
    }
}

#[cfg(target_os = "macos")]
fn syndrome(context: *mut libc::ucontext_t) -> (Option<u32>, u64) {
    // SAFETY: as above; macOS keeps the exception state in `__es`.
    unsafe {
        let state = &(*(*context).uc_mcontext).__es;
        (Some(state.__esr), state.__far)
    }
}

extern "C" fn on_signal(number: c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
    let context = context.cast::<libc::ucontext_t>();
    let (esr, address) = syndrome(context);
    // SAFETY: the kernel hands the handler a valid `siginfo_t`.
    let code = unsafe { (*info).si_code };
    SIGNAL.set(Some(Signal { number, code, esr, address }));
    let resume = RESUME.get();
    // SAFETY: the saved PC is the thread's to change; `RESUME` is the `ret` of the page of code
    // this thread is running.
    #[cfg(target_os = "macos")]
    unsafe {
        (*(*context).uc_mcontext).__ss.__pc = resume;
    }
    // SAFETY: as above.
    #[cfg(not(target_os = "macos"))]
    unsafe {
        (*context).uc_mcontext.pc = resume;
    }
}

/// Catches what a refused instruction or access sends, on a stack of its own (an SP that points
/// into the memory under test has no room for a frame).
fn catch() {
    thread_local!(static DONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if DONE.replace(true) {
        return;
    }
    const STACK: usize = 1 << 16;
    // SAFETY: a leaked stack for this thread's signals, and handlers that only record the signal
    // and move the saved PC.
    unsafe {
        let stack = Box::leak(vec![0u8; STACK].into_boxed_slice());
        let alternate = libc::stack_t { ss_sp: stack.as_mut_ptr().cast(), ss_flags: 0, ss_size: STACK };
        assert_eq!(libc::sigaltstack(&alternate, std::ptr::null_mut()), 0);
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = on_signal as extern "C" fn(c_int, *mut libc::siginfo_t, *mut c_void) as usize;
        action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
        libc::sigemptyset(&mut action.sa_mask);
        for signal in [libc::SIGILL, libc::SIGSEGV, libc::SIGBUS, libc::SIGTRAP] {
            assert_eq!(libc::sigaction(signal, &action, std::ptr::null_mut()), 0);
        }
    }
}

/// The host's CPU, running the words on a mapping of [`MEMORY`] bytes of its own.
pub struct Host {
    code: Code,
    memory: *mut u8,
    page_size: usize,
}

impl Drop for Host {
    fn drop(&mut self) {
        // SAFETY: the mapping `new` made, unmapped once.
        unsafe { libc::munmap(self.memory.cast(), MEMORY) };
    }
}

impl Host {
    pub fn new() -> Host {
        catch();
        let protection = libc::PROT_READ | libc::PROT_WRITE;
        // SAFETY: a new private anonymous mapping, unmapped when the `Host` drops.
        let at = unsafe { libc::mmap(std::ptr::null_mut(), MEMORY, protection, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0) };
        assert!(at != libc::MAP_FAILED, "mmap of the memory");
        // SAFETY: asks for a constant.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        Host { code: Code::new(), memory: at.cast(), page_size }
    }

    fn base(&self) -> u64 {
        self.memory as u64
    }

    /// An address of the guest's memory made the host's, and back. Anything else stays.
    fn to_host(&self, address: u64) -> u64 {
        if (DATA..DATA + MEMORY as u64).contains(&address) { self.base() + (address - DATA) } else { address }
    }

    fn to_guest(&self, address: u64) -> u64 {
        if (self.base()..self.base() + MEMORY as u64).contains(&address) { DATA + (address - self.base()) } else { address }
    }

    fn protect(&self, from: usize, to: usize, protection: c_int) {
        // SAFETY: inside the mapping, page aligned.
        let done = unsafe { libc::mprotect(self.memory.add(from).cast(), to - from, protection) };
        assert_eq!(done, 0, "mprotect");
    }

    fn outcome(&self, signal: Option<Signal>, words: &[u32]) -> Outcome {
        let Some(signal) = signal else { return Outcome::Done };
        let class = signal.esr.map(|esr| (esr >> 26) as u8);
        match (signal.number, class, signal.esr) {
            (_, Some(0x24 | 0x25), Some(esr)) => {
                Outcome::Fault { address: self.to_guest(signal.address), write: esr & (1 << 6) != 0, why: refusal(esr) }
            }
            (_, Some(0x26), _) => Outcome::Trap { class: 0x26, iss: 0 },
            (libc::SIGILL, ..) => Outcome::Undefined,
            // Which word it was isn't known: a case with a BRK has one word.
            (libc::SIGTRAP, ..) => Outcome::Trap { class: 0x3c, iss: words.first().map_or(0, |w| (w >> 5) & 0xffff) },
            // No syndrome: the signal's code is all there is.
            (libc::SIGBUS, ..) if signal.code == libc::BUS_ADRALN => {
                Outcome::Fault { address: self.to_guest(signal.address), write: false, why: Refusal::Alignment }
            }
            _ => Outcome::Fault { address: self.to_guest(signal.address), write: false, why: Refusal::Denied },
        }
    }
}

impl Executor for Host {
    fn name(&self) -> String {
        "host".into()
    }

    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run {
        // `mprotect` goes by the host's pages, which may be 16 KiB.
        let host_page = self.page_size.max(0x1000);
        let (from, to) = (image.window.start / host_page * host_page, image.window.end.div_ceil(host_page) * host_page);
        self.protect(from, to, libc::PROT_READ | libc::PROT_WRITE);
        // SAFETY: the window is inside the mapping and image.
        unsafe { std::ptr::copy_nonoverlapping(image.bytes.as_ptr().add(from), self.memory.add(from), to - from) };
        // A page of the image has the permission of the first page of its host page.
        for start in (from..to).step_by(host_page) {
            let protection = match image.access[start / 0x1000] {
                Access::ReadWrite => libc::PROT_READ | libc::PROT_WRITE,
                Access::ReadOnly => libc::PROT_READ,
                Access::Nothing => libc::PROT_NONE,
            };
            assert!(
                image.access[start / 0x1000..(start + host_page) / 0x1000].iter().all(|&a| a == image.access[start / 0x1000]),
                "the host's pages are {host_page} bytes: the image's permissions change inside one"
            );
            self.protect(start, start + host_page, protection);
        }
        let mut with_ret = words.to_vec();
        with_ret.push(0xd65f_03c0);
        self.code.set(0, &with_ret);
        RESUME.set(self.code.address(words.len()));
        SIGNAL.set(None);

        let mut r = state.clone();
        r.x[1] = self.to_host(r.x[1]);
        let sp_in = self.to_host(r.sp);
        let (fpsr, nzcv, sp_out): (u64, u64, u64);
        // SAFETY: the page holds the words under test, which the caller has made touch only X0 to
        // X7, V0 to V31, SP, the flags, FPCR, FPSR and the memory of the mapping, then a `ret`; a
        // signal the words cause is caught and resumes at that `ret` with the registers as they
        // were. The stack pointer is the words', and put back as soon as they are done; `FPCR` is
        // put back here.
        unsafe {
            core::arch::asm!(
                ".arch_extension fp16",
                "mrs {saved}, fpcr",
                "msr fpcr, {fpcr}",
                "msr fpsr, {fpsr_in}",
                "msr nzcv, {nzcv_in}",
                "ldp q0, q1, [x9, #0]", "ldp q2, q3, [x9, #32]", "ldp q4, q5, [x9, #64]", "ldp q6, q7, [x9, #96]",
                "ldp q8, q9, [x9, #128]", "ldp q10, q11, [x9, #160]", "ldp q12, q13, [x9, #192]", "ldp q14, q15, [x9, #224]",
                "ldp q16, q17, [x9, #256]", "ldp q18, q19, [x9, #288]", "ldp q20, q21, [x9, #320]", "ldp q22, q23, [x9, #352]",
                "ldp q24, q25, [x9, #384]", "ldp q26, q27, [x9, #416]", "ldp q28, q29, [x9, #448]", "ldp q30, q31, [x9, #480]",
                "mov x11, sp",
                "mov sp, {sp_in}",
                "blr x10",
                "mov {sp_out}, sp",
                "mov sp, x11",
                "stp q0, q1, [x9, #0]", "stp q2, q3, [x9, #32]", "stp q4, q5, [x9, #64]", "stp q6, q7, [x9, #96]",
                "stp q8, q9, [x9, #128]", "stp q10, q11, [x9, #160]", "stp q12, q13, [x9, #192]", "stp q14, q15, [x9, #224]",
                "stp q16, q17, [x9, #256]", "stp q18, q19, [x9, #288]", "stp q20, q21, [x9, #320]", "stp q22, q23, [x9, #352]",
                "stp q24, q25, [x9, #384]", "stp q26, q27, [x9, #416]", "stp q28, q29, [x9, #448]", "stp q30, q31, [x9, #480]",
                "mrs {fpsr_out}, fpsr",
                "mrs {nzcv_out}, nzcv",
                "msr fpcr, {saved}",
                saved = out(reg) _,
                fpcr = in(reg) r.fpcr,
                fpsr_in = in(reg) r.fpsr,
                nzcv_in = in(reg) r.nzcv,
                sp_in = in(reg) sp_in,
                sp_out = out(reg) sp_out,
                fpsr_out = lateout(reg) fpsr,
                nzcv_out = lateout(reg) nzcv,
                in("x9") r.v.as_mut_ptr(),
                in("x10") self.code.address(0),
                out("x11") _,
                inout("x0") r.x[0], inout("x1") r.x[1], inout("x2") r.x[2], inout("x3") r.x[3],
                inout("x4") r.x[4], inout("x5") r.x[5], inout("x6") r.x[6], inout("x7") r.x[7],
                out("x30") _,
                out("v0") _, out("v1") _, out("v2") _, out("v3") _, out("v4") _, out("v5") _, out("v6") _, out("v7") _,
                out("v8") _, out("v9") _, out("v10") _, out("v11") _, out("v12") _, out("v13") _, out("v14") _, out("v15") _,
                out("v16") _, out("v17") _, out("v18") _, out("v19") _, out("v20") _, out("v21") _, out("v22") _, out("v23") _,
                out("v24") _, out("v25") _, out("v26") _, out("v27") _, out("v28") _, out("v29") _, out("v30") _, out("v31") _,
                options(nostack),
            );
        }
        r.fpsr = fpsr;
        r.nzcv = nzcv;
        r.sp = self.to_guest(sp_out);
        r.x[1] = self.to_guest(r.x[1]);
        let signal = SIGNAL.take();

        self.protect(from, to, libc::PROT_READ | libc::PROT_WRITE);
        // SAFETY: as above.
        unsafe { std::ptr::copy_nonoverlapping(self.memory.add(from), image.bytes.as_mut_ptr().add(from), to - from) };
        Run { outcome: self.outcome(signal, words), state: r, end: None }
    }
}
