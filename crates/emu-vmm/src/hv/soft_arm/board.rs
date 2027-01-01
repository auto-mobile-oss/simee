//! What one vCPU reaches outside its registers ([`Env`]): the RAM, the GIC's registers and its own
//! timers, devices, and what its invalidations have to reach.
use std::sync::{Arc, PoisonError};
use std::time::Duration;

use emu_a64cpu::{Vector, reg};
use emu_a64interp::{Env, Tlbi};
use emu_gicv3::{DIST_SIZE, GenericTimers, IccEffect, IccReg, REDIST_STRIDE, SPI_COUNT, TimerReg};
use emu_hvf::GuestRam;

use super::smp::Inbox;
use super::{Clock, Shared};
use crate::vcpu::Cpus;

/// What the vCPU reaches outside its registers ([`Env`]), on its thread.
pub(super) struct Board<'a> {
    /// The vCPU's number.
    pub(super) idx: usize,
    pub(super) ram: Vec<Arc<GuestRam>>,
    pub(super) cpus: &'a Cpus,
    pub(super) shared: &'a Shared,
    pub(super) gic_at: Option<(u64, u64)>,
    pub(super) timers: GenericTimers,
    pub(super) clock: Clock,
    /// An access of this vCPU's may have changed what is signaled.
    pub(super) touched: bool,
    /// There are stubs, which have to hear of the guest's invalidations: these, since the last
    /// instruction.
    pub(super) native: bool,
    /// The vCPUs run translated code, which has to hear of each other's.
    pub(super) translates: bool,
    pub(super) invalidations: Vec<(Tlbi, bool)>,
    pub(super) code: Vec<Option<u64>>,
    /// What this vCPU broadcast that the others have still to hear of, and whether a `DSB` asked
    /// for them to.
    pub(super) outgoing: Inbox,
    pub(super) barrier: bool,
    /// How many times each INTID was acknowledged, since the last [`Board::taken_line`].
    pub(super) taken: [u64; TAKEN],
}

/// SGIs, PPIs and SPIs.
pub(super) const TAKEN: usize = 32 + SPI_COUNT as usize;

/// Which of the GIC's frames `address` is in, and where.
enum Frame {
    Distributor(u32),
    /// Which vCPU's, and where in it.
    Redistributor(usize, u32),
}

impl Board<'_> {
    pub(super) fn count(&self) -> u64 {
        self.clock.count()
    }

    fn frame(&self, address: u64) -> Option<Frame> {
        let (dist, redist) = self.gic_at?;
        let within = |base: u64, size: u32| address.checked_sub(base).filter(|&at| at < u64::from(size)).map(|at| at as u32);
        let redistributors = REDIST_STRIDE * self.shared.vcpus.len() as u32;
        let redistributor = |at: u32| Frame::Redistributor((at / REDIST_STRIDE) as usize, at % REDIST_STRIDE);
        within(dist, DIST_SIZE).map(Frame::Distributor).or_else(|| within(redist, redistributors).map(redistributor))
    }

    /// The INTIDs acknowledged since this was last asked, most often first.
    pub(super) fn taken_line(&mut self) -> String {
        let mut seen: Vec<(u64, usize)> = self.taken.iter().enumerate().filter(|(_, n)| **n != 0).map(|(id, n)| (*n, id)).collect();
        seen.sort_unstable_by(|a, b| b.cmp(a));
        self.taken = [0; TAKEN];
        seen.iter().take(8).map(|(n, id)| format!("{id}: {n}")).collect::<Vec<_>>().join(", ")
    }

    /// The interrupt to signal now, and the count at which a timer's line rises.
    pub(super) fn sample(&mut self) -> (Option<Vector>, u64) {
        let count = self.count();
        let mut guard = self.shared.gic();
        let gic = &mut *guard;
        let cpu = &mut gic.cpus[self.idx];
        cpu.update_timers(&self.timers, count);
        let vector = cpu.signal(&gic.dist).map(|c| if c.group1 { Vector::Irq } else { Vector::Fiq });
        (vector, self.timers.ticks_until_interrupt(count).map_or(u64::MAX, |t| count.saturating_add(t)))
    }

    /// `wfi`: until there is an interrupt to signal, masked or not, or the machine stops. Returns
    /// the ticks it took.
    pub(super) fn wait(&mut self) -> u64 {
        /// A wake is a notification; this only bounds what a lost one costs.
        const LOOK: Duration = Duration::from_secs(1);
        let from = self.count();
        let mut guard = self.shared.gic();
        loop {
            let count = self.count();
            let gic = &mut *guard;
            let cpu = &mut gic.cpus[self.idx];
            cpu.update_timers(&self.timers, count);
            if cpu.signal(&gic.dist).is_some() || self.cpus.is_stopping() {
                break;
            }
            let timer = self.timers.ticks_until_interrupt(count).map(|t| self.clock.duration(t));
            let timeout = timer.map_or(LOOK, |t| t.min(LOOK));
            guard = self.shared.vcpus[self.idx].wake.wait_timeout(guard, timeout).unwrap_or_else(PoisonError::into_inner).0;
        }
        drop(guard);
        self.touched = true;
        self.count() - from
    }
}

impl Env for Board<'_> {
    fn tlbi(&mut self, what: Tlbi, broadcast: bool) {
        if self.native {
            self.invalidations.push((what, broadcast));
        }
        if broadcast && self.shared.vcpus.len() > 1 {
            self.outgoing.tlb.push(what);
            if self.native {
                self.outgoing.stale.push(what);
            }
        }
    }

    fn dsb(&mut self) {
        self.barrier = true;
    }

    fn invalidate_code(&mut self, address: Option<u64>) {
        // This vCPU's translator has seen it; the others' have to.
        if self.translates && self.shared.vcpus.len() > 1 {
            match address {
                Some(address) => self.outgoing.add_page(address),
                None => self.outgoing.code = true,
            }
        }
        if self.native {
            self.code.push(address);
            // By address the host's own `IC IVAU` reaches every CPU; all of it has each vCPU's
            // stubs map their code anew.
            if address.is_none() && self.shared.vcpus.len() > 1 {
                self.outgoing.code = true;
            }
        }
    }

    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        for ram in &self.ram {
            // Aligned accesses of an integer's size are single copies.
            let got = match into.len() {
                4 => ram.read_u32(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                8 => ram.read_u64(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                2 => ram.read_u16(address).map(|v| into.copy_from_slice(&v.to_le_bytes())),
                _ => ram.read(address, into),
            };
            if got.is_ok() {
                return true;
            }
        }
        if let Some(ok) = self.shared.mapped.with(address, |view, at| view.read(at, into)) {
            return ok;
        }
        let size = into.len().min(8) as u8;
        let value = match self.frame(address) {
            Some(Frame::Distributor(at)) => self.shared.gic().dist.read(at, size),
            Some(Frame::Redistributor(of, at)) => self.shared.gic().cpus[of].gicr_read(at, size),
            None => {
                self.cpus.mmio_read(self.idx, address, &mut into[..usize::from(size)]);
                return true;
            }
        };
        into[..usize::from(size)].copy_from_slice(&value.to_le_bytes()[..usize::from(size)]);
        true
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        for ram in &self.ram {
            let put = match *from {
                [a, b, c, d] => ram.write_u32(address, u32::from_le_bytes([a, b, c, d])),
                [a, b, c, d, e, f, g, h] => ram.write_u64(address, u64::from_le_bytes([a, b, c, d, e, f, g, h])),
                [a, b] => ram.write_u16(address, u16::from_le_bytes([a, b])),
                _ => ram.write(address, from),
            };
            if put.is_ok() {
                return true;
            }
        }
        if let Some(ok) = self.shared.mapped.with(address, |view, at| view.write(at, from)) {
            return ok;
        }
        let size = from.len().min(8);
        let mut bytes = [0; 8];
        bytes[..size].copy_from_slice(&from[..size]);
        let value = u64::from_le_bytes(bytes);
        match self.frame(address) {
            Some(Frame::Distributor(at)) => {
                let mut guard = self.shared.gic();
                guard.dist.write(at, size as u8, value);
                // An enable, a priority or a route may be of another vCPU's interrupt.
                self.shared.poke(guard, self.shared.others(self.idx));
            }
            Some(Frame::Redistributor(of, at)) => {
                let mut guard = self.shared.gic();
                guard.cpus[of].gicr_write(at, size as u8, value);
                self.shared.poke(guard, (1 << of) & self.shared.others(self.idx));
            }
            None => {
                self.cpus.mmio_write(self.idx, address, &from[..size]);
                return true;
            }
        }
        self.touched = true;
        true
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.ram
            .iter()
            .find_map(|ram| ram.compare_exchange(address, size, current, new))
            .or_else(|| self.shared.mapped.with(address, |view, at| view.compare_exchange(at, size, current, new)).flatten())
    }

    fn read_register(&mut self, number: u16) -> Option<u64> {
        let (op0, op1, crn, crm, op2) = reg::fields(number);
        if let Some(timer) = TimerReg::decode(op0, op1, crn, crm, op2) {
            return Some(self.timers.read(timer, self.count(), self.clock.frequency));
        }
        if let Some(icc) = IccReg::decode(op0, op1, crn, crm, op2) {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            let value = gic.cpus[self.idx].icc_read(&mut gic.dist, icc);
            if matches!(icc, IccReg::Iar0 | IccReg::Iar1)
                && let Some(count) = value.and_then(|id| self.taken.get_mut(id as usize))
            {
                *count += 1;
            }
            // Reading an IAR takes the interrupt.
            self.touched = true;
            return value;
        }
        if number == reg::ISR_EL1 {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            return Some(gic.cpus[self.idx].signal(&gic.dist).map_or(0, |c| if c.group1 { 1 << 7 } else { 1 << 6 }));
        }
        eprintln!("emu: software CPU: no register S{op0}_{op1}_C{crn}_C{crm}_{op2} to read");
        None
    }

    fn write_register(&mut self, number: u16, value: u64) -> bool {
        let (op0, op1, crn, crm, op2) = reg::fields(number);
        if let Some(timer) = TimerReg::decode(op0, op1, crn, crm, op2) {
            let count = self.count();
            self.touched = true;
            return self.timers.write(timer, count, value);
        }
        if let Some(icc) = IccReg::decode(op0, op1, crn, crm, op2) {
            let mut guard = self.shared.gic();
            let gic = &mut *guard;
            let Some(effect) = gic.cpus[self.idx].icc_write(&mut gic.dist, icc, value) else { return false };
            let mut told = 0;
            if let IccEffect::Send(sgi) = effect {
                for (to, cpu) in gic.cpus.iter_mut().enumerate() {
                    if sgi.targets(cpu.affinity, to == self.idx) {
                        cpu.receive_sgi(sgi);
                        told |= 1 << to;
                    }
                }
            }
            // An SPI that ends may be pending again, at the vCPU it now goes to.
            if matches!(icc, IccReg::Eoir0 | IccReg::Eoir1 | IccReg::Dir) {
                told |= gic.routed_to((value & 0xff_ffff) as u32);
            }
            self.shared.poke(guard, told & self.shared.others(self.idx));
            self.touched = true;
            return true;
        }
        eprintln!("emu: software CPU: no register S{op0}_{op1}_C{crn}_C{crm}_{op2} to write {value:#x} to");
        false
    }
}
