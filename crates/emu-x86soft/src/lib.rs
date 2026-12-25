//! A machine of software x86-64 CPUs (#4827, docs/design/x86-translator.md sections 5 and 8): a thread for
//! each vCPU, their interrupts, clocks and halts, around the interpreter and the translated code. The
//! board plugs in with [`Board`], and `emu-vmm` will use a [`Machine`] where it uses KVM.
//!
//! Not built yet: these are the signatures the pieces of the design's section 9 fill in, so that they
//! can be written at once. [`Machine::new`] answers [`Error::Unavailable`], and no [`Machine`] can exist, so
//! nothing else can be called.

mod idle;
mod irq;
mod link;
mod mailbox;
mod mmu;
mod smc;
mod smp;
mod time;
mod vcpu;

use std::convert::Infallible;
use std::sync::Arc;

use emu_hvf::{GuestRam, HostRange};
use emu_x86cpu::{CpuModel, CpuState};
pub use emu_x86run::Error;

/// The machine around the CPUs. Called on a vCPU's thread, which counts as out of the guest meanwhile.
pub trait Board: Send + Sync {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]);
    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]);
    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]);
    fn port_write(&self, cpu: usize, port: u16, from: &[u8]);
    /// The guest ended a level-triggered interrupt.
    fn eoi(&self, vector: u8);
}

pub trait Clock: Send + Sync {
    /// The guest's counter, when it isn't the host's plus an offset.
    fn now(&self) -> Option<u64>;
}

pub struct Config {
    pub cpus: usize,
    pub ram: Arc<GuestRam>,
    pub model: CpuModel,
    /// Bytes of translated code to keep.
    pub code_cache: u32,
    pub clock: Arc<dyn Clock>,
}

/// An interrupt message from an I/O APIC or an MSI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    pub vector: u8,
    pub dest: u8,
    pub logical: bool,
    /// The delivery mode, as the message has it.
    pub delivery: u8,
    pub level: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Stopped,
    /// A triple fault, with the registers.
    Shutdown(String),
}

#[derive(Debug)]
pub struct Machine {
    never: Infallible,
}

impl Machine {
    /// Not built yet: [`Error::Unavailable`], as it will stay off x86-64 Linux.
    pub fn new(_config: Config) -> Result<Arc<Machine>, Error> {
        Err(Error::Unavailable("simee's own x86-64 CPU isn't built yet (#4827)".into()))
    }

    /// Before `run`: where the boot CPU starts. The others wait for a startup IPI.
    pub fn set_boot_state(&self, _state: CpuState) {
        match self.never {}
    }

    /// Runs one vCPU on the calling thread until `stop` or a triple fault.
    pub fn run(&self, _cpu: usize, _board: &dyn Board) -> Result<End, Error> {
        match self.never {}
    }

    pub fn interrupt(&self, _message: Message) {
        match self.never {}
    }

    pub fn stop(&self) {
        match self.never {}
    }

    /// A device wrote guest RAM. Before the guest can learn that it did.
    pub fn ram_written(&self, _at: u64, _len: u64) {
        match self.never {}
    }

    pub fn map_host(&self, _range: HostRange, _at: u64) -> Result<(), Error> {
        match self.never {}
    }

    /// No vCPU reaches the range once this returns.
    pub fn unmap_host(&self, _at: u64, _len: u64) -> Result<(), Error> {
        match self.never {}
    }

    pub fn counters(&self, _cpu: usize) -> Counters {
        match self.never {}
    }
}

/// Counted always: each is one add on a slow path.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    pub tlb_misses: u64,
    pub walks: u64,
    pub blocks: u64,
    pub lookups: u64,
    pub interpreted: u64,
    pub polls_taken: u64,
    pub invalidated: u64,
    pub watched_writes: u64,
    pub return_misses: u64,
    pub evictions: u64,
}
