//! Floating point and Advanced SIMD, vector loads and stores among them, on the host's CPU and on
//! the interpreter from the same state: V0 to V31, X0 to X7, `FPCR`, `FPSR`, NZCV and memory.
//! Every bit has to match.
//!
//! The words aren't written by hand. Random words that decode are grouped by operation, shape and
//! size; each group then runs with its operand bits and the registers random, floating point values
//! at the edges often. A form whose feature the host lacks is left out and named (SM3 and SM4 on
//! Apple's CPUs; `emu-a64interp` tests those against their standards).
//!
//! `A64DIFF_ROUNDS` sets the runs for each group (default 200), `A64DIFF_SEED` the start.
#![cfg(all(target_arch = "aarch64", target_os = "macos"))]
#![allow(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};

use emu_a64dec::{Addr, Args, Feature, Insn, Op, decode};
use emu_a64interp::{CpuState, Env, Mmu, Step, step};

unsafe extern "C" {
    fn mmap(at: *mut c_void, len: usize, protection: c_int, flags: c_int, file: c_int, offset: i64) -> *mut c_void;
    fn pthread_jit_write_protect_np(enabled: c_int);
    fn sys_icache_invalidate(start: *mut c_void, len: usize);
    fn sigaction(signal: c_int, action: *const Action, old: *mut Action) -> c_int;
    fn sysctlbyname(name: *const c_char, old: *mut c_void, len: *mut usize, new: *mut c_void, new_len: usize) -> c_int;
}

const MEMORY: usize = 0x4_0000;
/// Where X1, the base of every load and store, points into the memory.
const BASE: usize = 0x2_0000;

#[derive(Clone)]
#[repr(C)]
struct Registers {
    v: [u128; 32],
    x: [u64; 8],
    fpcr: u64,
    fpsr: u64,
    nzcv: u64,
}

/// `struct sigaction`.
#[repr(C)]
struct Action {
    handler: extern "C" fn(c_int, *mut c_void, *mut u8),
    mask: u32,
    flags: c_int,
}

/// Set when the host took the instruction as undefined.
static UNDEFINED: AtomicBool = AtomicBool::new(false);

/// Steps over an instruction the host doesn't have, to the `RET` after it.
extern "C" fn skip(_: c_int, _: *mut c_void, context: *mut u8) {
    UNDEFINED.store(true, Ordering::SeqCst);
    // SAFETY: the kernel hands a `ucontext_t`: its `uc_mcontext` pointer is at byte 48, and the
    // saved PC at byte 272 of what that points to.
    unsafe {
        let machine = context.add(48).cast::<*mut u8>().read();
        let pc = machine.add(272).cast::<u64>();
        pc.write(pc.read() + 4);
    }
}

fn catch_undefined() {
    // SIGILL with SA_SIGINFO.
    let action = Action { handler: skip, mask: 0, flags: 0x40 };
    // SAFETY: the handler only stores a flag and moves the saved PC, and only `Code::run` makes
    // this process execute a word the CPU may not have.
    assert_eq!(unsafe { sigaction(4, &action, std::ptr::null_mut()) }, 0);
}

/// A page that holds one instruction and a `RET`.
struct Code(*mut u32);

impl Code {
    fn new() -> Code {
        // SAFETY: a new anonymous mapping (read, write and execute; private, anonymous, JIT).
        let page = unsafe { mmap(std::ptr::null_mut(), 0x4000, 7, 0x2 | 0x1000 | 0x800, -1, 0) };
        assert!(page as isize > 0, "mmap of a JIT page");
        Code(page.cast())
    }

    fn set(&mut self, word: u32) {
        // SAFETY: the page is this thread's JIT mapping, writable between the two calls, and
        // holds at least two words; the cache is made coherent before it runs.
        unsafe {
            pthread_jit_write_protect_np(0);
            self.0.write_volatile(word);
            self.0.add(1).write_volatile(0xd65f_03c0); // ret
            pthread_jit_write_protect_np(1);
            sys_icache_invalidate(self.0.cast(), 8);
        }
    }

    /// Runs the instruction on the host.
    fn run(&self, r: &mut Registers) {
        let (fpsr, nzcv): (u64, u64);
        // SAFETY: the page holds one data processing instruction or one load or store whose base
        // and offset registers the caller has pointed well inside its buffer, then `ret`. Every
        // register such an instruction can write here is an output or a clobber, and `FPCR` is put
        // back before the block ends.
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
                "blr x10",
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
                fpsr_out = lateout(reg) fpsr,
                nzcv_out = lateout(reg) nzcv,
                in("x9") r.v.as_mut_ptr(),
                in("x10") self.0,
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
    }
}

const TABLE: u64 = 0x20_0000;
const DATA: u64 = 0x10_0000;

/// The word at address 0, the memory at `DATA`, and a translation table that maps the first
/// gigabyte to itself as Normal memory, so that unaligned accesses are allowed.
struct Guest {
    word: u32,
    memory: Vec<u8>,
}

impl Guest {
    fn range(&self, address: u64, len: usize) -> Option<std::ops::Range<usize>> {
        let start = usize::try_from(address.checked_sub(DATA)?).ok()?;
        (start + len <= self.memory.len()).then(|| start..start + len)
    }
}

impl Env for Guest {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        if address == 0 && into.len() == 4 {
            into.copy_from_slice(&self.word.to_le_bytes());
        } else if address == TABLE && into.len() == 8 {
            // A block: valid, the access flag, attribute 0.
            into.copy_from_slice(&0x401u64.to_le_bytes());
        } else if let Some(range) = self.range(address, into.len()) {
            into.copy_from_slice(&self.memory[range]);
        } else {
            return false;
        }
        true
    }
    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        let Some(range) = self.range(address, from.len()) else { return false };
        self.memory[range].copy_from_slice(from);
        true
    }
    fn compare_exchange(&mut self, _: u64, _: u8, _: u128, _: u128) -> Option<bool> {
        None
    }
    fn read_register(&mut self, _: u16) -> Option<u64> {
        None
    }
    fn write_register(&mut self, _: u16, _: u64) -> bool {
        false
    }
}

fn interpret(cpu: &mut CpuState, mmu: &mut Mmu, guest: &mut Guest, r: &mut Registers) -> Step {
    cpu.pc = 0;
    cpu.x[..8].copy_from_slice(&r.x);
    cpu.fp.v = r.v;
    cpu.fp.fpcr = r.fpcr;
    cpu.fp.fpsr = r.fpsr;
    cpu.pstate.nzcv = (r.nzcv >> 28) as u8;
    let ran = step(cpu, mmu, guest);
    r.x.copy_from_slice(&cpu.x[..8]);
    r.v = cpu.fp.v;
    r.fpsr = cpu.fp.fpsr;
    r.nzcv = u64::from(cpu.pstate.nzcv) << 28;
    ran
}

/// SplitMix64.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }

    /// A floating point number of `bits` bits, or an integer: the edges often.
    fn element(&mut self, bits: u32) -> u64 {
        let (exponent, fraction): (u32, u32) = match bits {
            16 => (5, 10),
            32 => (8, 23),
            _ => (11, 52),
        };
        let ones = u64::MAX >> (64 - bits);
        let max = (1u64 << exponent) - 1;
        let bias = max >> 1;
        let sign = self.below(2) << (bits - 1);
        let mantissa = match self.below(6) {
            0 => 0,
            1 => 1,
            2 => (1 << fraction) - 1,
            3 => 1 << (fraction - 1),
            // Few bits set: exact results and ties.
            4 => (self.next() & self.next() & self.next()) & ((1 << fraction) - 1),
            _ => self.next() & ((1 << fraction) - 1),
        };
        let e = match self.below(12) {
            0 => 0,
            1 => max,
            2 => 1,
            3 => max - 1,
            4 => bias,
            // Around the integer widths and the precisions.
            5 => (bias + [7, 8, 15, 16, 23, 24, 31, 32, 52, 53, 63, 64][self.below(12) as usize]).min(max - 1),
            6 => bias.saturating_sub(self.below(8)),
            // Where products and quotients leave the range.
            7 => (bias / 2 + self.below(9)).saturating_sub(4),
            8 => (bias + bias / 2 + self.below(9)).saturating_sub(4).min(max),
            9 => self.below(u64::from(fraction) + 4).min(max),
            _ => self.below(max + 1),
        };
        match self.below(8) {
            0 => self.next() & ones,
            1 => [0, 1, ones, 1 << (bits - 1), ones >> 1, (bits - 1) as u64, bits as u64][self.below(7) as usize],
            _ => sign | (e << fraction) | mantissa,
        }
    }

    fn registers(&mut self, bits: Option<u32>) -> Registers {
        let mut v = [0; 32];
        for r in &mut v {
            let width = match bits {
                Some(bits) if self.below(8) != 0 => bits,
                _ => [16, 32, 64][self.below(3) as usize],
            };
            let mut out = 0u128;
            for i in 0..128 / width {
                out |= u128::from(self.element(width)) << (i * width);
            }
            *r = out;
        }
        // Equal and opposite operands, for cancellation and comparisons.
        for _ in 0..4 {
            let (to, from) = (self.below(32) as usize, self.below(32) as usize);
            let flip = if self.below(2) == 0 { 0 } else { 0x8000_0000_0000_0000_8000_0000_0000_0000u128 };
            v[to] = v[from] ^ flip ^ u128::from(self.below(3));
        }
        let fpcr = match self.below(4) {
            0 => 0,
            // AHP, DN, FZ, RMode and FZ16.
            _ => self.next() & 0x07c8_0000,
        };
        let fpsr = if self.below(4) == 0 { self.next() & 0x0800_009f } else { 0 };
        let x = core::array::from_fn(|_| match self.below(4) {
            0 => self.element(32),
            1 => self.element(16),
            _ => self.element(64),
        });
        Registers { v, x, fpcr, fpsr, nzcv: self.below(16) << 28 }
    }
}

/// Which optional features the host has.
fn host_has(feature: Feature) -> bool {
    let name: &CStr = match feature {
        Feature::Simd => return true,
        Feature::Fp16 => c"hw.optional.arm.FEAT_FP16",
        Feature::Aes => c"hw.optional.arm.FEAT_AES",
        Feature::Pmull => c"hw.optional.arm.FEAT_PMULL",
        Feature::Sha1 => c"hw.optional.arm.FEAT_SHA1",
        Feature::Sha256 => c"hw.optional.arm.FEAT_SHA256",
        Feature::Sha512 => c"hw.optional.arm.FEAT_SHA512",
        Feature::Sha3 => c"hw.optional.arm.FEAT_SHA3",
        Feature::Rdm => c"hw.optional.arm.FEAT_RDM",
        Feature::DotProd => c"hw.optional.arm.FEAT_DotProd",
        Feature::Fhm => c"hw.optional.arm.FEAT_FHM",
        Feature::Fcma => c"hw.optional.arm.FEAT_FCMA",
        Feature::Jscvt => c"hw.optional.arm.FEAT_JSCVT",
        Feature::Frintts => c"hw.optional.arm.FEAT_FRINTTS",
        Feature::I8mm => c"hw.optional.arm.FEAT_I8MM",
        Feature::Bf16 => c"hw.optional.arm.FEAT_BF16",
        _ => return false,
    };
    let mut value = 0u32;
    let mut len = size_of::<u32>();
    // SAFETY: the name is a C string and `value` has room for the `len` bytes asked for.
    let status = unsafe { sysctlbyname(name.as_ptr(), (&raw mut value).cast(), &mut len, std::ptr::null_mut(), 0) };
    status == 0 && value != 0
}

/// Whether this comparison is about the instruction: it uses the V registers, and needs no address
/// from the PC.
fn compared(insn: &Insn) -> bool {
    let feature = insn.feature();
    let vector = !matches!(
        feature,
        Feature::Base
            | Feature::Crc32
            | Feature::Lse
            | Feature::Lrcpc
            | Feature::Lrcpc2
            | Feature::Sb
            | Feature::Lor
            | Feature::PAuth
            | Feature::FlagM
            | Feature::FlagM2
    );
    vector && !matches!(insn.args, Args::Mem { addr: Addr::Literal { .. }, .. })
}

fn memory(insn: &Insn) -> bool {
    matches!(insn.args, Args::Mem { .. } | Args::Pair { .. } | Args::Structure { .. })
}

/// The operation, its shape and its sizes: a group of words that differ in operands only.
fn group(insn: &Insn) -> String {
    let shape = match insn.args {
        Args::Mem { size, addr, .. } => format!("mem {size:?} {}", kind(addr)),
        Args::Pair { size, addr, .. } => format!("pair {size:?} {}", kind(addr)),
        Args::Structure { size, q, count, lane, addr, .. } => {
            format!("structure {size:?} {count} q={} lane={} {}", q && lane.is_none(), lane.is_some(), kind(addr))
        }
        Args::Fp { size, .. } => format!("fp {size:?}"),
        Args::FpCompare { size, zero, .. } => format!("compare {size:?} zero={zero}"),
        Args::FpCondCompare { size, .. } => format!("conditional compare {size:?}"),
        Args::FpSelect { size, .. } => format!("select {size:?}"),
        Args::FpConvert { from, to, .. } => format!("{from:?} to {to:?}"),
        Args::FpImm { size, .. } => format!("immediate {size:?}"),
        Args::FpInt { sf, size, fbits, top, .. } => format!("general {size:?} sf={sf} fixed={} top={top}", fbits != 0),
        Args::Lane { size, q, sf, .. } => format!("lane {size:?} q={q} sf={sf}"),
        Args::Vec { size, q, scalar, .. } => format!("vector {size:?} q={q} scalar={scalar}"),
        Args::VecImm { size, q, scalar, .. } => format!("vector imm {size:?} q={q} scalar={scalar}"),
        Args::VecElem { size, q, scalar, .. } => format!("by element {size:?} q={q} scalar={scalar}"),
        _ => String::from("other"),
    };
    format!("{} {shape}", insn.op.name())
}

fn kind(addr: Addr) -> &'static str {
    match addr {
        Addr::Offset { .. } => "offset",
        Addr::Pre { .. } => "pre",
        Addr::Post { .. } => "post",
        Addr::PostReg { .. } => "post register",
        Addr::Index { .. } => "index",
        Addr::Literal { .. } => "literal",
    }
}

/// The word with its general register fields made ones the harness loads (X0 to X7 or ZR; X1 as a
/// base, X2 as an offset).
fn fitted(word: u32) -> Option<u32> {
    let insn = decode(word)?;
    let field = |word: u32, at: u32, n: u32| (word & !(31 << at)) | (n << at);
    let low = |word: u32, at: u32| {
        let n = (word >> at) & 31;
        field(word, at, if n == 31 { 31 } else { n & 7 })
    };
    use Op::*;
    let out = match insn.args {
        Args::FpInt { .. } if matches!(insn.op, Scvtf | Ucvtf | FmovFromGeneral) => low(word, 5),
        Args::FpInt { .. } => low(word, 0),
        Args::Lane { .. } if matches!(insn.op, DupGeneral | InsGeneral) => low(word, 5),
        Args::Lane { .. } if matches!(insn.op, Smov | Umov) => low(word, 0),
        Args::Mem { addr, .. } | Args::Pair { addr, .. } | Args::Structure { addr, .. } => {
            let mut word = field(word, 5, 1);
            if matches!(addr, Addr::Index { .. } | Addr::PostReg { .. }) {
                word = field(word, 16, 2);
            }
            word
        }
        _ => word,
    };
    let again = decode(out)?;
    (group(&again) == group(&insn)).then_some(out)
}

/// The groups, each with one word of it: those of `emu-a64dec`'s corpus of one word per form, and
/// what random words add.
fn groups(random: &mut Random) -> BTreeMap<String, u32> {
    let mut found = BTreeMap::new();
    let mut add = |word: u32| {
        let Some(insn) = decode(word) else { return };
        if !compared(&insn) {
            return;
        }
        if let Some(word) = fitted(word) {
            found.entry(group(&insn)).or_insert(word);
        }
    };
    let corpus = include_str!("../../emu-a64dec/tests/llvm.tsv");
    for line in corpus.lines().filter(|l| !l.starts_with('#')) {
        add(u32::from_str_radix(line.split('\t').next().unwrap_or_default(), 16).expect("a word in hex"));
    }
    for i in 0..4_000_000u32 {
        let raw = random.next() as u32;
        // Data processing has bits 27:25 = 111; loads and stores of vectors 27 and 26, not 25.
        add(if i % 3 == 0 { (raw | 0x0c00_0000) & !0x0200_0000 } else { raw | 0x0e00_0000 });
    }
    found
}

/// A word of the same group with other operands.
fn vary(random: &mut Random, word: u32, name: &str) -> u32 {
    for _ in 0..8 {
        let mut mask = random.next() as u32 & 0x001f_ffff;
        if random.below(2) == 0 {
            // Register fields only.
            mask &= 0x001f_03ff;
        }
        let mut candidate = (word & !mask) | (random.next() as u32 & mask);
        if random.below(8) == 0 {
            // The destination is also a source.
            candidate = (candidate & !31) | ((candidate >> 5) & 31);
        }
        let Some(candidate) = fitted(candidate) else { continue };
        if decode(candidate).is_some_and(|insn| compared(&insn) && group(&insn) == name) {
            return candidate;
        }
    }
    word
}

/// The width of the floating point elements an instruction reads, to give it such values.
fn element_bits(insn: &Insn) -> Option<u32> {
    let size = match insn.args {
        Args::Fp { size, .. } | Args::FpCompare { size, .. } | Args::FpCondCompare { size, .. } | Args::FpSelect { size, .. } => size,
        Args::FpConvert { from, .. } => from,
        Args::FpInt { size, .. } | Args::Vec { size, .. } | Args::VecImm { size, .. } | Args::VecElem { size, .. } => size,
        _ => return None,
    };
    let bits = 8 * size.bytes();
    match insn.op {
        Op::Fcvtn | Op::Fcvtxn => Some(2 * bits),
        Op::Fmlal | Op::Fmlsl | Op::Fmlal2 | Op::Fmlsl2 => Some(16),
        _ if (16..=64).contains(&bits) => Some(bits),
        _ => None,
    }
}

/// The flags CPUs disagree on. `FJCVTZS` of a denormal that `FPCR.FZ` flushes: an M3 Max clears Z
/// (inexact), as the interpreter does; the CPU of GitHub's macOS runners sets it.
fn either(insn: &Insn, before: &Registers) -> u64 {
    let Insn { op: Op::Fjcvtzs, args: Args::FpInt { rn, .. } } = *insn else { return 0 };
    let value = before.v[usize::from(rn)] as u64;
    let denormal = value << 1 != 0 && value << 1 >> 53 == 0;
    if denormal && before.fpcr & (1 << 24) != 0 { 1 << 30 } else { 0 }
}

fn show(before: &Registers, host: &Registers, ours: &Registers, word: u32) -> String {
    let insn = decode(word);
    let mut out = format!("{word:08x} {insn:?}\n  fpcr={:08x} fpsr={:08x} nzcv={:x}\n", before.fpcr, before.fpsr, before.nzcv >> 28);
    let sources = [(word >> 5) & 31, (word >> 16) & 31, (word >> 10) & 31, word & 31];
    for n in sources.iter().collect::<BTreeSet<_>>() {
        out += &format!("  v{n} = {:032x}\n", before.v[*n as usize]);
    }
    for n in 0..32 {
        if host.v[n] != ours.v[n] {
            out += &format!("  v{n}: host {:032x}\n       ours {:032x}\n", host.v[n], ours.v[n]);
        }
    }
    for n in 0..8 {
        if host.x[n] != ours.x[n] {
            out += &format!("  x{n} from {:x}: host {:x}, ours {:x}\n", before.x[n], host.x[n], ours.x[n]);
        }
    }
    if host.fpsr != ours.fpsr {
        out += &format!("  fpsr: host {:08x}, ours {:08x}\n", host.fpsr, ours.fpsr);
    }
    if host.nzcv != ours.nzcv {
        out += &format!("  nzcv: host {:x}, ours {:x}\n", host.nzcv >> 28, ours.nzcv >> 28);
    }
    out
}

fn setting(name: &str, default: u64) -> u64 {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

#[test]
fn floating_point_and_vectors_match_the_host() {
    let mut random = Random(setting("A64DIFF_SEED", 0x6230));
    let rounds = setting("A64DIFF_ROUNDS", 200);
    let groups = groups(&mut random);
    let mut code = Code::new();
    catch_undefined();
    let mut host_memory: Vec<u8> = (0..MEMORY).map(|_| random.next() as u8).collect();
    let mut guest = Guest { word: 0, memory: host_memory.clone() };
    let mut cpu = CpuState::new(0);
    cpu.sys.cpacr = 3 << 20;
    // 4 KiB pages, a 39-bit space from TTBR0, Normal memory.
    cpu.sys.tcr = 25 | (1 << 23);
    cpu.sys.ttbr0 = TABLE;
    cpu.sys.mair = 0xff;
    cpu.sys.sctlr |= 1;
    let mut mmu = Mmu::new();

    let (mut ran, mut failures, mut left_out) = (0u64, Vec::new(), BTreeSet::new());
    for (name, &word) in &groups {
        let insn = decode(word).expect("grouped words decode");
        if !host_has(insn.feature()) {
            left_out.insert(format!("{:?}", insn.feature()));
            continue;
        }
        let loads_or_stores = memory(&insn);
        let rounds = if loads_or_stores { rounds.div_ceil(4) } else { rounds };
        for _ in 0..rounds {
            let word = vary(&mut random, word, name);
            let insn = decode(word).expect("varied words decode");
            code.set(word);
            guest.word = word;
            let mut before = random.registers(element_bits(&insn));
            if loads_or_stores {
                before.x[1] = DATA + BASE as u64 + random.below(64);
                before.x[2] = random.below(256);
            }
            let mut ours = before.clone();
            let outcome = interpret(&mut cpu, &mut mmu, &mut guest, &mut ours);
            let mut host = before.clone();
            if loads_or_stores {
                // The host's X1 points at the same place in its own copy.
                host.x[1] = host_memory.as_mut_ptr() as u64 + (before.x[1] - DATA);
            }
            UNDEFINED.store(false, Ordering::SeqCst);
            code.run(&mut host);
            let undefined = UNDEFINED.load(Ordering::SeqCst);
            if loads_or_stores {
                host.x[1] = DATA + (host.x[1].wrapping_sub(host_memory.as_ptr() as u64));
            }
            ran += 1;
            let memory_differs =
                loads_or_stores && guest.memory[BASE - 0x1_1000..BASE + 0x1_1000] != host_memory[BASE - 0x1_1000..BASE + 0x1_1000];
            // What the host doesn't have, the interpreter must not either.
            if undefined {
                if !matches!(outcome, Step::Exception(e) if e.syndrome >> 26 == 0) {
                    failures.push(format!("{name}: undefined on the host, {outcome:?} here: {word:08x} {insn:?}\n"));
                    guest.memory.copy_from_slice(&host_memory);
                    break;
                }
                continue;
            }
            if outcome != Step::Next
                || host.v != ours.v
                || host.x != ours.x
                || host.fpsr != ours.fpsr
                || host.nzcv & !either(&insn, &before) != ours.nzcv & !either(&insn, &before)
                || memory_differs
            {
                failures.push(format!("{name}: {outcome:?} memory differs: {memory_differs}\n{}", show(&before, &host, &ours, word)));
                guest.memory.copy_from_slice(&host_memory);
                break;
            }
        }
    }
    println!("{} groups, {ran} instructions compared; host lacks {left_out:?}", groups.len());
    assert!(failures.is_empty(), "{} groups differ:\n{}", failures.len(), failures.iter().take(40).cloned().collect::<String>());
    assert!(groups.len() > 2400, "{}", groups.len());
}
