//! What other threads leave for a vCPU ([`Mail`]), and the bell that says so ([`Bell`]).
//!
//! A sender finds out who a message is for from the [`Address`] that each vCPU publishes, sets a bit in that vCPU's
//! mail, and rings. Nothing here locks. An interrupt that nobody has taken yet is a bit, however often it is sent, as in an APIC's own
//! request register (SDM 13.8.4). `tear/src/x86smp.rs` has the steps in every order.

use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use emu_lapic::{BASE_ENABLE, BASE_X2APIC, Delivery, Lapic, SVR_ENABLE};
use emu_x86run::{Doorbell, Remote};

use crate::smp::Orders;

/// The bits of the request word.
pub(crate) mod request {
    /// The machine stops.
    pub const STOP: u32 = 1 << 0;
    /// Something is in the [`super::Mail`].
    pub const MAIL: u32 = 1 << 1;
    /// The local APIC's timer is due.
    pub const TIMER: u32 = 1 << 2;
    /// Somebody waits for the vCPU to be seen outside the guest: `emu_x86cache::Grace`.
    pub const POKE: u32 = 1 << 3;
}

/// Where a vCPU looks for requests, and sleeps until there is one.
#[derive(Debug, Default)]
pub(crate) struct Bell {
    /// Translated code polls the area's own word. Without an area, this one.
    area: OnceLock<Remote>,
    word: AtomicU32,
    asleep: AtomicBool,
    lock: Mutex<()>,
    rung: Condvar,
}

impl Bell {
    /// The vCPU runs translated code: from now on its area has the word.
    pub fn set_area(&self, remote: Remote) {
        let _ = self.area.set(remote);
    }

    /// The word without an area, and the steps of a sleep on it.
    pub fn steps(&self) -> Doorbell<'_> {
        Doorbell { word: &self.word, asleep: &self.asleep, silent: 0 }
    }

    /// What the caller stored before is seen by the vCPU once it has taken the bits.
    pub fn request(&self, bits: u32) {
        if let Some(area) = self.area.get() {
            return area.request(bits);
        }
        self.steps().set(bits);
        if self.steps().is_asleep() {
            // The sleeper looks at the word with the lock held, so it either finds the bits or sleeps by now.
            drop(self.lock.lock().unwrap_or_else(PoisonError::into_inner));
            self.rung.notify_all();
        }
    }

    /// The rest is for the vCPU's own thread, when it has no area.
    pub fn is_rung(&self) -> bool {
        self.word.load(Relaxed) != 0
    }

    pub fn take(&self) -> u32 {
        self.steps().take()
    }

    /// Waits until a bit is set, or `until`.
    pub fn wait(&self, until: Option<Instant>) {
        self.steps().lie_down();
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        while self.steps().look().is_some() {
            lock = match until.map(|u| u.saturating_duration_since(Instant::now())) {
                None => self.rung.wait(lock).unwrap_or_else(PoisonError::into_inner),
                Some(left) if left.is_zero() => break,
                Some(left) => self.rung.wait_timeout(lock, left).unwrap_or_else(PoisonError::into_inner).0,
            };
        }
        drop(lock);
        self.steps().get_up();
    }
}

/// How a sender reaches a vCPU's local APIC: the registers that say which destinations are its own.
#[derive(Debug)]
pub(crate) struct Address {
    id: u32,
    /// DFR's model in bits 31:28, the LDR's ID in 23:16, and the bits of `IA32_APIC_BASE` and the SVR that turn it on.
    word: AtomicU64,
}

const SOFTWARE_ENABLED: u64 = 1;

impl Address {
    pub fn new(lapic: &Lapic) -> Address {
        Address { id: lapic.id, word: AtomicU64::new(Address::of(lapic)) }
    }

    pub fn of(lapic: &Lapic) -> u64 {
        u64::from(lapic.dfr & 0xf000_0000 | lapic.ldr >> 24 << 16)
            | lapic.base & (BASE_ENABLE | BASE_X2APIC)
            | if lapic.svr & SVR_ENABLE != 0 { SOFTWARE_ENABLED } else { 0 }
    }

    /// An APIC with these registers, to ask about destinations.
    pub fn read(&self) -> Lapic {
        let word = self.word.load(Acquire);
        let mut lapic = Lapic::new(self.id, false);
        lapic.dfr = word as u32 | 0x0fff_ffff;
        lapic.ldr = (word as u32 & 0x00ff_0000) << 8;
        lapic.base = lapic.base & !(BASE_ENABLE | BASE_X2APIC) | word & (BASE_ENABLE | BASE_X2APIC);
        lapic.svr = if word & SOFTWARE_ENABLED != 0 { SVR_ENABLE } else { 0 };
        lapic
    }

    /// `word` is what [`Address::of`] answered, and the caller is the vCPU itself.
    pub fn set(&self, word: u64) {
        self.word.store(word, Release);
    }
}

/// What other threads leave for a vCPU.
#[derive(Debug)]
pub(crate) struct Mail {
    pub bell: Bell,
    pub address: Address,
    vectors: Vectors,
    /// NMI, INIT and startup IPIs. One word, because their order counts.
    orders: AtomicU32,
}

/// A bit for each vector: requested by an edge, and by a level-triggered interrupt. Each says all there is to know in one step. With a
/// bit for the vector and another for the mode, a vCPU could take the second message's mode with the first one's vector.
///
/// A cache line of their own: an interrupt then moves this one between the CPUs, and nothing beside it.
#[derive(Debug, Default)]
#[repr(align(64))]
struct Vectors {
    edge: [AtomicU64; 4],
    level: [AtomicU64; 4],
}

impl Mail {
    pub fn new(lapic: &Lapic) -> Mail {
        Mail { bell: Bell::default(), address: Address::new(lapic), vectors: Vectors::default(), orders: AtomicU32::new(0) }
    }

    /// Leaves an interrupt that is for this vCPU, and rings.
    pub fn post(&self, delivery: Delivery, vector: u8, level: bool) {
        if self.leave(delivery, vector, level) {
            self.bell.request(request::MAIL);
        }
    }

    /// Without the bell. False for what this CPU has nothing to do with.
    pub fn leave(&self, delivery: Delivery, vector: u8, level: bool) -> bool {
        match delivery {
            Delivery::Fixed | Delivery::LowestPriority => {
                let words = if level { &self.vectors.level } else { &self.vectors.edge };
                words[usize::from(vector / 64)].fetch_or(1 << (vector % 64), Release);
            }
            Delivery::Nmi => self.order(Orders::nmi),
            Delivery::Init => self.order(Orders::init),
            Delivery::StartUp => self.order(|o| o.start(vector)),
            // No system management mode, and the 8259 isn't wired to a vCPU.
            Delivery::Smi | Delivery::ExtInt => return false,
        }
        true
    }

    fn order(&self, add: impl Fn(Orders) -> Orders) {
        let _ = self.orders.try_update(AcqRel, Relaxed, |word| Some(add(Orders(word)).0));
    }

    /// Takes the vectors, and calls `f` with each and whether it is level-triggered. For the vCPU itself.
    ///
    /// The level-triggered ones come last: of an edge and a level that wait here together the APIC keeps the last one's mode, and an
    /// I/O APIC waits for the end of the level. An edge that comes after the level was taken from here does take its mode, as in a real APIC.
    pub fn take_vectors(&self, mut f: impl FnMut(u8, bool)) {
        for (words, level) in [(&self.vectors.edge, false), (&self.vectors.level, true)] {
            for (i, word) in words.iter().enumerate() {
                let mut left = if word.load(Relaxed) == 0 { 0 } else { word.swap(0, Acquire) };
                while left != 0 {
                    f((i as u32 * 64 + left.trailing_zeros()) as u8, level);
                    left &= left - 1;
                }
            }
        }
    }

    pub fn take_orders(&self) -> Orders {
        Orders(if self.orders.load(Relaxed) == 0 { 0 } else { self.orders.swap(0, Acquire) })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// A second message, level-triggered, comes while the vCPU takes the first: its end has to be told whichever took it.
    #[test]
    fn a_level_is_never_taken_as_an_edge() {
        let mail = Mail::new(&Lapic::new(0, true));
        const ROUNDS: usize = 200_000;
        let (sent, taken) = (AtomicU32::new(0), AtomicU32::new(0));
        std::thread::scope(|scope| {
            scope.spawn(|| {
                for n in 0..ROUNDS as u32 {
                    assert!(mail.leave(Delivery::Fixed, 0x61, false));
                    assert!(mail.leave(Delivery::Fixed, 0x61, true));
                    sent.store(n + 1, Release);
                    // An I/O APIC sends the next level only after the end of this one.
                    while taken.load(Acquire) != n + 1 {
                        std::hint::spin_loop();
                    }
                }
            });
            for n in 0..ROUNDS as u32 {
                let mut levels = 0;
                while levels == 0 {
                    let last = sent.load(Acquire) == n + 1;
                    mail.take_vectors(|vector, level| {
                        assert_eq!(vector, 0x61);
                        levels += u32::from(level);
                    });
                    assert!(levels > 0 || !last, "round {n}: the level was lost");
                }
                assert_eq!(levels, 1);
                taken.store(n + 1, Release);
            }
        });
    }

    #[test]
    fn a_bell_ends_a_wait_and_a_time_does() {
        let mail = Mail::new(&Lapic::new(0, true));
        let begin = Instant::now();
        mail.bell.wait(Some(begin + Duration::from_millis(5)));
        assert!(begin.elapsed() >= Duration::from_millis(5));
        std::thread::scope(|scope| {
            // Each round waits for the next, so one wake that is lost hangs the test.
            scope.spawn(|| {
                for _ in 0..2000 {
                    while mail.bell.is_rung() {
                        std::thread::yield_now();
                    }
                    mail.bell.request(request::POKE);
                }
            });
            for _ in 0..2000 {
                mail.bell.wait(None);
                assert_eq!(mail.bell.take(), request::POKE);
            }
        });
    }
}
