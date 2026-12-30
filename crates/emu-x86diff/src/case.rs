//! A case: a CPU's state and the instructions it starts at. As text it is one line that says only what
//! differs from [`Case::new`], so that it can be pasted into a test.

use std::fmt::{self, Display, Write as _};
use std::str::FromStr;

use emu_x86cpu::{Activity, Blocked, CpuState, Fpu, Msrs, Segment, cr0, cr4, efer, msr, rflags};
use emu_x86dec::{Insn, Mode, decode};

use crate::forms::offered;
use crate::layout::{self, selector};

/// The most instructions in a case.
pub const MAX_INSTRUCTIONS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Case {
    /// 64-bit code, or 32- or 16-bit code in compatibility mode.
    pub mode: Mode,
    /// CPL 0, not 3.
    pub kernel: bool,
    /// Where the code is, and where it is entered.
    pub at: u64,
    pub code: Vec<u8>,
    /// In encoding order. Compatibility mode has the lower half of the first eight.
    pub gpr: [u64; 16],
    pub rflags: u64,
    /// ds, es, fs and gs.
    pub data: [u16; 4],
    /// Loaded after the selectors, so they are the segments' bases in every mode.
    pub fs_base: u64,
    pub gs_base: u64,
    pub fpu: Fpu,
    /// Bytes to put in memory over what the pages hold, in order.
    pub memory: Vec<(u64, Vec<u8>)>,
}

/// Where code is when nothing says otherwise: more than a rel8 away from the first page's ends.
pub const CODE: u64 = 0x1400;
/// RSP: in the middle of a data page.
pub const STACK: u64 = 0x4800;
/// Interrupts on, and the bit that is always 1.
const FLAGS: u64 = rflags::IF | rflags::ONE;

/// What `finit` and a reset of MXCSR leave (SDM 1 table 8-1, 10.2.3).
pub fn fpu_default() -> Fpu {
    let mut image = [0; 512];
    image[..2].copy_from_slice(&0x37fu16.to_le_bytes());
    image[MXCSR..MXCSR + 4].copy_from_slice(&0x1f80u32.to_le_bytes());
    Fpu(image)
}

/// Offsets in an FXSAVE64 image (SDM 2A, FXSAVE).
pub const FCW: usize = 0;
pub const FSW: usize = 2;
pub const FTW: usize = 4;
pub const MXCSR: usize = 24;
pub const ST: usize = 32;
pub const XMM: usize = 160;

/// The registers' names in encoding order.
pub const NAMES: [&str; 16] =
    ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];
const DATA_NAMES: [&str; 4] = ["ds", "es", "fs", "gs"];

/// The MSRs system calls use. The entry points hold `int3`.
pub fn msrs() -> Msrs {
    Msrs {
        efer: efer::SCE | efer::LME | efer::LMA | efer::NXE,
        star: u64::from(selector::KERNEL_64) << 32 | u64::from(selector::USER_32) << 48,
        lstar: 0x1100,
        cstar: 0x1140,
        sfmask: rflags::TF | rflags::IF | rflags::DF | rflags::AC,
        kernel_gs_base: 0x5100,
        sysenter_cs: selector::KERNEL_64.into(),
        sysenter_esp: 0x5800,
        sysenter_eip: 0x1180,
        pat: msr::PAT_RESET,
        ..Msrs::default()
    }
}

/// CR0 and CR4 of every case: protection and alignment checks on, SSE on, SMEP and SMAP off.
pub const CR0: u64 = cr0::PE | cr0::MP | cr0::ET | cr0::NE | cr0::WP | cr0::AM | cr0::PG;
pub const CR4: u64 = cr4::DE | cr4::PAE | cr4::OSFXSR | cr4::OSXMMEXCPT | cr4::FSGSBASE;

impl Case {
    pub fn new(mode: Mode, kernel: bool) -> Case {
        let mut gpr = [0; 16];
        gpr[4] = STACK;
        let data = [if kernel { selector::KERNEL_DATA } else { selector::USER_DATA }; 4];
        Case {
            mode,
            kernel,
            at: CODE,
            code: Vec::new(),
            gpr,
            rflags: FLAGS,
            data,
            fs_base: 0,
            gs_base: 0,
            fpu: fpu_default(),
            memory: Vec::new(),
        }
    }

    pub fn code_selector(&self) -> u16 {
        match (self.mode, self.kernel) {
            (Mode::Bits64, true) => selector::KERNEL_64,
            (Mode::Bits64, false) => selector::USER_64,
            (Mode::Bits32, true) => selector::KERNEL_32,
            (Mode::Bits32, false) => selector::USER_32,
            (Mode::Bits16, true) => selector::KERNEL_16,
            (Mode::Bits16, false) => selector::USER_16,
        }
    }

    pub fn stack_selector(&self) -> u16 {
        match (self.mode, self.kernel) {
            (Mode::Bits16, true) => selector::KERNEL_STACK_16,
            (Mode::Bits16, false) => selector::USER_STACK_16,
            (_, true) => selector::KERNEL_DATA,
            (_, false) => selector::USER_DATA,
        }
    }

    /// The whole CPU, in `slot`'s address space.
    pub fn state(&self, slot: u64) -> CpuState {
        let [ds, es, fs, gs] = self.data.map(layout::segment);
        let seg = [
            es,
            layout::segment(self.code_selector()),
            layout::segment(self.stack_selector()),
            ds,
            Segment { base: self.fs_base, ..fs },
            Segment { base: self.gs_base, ..gs },
        ];
        CpuState {
            gpr: self.gpr,
            rip: self.at,
            rflags: self.rflags,
            fpu: self.fpu.clone(),
            seg,
            ldt: Segment { attrs: 0x82, limit: 0xffff, ..Segment::default() },
            tr: layout::tr(),
            gdt: layout::gdtr(),
            idt: layout::idtr(),
            cr0: CR0,
            cr2: 0,
            cr3: layout::cr3(slot),
            cr4: CR4,
            dr: [0, 0, 0, 0, 0, 0, 0xffff_0ff0, 0x400],
            msr: msrs(),
            blocked: Blocked::default(),
            activity: Activity::Running,
        }
    }

    /// The instructions in order, as the guest's CPU model decodes them; it ends at bytes that are none.
    pub fn instructions(&self) -> Vec<Insn> {
        self.instructions_from(0)
    }

    /// The same from the byte `at` on, which may be inside one of them.
    pub fn instructions_from(&self, mut at: usize) -> Vec<Insn> {
        let mut out = Vec::new();
        while at < self.code.len() {
            // Past the end is `int3`, as in memory: an incomplete instruction goes on into it.
            let mut bytes = [layout::FILL; 15];
            let rest = &self.code[at..];
            let len = rest.len().min(15);
            bytes[..len].copy_from_slice(&rest[..len]);
            let Ok(insn) = decode(&offered(), self.mode, &bytes, self.at + at as u64) else { break };
            at += insn.len();
            out.push(insn);
        }
        out
    }

    /// What a page holds at `at` before the case runs; `None` where there is none.
    pub fn byte(&self, at: u64) -> Option<u8> {
        let at = layout::home(at);
        let code = (0..self.code.len()).find(|&n| layout::home(self.at.wrapping_add(n as u64)) == at);
        if let Some(n) = code.filter(|_| layout::Page::at(at).is_some_and(|(_, p)| p.rights == layout::Rights::Code)) {
            return Some(self.code[n]);
        }
        let brought = self.memory.iter().rev().find_map(|(from, bytes)| {
            let is_here = |n: usize| layout::home(from.wrapping_add(n as u64)) == at;
            (0..bytes.len()).rev().find(|&n| is_here(n)).map(|n| bytes[n])
        });
        brought.or_else(|| layout::Page::at(at).map(|(n, page)| page.initial(n)[(at - page.linear) as usize]))
    }

    /// The address after the last byte of code.
    pub fn end(&self) -> u64 {
        self.at + self.code.len() as u64
    }

    /// The XMM register's 16 bytes.
    pub fn xmm_mut(&mut self, n: usize) -> &mut [u8] {
        &mut self.fpu.0[XMM + 16 * n..][..16]
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(2 * bytes.len()), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn unhex(text: &str) -> Result<Vec<u8>, String> {
    let digits: Vec<u32> = text.chars().map(|c| c.to_digit(16)).collect::<Option<_>>().ok_or_else(|| format!("not hex: {text}"))?;
    if !digits.len().is_multiple_of(2) {
        return Err(format!("half a byte: {text}"));
    }
    Ok(digits.as_chunks::<2>().0.iter().map(|d| (d[0] << 4 | d[1]) as u8).collect())
}

/// The parts of the FXSAVE image that are registers, with their names and lengths.
fn fpu_fields() -> Vec<(String, usize, usize)> {
    let mut fields = vec![("fcw".into(), FCW, 2), ("fsw".into(), FSW, 2), ("ftw".into(), FTW, 1), ("mxcsr".into(), MXCSR, 4)];
    fields.extend((0..8).map(|n| (format!("st{n}"), ST + 16 * n, 10)));
    fields.extend((0..16).map(|n| (format!("xmm{n}"), XMM + 16 * n, 16)));
    fields
}

/// `64 user code=4801c8 rax=1`: the mode and ring, then `name=value` for each part that isn't as in
/// [`Case::new`]. Numbers are hex; bytes (`code`, `mem`, the x87 and SSE registers) are in memory order.
impl Display for Case {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let plain = Case::new(self.mode, self.kernel);
        write!(f, "{} {}", self.mode.bits(), if self.kernel { "kernel" } else { "user" })?;
        if self.at != plain.at {
            write!(f, " at={:x}", self.at)?;
        }
        write!(f, " code={}", hex(&self.code))?;
        for (n, name) in NAMES.iter().enumerate().filter(|&(n, _)| self.gpr[n] != plain.gpr[n]) {
            write!(f, " {name}={:x}", self.gpr[n])?;
        }
        if self.rflags != plain.rflags {
            write!(f, " flags={:x}", self.rflags)?;
        }
        for (n, name) in DATA_NAMES.iter().enumerate().filter(|&(n, _)| self.data[n] != plain.data[n]) {
            write!(f, " {name}={:x}", self.data[n])?;
        }
        for (name, value) in [("fsbase", self.fs_base), ("gsbase", self.gs_base)] {
            if value != 0 {
                write!(f, " {name}={value:x}")?;
            }
        }
        for (name, at, len) in fpu_fields() {
            if self.fpu.0[at..at + len] != plain.fpu.0[at..at + len] {
                write!(f, " {name}={}", hex(&self.fpu.0[at..at + len]))?;
            }
        }
        for (at, bytes) in &self.memory {
            write!(f, " mem={at:x}:{}", hex(bytes))?;
        }
        Ok(())
    }
}

impl FromStr for Case {
    type Err = String;

    fn from_str(text: &str) -> Result<Case, String> {
        let mut words = text.split_whitespace();
        let mode = match words.next() {
            Some("64") => Mode::Bits64,
            Some("32") => Mode::Bits32,
            Some("16") => Mode::Bits16,
            other => return Err(format!("not a mode: {other:?}")),
        };
        let kernel = match words.next() {
            Some("kernel") => true,
            Some("user") => false,
            other => return Err(format!("not a ring: {other:?}")),
        };
        let mut case = Case::new(mode, kernel);
        let fields = fpu_fields();
        for word in words {
            let (name, value) = word.split_once('=').ok_or_else(|| format!("no value: {word}"))?;
            let number = || u64::from_str_radix(value, 16).map_err(|e| format!("{word}: {e}"));
            if let Some(n) = NAMES.iter().position(|&x| x == name) {
                case.gpr[n] = number()?;
            } else if let Some(n) = DATA_NAMES.iter().position(|&x| x == name) {
                case.data[n] = number()? as u16;
            } else if let Some((_, at, len)) = fields.iter().find(|(x, ..)| x == name) {
                let bytes = unhex(value)?;
                if bytes.len() != *len {
                    return Err(format!("{word}: not {len} bytes"));
                }
                case.fpu.0[*at..at + len].copy_from_slice(&bytes);
            } else {
                match name {
                    "at" => case.at = number()?,
                    "code" => case.code = unhex(value)?,
                    "flags" => case.rflags = number()?,
                    "fsbase" => case.fs_base = number()?,
                    "gsbase" => case.gs_base = number()?,
                    "mem" => {
                        let (at, bytes) = value.split_once(':').ok_or_else(|| format!("no address: {word}"))?;
                        case.memory.push((u64::from_str_radix(at, 16).map_err(|e| format!("{word}: {e}"))?, unhex(bytes)?));
                    }
                    _ => return Err(format!("no such part: {name}")),
                }
            }
        }
        Ok(case)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_case_is_the_same_after_its_text() {
        let mut case = Case::new(Mode::Bits32, true);
        case.code = vec![0x01, 0xc8];
        assert_eq!(case.to_string(), "32 kernel code=01c8");
        case.at = 0x1ffe;
        case.gpr[0] = u64::MAX;
        case.gpr[4] = 0;
        case.rflags = 0xad7;
        case.data[1] = selector::USER_SMALL;
        case.gs_base = 0x4000;
        case.xmm_mut(3).fill(0xa5);
        case.fpu.0[ST + 16] = 7;
        case.memory = vec![(0x4000, vec![1, 2]), (0x5000, vec![3])];
        let text = case.to_string();
        assert_eq!(text.parse(), Ok(case), "{text}");
        for wrong in ["", "64", "64 user rax", "64 user rax=x", "64 user code=123", "64 user xmm0=12", "64 user what=1"] {
            assert!(wrong.parse::<Case>().is_err(), "{wrong}");
        }
    }

    #[test]
    fn the_state_is_in_the_mode_it_says() {
        for (mode, long, big) in [(Mode::Bits64, true, false), (Mode::Bits32, false, true), (Mode::Bits16, false, false)] {
            for kernel in [true, false] {
                let state = Case::new(mode, kernel).state(layout::slot(0));
                assert_eq!(state.cpl(), if kernel { 0 } else { 3 });
                assert_eq!((state.is_64bit(), state.seg[1].big()), (long, big));
            }
        }
    }
}
