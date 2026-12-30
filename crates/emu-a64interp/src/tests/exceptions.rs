//! Exceptions: to the kernel and back, and interrupts from a GIC and its timer.

use emu_a64cpu::{Vector, reg};
use emu_gicv3::{Cpu, Distributor, GenericTimers, IccReg, TimerReg, VIRTUAL_TIMER_INTID};

use super::{CODE, Machine};
use crate::{Env, Step};

#[test]
fn down_to_el0_and_back_by_supervisor_call() {
    // The kernel sets a vector table at 0x10000 and drops to EL0.
    let kernel: &[u32] = &[
        0xd2a00021, // mov x1, #0x10000 ; =65536
        0xd518c001, // msr VBAR_EL1, x1
        0xd2860002, // mov x2, #0x3000 ; =12288
        0xd5184102, // msr SP_EL0, x2
        0xd5184023, // msr ELR_EL1, x3
        0xd518401f, // msr SPSR_EL1, xzr
        0xd69f03e0, // eret
    ];
    let user: &[u32] = &[
        0xd2800280, // mov x0, #0x14 ; =20
        0xd4000021, // svc #0x1
        0x91000400, // add x0, x0, #0x1
        0xd4000041, // svc #0x2
        0xd4200060, // brk #0x3
    ];
    // The handler of a synchronous exception from EL0: SVC 1 doubles x0, SVC 2 ends.
    let handler: &[u32] = &[
        0xd5385204, // mrs x4, ESR_EL1
        0xd35afc85, // lsr x5, x4, #26
        0xf10054bf, // cmp x5, #0x15
        0x54000121, // b.ne 0x30 <ltmp0+0x30>
        0x92403c85, // and x5, x4, #0xffff
        0xf10004bf, // cmp x5, #0x1
        0x540000a1, // b.ne 0x2c <ltmp0+0x2c>
        0x8b000000, // add x0, x0, x0
        0xd5384006, // mrs x6, SPSR_EL1
        0xd5384107, // mrs x7, SP_EL0
        0xd69f03e0, // eret
        0xd4000002, // hvc #0
        0xd4000022, // hvc #0x1
    ];
    let mut m = Machine::new(kernel);
    m.load(0x2000, user);
    m.load(0x10400, handler);
    m.cpu.x[3] = 0x2000;
    // Through the exceptions, to the handler's HVC.
    while matches!(m.step(), Step::Next | Step::Exception(_)) {}
    assert_eq!(m.last, Step::Hypercall(0), "{:x}", m.cpu.sys.esr);
    assert_eq!((m.cpu.x[0], m.cpu.x[7], m.cpu.pstate.el), (41, 0x3000, 1));
    assert_eq!(m.cpu.sys.elr, 0x2000 + 16);
}

#[test]
fn an_illegal_return_faults_at_the_next_instruction() {
    let mut m = Machine::new(&[
        0xd2800121, // mov x1, #0x9 ; =9
        0xd5184001, // msr SPSR_EL1, x1
        0xd5184022, // msr ELR_EL1, x2
        0xd69f03e0, // eret
    ]);
    m.cpu.x[2] = CODE + 16;
    m.go();
    assert_eq!(m.syndrome().map(|s| s.0), Some(0x0e));
}

#[test]
fn a_misaligned_pc_and_a_breakpoint() {
    let mut m = Machine::new(&[
        0xd61f0020, // br x1
    ]);
    m.cpu.x[1] = 0x1002;
    m.go();
    assert_eq!((m.syndrome().map(|s| s.0), m.cpu.sys.far, m.cpu.sys.elr), (Some(0x22), 0x1002, 0x1002));
    let mut m = Machine::new(&[
        0xd4210000, // brk #0x800
    ]);
    m.go();
    assert_eq!((m.cpu.sys.esr, m.cpu.sys.elr), (0xf200_0800, CODE));
}

/// The GIC and the timer of one vCPU behind [`Env`], as a machine would put them.
struct Board {
    ram: super::Ram,
    dist: Distributor,
    gic: Cpu,
    timers: GenericTimers,
    count: u64,
}

impl Env for Board {
    fn read(&mut self, address: u64, into: &mut [u8]) -> bool {
        self.ram.read(address, into)
    }

    fn write(&mut self, address: u64, from: &[u8]) -> bool {
        self.ram.write(address, from)
    }

    fn compare_exchange(&mut self, address: u64, size: u8, current: u128, new: u128) -> Option<bool> {
        self.ram.compare_exchange(address, size, current, new)
    }

    fn read_register(&mut self, n: u16) -> Option<u64> {
        let (op0, op1, crn, crm, op2) = reg::fields(n);
        if let Some(r) = IccReg::decode(op0, op1, crn, crm, op2) {
            return self.gic.icc_read(&mut self.dist, r);
        }
        TimerReg::decode(op0, op1, crn, crm, op2).map(|r| self.timers.read(r, self.count, 1_000_000))
    }

    fn write_register(&mut self, n: u16, value: u64) -> bool {
        let (op0, op1, crn, crm, op2) = reg::fields(n);
        if let Some(r) = IccReg::decode(op0, op1, crn, crm, op2) {
            return self.gic.icc_write(&mut self.dist, r, value).is_some();
        }
        TimerReg::decode(op0, op1, crn, crm, op2).is_some_and(|r| self.timers.write(r, self.count, value))
    }
}

#[test]
fn a_timer_interrupt_wakes_wfi() {
    let mut m = Machine::new(&[
        0xd2a00021, // mov x1, #0x10000 ; =65536
        0xd518c001, // msr VBAR_EL1, x1
        0xd2801e01, // mov x1, #0xf0 ; =240
        0xd5184601, // msr ICC_PMR_EL1, x1
        0xd2800021, // mov x1, #0x1 ; =1
        0xd518cce1, // msr ICC_IGRPEN1_EL1, x1
        0xd2800c81, // mov x1, #0x64 ; =100
        0xd51be301, // msr CNTV_TVAL_EL0, x1
        0xd2800021, // mov x1, #0x1 ; =1
        0xd51be321, // msr CNTV_CTL_EL0, x1
        0xd50342ff, // msr DAIFClr, #0x2
        0xd503207f, // wfi
        0xd4000022, // hvc #0x1
    ]);
    // IRQ from EL1 with its own stack: 0x280.
    m.load(
        0x10280,
        &[
            0xd538cc02, // mrs x2, ICC_IAR1_EL1
            0xd51be33f, // msr CNTV_CTL_EL0, xzr
            0xd518cc22, // msr ICC_EOIR1_EL1, x2
            0xd69f03e0, // eret
        ],
    );
    let mut dist = Distributor::new();
    // GICD_CTLR: group 1 on. GICR_WAKER awake, and the timer's PPI in group 1 and enabled.
    dist.write(0, 4, 2);
    let mut gic = Cpu::new(0, 0, true);
    gic.gicr_write(0x14, 4, 0);
    gic.gicr_write(0x1_0080, 4, 1 << VIRTUAL_TIMER_INTID);
    gic.gicr_write(0x1_0100, 4, 1 << VIRTUAL_TIMER_INTID);
    let mut board = Board { ram: m.ram, dist, gic, timers: GenericTimers::new(0), count: 0 };
    let mut interrupts = 0;
    let end = loop {
        board.gic.update_timers(&board.timers, board.count);
        if board.gic.signal(&board.dist).is_some() && m.cpu.interrupt(Vector::Irq) {
            interrupts += 1;
        }
        match crate::step(&mut m.cpu, &mut m.mmu, &mut board) {
            Step::WaitForInterrupt => board.count += board.timers.ticks_until_interrupt(board.count).expect("armed"),
            Step::Next | Step::Exception(_) => board.count += 1,
            other => break other,
        }
        assert!(board.count < 10_000);
    };
    assert_eq!((end, interrupts, m.cpu.x[2]), (Step::Hypercall(1), 1, u64::from(VIRTUAL_TIMER_INTID)));
}
