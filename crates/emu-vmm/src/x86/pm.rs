//! The ACPI fixed hardware the FADT names (`x86/acpi.rs`): the PM1a event block at `0x600`
//! (status, enable), the PM1a control block at `0x604`, the PM timer at `0x608`, and the reset
//! control register at `0xcf9` (`RESET_REG`).
//!
//! What a Linux x86_64 kernel does with it: reads `SCI_EN` in PM1a control to see ACPI is on
//! (the FADT has no `SMI_CMD`, so it must already be), uses the PM timer as a clocksource and to
//! calibrate (`acpi_pm`), powers off by writing `SLP_TYP_S5 << 10 | SLP_EN` to PM1a control (and
//! suspends to RAM with `SLP_TYP_S3`, where the DSDT names it), and
//! resets by writing `RESET_VALUE` to `0xcf9` (the ACPI reset, and `reboot=pci`'s read-modify-write).
//! Power-off and reset go to the machine as a [`StopReason`].
//!
//! The PM timer counts at 3.579545 MHz from [`GuestNanos`] and is 24 bits wide, wrapping at
//! 2^24, as the FADT says (no `TMR_VAL_EXT`) and as stock's (QEMU's) is. Its overflow status
//! (`TMR_STS`) is not raised: Linux never enables it.
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use super::layout::{PM_TMR, PM_TMR_HZ, PM1A_CNT, PM1A_EVT, RESET_PORT, SLP_TYP_S3, SLP_TYP_S5};
use super::pio::{GuestNanos, PioDevice};
use crate::irq::IrqLine;
use crate::vcpu::StopReason;

/// The PM timer's width: 24 bits, as the FADT's flags (no `TMR_VAL_EXT`) declare.
pub const PM_TMR_MASK: u32 = 0x00ff_ffff;

/// PM1 status and enable bits (ACPI 6.5 4.8.3.1).
pub const TMR_STS: u16 = 1 << 0;
pub const PWRBTN_STS: u16 = 1 << 8;
pub const WAK_STS: u16 = 1 << 15;
/// PM1 control: SCI_EN (read-only here: ACPI is always on), SLP_TYP, SLP_EN (write-only).
pub const SCI_EN: u16 = 1 << 0;
pub const SLP_TYP_SHIFT: u16 = 10;
pub const SLP_EN: u16 = 1 << 13;
/// Reset control: SYS_RST (bit 1) picks a full reset, RST_CPU (bit 2) performs it.
const RST_CPU: u8 = 1 << 2;

/// Where power-off and reset requests go: the machine's stop (`Cpus::request_stop`).
pub type PowerSignal = Arc<dyn Fn(StopReason) + Send + Sync>;

struct State {
    sts: u16,
    en: u16,
    cnt: u16,
    reset: u8,
    /// The level last driven on the SCI.
    level: bool,
}

pub struct Pm {
    state: Mutex<State>,
    time: Arc<dyn GuestNanos>,
    sci: Arc<dyn IrqLine>,
    power: PowerSignal,
    /// Waits out the guest's sleep ([`Pm::on_sleep`]).
    sleep: OnceLock<Box<dyn Fn() + Send + Sync>>,
}

/// What a write asks of the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Ask {
    Stop(StopReason),
    Sleep,
}

impl Pm {
    /// The PM block, counting `time`, raising `sci` (ISA IRQ 9) and sending power-off and reset
    /// to `power`.
    pub fn new(time: Arc<dyn GuestNanos>, sci: Arc<dyn IrqLine>, power: PowerSignal) -> Pm {
        Pm { state: Mutex::new(State { sts: 0, en: 0, cnt: SCI_EN, reset: 0, level: false }), time, sci, power, sleep: OnceLock::new() }
    }

    /// Lets the guest suspend to RAM (S3): its write returns when `sleep` does, with the wake status set. The CPU keeps its registers
    /// and doesn't start over at the FACS's waking vector as after a real S3. Linux is ready for that: once the wake status is
    /// set it goes on from the state it saved, as it does when a machine wakes before it slept.
    pub fn on_sleep(&self, sleep: Box<dyn Fn() + Send + Sync>) {
        let _ = self.sleep.set(sleep);
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// The PM timer's value now: 24 bits, the upper byte reading zero.
    pub fn timer(&self) -> u32 {
        emu_ticks::pm_timer(self.time.now_ns(), u64::from(PM_TMR_HZ))
    }

    /// Sets PM1 status bits (a host-side event such as a power-button press), raising the SCI
    /// where they are enabled.
    pub fn signal(&self, bits: u16) {
        let mut s = self.lock();
        s.sts |= bits;
        self.update(&mut s);
    }

    fn update(&self, s: &mut State) {
        let level = s.cnt & SCI_EN != 0 && s.sts & s.en != 0;
        if level != s.level {
            s.level = level;
            self.sci.set(level);
        }
    }

    fn read_byte(s: &State, port: u16, timer: u32) -> u8 {
        let byte = |v: u32, i: u16| (v >> (8 * i)) as u8;
        match port {
            p if (PM1A_EVT..PM1A_EVT + 2).contains(&p) => byte(u32::from(s.sts), p - PM1A_EVT),
            p if (PM1A_EVT + 2..PM1A_EVT + 4).contains(&p) => byte(u32::from(s.en), p - PM1A_EVT - 2),
            p if (PM1A_CNT..PM1A_CNT + 2).contains(&p) => byte(u32::from(s.cnt), p - PM1A_CNT),
            p if (PM_TMR..PM_TMR + 4).contains(&p) => byte(timer, p - PM_TMR),
            RESET_PORT => s.reset,
            _ => 0xff,
        }
    }

    /// One byte of a write; `Some` when it asks something of the machine.
    fn write_byte(s: &mut State, port: u16, v: u8) -> Option<Ask> {
        let set = |reg: &mut u16, i: u16, v: u8| *reg = *reg & !(0xff << (8 * i)) | u16::from(v) << (8 * i);
        match port {
            // Status bits clear where a one is written.
            p if (PM1A_EVT..PM1A_EVT + 2).contains(&p) => s.sts &= !(u16::from(v) << (8 * (p - PM1A_EVT))),
            p if (PM1A_EVT + 2..PM1A_EVT + 4).contains(&p) => set(&mut s.en, p - PM1A_EVT - 2, v),
            p if (PM1A_CNT..PM1A_CNT + 2).contains(&p) => {
                let mut cnt = s.cnt;
                set(&mut cnt, p - PM1A_CNT, v);
                // SCI_EN stays set; SLP_EN reads back as zero.
                s.cnt = (cnt | SCI_EN) & !SLP_EN;
                let typ = (cnt >> SLP_TYP_SHIFT) & 7;
                if cnt & SLP_EN != 0 && typ == u16::from(SLP_TYP_S5) {
                    return Some(Ask::Stop(StopReason::PowerOff));
                }
                if cnt & SLP_EN != 0 && typ == u16::from(SLP_TYP_S3) {
                    return Some(Ask::Sleep);
                }
            }
            RESET_PORT => {
                s.reset = v & !RST_CPU;
                if v & RST_CPU != 0 {
                    return Some(Ask::Stop(StopReason::Reset));
                }
            }
            _ => {}
        }
        None
    }
}

impl PioDevice for Pm {
    fn read(&self, port: u16, data: &mut [u8]) {
        let timer = self.timer();
        let s = self.lock();
        for (i, b) in data.iter_mut().enumerate() {
            *b = Self::read_byte(&s, port.wrapping_add(i as u16), timer);
        }
    }

    fn write(&self, port: u16, data: &[u8]) {
        let mut ask = None;
        {
            let mut s = self.lock();
            for (i, &v) in data.iter().enumerate() {
                ask = ask.or(Self::write_byte(&mut s, port.wrapping_add(i as u16), v));
            }
            self.update(&mut s);
        }
        match ask {
            Some(Ask::Stop(reason)) => (self.power)(reason),
            Some(Ask::Sleep) => {
                if let Some(sleep) = self.sleep.get() {
                    sleep();
                    self.signal(WAK_STS);
                }
            }
            None => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::irq::CountLine;
    use crate::x86::layout::RESET_VALUE;
    use crate::x86::pio::{ManualNanos, PioBus, Widths};
    use emu_ticks::ticks_to_ns;

    struct Board {
        bus: PioBus,
        time: Arc<ManualNanos>,
        sci: Arc<CountLine>,
        pm: Arc<Pm>,
        stops: Arc<Mutex<Vec<StopReason>>>,
    }

    fn board() -> Board {
        let time = Arc::new(ManualNanos::default());
        let sci = Arc::new(CountLine::default());
        let stops = Arc::new(Mutex::new(Vec::new()));
        let sink = stops.clone();
        let power: PowerSignal = Arc::new(move |r| sink.lock().expect("lock").push(r));
        let pm = Arc::new(Pm::new(time.clone(), sci.clone(), power));
        let mut bus = PioBus::new();
        bus.insert(PM1A_EVT, 4, pm.clone());
        bus.insert(PM1A_CNT, 2, pm.clone());
        bus.insert(PM_TMR, 4, pm.clone());
        bus.insert_sized(RESET_PORT, 1, Widths::BYTE, pm.clone());
        Board { bus, time, sci, pm, stops }
    }

    fn inw(b: &Board, port: u16) -> u16 {
        let mut d = [0u8; 2];
        b.bus.read(port, &mut d);
        u16::from_le_bytes(d)
    }

    fn inl(b: &Board, port: u16) -> u32 {
        let mut d = [0u8; 4];
        b.bus.read(port, &mut d);
        u32::from_le_bytes(d)
    }

    fn stops(b: &Board) -> Vec<StopReason> {
        b.stops.lock().expect("lock").clone()
    }

    #[test]
    fn acpi_is_on_at_boot() {
        let b = board();
        assert_eq!(inw(&b, PM1A_CNT) & SCI_EN, SCI_EN);
        // Clearing it is refused: there is no legacy mode to go back to.
        b.bus.write(PM1A_CNT, &0u16.to_le_bytes());
        assert_eq!(inw(&b, PM1A_CNT) & SCI_EN, SCI_EN);
    }

    /// `acpi_pm_read` / `acpi_pm_read_verified`: 32-bit reads that count at 3.579545 MHz and
    /// wrap at 2^24 (`ACPI_PM_MASK`, with the FADT's `TMR_VAL_EXT` clear).
    #[test]
    fn the_pm_timer_counts_and_wraps_at_24_bits() {
        let b = board();
        assert_eq!(inl(&b, PM_TMR), 0);
        b.time.advance(1_000_000_000);
        assert_eq!(inl(&b, PM_TMR), PM_TMR_HZ & PM_TMR_MASK);
        b.time.advance(ticks_to_ns((1 << 24) * 2 - u64::from(PM_TMR_HZ) - 1, u64::from(PM_TMR_HZ)));
        assert_eq!(inl(&b, PM_TMR), PM_TMR_MASK, "the top byte reads zero");
        b.time.advance(ticks_to_ns(2, u64::from(PM_TMR_HZ)));
        assert_eq!(inl(&b, PM_TMR), 1, "wrapped");
        // A byte read of the low byte agrees with the 32-bit one.
        let mut lo = [0u8];
        b.bus.read(PM_TMR, &mut lo);
        assert_eq!(lo[0], 1);
    }

    /// `acpi_hw_legacy_sleep` for S5: SLP_TYP first, then SLP_TYP | SLP_EN, 16-bit writes.
    #[test]
    fn writing_slp_en_with_s5_powers_off() {
        let b = board();
        let typ = u16::from(SLP_TYP_S5) << SLP_TYP_SHIFT;
        let cnt = inw(&b, PM1A_CNT) & !(7 << SLP_TYP_SHIFT | SLP_EN);
        b.bus.write(PM1A_CNT, &(cnt | typ).to_le_bytes());
        assert!(stops(&b).is_empty());
        b.bus.write(PM1A_CNT, &(cnt | typ | SLP_EN).to_le_bytes());
        assert_eq!(stops(&b), [StopReason::PowerOff]);
        assert_eq!(inw(&b, PM1A_CNT) & SLP_EN, 0, "SLP_EN is write-only");
        // S3, which the DSDT doesn't offer unless the guest may sleep, does nothing then.
        b.bus.write(PM1A_CNT, &(u16::from(SLP_TYP_S3) << SLP_TYP_SHIFT | SLP_EN).to_le_bytes());
        assert_eq!((stops(&b).len(), inw(&b, PM1A_EVT) & WAK_STS), (1, 0));
    }

    /// `acpi_hw_legacy_sleep` for S3: once its write is done Linux waits for `WAK_STS`, and goes on.
    #[test]
    fn writing_slp_en_with_s3_returns_awake() {
        let b = board();
        let slept = Arc::new(Mutex::new(Vec::new()));
        let (pm, seen) = (Arc::downgrade(&b.pm), slept.clone());
        b.pm.on_sleep(Box::new(move || {
            // Nobody holds the PM block's state meanwhile: other threads signal it.
            let pm = pm.upgrade().expect("the board's");
            pm.signal(0);
            seen.lock().expect("lock").push(pm.lock().sts & WAK_STS);
        }));
        let s3 = u16::from(SLP_TYP_S3) << SLP_TYP_SHIFT;
        b.bus.write(PM1A_CNT, &s3.to_le_bytes());
        assert!(slept.lock().expect("lock").is_empty(), "not without SLP_EN");
        b.bus.write(PM1A_CNT, &(s3 | SLP_EN).to_le_bytes());
        assert_eq!(*slept.lock().expect("lock"), [0], "not awake yet");
        assert_eq!(inw(&b, PM1A_EVT) & WAK_STS, WAK_STS);
        assert!(stops(&b).is_empty());
    }

    /// The FADT's reset register (`acpi_reboot`), then `reboot=pci`'s sequence (`native_machine_
    /// emergency_restart`, BOOT_CF9_FORCE): read 0xcf9, write it with SYS_RST, then with the code.
    #[test]
    fn writing_the_reset_value_to_cf9_resets() {
        let b = board();
        b.bus.write(RESET_PORT, &[RESET_VALUE]);
        assert_eq!(stops(&b), [StopReason::Reset]);
        let mut d = [0u8];
        b.bus.read(RESET_PORT, &mut d);
        let cf9 = d[0] & !0x06;
        b.bus.write(RESET_PORT, &[cf9 | 0x02]);
        assert_eq!(stops(&b).len(), 1, "SYS_RST alone doesn't reset");
        b.bus.write(RESET_PORT, &[cf9 | 0x06]);
        assert_eq!(stops(&b), [StopReason::Reset, StopReason::Reset]);
        // A word or dword access at 0xcf9 isn't the reset register.
        assert!(!b.bus.write(RESET_PORT, &[0x06, 0]));
    }

    #[test]
    fn enabled_status_raises_the_sci_until_cleared() {
        let b = board();
        b.pm.signal(PWRBTN_STS);
        assert!(!b.sci.level(), "not enabled");
        assert_eq!(inw(&b, PM1A_EVT) & PWRBTN_STS, PWRBTN_STS);
        b.bus.write(PM1A_EVT + 2, &PWRBTN_STS.to_le_bytes());
        assert!(b.sci.level());
        b.bus.write(PM1A_EVT, &PWRBTN_STS.to_le_bytes());
        assert!(!b.sci.level());
        assert_eq!(inw(&b, PM1A_EVT), 0);
    }
}
