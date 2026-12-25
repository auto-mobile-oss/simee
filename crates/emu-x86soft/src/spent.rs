//! Where a vCPU's time goes ([`Spent`]).
//!
//! A vCPU does one thing at a time, and turns from one to the next: the time in between belongs to the first. So the parts always add up to the
//! time since it began, and what no part of the code turned to stays with [`Part::Rest`]. What it waited for in `emu-x86cache` is taken out of
//! the part that it was in.
//!
//! A turn reads the clock. Those around a halt and a CPU given up are made always, and the waits are timed always. The ones around each way
//! into translated code, each translation and each interpreted instruction are made only with `EMU_X86_COUNT=1`.

use std::fmt;
use std::time::{Duration, Instant};

use emu_x86cache::{Took, Wait, waited};

/// What a vCPU's time goes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Part {
    /// Translated code, with the TLB's misses that it comes back from. Only when asked for, as are the next three; else it is in `Rest`.
    Running,
    Interpreting,
    /// The board's devices.
    Board,
    Translating,
    /// The waits of [`emu_x86cache::Wait`], by its names. Counted are those that weren't over at once.
    Grace,
    Exclusive,
    Parked,
    Lock,
    Serialize,
    /// A loop around a `pause`: the CPU given up, so many times. When asked for, all of the loop.
    Spinning,
    /// In `hlt`, until the thread runs again.
    Halted,
    /// Before a startup IPI.
    Unstarted,
    /// Everything else. Finding blocks, requests, and entering the handlers of interrupts and exceptions have no part of their own.
    #[default]
    Rest,
}

impl Part {
    pub const ALL: [Part; 13] = [
        Part::Running,
        Part::Interpreting,
        Part::Board,
        Part::Translating,
        Part::Grace,
        Part::Exclusive,
        Part::Parked,
        Part::Lock,
        Part::Serialize,
        Part::Spinning,
        Part::Halted,
        Part::Unstarted,
        Part::Rest,
    ];

    fn of(wait: Wait) -> Part {
        match wait {
            Wait::Grace => Part::Grace,
            Wait::Exclusive => Part::Exclusive,
            Wait::Parked => Part::Parked,
            Wait::Lock => Part::Lock,
            Wait::Serialize => Part::Serialize,
        }
    }
}

/// What a loop around a `pause` is made of.
const LOOP: [Part; 3] = [Part::Running, Part::Interpreting, Part::Rest];
/// The most instructions that the interpreter has from one `pause` of a loop to the next.
const SHORT: u64 = 8;

/// A vCPU's time, by [`Part`].
#[derive(Clone, Copy, Default)]
pub struct Spent {
    parts: [Took; Part::ALL.len()],
    /// What it does now, and since when. No time while it doesn't run.
    now: Part,
    since: Option<Instant>,
    /// Whether the hot paths are timed too.
    asked: bool,
    /// What its thread had waited when that was last taken over.
    waited: [Took; Wait::ALL.len()],
}

/// A vCPU's last `pause`: where, how many instructions had been interpreted, and [`LOOP`]'s parts then.
#[derive(Clone, Copy, Default)]
pub(crate) struct Paused {
    rip: u64,
    interpreted: u64,
    parts: [Took; LOOP.len()],
}

impl Spent {
    pub fn on(&self, part: Part) -> Took {
        self.parts[part as usize]
    }

    /// The time since it began, or from there to its end: all parts together.
    pub fn all(&self) -> Duration {
        self.parts.iter().map(Took::time).sum()
    }

    /// On the vCPU's thread, as is everything below but [`Spent::until`].
    pub(crate) fn start(&mut self, asked: bool) {
        *self = Spent { asked, since: Some(Instant::now()), waited: waited(), ..Spent::default() };
    }

    pub(crate) fn end(&mut self) {
        self.back_to(Part::Rest);
        self.since = None;
    }

    /// As it is at `now`, for another thread.
    pub(crate) fn until(mut self, now: Instant) -> Spent {
        self.close(now);
        self.since = None;
        self
    }

    /// Takes over what the thread has waited. Reads no clock.
    pub(crate) fn collect(&mut self) {
        let Some(since) = &mut self.since else { return };
        let waited = waited();
        // As most often.
        if waited == self.waited {
            return;
        }
        for ((wait, now), before) in Wait::ALL.into_iter().zip(waited).zip(self.waited) {
            let ns = now.ns - before.ns;
            let part = &mut self.parts[Part::of(wait) as usize];
            part.ns += ns;
            part.times += now.times - before.times;
            // Each was after `since`, so this leaves the time around them.
            *since += Duration::from_nanos(ns);
        }
        self.waited = waited;
    }

    fn close(&mut self, now: Instant) {
        if let Some(since) = &mut self.since {
            self.parts[self.now as usize].ns += now.saturating_duration_since(*since).as_nanos() as u64;
            *since = now;
        }
    }

    /// Turns to `part`, and answers what it did before.
    pub(crate) fn turn_to(&mut self, part: Part) -> Part {
        let before = self.now;
        if part != before {
            self.back_to(part);
            self.parts[part as usize].times += u64::from(self.since.is_some());
        }
        before
    }

    /// The same without counting another time.
    pub(crate) fn back_to(&mut self, part: Part) {
        if self.since.is_some() {
            self.collect();
            self.close(Instant::now());
        }
        self.now = part;
    }

    /// [`Spent::turn_to`] on a hot path: only when that was asked for.
    #[inline]
    pub(crate) fn enter(&mut self, part: Part) -> Part {
        if self.asked { self.turn_to(part) } else { self.now }
    }

    /// [`Spent::back_to`] what [`Spent::enter`] answered.
    #[inline]
    pub(crate) fn leave(&mut self, before: Part) {
        if self.asked && before != self.now {
            self.back_to(before);
        }
    }

    /// A `pause` at `rip`, the `interpreted`th instruction of the interpreter's. With few of those since the last one there, it was a turn of a
    /// loop that waits, and all its time goes to [`Part::Spinning`].
    pub(crate) fn pause(&mut self, last: &mut Paused, rip: u64, interpreted: u64) {
        if rip == last.rip && interpreted - last.interpreted <= SHORT {
            for (part, before) in LOOP.into_iter().zip(last.parts) {
                let part = &mut self.parts[part as usize];
                let ns = part.ns - before.ns;
                *part = before;
                self.parts[Part::Spinning as usize].ns += ns;
            }
        }
        *last = Paused { rip, interpreted, parts: LOOP.map(|part| self.on(part)) };
    }
}

/// Milliseconds, and how many times in brackets: `512.0 ms: 0.8 translating (52), 0.1 grace (3), 400.2 halted (17), 110.9 not accounted for`.
impl fmt::Display for Spent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |part| 1e3 * self.on(part).time().as_secs_f64();
        write!(f, "{:.1} ms: ", 1e3 * self.all().as_secs_f64())?;
        for part in Part::ALL {
            let times = self.on(part).times;
            if part != Part::Rest && times > 0 {
                write!(f, "{:.1} {} ({times}), ", ms(part), format!("{part:?}").to_lowercase())?;
            }
        }
        write!(f, "{:.1} {}", ms(Part::Rest), if self.asked { "not accounted for" } else { "running or not accounted for" })
    }
}

/// The same, as the other [`Counters`](crate::Counters) are printed.
impl fmt::Debug for Spent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::count::Count;
    use crate::mailbox::request;
    use crate::mmu::tests::{Rig, kernel};
    use crate::translate::Translator;
    use crate::vcpu::Vcpu;

    const FOR: Duration = Duration::from_millis(200);
    const AT: u64 = 0x8_0000;

    /// Runs `code` for [`FOR`] with everything timed.
    fn run(translate: bool, code: &[u8]) -> Spent {
        let mut r = Rig::new(1);
        if translate {
            r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 1).expect("a translator"));
            r.inner.mail[0].bell.set_area(r.inner.translator.as_ref().expect("just made").area(0));
        }
        assert!(r.inner.memory.write(AT, code));
        let mut s = kernel();
        s.rip = AT;
        let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, s);
        cpu.count = Some(Box::<Count>::default());
        let (mail, begin) = (&r.inner.mail, Instant::now());
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(FOR);
                mail[0].bell.request(request::STOP);
            });
            cpu.run();
        });
        let (spent, outside) = (r.inner.counters(0).spent, begin.elapsed());
        println!("{}, translated: {translate}: {spent}", code.len());
        assert!(FOR.mul_f64(0.9) <= spent.all() && spent.all() <= outside, "{spent}, of {outside:?}");
        spent
    }

    fn hosts() -> impl Iterator<Item = bool> {
        [false, true].into_iter().filter(|t| !t || cfg!(all(target_os = "linux", target_arch = "x86_64")))
    }

    /// A scheduler can keep the thread away for long, wherever it is. So one good run of a few is enough.
    fn some_run(translate: bool, code: &[u8], good: impl Fn(&Spent) -> bool) {
        assert!((0..5).any(|_| good(&run(translate, code))));
    }

    #[test]
    fn a_loop_is_run_or_interpreted_and_one_around_a_pause_spins() {
        for translate in hosts() {
            let (part, not) = if translate { (Part::Running, Part::Interpreting) } else { (Part::Interpreting, Part::Running) };
            // inc eax; jmp back to it
            some_run(translate, &[0xff, 0xc0, 0xeb, 0xfc], |busy| {
                assert_eq!(busy.on(Part::Spinning).ns, 0);
                busy.on(part).time() > busy.all().mul_f64(0.6) && busy.on(not).time() < busy.all().mul_f64(0.1)
            });
            // pause; jmp back to it
            some_run(translate, &[0xf3, 0x90, 0xeb, 0xfc], |waits| waits.on(Part::Spinning).time() > waits.all().mul_f64(0.8));
        }
    }

    #[test]
    fn hot_paths_read_the_clock_only_when_asked_to() {
        let mut spent = Spent::default();
        assert_eq!((spent.turn_to(Part::Halted), spent.all()), (Part::Rest, Duration::ZERO), "it hasn't begun");
        spent.start(false);
        let before = spent.since;
        let was = spent.enter(Part::Running);
        spent.leave(was);
        assert_eq!((spent.since, spent.on(Part::Running)), (before, Took::default()));
        spent.start(true);
        let was = spent.enter(Part::Interpreting);
        let nested = spent.enter(Part::Interpreting);
        std::thread::sleep(Duration::from_millis(2));
        spent.leave(nested);
        spent.leave(was);
        let took = spent.on(Part::Interpreting);
        assert!(took.times == 1 && took.time() >= Duration::from_millis(2), "{spent}");
        let text = spent.to_string();
        assert!(text.contains(" interpreting (1), ") && text.ends_with(" not accounted for"), "{text}");
    }

    /// With the cache's own waits: another vCPU that stays inside, and a thread that has the lock.
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    #[test]
    fn what_holds_a_translation_up_is_not_translating() {
        use std::sync::mpsc;

        use emu_x86cache::{BlockId, Host, Patch};

        /// Is asked with the lock held.
        struct Slow(mpsc::Sender<()>);

        impl Host for Slow {
            fn write(&self, _: u32, _: &[u8]) {}
            fn stored(&self, _: BlockId) {}
            fn close(&self, _: u32) {}
            fn patch(&self, _: Patch) {}
            fn serialize(&self) {}
            fn forget(&self, cpu: usize) {
                if cpu != 0 {
                    return;
                }
                self.0.send(()).expect("it listens");
                std::thread::sleep(FOR);
            }
            fn clear_write_tags(&self, _: usize, _: u64) {}
            fn poke(&self, _: usize) {}
        }

        const OTHER: u64 = AT + 0x1000;
        for part in [Part::Grace, Part::Lock] {
            let mut r = Rig::new(2);
            r.inner.translator = Some(Translator::new(r.inner.decodes, 1 << 20, 256, 2).expect("a translator"));
            for at in [AT, OTHER] {
                // nop; ret
                assert!(r.inner.memory.write(at, &[0x90, 0xc3]));
            }
            let mut cpu = Vcpu::new(&r.inner, 0, &r.devices, kernel());
            cpu.bus.enter();
            let code = r.inner.code().expect("a translator");
            let cache = &code.translator.cache;
            let mut translate = |rip| {
                let s = cpu.regs.get_mut();
                (s.rip, s.gpr[4]) = (rip, 0x9_0800);
                let begin = Instant::now();
                cpu.bus.counters.spent.start(true);
                assert!(cpu.translated(code).is_ok());
                cpu.bus.counters.spent.end();
                (cpu.bus.counters.spent, begin.elapsed())
            };
            translate(AT);
            // The page may have a write tag, so a translation waits for whoever is inside.
            assert!(cache.allow_writes(OTHER, || ()));
            let (spent, outside) = std::thread::scope(|scope| {
                if part == Part::Grace {
                    let (inside, bell) = (r.inner.grace.enter(1).expect("no step"), &r.inner.mail[1].bell);
                    scope.spawn(move || {
                        while !bell.is_rung() {
                            std::thread::yield_now();
                        }
                        std::thread::sleep(FOR);
                        drop(inside);
                    });
                } else {
                    let (has, wait) = mpsc::channel();
                    scope.spawn(move || cache.written(AT, !0, &Slow(has)).gone().len());
                    wait.recv().expect("it has the lock");
                }
                translate(OTHER)
            });
            println!("{spent}, of {outside:?}");
            let waited = spent.on(part);
            assert!(waited.times == 1 && waited.time() > FOR / 2, "{part:?}: {spent}");
            assert_eq!(spent.on(Part::Translating).times, 1, "{spent}");
            // Which it would be over if the wait were in two parts.
            assert!(spent.all() <= outside, "{spent}, of {outside:?}");
        }
    }
}
