//! A vCPU's own interrupt state: its local APIC with what waits to be taken ([`Irq`]), and sending to the others.
//!
//! A [`Lapic`] belongs to its vCPU's thread. What others send is in its [`Mail`] until the vCPU takes the request and
//! moves it into its APIC.

use emu_lapic::{Access, Delivery, Event as Asked, Lapic, Target};
use emu_x86cpu::{CpuState, Event};
use emu_x86interp::{takes_interrupt, takes_nmi};

use crate::mailbox::{Address, Mail};
use crate::smp::Orders;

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

/// Whether an interrupt that reaches the APIC now is requested there.
fn takes(lapic: &Lapic, vector: u8) -> bool {
    lapic.is_enabled() && vector >= 16
}

/// Sends an interrupt to every vCPU that `target` names. `from` is the vCPU that sent an IPI. Whether one takes it.
pub(crate) fn send(cpus: &[Mail], from: Option<usize>, target: Target, mode: Delivery, vector: u8, level: bool) -> bool {
    let mut taken = false;
    // Which local APIC keeps it: `Lapic::accept`.
    let fixed = matches!(mode, Delivery::Fixed | Delivery::LowestPriority);
    let mut post = |mail: &Mail, lapic: &Lapic| {
        // An I/O APIC sends one that isn't taken again: if this one stayed in the mail, there would be two.
        if !(fixed && level) || lapic.is_enabled() {
            mail.post(mode, vector, level);
        }
        taken |= !fixed || takes(lapic, vector);
    };
    let found = || {
        cpus.iter().enumerate().filter_map(|(i, mail)| {
            let lapic = mail.address.read();
            lapic.is_target(target, Some(i) == from).then_some((mail, lapic))
        })
    };
    if matches!(mode, Delivery::LowestPriority) {
        // Which of those that take interrupts gets it is left to the chipset (SDM 13.6.2.4). The vector says: so each
        // interrupt stays with one CPU, whose caches have what its handler needs, and several are spread.
        let bidders = || found().filter(|(_, lapic)| lapic.is_enabled());
        if let Some(n) = usize::from(vector).checked_rem(bidders().count())
            && let Some((mail, lapic)) = bidders().nth(n).or_else(|| bidders().next())
        {
            post(mail, &lapic);
        }
    } else {
        found().for_each(|(mail, lapic)| post(mail, &lapic));
    }
    taken
}

/// Sends what an I/O APIC or an MSI says.
pub(crate) fn send_message(cpus: &[Mail], message: crate::Message) -> bool {
    let target = Target::Apic { dest: emu_lapic::message_destination(message.dest), logical: message.logical };
    delivery(message.delivery).is_some_and(|mode| send(cpus, None, target, mode, message.vector, message.level))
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
    /// Level-triggered ones whose sender was told that they are taken, and which weren't: the APIC was turned off before.
    refused: Vec<u8>,
}

impl Irq {
    pub fn new(lapic: Lapic) -> Irq {
        Irq { lapic, nmi: false, changed: true, waiting: false, published: Address::of(&lapic), refused: Vec::new() }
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
            mail.address.set(now);
        }
    }

    /// Takes the vectors that others left. To be called before the guest turns its APIC off as well: what came before that was
    /// requested, and stays so (SDM volume 3A, 13.4.7.2).
    pub fn receive(&mut self, mail: &Mail) {
        self.changed = true;
        mail.take_vectors(|vector, level| {
            // A vector under 16 was refused when it was sent.
            if level && vector >= 16 && !self.lapic.is_enabled() {
                self.refused.push(vector);
            }
            self.lapic.accept(Delivery::Fixed, vector, level);
        });
    }

    /// Level-triggered interrupts that nobody will end. An I/O APIC waits for it, so the caller tells it.
    pub fn refused(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.refused)
    }

    /// Takes what others left. What it answers, but for an NMI, is the caller's to do: an INIT first, for which the APIC is ready
    /// then.
    pub fn collect(&mut self, mail: &Mail) -> Orders {
        self.receive(mail);
        // After the vectors: those sent before an INIT are gone with it, and until its startup IPI the APIC takes none.
        let orders = mail.take_orders();
        if orders.has_init() {
            self.nmi = false;
            self.lapic.init();
            self.publish(mail);
        }
        if orders.has_nmi() {
            self.nmi |= self.lapic.accept(Delivery::Nmi, 0, false) == Asked::Nmi;
        }
        orders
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
    use emu_lapic::{BASE_ADDRESS, BASE_ENABLE, BASE_X2APIC, Time};
    use emu_x86cpu::rflags;

    use super::*;
    use crate::Message;
    use crate::mailbox::request;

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
        assert_eq!(irqs[1].collect(&mail[1]), Orders::default());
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
        let mut got = [0; 3];
        for vector in 0x40..0x50 {
            send_message(&mail, Message { logical: true, delivery: 1, ..message(vector, 0b110) });
            who(&mail).iter().zip(&mut got).for_each(|(on, n)| *n += u32::from(*on));
        }
        assert_eq!(got, [0, 8, 8], "spread over those it may go to");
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
        assert_eq!(irqs[2].collect(&mail[2]), Orders::default());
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

    /// Its sender was told that it is taken, and an I/O APIC waits for its end.
    #[test]
    fn a_level_interrupt_from_before_the_apic_is_turned_off_is_ended() {
        let level = |mail| send_message(std::slice::from_ref(mail), Message { level: true, ..message(0x61, 0) });
        // The guest's write finds it in the mail, and it stays requested.
        let (mut irq, mail) = cpu(0);
        assert!(level(&mail));
        irq.receive(&mail);
        irq.change().mmio_write(0xf0, 0xff, NOW);
        irq.publish(&mail);
        irq.collect(&mail);
        assert!(irq.refused().is_empty() && !level(&mail), "and none after it is taken");
        irq.change().mmio_write(0xf0, 0x1ff, NOW);
        assert_eq!(irq.take(&open()), Some(Event::Interrupt(0x61)));
        assert_eq!(irq.change().eoi().map(|e| (e.vector, e.broadcast)), Some((0x61, true)));

        // It comes between that and the word to the senders.
        let (mut irq, mail) = cpu(0);
        irq.receive(&mail);
        irq.change().mmio_write(0xf0, 0xff, NOW);
        assert!(level(&mail));
        irq.publish(&mail);
        irq.collect(&mail);
        assert_eq!((irq.refused(), irq.refused()), (vec![0x61], vec![]));
        irq.change().mmio_write(0xf0, 0x1ff, NOW);
        assert_eq!(irq.take(&open()), None);
    }

    /// The APIC has one bit for how a vector was triggered last, set when it is requested (SDM volume 3A, 13.8.4). So no I/O APIC hears of the
    /// end of a level-triggered one, if an edge with its vector came before it was served. Guests give the two different vectors.
    #[test]
    fn an_edge_after_a_level_takes_its_end_away_as_on_a_real_apic() {
        let (mut irq, mail) = cpu(0);
        for (level, collected) in [(true, 1), (false, 2)] {
            send_message(std::slice::from_ref(&mail), Message { level, ..message(0x41, 0) });
            irq.collect(&mail);
            assert!(irq.may_have(), "{collected}");
        }
        assert_eq!(irq.take(&open()), Some(Event::Interrupt(0x41)));
        assert_eq!(irq.change().eoi().map(|e| (e.vector, e.broadcast)), Some((0x41, false)));
    }

    #[test]
    fn an_init_resets_the_apic_and_what_came_before_it_is_gone() {
        let (mut irq, mail) = cpu(1);
        let to = std::slice::from_ref(&mail);
        for (delivery, vector) in [(Delivery::Fixed, 0x40), (Delivery::Nmi, 0), (Delivery::Init, 0), (Delivery::StartUp, 0x9a)] {
            send(to, Some(0), Target::All, delivery, vector, false);
        }
        assert_eq!(mail.bell.take(), request::MAIL);
        assert_eq!(irq.collect(&mail), Orders::default().init().start(0x9a));
        assert_eq!(irq.lapic.svr, 0xff, "the APIC is as after a reset");
        let mut s = open();
        assert_eq!(irq.take(&s), None);
        // One that comes after it waits, for the startup IPI.
        send(to, Some(0), Target::All, Delivery::Nmi, 0, false);
        irq.collect(&mail);
        s.activity = emu_x86cpu::Activity::Running;
        assert_eq!(irq.take(&s), Some(Event::Nmi));
        assert_eq!((irq.collect(&mail), mail.bell.take()), (Orders::default(), request::MAIL));
    }
}
