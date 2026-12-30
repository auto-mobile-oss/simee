//! PSCI (Arm DEN 0022) for the backends that answer it themselves: Hypervisor.framework and simee's
//! own CPU. KVM answers it in the kernel.
use std::sync::{Condvar, Mutex, PoisonError};

const CPU_SUSPEND_32: u32 = 0x8400_0001;
const CPU_SUSPEND_64: u32 = 0xc400_0001;
const CPU_OFF: u32 = 0x8400_0002;
const CPU_ON_32: u32 = 0x8400_0003;
const CPU_ON_64: u32 = 0xc400_0003;
const AFFINITY_INFO_32: u32 = 0x8400_0004;
const AFFINITY_INFO_64: u32 = 0xc400_0004;
const MIGRATE_INFO_TYPE: u32 = 0x8400_0006;
const SYSTEM_OFF: u32 = 0x8400_0008;
const SYSTEM_RESET: u32 = 0x8400_0009;
const VERSION: u32 = 0x8400_0000;
/// From PSCI 1.0 on, as [`SYSTEM_SUSPEND_32`].
const FEATURES: u32 = 0x8400_000a;
const SYSTEM_SUSPEND_32: u32 = 0x8400_000e;
const SYSTEM_SUSPEND_64: u32 = 0xc400_000e;

const V0_2: i64 = 0x2;
const V1_0: i64 = 0x1_0000;

const SUCCESS: i64 = 0;
const NOT_SUPPORTED: i64 = -1;
const INVALID_PARAMS: i64 = -2;
const DENIED: i64 = -3;
const ALREADY_ON: i64 = -4;
const ON_PENDING: i64 = -5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Power {
    Off,
    Pending { entry: u64, ctx: u64 },
    On,
}

/// One vCPU's power state, and what its thread waits on while it is off.
pub(crate) struct CpuSlot {
    pub(crate) power: Mutex<Power>,
    pub(crate) cv: Condvar,
}

impl CpuSlot {
    pub(crate) fn new(power: Power) -> CpuSlot {
        CpuSlot { power: Mutex::new(power), cv: Condvar::new() }
    }

    fn state(&self) -> Power {
        *self.power.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the caller does about a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Answer {
    /// X0 gets this.
    Return(i64),
    /// `CPU_SUSPEND`: wait for an interrupt, then X0 gets 0.
    Wait,
    CpuOff,
    /// `SYSTEM_SUSPEND` by the last vCPU on: it starts again at `entry` once something wakes the guest.
    Suspend {
        entry: u64,
        ctx: u64,
    },
    PowerOff,
    Reset,
}

/// The call that vCPU `idx` made with `x`, its X0 to X3. `may_sleep`: the guest may suspend to RAM,
/// and is told PSCI 1.0, which has that call. `online` hears of a vCPU before it is turned on.
pub(crate) fn call(x: [u64; 4], idx: usize, slots: &[CpuSlot], may_sleep: bool, online: impl FnOnce(usize)) -> Answer {
    let [func, a1, a2, a3] = x;
    let ret = match func as u32 {
        // PSCI 0.2, matching the device tree. Linux looks for the calls of 1.0, suspend among them, only when it reads 1.0.
        VERSION if !may_sleep => V0_2,
        VERSION => V1_0,
        FEATURES if may_sleep => match a1 as u32 {
            CPU_SUSPEND_32 | CPU_SUSPEND_64 | CPU_OFF | CPU_ON_32 | CPU_ON_64 | AFFINITY_INFO_32 | AFFINITY_INFO_64 | MIGRATE_INFO_TYPE
            | SYSTEM_OFF | SYSTEM_RESET | FEATURES | SYSTEM_SUSPEND_32 | SYSTEM_SUSPEND_64 => SUCCESS,
            _ => NOT_SUPPORTED,
        },
        SYSTEM_SUSPEND_32 | SYSTEM_SUSPEND_64 if may_sleep => {
            if slots.iter().enumerate().all(|(i, s)| i == idx || s.state() == Power::Off) {
                return Answer::Suspend { entry: a1, ctx: a2 };
            }
            DENIED
        }
        CPU_SUSPEND_32 | CPU_SUSPEND_64 => return Answer::Wait,
        CPU_OFF => return Answer::CpuOff,
        CPU_ON_32 | CPU_ON_64 => {
            let target = (a1 & 0xff) as usize;
            match slots.get(target) {
                None => INVALID_PARAMS,
                Some(slot) => {
                    let mut p = slot.power.lock().unwrap_or_else(PoisonError::into_inner);
                    match *p {
                        Power::On => ALREADY_ON,
                        Power::Pending { .. } => ON_PENDING,
                        Power::Off => {
                            // Online before it runs: from now on it can send SGIs.
                            online(target);
                            *p = Power::Pending { entry: a2, ctx: a3 };
                            slot.cv.notify_all();
                            SUCCESS
                        }
                    }
                }
            }
        }
        AFFINITY_INFO_32 | AFFINITY_INFO_64 => match slots.get((a1 & 0xff) as usize) {
            None => INVALID_PARAMS,
            Some(slot) => match slot.state() {
                Power::On => 0,
                Power::Off => 1,
                Power::Pending { .. } => 2,
            },
        },
        MIGRATE_INFO_TYPE => 2, // no trusted OS
        SYSTEM_OFF => return Answer::PowerOff,
        SYSTEM_RESET => return Answer::Reset,
        _ => NOT_SUPPORTED,
    };
    Answer::Return(ret)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(slots: &[CpuSlot], may_sleep: bool, x: [u64; 4]) -> Answer {
        call(x, 0, slots, may_sleep, |_| {})
    }

    #[test]
    fn the_version_and_suspend_follow_whether_the_guest_may_sleep() {
        let slots = [CpuSlot::new(Power::Off)];
        assert_eq!(ask(&slots, false, [u64::from(VERSION), 0, 0, 0]), Answer::Return(V0_2));
        assert_eq!(ask(&slots, true, [u64::from(VERSION), 0, 0, 0]), Answer::Return(V1_0));
        let suspend = [u64::from(SYSTEM_SUSPEND_64), 0x1000, 7, 0];
        assert_eq!(ask(&slots, false, suspend), Answer::Return(NOT_SUPPORTED));
        assert_eq!(ask(&slots, true, suspend), Answer::Suspend { entry: 0x1000, ctx: 7 });
        assert_eq!(ask(&slots, false, [u64::from(SYSTEM_OFF), 0, 0, 0]), Answer::PowerOff);
    }

    #[test]
    fn a_vcpu_is_turned_on_once() {
        let slots = [CpuSlot::new(Power::Off), CpuSlot::new(Power::Off)];
        let on = [u64::from(CPU_ON_64), 1, 0x2000, 9];
        let mut heard = None;
        assert_eq!(call(on, 0, &slots, false, |t| heard = Some(t)), Answer::Return(SUCCESS));
        assert_eq!(heard, Some(1));
        assert_eq!(slots[1].state(), Power::Pending { entry: 0x2000, ctx: 9 });
        assert_eq!(ask(&slots, false, on), Answer::Return(ON_PENDING));
        assert_eq!(ask(&slots, false, [u64::from(AFFINITY_INFO_64), 1, 0, 0]), Answer::Return(2));
        assert_eq!(ask(&slots, false, [u64::from(CPU_ON_64), 5, 0, 0]), Answer::Return(INVALID_PARAMS));
    }
}
