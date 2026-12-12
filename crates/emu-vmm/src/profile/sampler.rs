//! The sampler: when to sample, what one sample of one vCPU is, and what sampling costs the guest.
//!
//! A hypervisor backend implements [`VcpuRegs`]: stop a vCPU (or catch it at its next exit), read
//! the registers a sample needs, walk its stack, let it run. On Hypervisor.framework a vCPU's
//! registers are read on its own thread, so the backend kicks it out of the guest
//! (`hv_vcpus_exit`) and samples in its exit path; the time that vCPU spends out of the guest is
//! what the profiler costs it, and [`Overhead`] adds it up. Everything here is pure: time comes
//! from the caller's clock.
//!
//! The schedule runs a round (every vCPU once) per period. A round that runs late doesn't make
//! the next ones bunch up to catch up: the rounds that were due meanwhile are counted as missed
//! and the next is a whole period on. When the profiler's cost passes its budget (a share of the
//! vCPUs' time), the rate halves, down to [`MIN_RATE_HZ`].

use sim_trace::profile::{Mode, Sample, Stop};

use super::mmu::{PhysMem, Translation};
use super::unwind::{MAX_DEPTH, unwind};

/// The registers a sample reads from a running vCPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Regs {
    pub pc: u64,
    /// x29.
    pub fp: u64,
    /// PSTATE (CPSR): its M field gives the exception level.
    pub pstate: u64,
    pub translation: Translation,
}

impl Regs {
    /// The exception level PSTATE.M says the vCPU was at.
    pub fn el(&self) -> u8 {
        (self.pstate >> 2 & 3) as u8
    }
}

/// What a vCPU was doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VcpuState {
    Running(Regs),
    /// Halted in WFI: idle.
    Idle,
}

/// Reads one vCPU: a hypervisor backend's half of the profiler.
pub trait VcpuRegs {
    fn vcpus(&self) -> u32;
    /// vCPU `vcpu`'s state now; `None` if it can't be read (it is stopping, or gone).
    fn read(&mut self, vcpu: u32) -> Option<VcpuState>;
}

/// `WFI`'s encoding.
const WFI: u32 = 0xd503_207f;

/// Whether the vCPU stopped right after a `WFI`: it was halted waiting for an interrupt. On
/// Hypervisor.framework an idle vCPU waits inside `hv_vcpu_run` (the framework handles the WFI
/// with its in-kernel GIC and timer), so a kick finds it there, with PC past the instruction, and
/// the sample is idle rather than the kernel's idle loop. Measured on an API 35 guest: every one
/// of 40,854 kernel samples in `cpu_do_idle` was at the instruction after its `wfi`.
pub fn halted_in_wfi(mem: &impl PhysMem, regs: &Regs) -> bool {
    let at = regs.translation.strip(regs.pc).wrapping_sub(4);
    let Ok(ipa) = regs.translation.translate(mem, at) else { return false };
    let Some(word) = mem.read_u64(ipa & !7) else { return false };
    let insn = if ipa & 4 == 0 { word as u32 } else { (word >> 32) as u32 };
    insn == WFI
}

/// One sample of a vCPU in `state` at `ts_ns`.
pub fn sample(mem: &impl PhysMem, vcpu: u32, ts_ns: u64, state: VcpuState, max_depth: usize) -> Sample {
    match state {
        VcpuState::Idle => Sample { ts_ns, vcpu, mode: Mode::Idle, pcs: Vec::new(), stop: Stop::NotWalked },
        VcpuState::Running(regs) => {
            let (pcs, stop) = unwind(&regs.translation, mem, regs.pc, regs.fp, max_depth);
            Sample { ts_ns, vcpu, mode: Mode::of_el(regs.el()), pcs, stop }
        }
    }
}

pub const MIN_RATE_HZ: u32 = 10;
pub const MAX_RATE_HZ: u32 = 10_000;
pub const DEFAULT_RATE_HZ: u32 = 1_000;
/// The share of the vCPUs' time the profiler may take before it halves its rate.
pub const DEFAULT_BUDGET: f64 = 0.05;
/// Rounds before the budget is checked, so one slow first round doesn't halve the rate.
const BUDGET_WARMUP_ROUNDS: u64 = 50;

/// When rounds are due.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    period_ns: u64,
    start_ns: u64,
    end_ns: u64,
    next_ns: u64,
    rounds: u64,
    missed: u64,
}

impl Schedule {
    /// `rate_hz` rounds a second for `duration_ns`, from `now_ns`.
    pub fn new(rate_hz: u32, duration_ns: u64, now_ns: u64) -> Result<Schedule, String> {
        if !(MIN_RATE_HZ..=MAX_RATE_HZ).contains(&rate_hz) {
            return Err(format!("rate {rate_hz} Hz is outside {MIN_RATE_HZ}..={MAX_RATE_HZ}"));
        }
        if duration_ns == 0 {
            return Err("a profile needs a duration".into());
        }
        let period_ns = 1_000_000_000 / u64::from(rate_hz);
        Ok(Schedule { period_ns, start_ns: now_ns, end_ns: now_ns.saturating_add(duration_ns), next_ns: now_ns, rounds: 0, missed: 0 })
    }

    /// When the next round is due; `None` once the duration is over.
    pub fn due(&self) -> Option<u64> {
        (self.next_ns < self.end_ns).then_some(self.next_ns)
    }

    /// A round ran at `now_ns`: the next is due a period after the one that was, skipping (and
    /// counting) any that came due while it was late.
    pub fn ran(&mut self, now_ns: u64) {
        self.rounds += 1;
        let next = self.next_ns.saturating_add(self.period_ns);
        // A round ending just as the next is due hasn't missed it.
        if now_ns > next {
            let late = (now_ns - next).div_ceil(self.period_ns);
            self.missed += late;
            self.next_ns = next.saturating_add(late * self.period_ns);
        } else {
            self.next_ns = next;
        }
    }

    pub fn rate_hz(&self) -> f64 {
        1e9 / self.period_ns as f64
    }

    /// Halves the rate, as long as it stays at or above [`MIN_RATE_HZ`]. Says whether it did.
    fn slow_down(&mut self) -> bool {
        let slower = self.period_ns * 2;
        if 1_000_000_000 / slower < u64::from(MIN_RATE_HZ) {
            return false;
        }
        self.next_ns = self.next_ns.saturating_sub(self.period_ns).saturating_add(slower);
        self.period_ns = slower;
        true
    }

    pub fn rounds(&self) -> u64 {
        self.rounds
    }

    pub fn missed(&self) -> u64 {
        self.missed
    }

    pub fn start_ns(&self) -> u64 {
        self.start_ns
    }
}

/// The time each vCPU spent being sampled instead of running the guest.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Overhead {
    paused_ns: Vec<u64>,
    samples: u64,
}

impl Overhead {
    pub fn new(vcpus: u32) -> Overhead {
        Overhead { paused_ns: vec![0; vcpus as usize], samples: 0 }
    }

    pub fn record(&mut self, vcpu: u32, paused_ns: u64) {
        if let Some(p) = self.paused_ns.get_mut(vcpu as usize) {
            *p = p.saturating_add(paused_ns);
        }
        self.samples += 1;
    }

    pub fn paused_ns(&self) -> &[u64] {
        &self.paused_ns
    }

    pub fn samples(&self) -> u64 {
        self.samples
    }

    /// The share of the vCPUs' time over `elapsed_ns` spent sampling.
    pub fn fraction(&self, elapsed_ns: u64) -> f64 {
        let capacity = elapsed_ns as f64 * self.paused_ns.len() as f64;
        if capacity <= 0.0 { 0.0 } else { self.paused_ns.iter().sum::<u64>() as f64 / capacity }
    }

    /// The mean cost of one sample.
    pub fn per_sample_ns(&self) -> u64 {
        self.paused_ns.iter().sum::<u64>().checked_div(self.samples).unwrap_or(0)
    }
}

/// Runs the schedule's rounds over a [`VcpuRegs`] and keeps the samples.
pub struct Profiler {
    pub schedule: Schedule,
    pub overhead: Overhead,
    pub samples: Vec<Sample>,
    /// Samples not kept once `max_samples` were.
    pub dropped: u64,
    /// vCPU reads that failed.
    pub unreadable: u64,
    /// Times the rate was halved to stay in budget.
    pub slowed: u32,
    max_samples: usize,
    max_depth: usize,
    budget: f64,
    /// Since the rate last changed: when, the vCPUs' paused time then, and rounds.
    window: (u64, u64, u64),
}

impl Profiler {
    pub fn new(schedule: Schedule, vcpus: u32, max_samples: usize) -> Profiler {
        let window = (schedule.start_ns(), 0, 0);
        Profiler {
            window,
            schedule,
            overhead: Overhead::new(vcpus),
            samples: Vec::new(),
            dropped: 0,
            unreadable: 0,
            slowed: 0,
            max_samples,
            max_depth: MAX_DEPTH,
            budget: DEFAULT_BUDGET,
        }
    }

    /// Sets the share of the vCPUs' time sampling may take.
    pub fn with_budget(mut self, budget: f64) -> Profiler {
        self.budget = budget;
        self
    }

    pub fn with_max_depth(mut self, depth: usize) -> Profiler {
        self.max_depth = depth;
        self
    }

    /// One round: each vCPU read, sampled and timed on `now` (nanoseconds, the host's monotonic
    /// clock). Samples carry the time their vCPU was read.
    pub fn round(&mut self, vcpus: &mut impl VcpuRegs, mem: &impl PhysMem, now: &mut impl FnMut() -> u64) {
        for vcpu in 0..vcpus.vcpus() {
            let t0 = now();
            let state = vcpus.read(vcpu);
            let Some(state) = state else {
                self.missed_read(vcpu, now().saturating_sub(t0));
                continue;
            };
            let s = sample(mem, vcpu, t0, state, self.max_depth);
            let paused = now().saturating_sub(t0);
            self.record(s, paused);
        }
        self.end_round(now());
    }

    /// The deepest walk a sample takes.
    pub fn max_depth(&self) -> usize {
        self.max_depth
    }

    /// Keeps a sample (taken elsewhere: a backend that samples each vCPU on its own thread) that
    /// held its vCPU out of the guest for `paused_ns`.
    pub fn record(&mut self, s: Sample, paused_ns: u64) {
        self.overhead.record(s.vcpu, paused_ns);
        if self.samples.len() < self.max_samples {
            self.samples.push(s);
        } else {
            self.dropped += 1;
        }
    }

    /// vCPU `vcpu` couldn't be read; trying cost it `paused_ns`.
    pub fn missed_read(&mut self, vcpu: u32, paused_ns: u64) {
        self.unreadable += 1;
        self.overhead.record(vcpu, paused_ns);
    }

    /// The round's reads are done at `end`: schedules the next, and halves the rate when the
    /// cost since it last changed is over budget.
    pub fn end_round(&mut self, end: u64) {
        self.schedule.ran(end);
        // The budget is judged on the time since the rate last changed, not the whole run's.
        let (since, paused_then, rounds) = &mut self.window;
        *rounds += 1;
        let paused: u64 = self.overhead.paused_ns().iter().sum();
        let capacity = end.saturating_sub(*since) as f64 * self.overhead.paused_ns().len() as f64;
        let over = capacity > 0.0 && (paused - *paused_then) as f64 / capacity > self.budget;
        if *rounds >= BUDGET_WARMUP_ROUNDS && over && self.schedule.slow_down() {
            self.slowed += 1;
            self.window = (end, paused, 0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::mmu::testing::*;
    use super::*;

    const MS: u64 = 1_000_000;

    #[test]
    fn a_vcpu_just_past_a_wfi_is_halted_and_one_anywhere_else_is_not() {
        let mut t = Tables::new(12, 48);
        let (root0, root1) = (t.page(), t.page());
        let text = 0xffff_ffc0_0801_0000u64;
        t.map_page(root1, text, RAM_BASE + 0x2000);
        // dsb sy; wfi; ret (cpu_do_idle), and a nop at +12.
        t.write_u64(RAM_BASE + 0x2000, 0xd503_207f_d503_3f9f);
        t.write_u64(RAM_BASE + 0x2008, 0xd503_201f_d65f_03c0);
        let translation = Translation { sctlr: 1, tcr: TCR_4K_48, ttbr0: root0, ttbr1: root1 };
        let at = |pc| Regs { pc, fp: 0, pstate: 0b0101, translation };
        assert!(halted_in_wfi(&t.ram, &at(text + 8)), "past the wfi");
        // A pointer-authenticated or tagged PC is stripped first.
        assert!(halted_in_wfi(&t.ram, &at((text + 8) & !(0xff << 56) | 0x5a << 56)));
        assert!(!halted_in_wfi(&t.ram, &at(text + 4)), "on the wfi, not yet halted");
        assert!(!halted_in_wfi(&t.ram, &at(text + 12)), "past the ret");
        assert!(!halted_in_wfi(&t.ram, &at(text + 0x1000 + 4)), "unmapped");
    }

    #[test]
    fn rounds_come_a_period_apart_until_the_duration_ends() {
        let mut s = Schedule::new(1000, 5 * MS, 100).expect("schedule");
        let mut at = Vec::new();
        while let Some(due) = s.due() {
            at.push(due);
            s.ran(due + 10_000);
        }
        assert_eq!(at, [100, 100 + MS, 100 + 2 * MS, 100 + 3 * MS, 100 + 4 * MS]);
        assert_eq!((s.rounds(), s.missed()), (5, 0));
        assert_eq!(s.rate_hz(), 1000.0);
    }

    #[test]
    fn a_late_round_skips_what_came_due_instead_of_bunching_up() {
        let mut s = Schedule::new(1000, 100 * MS, 0).expect("schedule");
        s.ran(3 * MS + 5);
        assert_eq!((s.due(), s.missed()), (Some(4 * MS), 3));
        s.ran(4 * MS + 1);
        assert_eq!((s.due(), s.missed()), (Some(5 * MS), 3));
    }

    #[test]
    fn a_round_ending_just_as_the_next_is_due_misses_nothing() {
        let mut s = Schedule::new(1000, 100 * MS, 0).expect("schedule");
        s.ran(MS);
        assert_eq!((s.due(), s.missed()), (Some(MS), 0), "due now, not skipped");
        s.ran(2 * MS + 1);
        assert_eq!((s.due(), s.missed()), (Some(3 * MS), 1));
    }

    #[test]
    fn rates_and_durations_are_checked() {
        assert!(Schedule::new(0, MS, 0).is_err());
        assert!(Schedule::new(MAX_RATE_HZ + 1, MS, 0).is_err());
        assert!(Schedule::new(1000, 0, 0).is_err());
        assert!(Schedule::new(MAX_RATE_HZ, u64::MAX, u64::MAX).is_ok(), "the end saturates");
    }

    #[test]
    fn overhead_is_the_paused_share_of_every_vcpus_time() {
        let mut o = Overhead::new(2);
        o.record(0, 30_000);
        o.record(1, 10_000);
        // A vCPU it doesn't know adds no time.
        o.record(7, 99);
        assert_eq!(o.paused_ns(), [30_000, 10_000]);
        // 40 µs of 2 vCPUs × 1 ms.
        assert!((o.fraction(MS) - 0.02).abs() < 1e-12);
        assert_eq!(o.per_sample_ns(), 13_333);
        assert_eq!(Overhead::new(0).fraction(MS), 0.0);
        assert_eq!(Overhead::new(1).per_sample_ns(), 0);
    }

    /// A guest with one vCPU in the kernel, one in a process and one idle; reading costs
    /// `cost_ns` of the fake clock.
    struct Fake {
        regs: [Option<VcpuState>; 3],
        clock: std::rc::Rc<std::cell::Cell<u64>>,
        cost_ns: u64,
    }

    impl VcpuRegs for Fake {
        fn vcpus(&self) -> u32 {
            3
        }

        fn read(&mut self, vcpu: u32) -> Option<VcpuState> {
            self.clock.set(self.clock.get() + self.cost_ns);
            self.regs[vcpu as usize]
        }
    }

    fn guest(cost_ns: u64) -> (Tables, Fake) {
        let mut t = Tables::new(12, 48);
        let (root0, root1) = (t.page(), t.page());
        let stack = 0xffff_ffc0_1000_0000u64;
        t.map_page(root1, stack, RAM_BASE + 0x1000);
        t.write_u64(RAM_BASE + 0x1000, 0);
        t.write_u64(RAM_BASE + 0x1008, 0xffff_ffc0_0801_0104);
        let translation = Translation { sctlr: 1, tcr: TCR_4K_48, ttbr0: root0, ttbr1: root1 };
        // EL1h is PSTATE.M = 0b0101; EL0t is 0.
        let kernel = Regs { pc: 0xffff_ffc0_0801_0000, fp: stack, pstate: 0b0101, translation };
        let user = Regs { pc: 0x7000_0010, fp: 0, pstate: 0, translation };
        let clock = std::rc::Rc::new(std::cell::Cell::new(0));
        (t, Fake { regs: [Some(VcpuState::Running(kernel)), Some(VcpuState::Running(user)), Some(VcpuState::Idle)], clock, cost_ns })
    }

    #[test]
    fn a_round_samples_every_vcpu_in_its_mode() {
        let (t, mut fake) = guest(1_000);
        let clock = fake.clock.clone();
        let mut p = Profiler::new(Schedule::new(1000, 10 * MS, 0).expect("schedule"), 3, 1000);
        p.round(&mut fake, &t.ram, &mut || clock.get());
        let s = &p.samples;
        assert_eq!(s.len(), 3);
        assert_eq!((s[0].mode, &s[0].pcs[..], s[0].stop), (Mode::Kernel, &[0xffff_ffc0_0801_0000, 0xffff_ffc0_0801_0104][..], Stop::End));
        assert_eq!((s[1].mode, &s[1].pcs[..]), (Mode::User, &[0x7000_0010][..]));
        assert_eq!((s[2].mode, s[2].stop), (Mode::Idle, Stop::NotWalked));
        assert_eq!(s.iter().map(|s| (s.vcpu, s.ts_ns)).collect::<Vec<_>>(), [(0, 0), (1, 1_000), (2, 2_000)]);
        assert_eq!(p.overhead.paused_ns(), [1_000, 1_000, 1_000]);
        assert_eq!(p.schedule.due(), Some(MS));
    }

    #[test]
    fn unreadable_vcpus_and_the_sample_cap_are_counted() {
        let (t, mut fake) = guest(0);
        fake.regs[1] = None;
        let clock = fake.clock.clone();
        let mut p = Profiler::new(Schedule::new(1000, 10 * MS, 0).expect("schedule"), 3, 3);
        p.round(&mut fake, &t.ram, &mut || clock.get());
        p.round(&mut fake, &t.ram, &mut || clock.get());
        assert_eq!((p.samples.len(), p.dropped, p.unreadable), (3, 1, 2));
    }

    #[test]
    fn over_budget_the_rate_halves_down_to_the_minimum() {
        // Each read costs 80 µs: 8% of a 1 kHz period, over the 5% budget; 4% at 500 Hz.
        let (t, mut fake) = guest(80_000);
        let clock = fake.clock.clone();
        let mut p = Profiler::new(Schedule::new(1000, 100_000 * MS, 0).expect("schedule"), 3, 0);
        while let Some(due) = p.schedule.due() {
            clock.set(clock.get().max(due));
            p.round(&mut fake, &t.ram, &mut || clock.get());
            if p.schedule.rounds() > 400 {
                break;
            }
        }
        assert!(p.slowed >= 1, "slowed {}", p.slowed);
        assert!(p.schedule.rate_hz() <= 500.0);
        // At the halved rate the cost is in budget: it stops there.
        assert_eq!(p.slowed, 1);
        let quiet = guest(1_000);
        let (t2, mut fake2) = quiet;
        let clock2 = fake2.clock.clone();
        let mut q = Profiler::new(Schedule::new(1000, 100 * MS, 0).expect("schedule"), 3, 0);
        while let Some(due) = q.schedule.due() {
            clock2.set(clock2.get().max(due));
            q.round(&mut fake2, &t2.ram, &mut || clock2.get());
        }
        assert_eq!((q.slowed, q.schedule.rounds()), (0, 100), "in budget, the rate holds");
    }

    #[test]
    fn the_rate_never_halves_below_the_minimum() {
        let mut s = Schedule::new(MIN_RATE_HZ * 4, MS, 0).expect("schedule");
        assert!(s.slow_down());
        assert!(s.slow_down());
        assert!(!s.slow_down());
        assert_eq!(s.rate_hz(), f64::from(MIN_RATE_HZ));
    }

    #[test]
    fn sampled_stacks_symbolize_into_a_flame_graph_with_the_kernels_share() {
        use sim_trace::profile::folded::{Shares, folded};
        use sim_trace::profile::kallsyms::Kallsyms;
        use sim_trace::profile::symbolize::Symbolizer;

        let (t, mut fake) = guest(1_000);
        let clock = fake.clock.clone();
        let mut p = Profiler::new(Schedule::new(1000, 4 * MS, 0).expect("schedule"), 3, 100);
        while let Some(due) = p.schedule.due() {
            clock.set(clock.get().max(due));
            p.round(&mut fake, &t.ram, &mut || clock.get());
        }
        let kernel =
            Kallsyms::parse("ffffffc008010000 T do_idle\nffffffc008010100 T el0_svc\nffffffc008011000 T _etext\n").expect("kallsyms");
        let mut symbolizer = Symbolizer::new(Some(kernel));
        symbolizer.add_jit(0x7000_0000, 0x7100_0000);
        assert_eq!(folded(&p.samples, &symbolizer), "[idle] 4\n[jit]_[j] 4\nel0_svc_[k];do_idle_[k] 4\n");
        let shares = Shares::of(&p.samples);
        assert_eq!((shares.kernel, shares.user, shares.idle), (4, 4, 4));
        assert!((shares.kernel_of_busy() - 0.5).abs() < 1e-9);
    }
}
