//! Interrupts: what other threads leave for a vCPU ([`Mail`]), and the vCPU's own local APIC with what waits to
//! be taken ([`Irq`]).
//!
//! A [`Lapic`] belongs to its vCPU's thread. A sender finds out who a message is for from the [`Address`] that each vCPU
//! publishes, sets the vector's bit in that vCPU's mail and rings; the vCPU moves the bits into its APIC when it takes
//! the request. So nothing here locks, and an interrupt that nobody has taken yet is a bit, however often it is sent, as in
//! an APIC's own request register (SDM 13.8.4).

use std::sync::atomic::Ordering::{AcqRel, Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::{Condvar, Mutex, OnceLock, PoisonError};
use std::time::Instant;

use emu_lapic::{Access, BASE_ENABLE, BASE_X2APIC, Delivery, Event as Asked, Lapic, SVR_ENABLE, Target};
use emu_x86cpu::{CpuState, Event};
use emu_x86interp::{takes_interrupt, takes_nmi};
use emu_x86run::Remote;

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
    lock: Mutex<()>,
    rung: Condvar,
}

impl Bell {
    /// The vCPU runs translated code: from now on its area has the word.
    pub fn set_area(&self, remote: Remote) {
        let _ = self.area.set(remote);
    }

    /// What the caller stored before is seen by the vCPU once it has taken the bits.
    pub fn request(&self, bits: u32) {
        if let Some(area) = self.area.get() {
            return area.request(bits);
        }
        if self.word.fetch_or(bits, SeqCst) & bits != bits {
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
        self.word.swap(0, SeqCst)
    }

    /// Waits until a bit is set, or `until`.
    pub fn wait(&self, until: Option<Instant>) {
        let mut lock = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        while self.word.load(SeqCst) == 0 {
            lock = match until.map(|u| u.saturating_duration_since(Instant::now())) {
                None => self.rung.wait(lock).unwrap_or_else(PoisonError::into_inner),
                Some(left) if left.is_zero() => return,
                Some(left) => self.rung.wait_timeout(lock, left).unwrap_or_else(PoisonError::into_inner).0,
            };
        }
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
    fn new(lapic: &Lapic) -> Address {
        Address { id: lapic.id, word: AtomicU64::new(Address::of(lapic)) }
    }

    fn of(lapic: &Lapic) -> u64 {
        u64::from(lapic.dfr & 0xf000_0000 | lapic.ldr >> 24 << 16)
            | lapic.base & (BASE_ENABLE | BASE_X2APIC)
            | if lapic.svr & SVR_ENABLE != 0 { SOFTWARE_ENABLED } else { 0 }
    }

    /// An APIC with these registers, to ask about destinations.
    fn read(&self) -> Lapic {
        let word = self.word.load(Acquire);
        let mut lapic = Lapic::new(self.id, false);
        lapic.dfr = word as u32 | 0x0fff_ffff;
        lapic.ldr = (word as u32 & 0x00ff_0000) << 8;
        lapic.base = lapic.base & !(BASE_ENABLE | BASE_X2APIC) | word & (BASE_ENABLE | BASE_X2APIC);
        lapic.svr = if word & SOFTWARE_ENABLED != 0 { SVR_ENABLE } else { 0 };
        lapic
    }
}

/// What other threads leave for a vCPU.
#[derive(Debug)]
pub(crate) struct Mail {
    pub bell: Bell,
    address: Address,
    /// A bit for each vector: requested, and by a level-triggered interrupt.
    vectors: [AtomicU64; 4],
    level: [AtomicU64; 4],
    nmi: AtomicBool,
    init: AtomicBool,
    /// A startup IPI's vector and [`STARTED`], or 0.
    startup: AtomicU32,
}

const STARTED: u32 = 1 << 8;

impl Mail {
    pub fn new(lapic: &Lapic) -> Mail {
        Mail {
            bell: Bell::default(),
            address: Address::new(lapic),
            vectors: Default::default(),
            level: Default::default(),
            nmi: AtomicBool::new(false),
            init: AtomicBool::new(false),
            startup: AtomicU32::new(0),
        }
    }

    /// Leaves an interrupt that is for this vCPU, and rings.
    fn post(&self, delivery: Delivery, vector: u8, level: bool) {
        match delivery {
            Delivery::Fixed | Delivery::LowestPriority => {
                let (word, bit) = (usize::from(vector / 64), 1 << (vector % 64));
                if level {
                    self.level[word].fetch_or(bit, Relaxed);
                }
                // Release: who takes the vector also finds that it is level-triggered.
                self.vectors[word].fetch_or(bit, Release);
            }
            Delivery::Nmi => self.nmi.store(true, Release),
            Delivery::Init => self.init.store(true, Release),
            Delivery::StartUp => self.startup.store(STARTED | u32::from(vector), Release),
            // No system management mode, and the 8259 isn't wired to a vCPU.
            Delivery::Smi | Delivery::ExtInt => return,
        }
        self.bell.request(request::MAIL);
    }
}

/// The delivery mode of a message (SDM 13.11.2); `None` for the reserved ones.
fn delivery(mode: u8) -> Option<Delivery> {
    Some(match mode & 7 {
        0 => Delivery::Fixed,
        1 => Delivery::LowestPriority,
        2 => Delivery::Smi,
        4 => Delivery::Nmi,
        5 => Delivery::Init,
        7 => Delivery::ExtInt,
        _ => return None,
    })
}

/// Sends an interrupt to every vCPU that `target` names. `from` is the vCPU that sent an IPI. Whether one takes it.
pub(crate) fn send(cpus: &[Mail], from: Option<usize>, target: Target, mode: Delivery, vector: u8, level: bool) -> bool {
    let mut taken = false;
    // Which local APIC keeps it: `Lapic::accept`.
    let mut post = |mail: &Mail, lapic: &Lapic| {
        mail.post(mode, vector, level);
        taken |= !matches!(mode, Delivery::Fixed | Delivery::LowestPriority) || lapic.is_enabled() && vector >= 16;
    };
    let mut found = cpus.iter().enumerate().filter_map(|(i, mail)| {
        let lapic = mail.address.read();
        lapic.is_target(target, Some(i) == from).then_some((mail, lapic))
    });
    if matches!(mode, Delivery::LowestPriority) {
        // Any of those that take interrupts will do: "the lowest priority" is left to the chipset (SDM 13.6.2.4).
        if let Some((mail, lapic)) = found.find(|(_, lapic)| lapic.is_enabled()) {
            post(mail, &lapic);
        }
    } else {
        found.for_each(|(mail, lapic)| post(mail, &lapic));
    }
    taken
}

/// Sends what an I/O APIC or an MSI says.
pub(crate) fn send_message(cpus: &[Mail], message: crate::Message) -> bool {
    let target = Target::Apic { dest: emu_lapic::message_destination(message.dest), logical: message.logical };
    delivery(message.delivery).is_some_and(|mode| send(cpus, None, target, mode, message.vector, message.level))
}

/// What an INIT or a startup IPI does to the vCPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Start {
    Init,
    /// At page `vector` of the first MiB.
    At(u8),
}

/// A vCPU's own interrupt state.
#[derive(Clone)]
pub(crate) struct Irq {
    pub lapic: Lapic,
    nmi: bool,
    /// The APIC or `nmi` changed since `waiting` was worked out.
    changed: bool,
    /// Something could be taken if the guest lets it.
    waiting: bool,
    /// What [`Address`] was last given.
    published: u64,
}

impl Irq {
    pub fn new(lapic: Lapic) -> Irq {
        Irq { lapic, nmi: false, changed: true, waiting: false, published: Address::of(&lapic) }
    }

    /// The APIC, to change. Whoever does calls [`Irq::publish`] after.
    pub fn change(&mut self) -> &mut Lapic {
        self.changed = true;
        &mut self.lapic
    }

    /// Lets senders know which destinations are this vCPU's.
    pub fn publish(&mut self, mail: &Mail) {
        let now = Address::of(&self.lapic);
        if now != self.published {
            self.published = now;
            mail.address.word.store(now, Release);
        }
    }

    /// Takes what others left. An INIT or a startup IPI is for the caller.
    pub fn collect(&mut self, mail: &Mail) -> Option<Start> {
        self.changed = true;
        for (i, word) in mail.vectors.iter().enumerate() {
            if word.load(Relaxed) == 0 {
                continue;
            }
            let mut left = word.swap(0, Acquire);
            let level = mail.level[i].fetch_and(!left, AcqRel) & left;
            while left != 0 {
                let bit = left.trailing_zeros();
                left &= left - 1;
                self.lapic.accept(Delivery::Fixed, (i as u32 * 64 + bit) as u8, level >> bit & 1 != 0);
            }
        }
        if mail.nmi.swap(false, Acquire) {
            self.nmi |= self.lapic.accept(Delivery::Nmi, 0, false) == Asked::Nmi;
        }
        // INIT first: a guest sends the startup IPI after it.
        if mail.init.swap(false, Acquire) {
            if mail.startup.load(Relaxed) != 0 {
                // One thing at a time: come back for the other.
                mail.bell.request(request::MAIL);
            }
            self.nmi = false;
            self.lapic.init();
            self.publish(mail);
            return Some(Start::Init);
        }
        let startup = mail.startup.swap(0, Acquire);
        (startup != 0).then_some(Start::At(startup as u8))
    }

    /// Whether [`Irq::take`] is worth asking: a test for every instruction.
    pub fn may_have(&mut self) -> bool {
        if self.changed {
            self.changed = false;
            self.waiting = self.nmi || self.lapic.pending().is_some();
        }
        self.waiting
    }

    /// The interrupt the vCPU takes before the instruction at RIP, if there is one and nothing holds it back.
    ///
    /// NMI comes before the others (SDM table 7-2).
    pub fn take(&mut self, s: &CpuState) -> Option<Event> {
        if !self.may_have() {
            return None;
        }
        if self.nmi && takes_nmi(s) {
            self.nmi = false;
            self.changed = true;
            return Some(Event::Nmi);
        }
        if !takes_interrupt(s) {
            return None;
        }
        self.changed = true;
        self.lapic.acknowledge().map(Event::Interrupt)
    }

    /// The local APIC's page, while it answers to addresses.
    pub fn page(&self) -> Option<u64> {
        matches!(self.lapic.access(), Access::XApic).then_some(self.lapic.base & emu_x86walk::ADDRESS)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use emu_lapic::{BASE_ADDRESS, Time};
    use emu_x86cpu::rflags;

    use super::*;
    use crate::Message;

    const NOW: Time = Time { ticks: 0, tsc: 0 };

    /// A vCPU with its APIC on, and its mail.
    fn cpu(id: u32) -> (Irq, Mail) {
        let lapic = Lapic::new(id, id == 0);
        let (mut irq, mail) = (Irq::new(lapic), Mail::new(&lapic));
        irq.change().mmio_write(0xf0, 0x1ff, NOW);
        irq.publish(&mail);
        (irq, mail)
    }

    fn open() -> CpuState {
        let mut s = CpuState::reset(true);
        s.rflags |= rflags::IF;
        s
    }

    fn message(vector: u8, dest: u8) -> Message {
        Message { vector, dest, logical: false, delivery: 0, level: false }
    }

    #[test]
    fn a_message_reaches_the_cpu_it_names_and_is_taken_by_priority() {
        let (irqs, mail): (Vec<_>, Vec<_>) = (0..3).map(cpu).unzip();
        let mut irqs = irqs;
        for v in [0x31, 0xe0, 0x32, 0x31] {
            send_message(&mail, message(v, 1));
        }
        assert_eq!([0, 1, 2].map(|i| mail[i].bell.take()), [0, request::MAIL, 0]);
        assert_eq!(irqs[1].collect(&mail[1]), None);
        let s = open();
        assert_eq!(irqs[1].take(&s), Some(Event::Interrupt(0xe0)));
        assert_eq!(irqs[1].take(&s), None, "0xe0 is in service");
        irqs[1].change().eoi();
        assert_eq!(irqs[1].take(&s), Some(Event::Interrupt(0x32)));
        irqs[1].change().eoi();
        assert_eq!(irqs[1].take(&s), Some(Event::Interrupt(0x31)), "sent twice, taken once");
        irqs[1].change().eoi();
        assert_eq!(irqs[1].take(&s), None);
    }

    #[test]
    fn broadcast_logical_and_lowest_priority() {
        let (mut irqs, mail): (Vec<_>, Vec<_>) = (0..3).map(cpu).unzip();
        let who = |mail: &[Mail]| mail.iter().map(|m| m.bell.take() != 0).collect::<Vec<_>>();
        send_message(&mail, message(0x40, 0xff));
        assert_eq!(who(&mail), [true; 3]);
        // The flat model: a bit for each.
        for (i, irq) in irqs.iter_mut().enumerate() {
            irq.change().mmio_write(0xd0, 1 << (24 + i), NOW);
            irq.publish(&mail[i]);
        }
        send_message(&mail, Message { logical: true, ..message(0x41, 0b110) });
        assert_eq!(who(&mail), [false, true, true]);
        send_message(&mail, Message { logical: true, delivery: 1, ..message(0x42, 0b110) });
        assert_eq!(who(&mail).iter().filter(|on| **on).count(), 1);
        for (target, got) in [(Target::Myself, [false, true, false]), (Target::AllButSelf, [true, false, true]), (Target::All, [true; 3])] {
            send(&mail, Some(1), target, Delivery::Fixed, 0x50, false);
            assert_eq!(who(&mail), got);
        }
        // x2APIC mode numbers them by 32 bits.
        assert!(irqs[2].change().set_base(BASE_ADDRESS | BASE_ENABLE | BASE_X2APIC, 40).is_ok());
        irqs[2].publish(&mail[2]);
        send(&mail, Some(0), Target::Apic { dest: 2, logical: false }, Delivery::Fixed, 0x51, false);
        send(&mail, Some(0), Target::Apic { dest: 0x102, logical: false }, Delivery::Fixed, 0x52, false);
        assert_eq!(who(&mail), [false, false, true]);
        assert_eq!(irqs[2].collect(&mail[2]), None);
        let s = open();
        assert_eq!(irqs[2].take(&s), Some(Event::Interrupt(0x51)));
        // Turned off, it is nobody's destination.
        assert!(irqs[0].change().set_base(BASE_ADDRESS, 40).is_ok());
        irqs[0].publish(&mail[0]);
        send_message(&mail, message(0x40, 0));
        assert_eq!(who(&mail), [false; 3]);
    }

    #[test]
    fn the_guest_holds_interrupts_back() {
        let (mut irq, mail) = cpu(0);
        send_message(&[], message(0x40, 0));
        send(std::slice::from_ref(&mail), None, Target::All, Delivery::Nmi, 0, false);
        send(std::slice::from_ref(&mail), None, Target::All, Delivery::Fixed, 0x40, false);
        irq.collect(&mail);
        let mut s = open();
        s.blocked.after_mov_ss = true;
        assert_eq!(irq.take(&s), None);
        s.blocked.after_mov_ss = false;
        s.rflags &= !rflags::IF;
        s.blocked.nmi = true;
        assert_eq!(irq.take(&s), None);
        s.blocked.nmi = false;
        assert_eq!(irq.take(&s), Some(Event::Nmi));
        assert_eq!(irq.take(&s), None, "IF is clear");
        s.rflags |= rflags::IF;
        s.blocked.after_sti = true;
        assert_eq!(irq.take(&s), None, "the instruction after sti");
        s.blocked.after_sti = false;
        irq.change().set_cr8(4);
        assert_eq!(irq.take(&s), None, "the task priority");
        irq.change().set_cr8(3);
        assert_eq!(irq.take(&s), Some(Event::Interrupt(0x40)));
    }

    #[test]
    fn a_level_interrupt_says_so_at_its_end_and_the_next_edge_does_not() {
        let (mut irq, mail) = cpu(0);
        let s = open();
        for level in [true, false] {
            send_message(std::slice::from_ref(&mail), Message { level, ..message(0x61, 0) });
            irq.collect(&mail);
            assert_eq!(irq.take(&s), Some(Event::Interrupt(0x61)));
            assert_eq!(irq.change().eoi().map(|e| (e.vector, e.broadcast)), Some((0x61, level)));
        }
    }

    #[test]
    fn init_comes_before_the_startup_it_was_sent_with() {
        let (mut irq, mail) = cpu(1);
        let to = std::slice::from_ref(&mail);
        send(to, Some(0), Target::All, Delivery::StartUp, 0x9a, false);
        send(to, Some(0), Target::All, Delivery::Init, 0, false);
        mail.bell.take();
        assert_eq!(irq.collect(&mail), Some(Start::Init));
        assert_eq!(irq.lapic.svr, 0xff, "the APIC is as after a reset");
        assert_eq!(mail.bell.take(), request::MAIL);
        assert_eq!(irq.collect(&mail), Some(Start::At(0x9a)));
        assert_eq!((irq.collect(&mail), mail.bell.take()), (None, 0));
    }

    #[test]
    fn a_bell_ends_a_wait_and_a_time_does() {
        let (_, mail) = cpu(0);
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
