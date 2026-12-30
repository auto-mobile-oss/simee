//! One SSE, MMX or x87 instruction for the interpreter, on the CPU this runs on.
//!
//! The guest's instruction becomes a stub: the same bytes with the memory operand at `[RDI]` and a general
//! register, if it has one, in EAX. XMM, MM and ST registers keep their names, since the guest's are all loaded
//! around it. The decoder checks every stub before it can run: [`Stub::is`].
//!
//! The CPU's state is the thread's own again afterwards. An unmasked SSE exception comes as SIGFPE, whose
//! handler asks [`claim`]; an unmasked x87 exception stays in the status word, since no stub waits for it.

use std::cell::Cell;
use std::collections::HashMap;
use std::ffi::c_int;
use std::sync::atomic::{AtomicPtr, Ordering, compiler_fence};

use emu_x86cpu::{CpuState, Exception, rflags};
use emu_x86dec::{Feature, Flow, Form, Insn, MAX_LEN, Mode, Model, Op, Operand, Reg, decode};

use crate::{CodeMemory, Error, fault, sys};

/// Room for the stubs, which start over when it is full.
const ROOM: u32 = 1 << 16;
/// An instruction of up to 15 bytes, and `ret`.
const STUB: usize = MAX_LEN + 1;
const RET: u8 = 0xc3;

/// Runs SSE, MMX and x87 instructions for one vCPU: the body of `emu_x86interp::Env::vector`.
///
/// It uses the thread's own x87 registers and leaves them as a program expects them, as an [`Area`](crate::Area) does between two
/// runs, so the two can take turns.
#[derive(Debug)]
pub struct Vector {
    /// What the host was found to have, of what a guest may use.
    offered: Model,
    code: CodeMemory,
    stubs: HashMap<[u8; STUB], (u32, Form)>,
    next: u32,
    /// The CPU that serialized last, since the last stub was written. `None` too if that can't be told.
    serialized: Option<u32>,
}

/// What a stub works on besides the FXSAVE image. The assembly below knows the layout.
#[repr(C, align(16))]
struct Frame {
    /// Aligned, whatever the guest's operand was.
    memory: [u8; 16],
    rax: u64,
    rcx: u64,
    rdx: u64,
    rflags: u64,
}

/// The stub this thread is running.
struct Running {
    at: usize,
    /// The vector of the exception it raised, or -1.
    trap: Cell<i64>,
}

thread_local! {
    /// Constant and nothing to drop, so that a signal handler only reads it.
    static RUNNING: AtomicPtr<Running> = const { AtomicPtr::new(std::ptr::null_mut()) };
}

unsafe extern "C" {
    fn simee_x86run_vector(frame: *mut Frame, fpu: *mut u8, stub: usize);
    static simee_x86run_vector_ret: u8;
}

// extern "C" fn(frame, fpu, stub). Loads the guest's x87, MMX, SSE and MXCSR state, runs the stub on it and stores it. The ABI
// leaves all of those registers to a callee, but for the control bits of MXCSR and the x87 control word (SysV x86-64, 3.2.1).
std::arch::global_asm!(
    ".pushsection .text.simee_x86run_vector,\"ax\",@progbits",
    ".p2align 4",
    ".globl simee_x86run_vector",
    ".hidden simee_x86run_vector",
    ".globl simee_x86run_vector_ret",
    ".hidden simee_x86run_vector_ret",
    "simee_x86run_vector:",
    "push rbx",
    "push r12",
    "sub rsp, 24",
    "stmxcsr [rsp]",
    "fnstcw [rsp + 4]",
    "mov rbx, rdi",
    "mov r12, rsi",
    "mov r8, rdx",
    "fxrstor64 [r12]",
    "push qword ptr [rbx + {RFLAGS}]",
    "popfq",
    "mov rax, [rbx + {RAX}]",
    "mov rcx, [rbx + {RCX}]",
    "mov rdx, [rbx + {RDX}]",
    "call r8",
    "mov [rbx + {RAX}], rax",
    "mov [rbx + {RCX}], rcx",
    "mov [rbx + {RDX}], rdx",
    "pushfq",
    "pop qword ptr [rbx + {RFLAGS}]",
    // Neither waits for an exception that is pending, and the second drops it.
    "fxsave64 [r12]",
    "fninit",
    "fldcw [rsp + 4]",
    "ldmxcsr [rsp]",
    "add rsp, 24",
    "pop r12",
    "pop rbx",
    // Also where the fault handler sends a stub that raised an exception: the stack is as at its start.
    "simee_x86run_vector_ret:",
    "ret",
    ".popsection",
    RAX = const std::mem::offset_of!(Frame, rax),
    RCX = const std::mem::offset_of!(Frame, rcx),
    RDX = const std::mem::offset_of!(Frame, rdx),
    RFLAGS = const std::mem::offset_of!(Frame, rflags),
);

/// Whether this CPU has the SHA, AES and PCLMULQDQ instructions. Where it does, a guest may be offered them: the decoder's model is
/// then `Model::ANDROID_SHA_AES`, and CPUID says so after `CpuModel::with_sha_aes`.
pub fn sha_aes() -> bool {
    sys::has(Feature::SHA) && sys::has(Feature::AES) && sys::has(Feature::PCLMULQDQ)
}

impl Vector {
    /// For a guest that is offered `offered`, which every instruction it runs has to be decoded with. An error on a host that
    /// lacks some of it: the stubs are the guest's own instructions.
    pub fn new(offered: &Model) -> Result<Vector, Error> {
        Self::on(offered, sys::has)
    }

    pub(crate) fn on(offered: &Model, has: impl Fn(Feature) -> bool) -> Result<Vector, Error> {
        sys::can_run(offered, has)?;
        fault::install()?;
        Ok(Vector { offered: *offered, code: CodeMemory::new(ROOM)?, stubs: HashMap::new(), next: 0, serialized: None })
    }

    /// Runs `insn` on `s`, with `memory` as its operand: the contract of `emu_x86interp::Env::vector`.
    pub fn run(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception> {
        let (at, general) = self.stub(insn);
        let mut frame =
            Frame { memory: [0; 16], rax: s.gpr[0], rcx: s.gpr[1], rdx: s.gpr[2], rflags: s.rflags & rflags::ARITHMETIC | rflags::ONE };
        if let Some(r) = general {
            frame.rax = s.gpr[r.number()];
        }
        if let Some(memory) = &memory {
            frame.memory[..memory.len()].copy_from_slice(memory);
        }
        // What the CPU would store of its own: the reserved byte, the pointers to the last x87 instruction, the mask of MXCSR.
        let keep = |fpu: &[u8; 512]| -> [u8; 32] { std::array::from_fn(|i| fpu[i]) };
        let head = keep(&s.fpu.0);
        // FXRSTOR faults on a bit that MXCSR doesn't have.
        s.fpu.0[26..28].fill(0);

        fault::ready_thread();
        self.serialize();
        let running = Running { at, trap: Cell::new(-1) };
        RUNNING.with(|r| {
            // The handler runs on this thread, so the compiler is all that has to keep the order.
            r.store((&raw const running).cast_mut(), Ordering::Relaxed);
            compiler_fence(Ordering::SeqCst);
            // SAFETY: the stub is one instruction that `Stub::is` checked, and `ret`. It reads and writes the FPU state, RAX, RCX,
            // RDX and the flags, which the assembly around it loads and stores, and up to 16 bytes at RDI, `frame.memory`. The
            // image is 512 bytes, aligned at 16 by `Fpu`, with a valid MXCSR. The assembly keeps what the ABI asks.
            unsafe { simee_x86run_vector(&mut frame, s.fpu.0.as_mut_ptr(), at) };
            compiler_fence(Ordering::SeqCst);
            r.store(std::ptr::null_mut(), Ordering::Relaxed);
        });

        s.fpu.0[5..24].copy_from_slice(&head[5..24]);
        s.fpu.0[28..32].copy_from_slice(&head[28..32]);
        if running.trap.get() >= 0 {
            return Err(fault::exception(running.trap.get() as u64, s));
        }
        if let Some(memory) = memory {
            let len = memory.len();
            memory.copy_from_slice(&frame.memory[..len]);
        }
        if matches!(insn.op(), Op::Pcmpestri | Op::Pcmpestri64 | Op::Pcmpistri) {
            s.gpr[1] = frame.rcx & 0xffff_ffff;
        }
        // A general register that is the destination; 32 bits clear the rest (SDM volume 1, 3.4.1.1).
        if let (Some(r), Some(Operand::Reg(to))) = (general, insn.operand(0))
            && r == to
        {
            s.gpr[r.number()] = if r.size() == 8 { frame.rax } else { frame.rax & 0xffff_ffff };
        }
        let flags = insn.flags();
        if flags.written | flags.cleared | flags.set | flags.undefined != 0 {
            s.rflags = s.rflags & !rflags::ARITHMETIC | frame.rflags & rflags::ARITHMETIC;
        }
        Ok(())
    }

    /// A stub is written through another address than it runs from, so a serializing instruction has to come between (SDM volume 3A,
    /// 11.1.3), on the CPU that runs it. After this comes no lock and no system call before the stub: see `CodeMemory::entering`.
    fn serialize(&mut self) {
        if self.serialized.is_none() || sys::cpu_number() != self.serialized {
            sys::serialize();
            // Only now: see `CodeMemory::entering`.
            self.serialized = sys::cpu_number();
        }
    }

    /// The address of the stub for `insn`, and the general register that is EAX in it.
    fn stub(&mut self, insn: &Insn) -> (usize, Option<Reg>) {
        let stub = Stub::new(insn);
        if let Some(&(at, form)) = self.stubs.get(&stub.bytes) {
            assert!(form == insn.form(), "{:?} has {form:?}'s stub", insn.form());
            return (self.code.address(at), stub.general);
        }
        assert!(stub.is(insn, &self.offered), "no stub for {:?}", insn.form());
        if self.next + STUB as u32 > ROOM {
            self.stubs.clear();
            self.next = 0;
        }
        let at = self.next;
        self.next += STUB as u32;
        self.code.write(at, &stub.bytes);
        self.serialized = None;
        self.stubs.insert(stub.bytes, (at, insn.form()));
        (self.code.address(at), stub.general)
    }
}

/// The code for one instruction.
struct Stub {
    /// The instruction, `ret`, and zeros.
    bytes: [u8; STUB],
    len: usize,
    general: Option<Reg>,
}

impl Stub {
    fn new(insn: &Insn) -> Stub {
        let (rex, code) = insn.opcode();
        // The ModR/M byte follows the opcode, of one byte for x87, else 0F and one more, or two after 38 and 3A.
        let at = match code {
            [0x0f, 0x38 | 0x3a, ..] => 3,
            [0x0f, ..] => 2,
            _ => 1,
        };
        let (opcode, modrm) = (&code[..at], code[at]);
        let general = insn.operands().find_map(|o| match o {
            Operand::Reg(r) if r.is_gpr() => Some(r),
            _ => None,
        });
        const W: u8 = 8;
        const R: u8 = 4;
        const B: u8 = 1;
        let (mut rex, mut modrm) = if insn.mem().is_some() {
            (rex & (W | R), modrm & 0x38 | 7)
        } else {
            // The third bit extends an index register, and there is none.
            (rex & (W | R | B), modrm)
        };
        // The general register is in the r/m field of these when it isn't memory, and in the reg field of the others.
        if general.is_some() {
            let in_rm = matches!(opcode, [0x0f, 0x2a | 0x6e | 0x7e | 0xc4] | [0x0f, 0x3a, 0x14..=0x17 | 0x20 | 0x22]);
            (rex, modrm) = if in_rm { (rex & !B, modrm & !7) } else { (rex & !R, modrm & !0x38) };
        }
        let mut bytes = [0; STUB];
        let mut len = 0;
        let mut push = |b: u8| {
            bytes[len] = b;
            len += 1;
        };
        // Of the prefixes only the ones that choose the instruction. x87 has none.
        if opcode[0] == 0x0f {
            let prefixes = insn.bytes().iter().take(insn.len() - code.len());
            prefixes.filter(|b| matches!(b, 0x66 | 0xf2 | 0xf3)).for_each(|b| push(*b));
            if rex != 0 {
                push(0x40 | rex);
            }
        }
        opcode.iter().for_each(|b| push(*b));
        push(modrm);
        if insn.operands().any(|o| matches!(o, Operand::Imm(_))) {
            push(code[code.len() - 1]);
        }
        bytes[len] = RET;
        Stub { bytes, len, general }
    }

    /// Whether this is `insn` with its operands where [`Vector::run`] puts them, and can't do anything else.
    ///
    /// An instruction that isn't offered isn't one: the host may not have it.
    fn is(&self, insn: &Insn, offered: &Model) -> bool {
        let Ok(own) = decode(offered, Mode::Bits64, &self.bytes[..self.len], 0) else { return false };
        let same = |(own, guest): (Operand, Operand)| match (own, guest) {
            (Operand::Reg(a), Operand::Reg(b)) if b.is_gpr() => a.is_gpr() && a.number() == 0 && a.size() == b.size() && b.size() >= 4,
            (Operand::Reg(a), Operand::Reg(b)) => a == b && (a.is_xmm() || a.is_mm() || a.is_st()),
            (Operand::Mem(a), Operand::Mem(b)) => {
                (a.base, a.index, a.disp, a.addr_size, a.seg) == (Some(Reg::RDI), None, 0, 8, Reg::DS)
                    && a.size == b.size
                    && (1..=16).contains(&a.size)
            }
            (Operand::Imm(a), Operand::Imm(b)) => a == b,
            _ => false,
        };
        let x87 = matches!(self.bytes[0], 0xd8..=0xdf);
        // cvtsd2si eax, [rdi] has neither.
        let simd = own.operands().any(|o| matches!(o, Operand::Reg(r) if r.is_xmm() || r.is_mm()))
            || matches!(own.op(), Op::Cvtss2si | Op::Cvttss2si | Op::Cvtsd2si | Op::Cvttsd2si);
        (x87 || simd)
            && own.form() == insn.form()
            && own.len() == self.len
            && own.flow() == Flow::Next
            && !own.privileged()
            && own.operands().count() == insn.operands().count()
            && own.operands().zip(insn.operands()).all(same)
    }
}

/// For the signal handler: whether a stub raised this SSE exception. It then goes on after the stub.
pub(crate) fn claim(signal: c_int, regs: &mut [i64; 23]) -> bool {
    let running = RUNNING.with(|r| r.load(Ordering::Relaxed));
    // SAFETY: `run` stored a pointer to its own local, which lives until it clears this, on this same thread.
    let Some(running) = (unsafe { running.as_ref() }) else { return false };
    let raised = signal == libc::SIGFPE && regs[libc::REG_RIP as usize] as usize == running.at;
    if raised {
        running.trap.set(regs[libc::REG_TRAPNO as usize]);
        regs[libc::REG_RIP as usize] = (&raw const simee_x86run_vector_ret).addr() as i64;
    }
    raised
}
