//! Register access: [`Register`] names, [`Value`]s, the segment and table layouts, and the
//! 64-bit entry state ([`LongMode`]) a kernel is started in.
use windows_sys::Win32::System::Hypervisor::{
    WHV_REGISTER_NAME, WHV_REGISTER_VALUE, WHV_X64_SEGMENT_REGISTER, WHV_X64_SEGMENT_REGISTER_0, WHV_X64_TABLE_REGISTER,
    WHvX64RegisterApicBase, WHvX64RegisterCr0, WHvX64RegisterCr2, WHvX64RegisterCr3, WHvX64RegisterCr4, WHvX64RegisterCr8,
    WHvX64RegisterCs, WHvX64RegisterCstar, WHvX64RegisterDeliverabilityNotifications, WHvX64RegisterDs, WHvX64RegisterEfer,
    WHvX64RegisterEs, WHvX64RegisterFs, WHvX64RegisterGdtr, WHvX64RegisterGs, WHvX64RegisterIdtr, WHvX64RegisterKernelGsBase,
    WHvX64RegisterLdtr, WHvX64RegisterLstar, WHvX64RegisterPat, WHvX64RegisterR8, WHvX64RegisterR9, WHvX64RegisterR10, WHvX64RegisterR11,
    WHvX64RegisterR12, WHvX64RegisterR13, WHvX64RegisterR14, WHvX64RegisterR15, WHvX64RegisterRax, WHvX64RegisterRbp, WHvX64RegisterRbx,
    WHvX64RegisterRcx, WHvX64RegisterRdi, WHvX64RegisterRdx, WHvX64RegisterRflags, WHvX64RegisterRip, WHvX64RegisterRsi, WHvX64RegisterRsp,
    WHvX64RegisterSfmask, WHvX64RegisterSs, WHvX64RegisterStar, WHvX64RegisterSysenterCs, WHvX64RegisterSysenterEip,
    WHvX64RegisterSysenterEsp, WHvX64RegisterTr, WHvX64RegisterTsc, WHvX64RegisterTscAux,
};

use crate::{Error, Result, Vcpu};

/// One segment register: a selector, base, limit in bytes, and the descriptor's attribute bits
/// (type 3:0, S 4, DPL 6:5, P 7, AVL 12, L 13, D/B 14, G 15), the layout of
/// `WHV_X64_SEGMENT_REGISTER.Attributes`. Field for field the same as `emu-vmm`'s
/// `x86::boot::Segment`, which converts with a struct literal (this crate doesn't depend on it).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Segment {
    pub selector: u16,
    pub base: u64,
    pub limit: u32,
    pub attrs: u16,
}

/// A descriptor table register (GDTR, IDTR).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Table {
    pub base: u64,
    pub limit: u16,
}

/// A register's value: 64 bits, a segment, or a descriptor table, by the [`Register`]'s kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Value {
    U64(u64),
    Segment(Segment),
    Table(Table),
}

/// The registers this crate reads and writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Register {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
    Rip,
    Rflags,
    Es,
    Cs,
    Ss,
    Ds,
    Fs,
    Gs,
    Ldtr,
    Tr,
    Idtr,
    Gdtr,
    Cr0,
    Cr2,
    Cr3,
    Cr4,
    Cr8,
    Efer,
    ApicBase,
    Pat,
    Tsc,
    TscAux,
    KernelGsBase,
    Star,
    Lstar,
    Cstar,
    Sfmask,
    SysenterCs,
    SysenterEip,
    SysenterEsp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    U64,
    Segment,
    Table,
}

impl Register {
    fn name(self) -> WHV_REGISTER_NAME {
        use Register::*;
        match self {
            Rax => WHvX64RegisterRax,
            Rcx => WHvX64RegisterRcx,
            Rdx => WHvX64RegisterRdx,
            Rbx => WHvX64RegisterRbx,
            Rsp => WHvX64RegisterRsp,
            Rbp => WHvX64RegisterRbp,
            Rsi => WHvX64RegisterRsi,
            Rdi => WHvX64RegisterRdi,
            R8 => WHvX64RegisterR8,
            R9 => WHvX64RegisterR9,
            R10 => WHvX64RegisterR10,
            R11 => WHvX64RegisterR11,
            R12 => WHvX64RegisterR12,
            R13 => WHvX64RegisterR13,
            R14 => WHvX64RegisterR14,
            R15 => WHvX64RegisterR15,
            Rip => WHvX64RegisterRip,
            Rflags => WHvX64RegisterRflags,
            Es => WHvX64RegisterEs,
            Cs => WHvX64RegisterCs,
            Ss => WHvX64RegisterSs,
            Ds => WHvX64RegisterDs,
            Fs => WHvX64RegisterFs,
            Gs => WHvX64RegisterGs,
            Ldtr => WHvX64RegisterLdtr,
            Tr => WHvX64RegisterTr,
            Idtr => WHvX64RegisterIdtr,
            Gdtr => WHvX64RegisterGdtr,
            Cr0 => WHvX64RegisterCr0,
            Cr2 => WHvX64RegisterCr2,
            Cr3 => WHvX64RegisterCr3,
            Cr4 => WHvX64RegisterCr4,
            Cr8 => WHvX64RegisterCr8,
            Efer => WHvX64RegisterEfer,
            ApicBase => WHvX64RegisterApicBase,
            Pat => WHvX64RegisterPat,
            Tsc => WHvX64RegisterTsc,
            TscAux => WHvX64RegisterTscAux,
            KernelGsBase => WHvX64RegisterKernelGsBase,
            Star => WHvX64RegisterStar,
            Lstar => WHvX64RegisterLstar,
            Cstar => WHvX64RegisterCstar,
            Sfmask => WHvX64RegisterSfmask,
            SysenterCs => WHvX64RegisterSysenterCs,
            SysenterEip => WHvX64RegisterSysenterEip,
            SysenterEsp => WHvX64RegisterSysenterEsp,
        }
    }

    fn kind(self) -> Kind {
        use Register::*;
        match self {
            Es | Cs | Ss | Ds | Fs | Gs | Ldtr | Tr => Kind::Segment,
            Idtr | Gdtr => Kind::Table,
            _ => Kind::U64,
        }
    }
}

fn kind_of(v: &Value) -> Kind {
    match v {
        Value::U64(_) => Kind::U64,
        Value::Segment(_) => Kind::Segment,
        Value::Table(_) => Kind::Table,
    }
}

fn to_raw(v: Value) -> WHV_REGISTER_VALUE {
    let mut r = WHV_REGISTER_VALUE::default();
    match v {
        Value::U64(x) => r.Reg64 = x,
        Value::Segment(s) => {
            r.Segment = WHV_X64_SEGMENT_REGISTER {
                Base: s.base,
                Limit: s.limit,
                Selector: s.selector,
                Anonymous: WHV_X64_SEGMENT_REGISTER_0 { Attributes: s.attrs },
            }
        }
        Value::Table(t) => r.Table = WHV_X64_TABLE_REGISTER { Pad: [0; 3], Limit: t.limit, Base: t.base },
    }
    r
}

fn from_raw(kind: Kind, r: &WHV_REGISTER_VALUE) -> Value {
    match kind {
        // SAFETY: the platform filled the register as its kind says: 64 bits.
        Kind::U64 => Value::U64(unsafe { r.Reg64 }),
        Kind::Segment => {
            // SAFETY: a segment register's value is a WHV_X64_SEGMENT_REGISTER.
            let s = unsafe { r.Segment };
            // SAFETY: Attributes is the u16 overlay of the attribute bitfield.
            let attrs = unsafe { s.Anonymous.Attributes };
            Value::Segment(Segment { selector: s.Selector, base: s.Base, limit: s.Limit, attrs })
        }
        Kind::Table => {
            // SAFETY: a table register's value is a WHV_X64_TABLE_REGISTER.
            let t = unsafe { r.Table };
            Value::Table(Table { base: t.Base, limit: t.Limit })
        }
    }
}

/// The general-purpose registers, `rip` and `rflags`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpRegs {
    pub rax: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rbx: u64,
    pub rsp: u64,
    pub rbp: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rip: u64,
    pub rflags: u64,
}

const GP: [Register; 18] = {
    use Register::*;
    [Rax, Rcx, Rdx, Rbx, Rsp, Rbp, Rsi, Rdi, R8, R9, R10, R11, R12, R13, R14, R15, Rip, Rflags]
};

impl GpRegs {
    fn to_array(self) -> [u64; 18] {
        let s = self;
        [s.rax, s.rcx, s.rdx, s.rbx, s.rsp, s.rbp, s.rsi, s.rdi, s.r8, s.r9, s.r10, s.r11, s.r12, s.r13, s.r14, s.r15, s.rip, s.rflags]
    }

    fn from_array(a: [u64; 18]) -> GpRegs {
        let [rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15, rip, rflags] = a;
        GpRegs { rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8, r9, r10, r11, r12, r13, r14, r15, rip, rflags }
    }
}

/// The boot CPU's state at a 64-bit kernel's entry (paging on, long mode active). Every register
/// not named keeps its reset value, except TR and LDTR, which [`Vcpu::set_long_mode`] makes a
/// busy 64-bit TSS and an LDT (base 0, limit 0xffff), the descriptors long-mode entry checks.
///
/// `emu-vmm` fills it from `x86::boot::entry_state`'s `LongModeState`, field for field:
/// `cs`/`ds` through [`Segment`]'s identical layout, and `gdt: Table { base: s.gdt_base,
/// limit: s.gdt_limit }`; `ds` is also loaded into `es`, `ss`, `fs` and `gs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LongMode {
    pub rip: u64,
    pub rsp: u64,
    pub rsi: u64,
    pub rflags: u64,
    pub cr0: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub efer: u64,
    pub cs: Segment,
    pub ds: Segment,
    pub gdt: Table,
}

/// TR and LDTR as the long-mode entry checks want them: a busy 64-bit TSS (type 11) and an LDT
/// (type 2), present.
const TR: Segment = Segment { selector: 0, base: 0, limit: 0xffff, attrs: 0x8b };
const LDTR: Segment = Segment { selector: 0, base: 0, limit: 0xffff, attrs: 0x82 };

impl Vcpu {
    /// Writes each register its value; a value of the wrong kind for its register (a segment for
    /// `Rax`) is [`Error::Invalid`] and writes nothing.
    pub fn set_registers(&mut self, regs: &[(Register, Value)]) -> Result<()> {
        if regs.iter().any(|(r, v)| r.kind() != kind_of(v)) {
            return Err(Error::Invalid("a register value of the wrong kind"));
        }
        let names: Vec<WHV_REGISTER_NAME> = regs.iter().map(|(r, _)| r.name()).collect();
        let values: Vec<WHV_REGISTER_VALUE> = regs.iter().map(|(_, v)| to_raw(*v)).collect();
        self.set_raw(&names, &values)
    }

    /// Reads the registers, in the order named.
    pub fn registers(&self, regs: &[Register]) -> Result<Vec<Value>> {
        let names: Vec<WHV_REGISTER_NAME> = regs.iter().map(|r| r.name()).collect();
        let mut values = vec![WHV_REGISTER_VALUE::default(); regs.len()];
        self.get_raw(&names, &mut values)?;
        Ok(regs.iter().zip(&values).map(|(r, v)| from_raw(r.kind(), v)).collect())
    }

    /// One 64-bit register; a segment or table register is [`Error::Invalid`].
    pub fn get(&self, reg: Register) -> Result<u64> {
        match self.registers(&[reg])?.first() {
            Some(Value::U64(x)) => Ok(*x),
            _ => Err(Error::Invalid("not a 64-bit register")),
        }
    }

    /// Sets one 64-bit register.
    pub fn set(&mut self, reg: Register, value: u64) -> Result<()> {
        self.set_registers(&[(reg, Value::U64(value))])
    }

    pub fn gp_registers(&self) -> Result<GpRegs> {
        let mut a = [0u64; 18];
        for (slot, v) in a.iter_mut().zip(self.registers(&GP)?) {
            if let Value::U64(x) = v {
                *slot = x;
            }
        }
        Ok(GpRegs::from_array(a))
    }

    pub fn set_gp_registers(&mut self, regs: &GpRegs) -> Result<()> {
        let pairs: Vec<(Register, Value)> = GP.iter().zip(regs.to_array()).map(|(r, v)| (*r, Value::U64(v))).collect();
        self.set_registers(&pairs)
    }

    /// Loads the 64-bit entry state in one call.
    pub fn set_long_mode(&mut self, s: &LongMode) -> Result<()> {
        use Register::*;
        let seg = Value::Segment;
        self.set_registers(&[
            (Cr4, Value::U64(s.cr4)),
            (Cr3, Value::U64(s.cr3)),
            (Efer, Value::U64(s.efer)),
            (Cr0, Value::U64(s.cr0)),
            (Gdtr, Value::Table(s.gdt)),
            (Cs, seg(s.cs)),
            (Ds, seg(s.ds)),
            (Es, seg(s.ds)),
            (Ss, seg(s.ds)),
            (Fs, seg(s.ds)),
            (Gs, seg(s.ds)),
            (Tr, seg(TR)),
            (Ldtr, seg(LDTR)),
            (Rflags, Value::U64(s.rflags)),
            (Rsp, Value::U64(s.rsp)),
            (Rsi, Value::U64(s.rsi)),
            (Rip, Value::U64(s.rip)),
        ])
    }

    /// Asks for an [`Exit::InterruptWindow`](crate::Exit::InterruptWindow) as soon as the guest
    /// can take an interrupt (IF set, no interrupt shadow), or stops asking. Only a VMM that
    /// injects interrupts itself needs it: [`Partition::request_interrupt`](crate::Partition::request_interrupt)
    /// waits for the window on its own.
    pub fn request_interrupt_window(&mut self, on: bool) -> Result<()> {
        // WHV_X64_DELIVERABILITY_NOTIFICATIONS_REGISTER: NmiNotification bit 0,
        // InterruptNotification bit 1.
        let mut v = WHV_REGISTER_VALUE::default();
        v.Reg64 = u64::from(on) << 1;
        self.set_raw(&[WHvX64RegisterDeliverabilityNotifications], &[v])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_round_trip_through_the_platforms_layout() {
        let s = Segment { selector: 0x10, base: 0x1234, limit: 0xffff_ffff, attrs: 0xa09b };
        assert_eq!(from_raw(Kind::Segment, &to_raw(Value::Segment(s))), Value::Segment(s));
        let t = Table { base: 0x500, limit: 31 };
        assert_eq!(from_raw(Kind::Table, &to_raw(Value::Table(t))), Value::Table(t));
        assert_eq!(from_raw(Kind::U64, &to_raw(Value::U64(7))), Value::U64(7));
    }

    #[test]
    fn registers_know_their_kind() {
        assert_eq!(Register::Cs.kind(), Kind::Segment);
        assert_eq!(Register::Gdtr.kind(), Kind::Table);
        assert_eq!(Register::Efer.kind(), Kind::U64);
        assert_eq!(GpRegs::from_array(GpRegs { rip: 9, r15: 3, ..Default::default() }.to_array()).rip, 9);
    }
}
