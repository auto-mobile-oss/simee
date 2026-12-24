//! An x86 local APIC (SDM vol. 3A, chapter 11; AMD APM vol. 2, chapter 16) for a CPU whose
//! hypervisor provides none: the software CPU's, and Hypervisor.framework's on Intel Macs. No I/O,
//! no clock, no threads and no dependencies.
//!
//! The caller owns one [`Lapic`] per vCPU and moves what comes out of it:
//!
//! - it brings the timer up to date with [`Lapic::advance`], and wakes for [`Lapic::next_timer`];
//! - a register write returns an [`Effect`]: an EOI for the I/O APIC, or an IPI, which goes to
//!   [`Lapic::accept`] of every local APIC that [`Lapic::is_target`] names (one of them for
//!   lowest-priority delivery, by [`Lapic::arbitration_priority`]);
//! - an I/O APIC entry or an MSI goes to [`Lapic::accept`] of those [`Lapic::is_destination`]
//!   names, its 8-bit destination widened by [`message_destination`];
//! - an [`Event`] is for the CPU itself: NMI, SMI, INIT, a startup IPI, or the 8259's vector;
//! - when the CPU can take an interrupt it asks [`Lapic::pending`] and [`Lapic::acknowledge`].
//!
//! The guest writes every register, so every value here may be anything. Charon and Aeneas translate
//! this crate to Lean, and `verify/` proves, for every state, value and time:
//!
//! - no function panics or overflows, and every loop ends;
//! - [`Lapic::pending`] names exactly the highest requested vector, and only when its class is above
//!   the task priority's and that of everything in service;
//! - [`Lapic::acknowledge`] moves that vector and nothing else, and the [`Lapic::eoi`] after it ends
//!   that vector and nothing else, naming it for the I/O APICs exactly when it was level-triggered
//!   and the broadcast isn't suppressed;
//! - a register access, tick or interrupt never loses a request, never requests a vector below 16 and
//!   never puts one into service;
//! - the timer expires exactly at the time [`Lapic::next_timer`] gives, a one-shot timer once.
//!
//! The model: version 0x14, six LVT entries (no CMCI), EOI-broadcast suppression, x2APIC, and
//! TSC-deadline mode. Level-triggered LINT0 is delivered as level, but its LVT remote IRR bit reads
//! 0 and the caller raises it again after the EOI if the line is still up.
//!
//! Keep it inside the Rust that Aeneas translates (docs/verification.md "Writing a verified
//! crate"): `Debug` is derived for the tests only, as Aeneas has no model of an enum's.
//! `scripts/verify.sh` fails when a change here leaves the Lean model stale.
#![no_std]
// Aeneas has no model of `contains` on a range.
#![allow(clippy::manual_range_contains, reason = "Aeneas translates two comparisons; RangeInclusive::contains is an axiom there")]

pub mod bits;
pub mod ipi;
pub mod regs;
pub mod timer;

pub use ipi::{BROADCAST, Command, Delivery, Ipi, Target, message_destination};
pub use regs::Reg;
pub use timer::{Mode, Time, Timer, Wake};

/// The version register: version 0x14, the highest LVT entry's number (5), and bit 24, EOI-broadcast
/// suppression.
pub const VERSION: u32 = 0x0105_0014;

/// `IA32_APIC_BASE` bits (SDM 11.4.4 and 11.12.1).
pub const BASE_BSP: u64 = 1 << 8;
pub const BASE_X2APIC: u64 = 1 << 10;
pub const BASE_ENABLE: u64 = 1 << 11;
/// Where the registers are at reset.
pub const BASE_ADDRESS: u64 = 0xfee0_0000;
const BASE_RESERVED: u64 = 0x2ff;

/// An LVT entry's mask bit.
pub const LVT_MASKED: u32 = 1 << 16;
const LVT_LEVEL: u32 = 1 << 15;

/// Spurious vector register bits (SDM 11.9).
pub const SVR_ENABLE: u32 = 1 << 8;
pub const SVR_SUPPRESS_EOI: u32 = 1 << 12;

/// Error status register bits (SDM 11.5.3).
pub const ESR_SEND_VECTOR: u32 = 1 << 5;
pub const ESR_RECEIVE_VECTOR: u32 = 1 << 6;
pub const ESR_REGISTER: u32 = 1 << 7;

/// The access raises a general-protection exception.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Fault;

/// How the guest reaches the registers.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Access {
    /// The local APIC is off (`IA32_APIC_BASE` bit 11 clear): the CPU works as if it had none.
    Disabled,
    /// Memory-mapped.
    XApic,
    /// Through MSRs 0x800 to 0x8ff.
    X2Apic,
}

/// What a register write asks of the caller.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Effect {
    None,
    /// Tell the I/O APICs that this level-triggered vector ended.
    Eoi(u8),
    Send(Ipi),
}

/// What an interrupt asks of the CPU at once. Fixed interrupts wait in the IRR instead.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Event {
    None,
    Nmi,
    Smi,
    /// The CPU resets and waits for a startup IPI; call [`Lapic::init`] then.
    Init,
    /// Startup at page `vector`; a CPU not waiting for it ignores it.
    StartUp(u8),
    /// Take the vector from the 8259.
    ExtInt,
}

/// The local interrupt sources besides the timer and errors.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub enum Source {
    Thermal,
    Performance,
    Lint0,
    Lint1,
}

/// The local vector table (SDM 11.5.1).
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Lvt {
    pub timer: u32,
    pub thermal: u32,
    pub performance: u32,
    pub lint0: u32,
    pub lint1: u32,
    pub error: u32,
}

/// One local APIC's state. The fields are public to save and restore it; no function here panics
/// for any value of them.
#[derive(Clone, Copy, PartialEq, Eq)]
#[cfg_attr(test, derive(Debug))]
pub struct Lapic {
    /// The x2APIC ID; its low 8 bits are the xAPIC ID.
    pub id: u32,
    /// `IA32_APIC_BASE`.
    pub base: u64,
    pub tpr: u8,
    /// The xAPIC logical destination register; x2APIC derives its own from the ID.
    pub ldr: u32,
    pub dfr: u32,
    pub svr: u32,
    pub irr: [u32; 8],
    pub isr: [u32; 8],
    pub tmr: [u32; 8],
    /// The error status register as last latched by a write of it.
    pub esr: u32,
    /// Errors since that write.
    pub errors: u32,
    pub icr: u64,
    pub lvt: Lvt,
    pub timer: Timer,
}

/// How `IA32_APIC_BASE` value `base` says the registers are reached.
pub fn access_of(base: u64) -> Access {
    if base & BASE_ENABLE == 0 {
        Access::Disabled
    } else if base & BASE_X2APIC == 0 {
        Access::XApic
    } else {
        Access::X2Apic
    }
}

/// Whether `IA32_APIC_BASE` can hold `value`: no reserved bit, and x2APIC mode only with the APIC on.
pub fn is_valid_base(value: u64, physical_bits: u8) -> bool {
    if physical_bits < 64 && value >> physical_bits != 0 {
        return false;
    }
    value & BASE_RESERVED == 0 && value & (BASE_ENABLE | BASE_X2APIC) != BASE_X2APIC
}

/// The processor priority (SDM 11.8.3.1) for a task priority and the highest vector in service: the
/// task priority unless the vector's class (its high 4 bits) is higher.
pub fn processor_priority(tpr: u8, in_service: Option<u8>) -> u8 {
    match in_service {
        Some(v) => {
            if v / 16 > tpr / 16 {
                v / 16 * 16
            } else {
                tpr
            }
        }
        None => tpr,
    }
}

/// The delivery mode of a thermal, performance or LINT entry; `None` for the reserved ones.
fn lvt_delivery(entry: u32) -> Option<Delivery> {
    let mode = (entry >> 8) & 7;
    if mode == 0 {
        Some(Delivery::Fixed)
    } else if mode == 2 {
        Some(Delivery::Smi)
    } else if mode == 4 {
        Some(Delivery::Nmi)
    } else if mode == 5 {
        Some(Delivery::Init)
    } else if mode == 7 {
        Some(Delivery::ExtInt)
    } else {
        None
    }
}

impl Lapic {
    /// The local APIC of the CPU with this ID after power-up (SDM 11.4.7.1): in xAPIC mode, disabled
    /// by software. `bsp`: this is the bootstrap processor.
    pub fn new(id: u32, bsp: bool) -> Lapic {
        let base = if bsp { BASE_ADDRESS | BASE_ENABLE | BASE_BSP } else { BASE_ADDRESS | BASE_ENABLE };
        Lapic {
            id,
            base,
            tpr: 0,
            ldr: 0,
            dfr: 0xffff_ffff,
            svr: 0xff,
            irr: [0; 8],
            isr: [0; 8],
            tmr: [0; 8],
            esr: 0,
            errors: 0,
            icr: 0,
            lvt: Lvt {
                timer: LVT_MASKED,
                thermal: LVT_MASKED,
                performance: LVT_MASKED,
                lint0: LVT_MASKED,
                lint1: LVT_MASKED,
                error: LVT_MASKED,
            },
            timer: Timer::reset(),
        }
    }

    /// An INIT: every register as after power-up, but the ID and `IA32_APIC_BASE` stay, and so does
    /// x2APIC mode (SDM 11.4.7.3 and 11.12.5.1).
    pub fn init(&mut self) {
        let base = self.base;
        *self = Lapic::new(self.id, false);
        self.base = base;
    }

    pub fn access(&self) -> Access {
        access_of(self.base)
    }

    /// Whether `IA32_APIC_BASE` turns the APIC off.
    pub fn is_off(&self) -> bool {
        self.base & BASE_ENABLE == 0
    }

    /// Whether the guest enabled the APIC in both `IA32_APIC_BASE` and the spurious vector register.
    pub fn is_enabled(&self) -> bool {
        !self.is_off() && self.svr & SVR_ENABLE != 0
    }

    /// The guest writes `IA32_APIC_BASE`, on a CPU with `physical_bits` of physical address. Faults
    /// for a reserved bit and for the mode changes SDM 11.12.5 forbids. Turning the APIC off resets
    /// it.
    pub fn set_base(&mut self, value: u64, physical_bits: u8) -> Result<(), Fault> {
        if !is_valid_base(value, physical_bits) {
            return Err(Fault);
        }
        match (self.access(), access_of(value)) {
            (Access::Disabled, Access::X2Apic) | (Access::X2Apic, Access::XApic) => return Err(Fault),
            (_, Access::Disabled) => *self = Lapic::new(self.id, false),
            // The high half of the ICR isn't preserved (SDM 11.12.5).
            (Access::XApic, Access::X2Apic) => self.icr &= 0xffff_ffff,
            _ => {}
        }
        self.base = value;
        Ok(())
    }

    // Priorities and delivery.

    /// The processor priority register.
    pub fn ppr(&self) -> u8 {
        processor_priority(self.tpr, bits::highest(&self.isr))
    }

    /// The vector the CPU should take now: the highest requested one, if its class is above the
    /// processor priority's (SDM 11.8.3). While the APIC is disabled by software, requests are held.
    pub fn pending(&self) -> Option<u8> {
        if !self.is_enabled() {
            return None;
        }
        let ppr = self.ppr();
        match bits::highest(&self.irr) {
            Some(v) if v / 16 > ppr / 16 => Some(v),
            _ => None,
        }
    }

    /// The CPU takes the interrupt: [`pending`](Self::pending)'s vector goes from requested to in
    /// service. `None` when there is none any more: the CPU takes
    /// [`spurious_vector`](Self::spurious_vector), which has no EOI (SDM 11.9).
    pub fn acknowledge(&mut self) -> Option<u8> {
        match self.pending() {
            Some(v) => {
                bits::clear(&mut self.irr, v);
                bits::set(&mut self.isr, v);
                Some(v)
            }
            None => None,
        }
    }

    pub fn spurious_vector(&self) -> u8 {
        (self.svr & 0xff) as u8
    }

    /// The end of the highest interrupt in service: its vector when the I/O APICs must hear of it,
    /// which is when it was level-triggered and the guest didn't suppress the broadcast
    /// (SDM 11.8.5).
    pub fn eoi(&mut self) -> Option<u8> {
        match bits::highest(&self.isr) {
            Some(v) => {
                bits::clear(&mut self.isr, v);
                if bits::test(&self.tmr, v) && self.svr & SVR_SUPPRESS_EOI == 0 { Some(v) } else { None }
            }
            None => None,
        }
    }

    /// CR8, the task priority's class (SDM 11.8.6).
    pub fn cr8(&self) -> u8 {
        self.tpr / 16
    }

    /// The guest writes CR8. The CPU faults for a value over 15; its low 4 bits count here.
    pub fn set_cr8(&mut self, value: u8) {
        self.tpr = (value % 16) * 16;
    }

    // Interrupts coming in.

    /// Requests fixed interrupt `vector`. Dropped while the APIC is disabled by software
    /// (SDM 11.4.7.2); a vector below 16 is an error instead (SDM 11.5.2).
    fn request(&mut self, vector: u8, level: bool) {
        if !self.is_enabled() {
            return;
        }
        if vector < 16 {
            self.log_error(ESR_RECEIVE_VECTOR);
            return;
        }
        self.latch(vector, level);
    }

    /// Sets `vector` in the IRR, and in the TMR whether it is level-triggered (SDM 11.8.4).
    fn latch(&mut self, vector: u8, level: bool) {
        bits::set(&mut self.irr, vector);
        if level {
            bits::set(&mut self.tmr, vector);
        } else {
            bits::clear(&mut self.tmr, vector);
        }
    }

    /// Logs an error, and requests the error interrupt for the first since the guest last wrote the
    /// ESR (SDM 11.5.3).
    fn log_error(&mut self, error: u32) {
        let first = self.errors == 0;
        self.errors |= error;
        if first && self.is_enabled() && self.lvt.error & LVT_MASKED == 0 {
            let vector = (self.lvt.error & 0xff) as u8;
            if vector < 16 {
                self.errors |= ESR_RECEIVE_VECTOR;
            } else {
                self.latch(vector, false);
            }
        }
    }

    /// Takes an interrupt that reached this APIC: an IPI, an I/O APIC entry's or an MSI. An IPI is
    /// never `level`.
    pub fn accept(&mut self, delivery: Delivery, vector: u8, level: bool) -> Event {
        if self.is_off() {
            return Event::None;
        }
        match delivery {
            Delivery::Fixed | Delivery::LowestPriority => {
                self.request(vector, level);
                Event::None
            }
            Delivery::Smi => Event::Smi,
            Delivery::Nmi => Event::Nmi,
            Delivery::Init => Event::Init,
            Delivery::StartUp => Event::StartUp(vector),
            // Software disable leaves only INIT, NMI, SMI and startup IPIs (SDM 11.4.7.2).
            Delivery::ExtInt => {
                if self.is_enabled() {
                    Event::ExtInt
                } else {
                    Event::None
                }
            }
        }
    }

    /// A local source raises its interrupt, as its LVT entry says. With the APIC off, LINT0 and
    /// LINT1 are the CPU's INTR and NMI pins (SDM 11.4.3).
    pub fn raise(&mut self, source: Source) -> Event {
        if self.is_off() {
            return match source {
                Source::Lint0 => Event::ExtInt,
                Source::Lint1 => Event::Nmi,
                Source::Thermal | Source::Performance => Event::None,
            };
        }
        // Level triggering is LINT0's alone, and ExtINT only the two pins' (SDM 11.5.1).
        let (entry, level, pin) = match source {
            Source::Thermal => (self.lvt.thermal, false, false),
            Source::Performance => (self.lvt.performance, false, false),
            Source::Lint0 => (self.lvt.lint0, self.lvt.lint0 & LVT_LEVEL != 0, true),
            Source::Lint1 => (self.lvt.lint1, false, true),
        };
        if entry & LVT_MASKED != 0 {
            return Event::None;
        }
        // Taking a performance interrupt masks its entry (SDM 11.5.1, "Mask").
        if matches!(source, Source::Performance) {
            self.lvt.performance |= LVT_MASKED;
        }
        match lvt_delivery(entry) {
            Some(Delivery::ExtInt) => {
                if pin {
                    self.accept(Delivery::ExtInt, 0, false)
                } else {
                    Event::None
                }
            }
            Some(delivery) => self.accept(delivery, (entry & 0xff) as u8, level),
            None => Event::None,
        }
    }

    // Destinations.

    /// The logical destination register: the guest's in xAPIC mode, and derived from the ID in
    /// x2APIC mode, cluster `id[19:4]` and bit `id[3:0]` (SDM 11.12.10.2).
    pub fn logical_id(&self) -> u32 {
        match self.access() {
            Access::X2Apic => ((self.id >> 4) << 16) | (1u32 << (self.id & 15)),
            Access::Disabled | Access::XApic => self.ldr,
        }
    }

    /// Whether an interrupt for `dest` is for this APIC (SDM 11.6.2). An 8-bit destination goes
    /// through [`message_destination`] first.
    pub fn is_destination(&self, dest: u32, logical: bool) -> bool {
        match self.access() {
            Access::Disabled => false,
            Access::X2Apic => {
                if dest == BROADCAST {
                    return true;
                }
                if !logical {
                    return dest == self.id;
                }
                let me = self.logical_id();
                dest >> 16 == me >> 16 && dest & me & 0xffff != 0
            }
            Access::XApic => {
                if dest == BROADCAST {
                    return true;
                }
                if dest > 0xff {
                    return false;
                }
                if !logical {
                    return dest == self.id & 0xff;
                }
                let me = self.ldr >> 24;
                // The cluster model compares the high 4 bits; the flat one takes any common bit.
                if self.dfr >> 28 == 0 { dest >> 4 == me >> 4 && dest & me & 15 != 0 } else { dest & me != 0 }
            }
        }
    }

    /// Whether an IPI for `target` is for this APIC, `sender` saying whether this one sent it.
    pub fn is_target(&self, target: Target, sender: bool) -> bool {
        if self.is_off() {
            return false;
        }
        match target {
            Target::Apic { dest, logical } => self.is_destination(dest, logical),
            Target::Myself => sender,
            Target::All => true,
            Target::AllButSelf => !sender,
        }
    }

    /// This APIC's bid for a lowest-priority interrupt: of those it is for, the one with the lowest
    /// takes it (SDM 11.6.2.4). `None` when it accepts no fixed interrupts.
    pub fn arbitration_priority(&self) -> Option<u8> {
        if self.is_enabled() { Some(self.ppr()) } else { None }
    }

    // The timer.

    /// Brings the timer up to `now`, and requests its interrupt if it expired and isn't masked.
    /// Every register access does this first.
    pub fn advance(&mut self, now: Time) {
        let expired = self.timer.advance(timer::mode(self.lvt.timer), now);
        if expired && self.lvt.timer & LVT_MASKED == 0 {
            self.request((self.lvt.timer & 0xff) as u8, false);
        }
    }

    /// When to call [`advance`](Self::advance) next so the timer's interrupt is on time; `None` when
    /// it has none coming.
    pub fn next_timer(&self) -> Option<Wake> {
        if self.lvt.timer & LVT_MASKED != 0 { None } else { self.timer.next_expiry(timer::mode(self.lvt.timer)) }
    }

    /// The guest reads `IA32_TSC_DEADLINE` (MSR 0x6e0): 0 outside TSC-deadline mode and once it
    /// passed.
    pub fn tsc_deadline(&mut self, now: Time) -> u64 {
        self.advance(now);
        self.timer.deadline
    }

    /// The guest writes `IA32_TSC_DEADLINE`: a deadline already past expires at once.
    pub fn set_tsc_deadline(&mut self, deadline: u64, now: Time) {
        self.advance(now);
        self.timer.set_deadline(timer::mode(self.lvt.timer), deadline);
        self.advance(now);
    }

    // The registers.

    /// A 32-bit read at `offset` into the xAPIC page. Only offsets that are a multiple of 16 name a
    /// register (SDM 11.4.1). 0 unless in xAPIC mode, when the page isn't the APIC's.
    pub fn mmio_read(&mut self, offset: u16, now: Time) -> u32 {
        if !matches!(self.access(), Access::XApic) {
            return 0;
        }
        self.advance(now);
        if offset & 15 != 0 || offset >= 0x1000 {
            return 0;
        }
        match regs::register((offset / 16) as u8) {
            Reg::Reserved | Reg::SelfIpi => {
                self.log_error(ESR_REGISTER);
                0
            }
            Reg::Id => (self.id & 0xff) << 24,
            Reg::IcrHigh => (self.icr >> 32) as u32,
            Reg::Icr => (self.icr & 0xffff_ffff) as u32,
            register => self.register_value(register, now),
        }
    }

    /// A 32-bit write at `offset` into the xAPIC page; see [`mmio_read`](Self::mmio_read).
    pub fn mmio_write(&mut self, offset: u16, value: u32, now: Time) -> Effect {
        if !matches!(self.access(), Access::XApic) {
            return Effect::None;
        }
        self.advance(now);
        if offset & 15 != 0 || offset >= 0x1000 {
            return Effect::None;
        }
        match regs::register((offset / 16) as u8) {
            Reg::Reserved | Reg::SelfIpi => {
                self.log_error(ESR_REGISTER);
                Effect::None
            }
            Reg::Ldr => {
                self.ldr = value & 0xff00_0000;
                Effect::None
            }
            Reg::Dfr => {
                self.dfr = value | 0x0fff_ffff;
                Effect::None
            }
            Reg::IcrHigh => {
                self.icr = (self.icr & 0xffff_ffff) | (((value & 0xff00_0000) as u64) << 32);
                Effect::None
            }
            Reg::Icr => {
                let low = (value & regs::ICR_LOW) as u64;
                self.send((self.icr & 0xffff_ffff_0000_0000) | low, false)
            }
            register => self.write_register(register, value, now),
        }
    }

    /// `RDMSR` of `msr`, 0x800 to 0x8ff: faults outside x2APIC mode, and for a register that can't be
    /// read (SDM 11.12.1.2 and table 11-6).
    pub fn msr_read(&mut self, msr: u32, now: Time) -> Result<u64, Fault> {
        let register = match self.x2apic_register(msr) {
            Some(r) => r,
            None => return Err(Fault),
        };
        if !regs::x2apic_readable(register) {
            return Err(Fault);
        }
        self.advance(now);
        Ok(self.x2apic_value(register, now))
    }

    /// `WRMSR` of `msr`, 0x800 to 0x8ff: faults outside x2APIC mode, for a register that can't be
    /// written, and for a reserved bit.
    pub fn msr_write(&mut self, msr: u32, value: u64, now: Time) -> Result<Effect, Fault> {
        let register = match self.x2apic_register(msr) {
            Some(r) => r,
            None => return Err(Fault),
        };
        if !regs::x2apic_accepts(register, value) {
            return Err(Fault);
        }
        self.advance(now);
        match register {
            Reg::Icr => Ok(self.send(value, true)),
            Reg::SelfIpi => {
                let vector = (value & 0xff) as u8;
                if vector < 16 {
                    self.log_error(ESR_SEND_VECTOR);
                } else {
                    self.request(vector, false);
                }
                Ok(Effect::None)
            }
            register => Ok(self.write_register(register, (value & 0xffff_ffff) as u32, now)),
        }
    }

    /// The register MSR `msr` is, in x2APIC mode.
    fn x2apic_register(&self, msr: u32) -> Option<Reg> {
        if matches!(self.access(), Access::X2Apic) && msr >= 0x800 && msr <= 0x8ff {
            Some(regs::register((msr - 0x800) as u8))
        } else {
            None
        }
    }

    /// Keeps `icr` as written and sends what it says.
    fn send(&mut self, icr: u64, x2apic: bool) -> Effect {
        self.icr = icr;
        match ipi::decode(icr, x2apic) {
            Command::Send(message) => Effect::Send(message),
            Command::IllegalVector => {
                self.log_error(ESR_SEND_VECTOR);
                Effect::None
            }
            Command::Nothing => Effect::None,
        }
    }

    fn x2apic_value(&self, register: Reg, now: Time) -> u64 {
        match register {
            Reg::Id => self.id as u64,
            Reg::Icr => self.icr,
            register => self.register_value(register, now) as u64,
        }
    }

    /// The registers that read the same in both modes. 0 for the others and the write-only ones.
    fn register_value(&self, register: Reg, now: Time) -> u32 {
        match register {
            Reg::Version => VERSION,
            Reg::Tpr => self.tpr as u32,
            Reg::Ppr => self.ppr() as u32,
            Reg::Ldr => self.logical_id(),
            Reg::Dfr => self.dfr,
            Reg::Svr => self.svr,
            Reg::Isr(i) => self.isr[(i % 8) as usize],
            Reg::Tmr(i) => self.tmr[(i % 8) as usize],
            Reg::Irr(i) => self.irr[(i % 8) as usize],
            Reg::Esr => self.esr,
            Reg::LvtTimer => self.lvt.timer,
            Reg::LvtThermal => self.lvt.thermal,
            Reg::LvtPerformance => self.lvt.performance,
            Reg::LvtLint0 => self.lvt.lint0,
            Reg::LvtLint1 => self.lvt.lint1,
            Reg::LvtError => self.lvt.error,
            Reg::InitialCount => self.timer.initial,
            Reg::CurrentCount => self.timer.current(timer::mode(self.lvt.timer), now.ticks),
            Reg::Divide => self.timer.divide,
            _ => 0,
        }
    }

    /// The writes that mean the same in both modes. Nothing for the others and the read-only ones.
    fn write_register(&mut self, register: Reg, value: u32, now: Time) -> Effect {
        match register {
            Reg::Eoi => {
                return match self.eoi() {
                    Some(v) => Effect::Eoi(v),
                    None => Effect::None,
                };
            }
            Reg::Tpr => self.tpr = (value & 0xff) as u8,
            Reg::Svr => self.write_svr(value),
            Reg::Esr => {
                self.esr = self.errors;
                self.errors = 0;
            }
            Reg::LvtTimer => {
                let entry = self.lvt_entry(value, regs::LVT_TIMER);
                self.timer.change_mode(timer::mode(self.lvt.timer), timer::mode(entry));
                self.lvt.timer = entry;
            }
            Reg::LvtThermal => self.lvt.thermal = self.lvt_entry(value, regs::LVT_THERMAL),
            Reg::LvtPerformance => self.lvt.performance = self.lvt_entry(value, regs::LVT_THERMAL),
            Reg::LvtLint0 => self.lvt.lint0 = self.lvt_entry(value, regs::LVT_LINT),
            Reg::LvtLint1 => self.lvt.lint1 = self.lvt_entry(value, regs::LVT_LINT),
            Reg::LvtError => self.lvt.error = self.lvt_entry(value, regs::LVT_ERROR),
            Reg::InitialCount => self.timer.set_initial(timer::mode(self.lvt.timer), value, now.ticks),
            Reg::Divide => self.timer.set_divide(timer::mode(self.lvt.timer), value, now.ticks),
            _ => {}
        }
        Effect::None
    }

    /// What the guest's write of `value` leaves in an LVT entry with these `writable` bits: masked
    /// whatever it says while the APIC is disabled by software (SDM 11.4.7.2).
    fn lvt_entry(&self, value: u32, writable: u32) -> u32 {
        let entry = value & writable;
        if self.svr & SVR_ENABLE == 0 { entry | LVT_MASKED } else { entry }
    }

    /// The spurious vector register: disabling the APIC masks every LVT entry.
    fn write_svr(&mut self, value: u32) {
        self.svr = value & regs::SVR;
        if self.svr & SVR_ENABLE == 0 {
            self.lvt.timer |= LVT_MASKED;
            self.lvt.thermal |= LVT_MASKED;
            self.lvt.performance |= LVT_MASKED;
            self.lvt.lint0 |= LVT_MASKED;
            self.lvt.lint1 |= LVT_MASKED;
            self.lvt.error |= LVT_MASKED;
        }
    }
}

#[cfg(test)]
mod tests;
