//! What vCPUs do to each other: interrupts that wake or stop one, the invalidations one
//! broadcasts and the others make ([`emu_shootdown`]), and PSCI's on and off.
use std::sync::atomic::Ordering;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use emu_a64cpu::CpuState;
use emu_a64interp::Mmu;
use emu_a64run::Translator;
use emu_a64walk::stale::Stale;
use emu_a64walk::tlb::Batch;
use emu_gicv3::{Cpu, Distributor, INTID_LIMIT};
use emu_shootdown::Shootdown;

use super::super::psci::{CpuSlot, Power};
use super::native_el0::{self, Native};
use super::{Gic, HostMap, Shared, Vcpu};
use crate::vcpu::{Cpus, StopReason};

/// What one vCPU has been asked by the others to drop. Bounded, whatever the guest runs
/// ([`Batch`]).
#[derive(Clone, Copy, Default)]
pub(super) struct Inbox {
    pub(super) tlb: Batch,
    /// The same operations for native stubs, by address: a batch past its size is everything.
    pub(super) stale: Stale,
    /// `IC IALLU`: all of the instruction cache.
    pub(super) code: bool,
    /// `IC IVAU`, for translated code, which the host's own doesn't reach: the pages, by physical
    /// address. More than these are `code`.
    pages: [u64; PAGES],
    pages_len: usize,
}

const PAGES: usize = 16;

/// What one vCPU has of its own that holds what the guest may invalidate.
pub(super) struct Caches<'a> {
    pub(super) mmu: &'a mut Mmu,
    pub(super) native: Option<&'a mut Native>,
    pub(super) translator: &'a mut Option<Translator>,
    /// The registers the guest's tables are read by, where a stub is running guest code as this is served.
    pub(super) cpu: Option<&'a CpuState>,
}

impl Inbox {
    pub(super) fn is_empty(&self) -> bool {
        self.tlb.len == 0 && !self.code && self.pages_len == 0
    }

    /// Adds the page of a physical address whose code may have changed.
    pub(super) fn add_page(&mut self, address: u64) {
        let page = address & !0xfff;
        if self.code || self.pages[..self.pages_len].contains(&page) {
            return;
        }
        match self.pages.get_mut(self.pages_len) {
            Some(slot) => {
                *slot = page;
                self.pages_len += 1;
            }
            None => self.code = true,
        }
    }

    fn add(&mut self, other: &Inbox) {
        for &what in other.tlb.items.iter().take(other.tlb.len) {
            self.tlb.push(what);
        }
        self.stale.merge(&other.stale);
        self.code |= other.code;
        for &page in &other.pages[..other.pages_len] {
            self.add_page(page);
        }
    }
}

impl Gic {
    /// The vCPUs SPI `intid` goes to, one bit each; none for another INTID.
    pub(super) fn routed_to(&self, intid: u32) -> u32 {
        if !(32..INTID_LIMIT).contains(&intid) {
            return 0;
        }
        let (word, bit) = ((intid - 32) / 32, 1 << (intid % 32));
        let goes = |cpu: &Cpu| self.dist.routed(word, cpu.affinity) & bit != 0;
        self.cpus.iter().enumerate().filter(|(_, cpu)| goes(cpu)).fold(0, |mask, (i, _)| mask | 1 << i)
    }
}

impl Shared {
    pub(super) fn new(count: usize, live: bool) -> Shared {
        let cpus = (0..count).map(|i| Cpu::new(i as u16, i as u32, i == count - 1)).collect();
        let vcpu = |_| Vcpu {
            wake: Condvar::new(),
            changed: true.into(),
            running: native_el0::Running::new(0),
            shot: false.into(),
            nudge: native_el0::Wake::default(),
        };
        Shared {
            gic: Mutex::new(Gic { dist: Distributor::new(), cpus }),
            vcpus: (0..count).map(vcpu).collect(),
            slots: (0..count).map(|i| CpuSlot::new(if i == 0 { Power::On } else { Power::Off })).collect(),
            shootdown: Shootdown::new(count),
            mapped: HostMap::default(),
            live,
            #[cfg(test)]
            storm: false.into(),
        }
    }

    pub(super) fn gic(&self) -> MutexGuard<'_, Gic> {
        self.gic.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Every vCPU but `idx`, one bit each.
    pub(super) fn others(&self, idx: usize) -> u32 {
        ((1 << self.vcpus.len()) - 1) & !(1 << idx)
    }

    /// The vCPUs in `mask`.
    fn of(&self, mask: u32) -> impl Iterator<Item = (usize, &Vcpu)> {
        self.vcpus.iter().enumerate().filter(move |(i, _)| mask & (1 << i) != 0)
    }

    /// Has a vCPU that runs guest code, natively too, look again.
    fn interrupt(vcpu: &Vcpu) {
        // `SeqCst` with the vCPU's telling of its thread: one of the two sees the other.
        vcpu.changed.store(true, Ordering::SeqCst);
        if let Some((pid, tid)) = native_el0::unpacked(vcpu.running.load(Ordering::SeqCst)) {
            native_el0::kick(pid, tid);
        }
    }

    /// Has a vCPU serve what was posted to it, without stopping the guest code that runs for it: where that is a
    /// stub's thread, the vCPU looks at the stub, and only what can't be made under it stops it.
    fn tap(vcpu: &Vcpu) {
        vcpu.shot.store(true, Ordering::SeqCst);
        vcpu.nudge.post();
    }

    /// The GIC changed, under `guard`, for the vCPUs in `mask`: whether they run or wait, they ask
    /// it again.
    pub(super) fn poke(&self, guard: MutexGuard<'_, Gic>, mask: u32) {
        self.of(mask).for_each(|(_, vcpu)| Self::interrupt(vcpu));
        drop(guard);
        self.of(mask).for_each(|(_, vcpu)| vcpu.wake.notify_all());
    }

    /// vCPU `idx` waits in `wait`, running no guest code: no shootdown waits for it, and it does
    /// what it was asked before its next instruction.
    pub(super) fn asleep<T>(&self, idx: usize, wait: impl FnOnce() -> T) -> T {
        self.shootdown.leave(idx);
        let out = wait();
        self.shootdown.enter(idx);
        out
    }

    /// vCPU `idx`, between two instructions, drops what the others asked it to.
    pub(super) fn serve(&self, idx: usize, own: &mut Caches<'_>) {
        #[cfg(test)]
        if self.storm.load(Ordering::SeqCst) {
            self.vcpus[idx].shot.store(true, Ordering::SeqCst);
            self.vcpus[idx].nudge.post();
        }
        self.shootdown.serve(idx, |asked| {
            for &what in asked.tlb.items.iter().take(asked.tlb.len) {
                own.mmu.flush(what);
            }
            if let Some(native) = own.native.as_deref_mut() {
                native.note(&asked.stale);
            }
            if asked.tlb.len != 0
                && let Some(translator) = own.translator
            {
                translator.flush_tlb();
            }
            if asked.code
                && let Some(native) = own.native.as_deref_mut()
            {
                native.code_changed(None);
            }
            if let (Some(native), Some(cpu)) = (own.native.as_deref_mut(), own.cpu) {
                native.settle(cpu);
            }
            if let Some(translator) = own.translator {
                if asked.code {
                    translator.code_changed(None);
                }
                for &page in &asked.pages[..asked.pages_len] {
                    translator.code_changed(Some(page));
                }
            }
        });
    }

    /// The `DSB` of vCPU `idx` after it broadcast `asked`: until no other vCPU can run guest code
    /// with what that drops.
    pub(super) fn shoot_down(&self, idx: usize, asked: &Inbox, cpus: &Cpus, own: &mut Caches<'_>) {
        let others = self.others(idx);
        let mut waits = [0; super::MAX_CPUS as usize];
        for (to, vcpu) in self.of(others) {
            waits[to] = self.shootdown.post(to, |inbox| inbox.add(asked));
            if self.live {
                Self::tap(vcpu);
            } else {
                Self::interrupt(vcpu);
            }
        }
        for (to, _) in self.of(others) {
            let mut looks = 0u32;
            while !self.shootdown.complete(to, waits[to]) && !cpus.is_stopping() {
                // The one waited for may be waiting for this one.
                self.serve(idx, own);
                looks = looks.saturating_add(1);
                match looks {
                    0..64 => std::hint::spin_loop(),
                    64..4096 => std::thread::yield_now(),
                    _ => std::thread::sleep(Duration::from_micros(50)),
                }
            }
        }
    }

    /// Waits for PSCI `CPU_ON` of vCPU `idx`, which the boot CPU needs only after a `CPU_OFF`: where
    /// to start and its X0, or `None` when the machine stops instead.
    pub(super) fn turned_on(&self, idx: usize, cpus: &Cpus) -> Option<(u64, u64)> {
        let slot = &self.slots[idx];
        let mut power = slot.power.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if cpus.is_stopping() {
                return None;
            }
            if let Power::Pending { entry, ctx } = *power {
                *power = Power::On;
                return Some((entry, ctx));
            }
            power = slot.cv.wait_timeout(power, Duration::from_secs(1)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// vCPU `idx` made `CPU_OFF`. With none left on, nothing would ever run again.
    pub(super) fn turn_off(&self, idx: usize, cpus: &Cpus) {
        *self.slots[idx].power.lock().unwrap_or_else(PoisonError::into_inner) = Power::Off;
        let off = |s: &CpuSlot| *s.power.lock().unwrap_or_else(PoisonError::into_inner) == Power::Off;
        if self.slots.iter().all(off) {
            cpus.request_stop(StopReason::Fault(format!("vcpu{idx}: the guest turned its last CPU off")));
        }
    }

    pub(super) fn force_exit_all(&self) {
        // Under the lock: a vCPU between its look and its wait hears the notification.
        let guard = self.gic();
        self.poke(guard, (1 << self.vcpus.len()) - 1);
        for slot in &self.slots {
            let _power = slot.power.lock().unwrap_or_else(PoisonError::into_inner);
            slot.cv.notify_all();
        }
    }
}
