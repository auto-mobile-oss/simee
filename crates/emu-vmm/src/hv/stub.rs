//! A backend for tests, on every host: a boot CPU that knows the few instructions the tests' guests are
//! written with, and nothing of paging, flags or interrupt handlers. The other CPUs never start.
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::thread::JoinHandle;

use emu_hvf::GuestRam;

use super::{ApicInfo, Eoi};
use crate::vcpu::{Cpus, ForceExit, StopReason};
use crate::x86::boot::LongModeState;
use crate::x86::inject::{Inject, Interrupt};
use crate::x86::layout::LAPIC_BASE;

#[derive(Default)]
pub struct Hypervisor {
    ram: OnceLock<Arc<GuestRam>>,
    waker: Arc<Waker>,
}

/// Wakes a halted CPU.
#[derive(Default)]
struct Waker {
    rung: Mutex<bool>,
    cv: Condvar,
}

impl Waker {
    fn ring(&self) {
        *self.rung.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.cv.notify_all();
    }

    fn wait(&self) {
        let rung = self.rung.lock().unwrap_or_else(PoisonError::into_inner);
        *self.cv.wait_while(rung, |rung| !*rung).unwrap_or_else(PoisonError::into_inner) = false;
    }
}

impl Inject for Waker {
    fn inject(&self, _: Interrupt) -> bool {
        self.ring();
        true
    }
}

impl Hypervisor {
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> anyhow::Result<()> {
        self.ram.set(ram.clone()).map_err(|_| anyhow::anyhow!("the stub has one piece of RAM"))
    }

    pub fn guest_phys_bits(&self) -> u8 {
        36
    }

    pub fn interrupt_controller(&self) -> ApicInfo {
        ApicInfo { lapic_base: LAPIC_BASE, in_hypervisor: true }
    }

    pub fn injector(&self) -> Arc<dyn Inject> {
        self.waker.clone()
    }

    pub fn start_vcpus(&self, cpus: &Arc<Cpus>, state: &LongModeState, _: Eoi) -> anyhow::Result<Vec<JoinHandle<()>>> {
        let ram = self.ram.get().ok_or_else(|| anyhow::anyhow!("no RAM"))?;
        crate::vcpu::spawn_vcpus(cpus, |idx| {
            let (cpus, ram, waker, rip) = (cpus.clone(), ram.clone(), self.waker.clone(), state.rip);
            std::thread::Builder::new().name(format!("vcpu{idx}")).spawn(move || {
                if idx == 0 {
                    cpus.finish(idx, run(&cpus, &ram, &waker, rip));
                }
            })
        })
    }
}

impl ForceExit for Hypervisor {
    fn force_exit_all(&self) {
        self.waker.ring();
    }
}

fn run(cpus: &Cpus, ram: &GuestRam, waker: &Waker, mut rip: u64) -> Result<(), String> {
    let (mut ax, mut dx) = (0u16, 0u16);
    while !cpus.is_stopping() {
        let mut code = [0; 4];
        ram.read(rip, &mut code).map_err(|e| format!("fetching at {rip:#x}: {e}"))?;
        let [al, ah] = ax.to_le_bytes();
        rip += match code {
            // mov dx, imm16; mov ax, imm16; mov al, imm8
            [0x66, 0xba, low, high] => {
                dx = u16::from_le_bytes([low, high]);
                4
            }
            [0x66, 0xb8, low, high] => {
                ax = u16::from_le_bytes([low, high]);
                4
            }
            [0xb0, low, ..] => {
                ax = u16::from_le_bytes([low, ah]);
                2
            }
            // out dx, al; out dx, ax; in al, dx
            [0xee, ..] => {
                cpus.pio_write(0, dx, &[al]);
                1
            }
            [0x66, 0xef, ..] => {
                cpus.pio_write(0, dx, &ax.to_le_bytes());
                2
            }
            [0xec, ..] => {
                let mut read = [0];
                cpus.pio_read(0, dx, &mut read);
                ax = u16::from_le_bytes([read[0], ah]);
                1
            }
            // nop; hlt; jmp rel8
            [0x90, ..] => 1,
            [0xf4, ..] => {
                waker.wait();
                1
            }
            [0xeb, by, ..] => {
                rip = rip.wrapping_add_signed(i64::from(by as i8));
                2
            }
            // ud2, with no interrupt table to raise it through
            [0x0f, 0x0b, ..] => {
                cpus.request_stop(StopReason::Fault(format!("vcpu0: triple fault (rip {rip:#x})")));
                0
            }
            other => return Err(format!("the stub doesn't know {other:02x?} at {rip:#x}")),
        };
    }
    Ok(())
}
