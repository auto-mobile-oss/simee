#![cfg(windows)]
//! The Windows Hypervisor Platform (WHPX) behind safe types: the one `unsafe` boundary the x86_64
//! Windows backend of `emu-vmm` crosses (#247). The machine model it runs, the local APIC aside,
//! is `emu-vmm`'s backend-neutral `x86` module; this crate is the hypervisor half only.
//!
//! `winhvplatform.dll` is only on a host that has the "Windows Hypervisor Platform" feature
//! switched on, and a static import of it would stop the whole process from starting without it.
//! So the entry points are looked up at runtime ([`Api`], through `LoadLibraryW` and
//! `GetProcAddress`), and a host without the platform gets [`Error::Unavailable`] saying how to
//! turn it on, never a loader failure. The instruction emulator (`winhvemulation.dll`, part of the
//! same feature) is looked up the same way.
//!
//! What is here: the probes ([`available`], and [`probe`]: what `doctor` and setup report), a [`Partition`] (processor count, the local APIC mode,
//! the extended exits and the CPUID exit list, all set before setup; guest memory mappings;
//! interrupt injection with [`Partition::request_interrupt`]) and its [`Vcpu`]s (registers, the
//! 64-bit entry state with [`Vcpu::set_long_mode`], run, the exits decoded into [`Exit`] and
//! completed with [`Vcpu::complete_io`], [`Vcpu::emulate_mmio`] and the rest, and a [`Canceler`]
//! to stop a run from another thread). The CPUID and MSR policy is in [`cpuid_policy`] and
//! [`msr_read_policy`].
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use emu_hvf::GuestRam;

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Hypervisor::{
    WHV_CAPABILITY, WHV_CAPABILITY_CODE, WHV_EMULATOR_CALLBACKS, WHV_EMULATOR_STATUS, WHV_EXTENDED_VM_EXITS, WHV_INTERRUPT_CONTROL,
    WHV_MAP_GPA_RANGE_FLAGS, WHV_MEMORY_ACCESS_CONTEXT, WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY, WHV_PARTITION_PROPERTY_CODE,
    WHV_REGISTER_NAME, WHV_REGISTER_VALUE, WHV_RUN_VP_EXIT_CONTEXT, WHV_TRANSLATE_GVA_FLAGS, WHV_TRANSLATE_GVA_RESULT, WHV_VP_EXIT_CONTEXT,
    WHV_X64_IO_PORT_ACCESS_CONTEXT, WHvCapabilityCodeHypervisorPresent, WHvMapGpaRangeFlagExecute, WHvMapGpaRangeFlagRead,
    WHvMapGpaRangeFlagWrite, WHvPartitionPropertyCodeCpuidExitList, WHvPartitionPropertyCodeExceptionExitBitmap,
    WHvPartitionPropertyCodeExtendedVmExits, WHvPartitionPropertyCodeLocalApicEmulationMode, WHvPartitionPropertyCodeProcessorCount,
    WHvX64InterruptDestinationModeLogical, WHvX64InterruptDestinationModePhysical, WHvX64InterruptTriggerModeEdge,
    WHvX64InterruptTriggerModeLevel, WHvX64InterruptTypeFixed, WHvX64InterruptTypeInit, WHvX64InterruptTypeLowestPriority,
    WHvX64InterruptTypeNmi, WHvX64InterruptTypeSipi, WHvX64LocalApicEmulationModeNone, WHvX64LocalApicEmulationModeX2Apic,
    WHvX64LocalApicEmulationModeXApic,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::core::{HRESULT, w};

mod emulate;
mod exit;
#[cfg(test)]
mod guest_tests;
mod policy;
mod probe;
mod regs;

pub use emulate::{IoAccess, MmioAccess};
pub use exit::Exit;
pub use policy::{CPUID_EXIT_LEAVES, cpuid_policy, msr_read_policy};
pub use probe::{Probe, probe};
pub use regs::{GpRegs, LongMode, Register, Segment, Table, Value};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The platform isn't there: its DLL didn't load, or the hypervisor isn't running.
    #[error("the Windows Hypervisor Platform is unavailable: {0}")]
    Unavailable(String),
    /// A WHPX call failed with this `HRESULT`.
    #[error("{call} failed: HRESULT {code:#010x}")]
    Hresult { call: &'static str, code: u32 },
    /// A call that doesn't fit the vCPU's state: completing an exit it didn't take, or a register
    /// value of the wrong kind.
    #[error("{0}")]
    Invalid(&'static str),
    /// The instruction emulator couldn't finish the access; `status` is its
    /// `WHV_EMULATOR_STATUS` bits (bit 0 success, then which callback failed).
    #[error("the instruction emulator didn't complete the access: status {status:#x}")]
    Emulation { status: u32 },
}

pub type Result<T> = std::result::Result<T, Error>;

const HOW_TO_ENABLE: &str = "turn on the \"Windows Hypervisor Platform\" optional feature (Turn Windows features on or off) and restart";

fn check(call: &'static str, hr: HRESULT) -> Result<()> {
    if hr < 0 { Err(Error::Hresult { call, code: hr as u32 }) } else { Ok(()) }
}

type GetCapability = unsafe extern "system" fn(WHV_CAPABILITY_CODE, *mut c_void, u32, *mut u32) -> HRESULT;
type CreatePartition = unsafe extern "system" fn(*mut WHV_PARTITION_HANDLE) -> HRESULT;
type PartitionCall = unsafe extern "system" fn(WHV_PARTITION_HANDLE) -> HRESULT;
type SetPartitionProperty = unsafe extern "system" fn(WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY_CODE, *const c_void, u32) -> HRESULT;
type MapGpaRange = unsafe extern "system" fn(WHV_PARTITION_HANDLE, *const c_void, u64, u64, WHV_MAP_GPA_RANGE_FLAGS) -> HRESULT;
type UnmapGpaRange = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u64, u64) -> HRESULT;
type CreateVirtualProcessor = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, u32) -> HRESULT;
type DeleteVirtualProcessor = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32) -> HRESULT;
type RunVirtualProcessor = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, *mut c_void, u32) -> HRESULT;
type CancelRunVirtualProcessor = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, u32) -> HRESULT;
type GetRegisters = unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, *const WHV_REGISTER_NAME, u32, *mut WHV_REGISTER_VALUE) -> HRESULT;
type SetRegisters =
    unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, *const WHV_REGISTER_NAME, u32, *const WHV_REGISTER_VALUE) -> HRESULT;
type RequestInterrupt = unsafe extern "system" fn(WHV_PARTITION_HANDLE, *const WHV_INTERRUPT_CONTROL, u32) -> HRESULT;
type TranslateGva =
    unsafe extern "system" fn(WHV_PARTITION_HANDLE, u32, u64, WHV_TRANSLATE_GVA_FLAGS, *mut WHV_TRANSLATE_GVA_RESULT, *mut u64) -> HRESULT;
type EmulatorCreate = unsafe extern "system" fn(*const WHV_EMULATOR_CALLBACKS, *mut *mut c_void) -> HRESULT;
type EmulatorDestroy = unsafe extern "system" fn(*const c_void) -> HRESULT;
type EmulatorTryIo = unsafe extern "system" fn(
    *const c_void,
    *const c_void,
    *const WHV_VP_EXIT_CONTEXT,
    *const WHV_X64_IO_PORT_ACCESS_CONTEXT,
    *mut WHV_EMULATOR_STATUS,
) -> HRESULT;
type EmulatorTryMmio = unsafe extern "system" fn(
    *const c_void,
    *const c_void,
    *const WHV_VP_EXIT_CONTEXT,
    *const WHV_MEMORY_ACCESS_CONTEXT,
    *mut WHV_EMULATOR_STATUS,
) -> HRESULT;

/// The entry points of `winhvplatform.dll` and `winhvemulation.dll` this crate calls, resolved once.
pub struct Api {
    get_capability: GetCapability,
    create_partition: CreatePartition,
    setup_partition: PartitionCall,
    delete_partition: PartitionCall,
    set_partition_property: SetPartitionProperty,
    map_gpa_range: MapGpaRange,
    unmap_gpa_range: UnmapGpaRange,
    create_virtual_processor: CreateVirtualProcessor,
    delete_virtual_processor: DeleteVirtualProcessor,
    run_virtual_processor: RunVirtualProcessor,
    cancel_run_virtual_processor: CancelRunVirtualProcessor,
    get_registers: GetRegisters,
    set_registers: SetRegisters,
    request_interrupt: RequestInterrupt,
    translate_gva: TranslateGva,
    emulator_create: EmulatorCreate,
    emulator_destroy: EmulatorDestroy,
    emulator_try_io: EmulatorTryIo,
    emulator_try_mmio: EmulatorTryMmio,
}

/// Looks `$name` up in `$dll` (whose file name is `$file`) as a function pointer of type `$ty`.
macro_rules! symbol {
    ($dll:expr, $file:literal, $name:literal, $ty:ty) => {{
        // SAFETY: `$dll` is a loaded module and the name is a NUL-terminated literal.
        let p = unsafe { GetProcAddress($dll, concat!($name, "\0").as_ptr()) };
        match p {
            // SAFETY: the symbol is documented with this signature (winhvplatform.h,
            // winhvemulation.h); the cast changes only the pointer's type.
            Some(f) => unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f) },
            None => return Err(Error::Unavailable(format!("{} has no {}; {HOW_TO_ENABLE}", $file, $name))),
        }
    }};
}

impl Api {
    /// The platform's entry points, loading its DLLs on first use; the same answer after.
    pub fn get() -> Result<&'static Api> {
        static API: OnceLock<std::result::Result<Api, String>> = OnceLock::new();
        API.get_or_init(|| Api::load().map_err(|e| e.to_string())).as_ref().map_err(|e| Error::Unavailable(e.clone()))
    }

    fn load() -> Result<Api> {
        // SAFETY: a NUL-terminated wide literal naming a system DLL; the module is never freed.
        let dll: HMODULE = unsafe { LoadLibraryW(w!("winhvplatform.dll")) };
        if dll.is_null() {
            return Err(Error::Unavailable(format!("winhvplatform.dll didn't load; {HOW_TO_ENABLE}")));
        }
        // SAFETY: as above; the emulator ships with the same optional feature.
        let emu: HMODULE = unsafe { LoadLibraryW(w!("winhvemulation.dll")) };
        if emu.is_null() {
            return Err(Error::Unavailable(format!("winhvemulation.dll didn't load; {HOW_TO_ENABLE}")));
        }
        Ok(Api {
            get_capability: symbol!(dll, "winhvplatform.dll", "WHvGetCapability", GetCapability),
            create_partition: symbol!(dll, "winhvplatform.dll", "WHvCreatePartition", CreatePartition),
            setup_partition: symbol!(dll, "winhvplatform.dll", "WHvSetupPartition", PartitionCall),
            delete_partition: symbol!(dll, "winhvplatform.dll", "WHvDeletePartition", PartitionCall),
            set_partition_property: symbol!(dll, "winhvplatform.dll", "WHvSetPartitionProperty", SetPartitionProperty),
            map_gpa_range: symbol!(dll, "winhvplatform.dll", "WHvMapGpaRange", MapGpaRange),
            unmap_gpa_range: symbol!(dll, "winhvplatform.dll", "WHvUnmapGpaRange", UnmapGpaRange),
            create_virtual_processor: symbol!(dll, "winhvplatform.dll", "WHvCreateVirtualProcessor", CreateVirtualProcessor),
            delete_virtual_processor: symbol!(dll, "winhvplatform.dll", "WHvDeleteVirtualProcessor", DeleteVirtualProcessor),
            run_virtual_processor: symbol!(dll, "winhvplatform.dll", "WHvRunVirtualProcessor", RunVirtualProcessor),
            cancel_run_virtual_processor: symbol!(dll, "winhvplatform.dll", "WHvCancelRunVirtualProcessor", CancelRunVirtualProcessor),
            get_registers: symbol!(dll, "winhvplatform.dll", "WHvGetVirtualProcessorRegisters", GetRegisters),
            set_registers: symbol!(dll, "winhvplatform.dll", "WHvSetVirtualProcessorRegisters", SetRegisters),
            request_interrupt: symbol!(dll, "winhvplatform.dll", "WHvRequestInterrupt", RequestInterrupt),
            translate_gva: symbol!(dll, "winhvplatform.dll", "WHvTranslateGva", TranslateGva),
            emulator_create: symbol!(emu, "winhvemulation.dll", "WHvEmulatorCreateEmulator", EmulatorCreate),
            emulator_destroy: symbol!(emu, "winhvemulation.dll", "WHvEmulatorDestroyEmulator", EmulatorDestroy),
            emulator_try_io: symbol!(emu, "winhvemulation.dll", "WHvEmulatorTryIoEmulation", EmulatorTryIo),
            emulator_try_mmio: symbol!(emu, "winhvemulation.dll", "WHvEmulatorTryMmioEmulation", EmulatorTryMmio),
        })
    }
}

/// Whether this host can run a WHPX guest: the DLL loads and the hypervisor is present. `Err` is
/// [`Error::Unavailable`] saying what to turn on; a host that has the platform answers `Ok(())`.
pub fn available() -> Result<()> {
    if !hypervisor_present()? {
        return Err(Error::Unavailable(format!("the hypervisor isn't running; {HOW_TO_ENABLE}")));
    }
    Ok(())
}

/// The platform's `HypervisorPresent` capability: whether the hypervisor runs. `Err` when the
/// platform's DLL doesn't load or the call fails.
pub fn hypervisor_present() -> Result<bool> {
    let api = Api::get()?;
    let mut present = WHV_CAPABILITY::default();
    let mut written = 0u32;
    // SAFETY: `present` is a WHV_CAPABILITY, the size passed is its size, and `written` is a u32.
    let hr = unsafe {
        (api.get_capability)(
            WHvCapabilityCodeHypervisorPresent,
            (&raw mut present).cast(),
            size_of::<WHV_CAPABILITY>() as u32,
            &mut written,
        )
    };
    check("WHvGetCapability", hr)?;
    // SAFETY: HypervisorPresent is the member the call filled for this capability code.
    Ok(unsafe { present.HypervisorPresent } != 0)
}

/// Who emulates the local APIC: the platform in the kernel (the fast path, and the one the x86
/// machine model assumes), or the VMM. [`Partition::request_interrupt`] needs the platform's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApicMode {
    None,
    XApic,
    X2Apic,
}

/// How a guest memory mapping may be touched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Access {
    pub read: bool,
    pub write: bool,
    pub execute: bool,
}

impl Access {
    pub const RWX: Access = Access { read: true, write: true, execute: true };

    fn flags(self) -> WHV_MAP_GPA_RANGE_FLAGS {
        let mut f = 0;
        if self.read {
            f |= WHvMapGpaRangeFlagRead;
        }
        if self.write {
            f |= WHvMapGpaRangeFlagWrite;
        }
        if self.execute {
            f |= WHvMapGpaRangeFlagExecute;
        }
        f
    }
}

/// A partition's setup: everything the platform only takes before `WHvSetupPartition`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub cpus: u32,
    pub apic: ApicMode,
    /// CPUID leaves that exit to the VMM as [`Exit::Cpuid`] (the rest the platform answers);
    /// empty for none.
    pub cpuid_exits: Vec<u32>,
    /// Exit as [`Exit::Msr`] on the MSRs the platform doesn't implement (rather than a `#GP`).
    pub msr_exits: bool,
    /// Exceptions that exit as [`Exit::Exception`]: bit `n` is vector `n`; 0 for none.
    pub exception_exits: u64,
}

impl Config {
    /// `cpus` processors and the given APIC, with the CPUID leaves [`cpuid_policy`] rewrites
    /// ([`CPUID_EXIT_LEAVES`]) and unimplemented MSRs exiting, and no exception exits.
    pub fn new(cpus: u32, apic: ApicMode) -> Config {
        Config { cpus, apic, cpuid_exits: CPUID_EXIT_LEAVES.to_vec(), msr_exits: true, exception_exits: 0 }
    }

    /// The `WHV_EXTENDED_VM_EXITS` bits: X64CpuidExit (0), X64MsrExit (1), ExceptionExit (2).
    fn extended_exits(&self) -> u64 {
        u64::from(!self.cpuid_exits.is_empty()) | (u64::from(self.msr_exits) << 1) | (u64::from(self.exception_exits != 0) << 2)
    }
}

/// How an interrupt is delivered: the local APIC's delivery modes the platform injects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Fixed,
    LowestPriority,
    Nmi,
    Init,
    Sipi,
}

/// An interrupt for [`Partition::request_interrupt`]: what an IOAPIC redirection entry or an MSI
/// message says (vector, destination APIC ID or logical mask, destination mode, trigger mode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupt {
    pub delivery: Delivery,
    pub vector: u8,
    /// An APIC ID (physical) or a logical destination mask.
    pub destination: u32,
    pub logical: bool,
    /// Level-triggered: the guest's EOI then exits as [`Exit::ApicEoi`], so the IOAPIC can
    /// clear its remote IRR.
    pub level: bool,
}

impl Interrupt {
    /// A fixed, edge-triggered interrupt at `vector` for the CPU whose APIC ID is `apic_id`.
    pub fn fixed(vector: u8, apic_id: u32) -> Interrupt {
        Interrupt { delivery: Delivery::Fixed, vector, destination: apic_id, logical: false, level: false }
    }

    /// The `WHV_INTERRUPT_CONTROL`: Type in bits 0..8, DestinationMode 8..12, TriggerMode 12..16.
    fn control(&self) -> WHV_INTERRUPT_CONTROL {
        let kind = match self.delivery {
            Delivery::Fixed => WHvX64InterruptTypeFixed,
            Delivery::LowestPriority => WHvX64InterruptTypeLowestPriority,
            Delivery::Nmi => WHvX64InterruptTypeNmi,
            Delivery::Init => WHvX64InterruptTypeInit,
            Delivery::Sipi => WHvX64InterruptTypeSipi,
        };
        let mode = if self.logical { WHvX64InterruptDestinationModeLogical } else { WHvX64InterruptDestinationModePhysical };
        let trigger = if self.level { WHvX64InterruptTriggerModeLevel } else { WHvX64InterruptTriggerModeEdge };
        WHV_INTERRUPT_CONTROL {
            _bitfield: (kind as u64 & 0xff) | ((mode as u64 & 0xf) << 8) | ((trigger as u64 & 0xf) << 12),
            Destination: self.destination,
            Vector: u32::from(self.vector),
        }
    }
}

/// A WHPX partition: one guest's address space and its virtual processors. Deleted on drop, after
/// every [`Vcpu`] made from it (they hold an `Arc` to it).
pub struct Partition {
    api: &'static Api,
    handle: WHV_PARTITION_HANDLE,
    apic: ApicMode,
    /// The RAM [`Partition::map_ram`] mapped: kept until the partition is deleted (`Drop` runs
    /// before the fields drop), so the guest never touches freed memory.
    ram: Mutex<Vec<Arc<GuestRam>>>,
}

impl Partition {
    /// A new partition with `cpus` virtual processors and the given local APIC mode, set up and
    /// ready for memory and vCPUs; the rest as [`Config::new`].
    pub fn new(cpus: u32, apic: ApicMode) -> Result<Arc<Partition>> {
        Partition::with_config(&Config::new(cpus, apic))
    }

    /// A new partition set up as `config` says.
    pub fn with_config(config: &Config) -> Result<Arc<Partition>> {
        let api = Api::get()?;
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: `handle` is a valid out-pointer.
        check("WHvCreatePartition", unsafe { (api.create_partition)(&mut handle) })?;
        // From here the guard deletes the partition on an early return.
        let p = Partition { api, handle, apic: config.apic, ram: Mutex::new(Vec::new()) };
        let mut prop = WHV_PARTITION_PROPERTY::default();
        prop.ProcessorCount = config.cpus;
        p.set_property("WHvSetPartitionProperty(ProcessorCount)", WHvPartitionPropertyCodeProcessorCount, &prop)?;
        let mut prop = WHV_PARTITION_PROPERTY::default();
        prop.LocalApicEmulationMode = match config.apic {
            ApicMode::None => WHvX64LocalApicEmulationModeNone,
            ApicMode::XApic => WHvX64LocalApicEmulationModeXApic,
            ApicMode::X2Apic => WHvX64LocalApicEmulationModeX2Apic,
        };
        p.set_property("WHvSetPartitionProperty(LocalApicEmulationMode)", WHvPartitionPropertyCodeLocalApicEmulationMode, &prop)?;
        let exits = config.extended_exits();
        if exits != 0 {
            let mut prop = WHV_PARTITION_PROPERTY::default();
            prop.ExtendedVmExits = WHV_EXTENDED_VM_EXITS { AsUINT64: exits };
            p.set_property("WHvSetPartitionProperty(ExtendedVmExits)", WHvPartitionPropertyCodeExtendedVmExits, &prop)?;
        }
        if !config.cpuid_exits.is_empty() {
            // The property is the array itself, its size the array's.
            p.set_property_raw(
                "WHvSetPartitionProperty(CpuidExitList)",
                WHvPartitionPropertyCodeCpuidExitList,
                config.cpuid_exits.as_ptr().cast(),
                std::mem::size_of_val(config.cpuid_exits.as_slice()) as u32,
            )?;
        }
        if config.exception_exits != 0 {
            let mut prop = WHV_PARTITION_PROPERTY::default();
            prop.ExceptionExitBitmap = config.exception_exits;
            p.set_property("WHvSetPartitionProperty(ExceptionExitBitmap)", WHvPartitionPropertyCodeExceptionExitBitmap, &prop)?;
        }
        // SAFETY: the handle is a live partition.
        check("WHvSetupPartition", unsafe { (api.setup_partition)(p.handle) })?;
        Ok(Arc::new(p))
    }

    /// The local APIC mode the partition was set up with.
    pub fn apic(&self) -> ApicMode {
        self.apic
    }

    fn set_property(&self, call: &'static str, code: WHV_PARTITION_PROPERTY_CODE, prop: &WHV_PARTITION_PROPERTY) -> Result<()> {
        self.set_property_raw(call, code, (prop as *const WHV_PARTITION_PROPERTY).cast(), size_of::<WHV_PARTITION_PROPERTY>() as u32)
    }

    /// Sets a property from `size` bytes at `value`, which must be readable for that many bytes
    /// (every caller passes a reference or a slice of that size).
    fn set_property_raw(&self, call: &'static str, code: WHV_PARTITION_PROPERTY_CODE, value: *const c_void, size: u32) -> Result<()> {
        // SAFETY: the handle is a live partition and `value` is readable for `size` bytes (above).
        check(call, unsafe { (self.api.set_partition_property)(self.handle, code, value, size) })
    }

    /// Maps `size` bytes of host memory at `host` into the guest at `gpa`.
    ///
    /// # Safety
    ///
    /// `host` must be page-aligned, valid for `size` bytes (a page-aligned multiple), and stay
    /// allocated and unmoved until [`Partition::unmap`] removes the mapping or the partition is
    /// dropped: the guest reads and writes it directly.
    pub unsafe fn map(&self, host: *const u8, gpa: u64, size: u64, access: Access) -> Result<()> {
        // SAFETY: the handle is live; the caller guarantees the host range.
        check("WHvMapGpaRange", unsafe { (self.api.map_gpa_range)(self.handle, host.cast(), gpa, size, access.flags()) })
    }

    /// Maps `ram` at its guest address ([`GuestRam::base`]), readable, writable and executable, and
    /// keeps it until the partition is deleted: the safe way to give a guest its RAM.
    pub fn map_ram(&self, ram: &Arc<GuestRam>) -> Result<()> {
        let mut kept = self.ram.lock().unwrap_or_else(PoisonError::into_inner);
        // Kept first: a failure below may leave the regions before it mapped.
        kept.push(Arc::clone(ram));
        for (gpa, len) in ram.regions() {
            let host = ram.host_range(gpa, len as usize).ok_or(Error::Invalid("guest RAM has no host mapping"))?;
            // SAFETY: `GuestRam` regions are page-aligned multiples of 16 KiB, and the Arc pushed above
            // keeps this one allocated and unmoved until after the partition is deleted.
            unsafe { self.map(host.as_ptr(), gpa, len, Access::RWX)? };
        }
        Ok(())
    }

    /// Removes the mapping of `size` bytes at guest address `gpa`.
    pub fn unmap(&self, gpa: u64, size: u64) -> Result<()> {
        // SAFETY: the handle is live; unmapping takes no host pointer.
        check("WHvUnmapGpaRange", unsafe { (self.api.unmap_gpa_range)(self.handle, gpa, size) })
    }

    /// Delivers an interrupt through the platform's local APICs (the IOAPIC's or an MSI's output):
    /// the target CPU takes it when its IF and TPR allow, whether or not it is running now. Needs
    /// a partition set up with [`ApicMode::XApic`] or [`ApicMode::X2Apic`].
    pub fn request_interrupt(&self, interrupt: &Interrupt) -> Result<()> {
        let control = interrupt.control();
        // SAFETY: the handle is live and `control` is a WHV_INTERRUPT_CONTROL of the size passed.
        check("WHvRequestInterrupt", unsafe {
            (self.api.request_interrupt)(self.handle, &control, size_of::<WHV_INTERRUPT_CONTROL>() as u32)
        })
    }
}

impl Drop for Partition {
    fn drop(&mut self) {
        // SAFETY: the handle is a live partition, deleted once, with no vCPU left (they hold an Arc).
        // A failure leaves nothing to do in a destructor.
        let _ = unsafe { (self.api.delete_partition)(self.handle) };
    }
}

/// One virtual processor of a [`Partition`], deleted on drop.
pub struct Vcpu {
    partition: Arc<Partition>,
    index: u32,
    emulator: emulate::Emulator,
    /// The last exit's context: what the `complete_*` and `emulate_*` calls finish.
    last: WHV_RUN_VP_EXIT_CONTEXT,
}

impl Vcpu {
    pub fn new(partition: &Arc<Partition>, index: u32) -> Result<Vcpu> {
        let emulator = emulate::Emulator::new(partition.api)?;
        let p = &partition.api;
        // SAFETY: the handle is a live partition.
        check("WHvCreateVirtualProcessor", unsafe { (p.create_virtual_processor)(partition.handle, index, 0) })?;
        Ok(Vcpu { partition: Arc::clone(partition), index, emulator, last: WHV_RUN_VP_EXIT_CONTEXT::default() })
    }

    /// Runs the vCPU until it exits.
    pub fn run(&mut self) -> Result<Exit> {
        let mut ctx = WHV_RUN_VP_EXIT_CONTEXT::default();
        // SAFETY: the handle is live, and `ctx` is a WHV_RUN_VP_EXIT_CONTEXT of the size passed.
        let hr = unsafe {
            (self.partition.api.run_virtual_processor)(
                self.partition.handle,
                self.index,
                (&raw mut ctx).cast(),
                size_of::<WHV_RUN_VP_EXIT_CONTEXT>() as u32,
            )
        };
        check("WHvRunVirtualProcessor", hr)?;
        self.last = ctx;
        Ok(exit::decode(&ctx))
    }

    /// A handle that stops this vCPU's runs from another thread; see [`Canceler`].
    pub fn canceler(&self) -> Canceler {
        Canceler { partition: Arc::clone(&self.partition), index: self.index }
    }

    fn get_raw(&self, names: &[WHV_REGISTER_NAME], values: &mut [WHV_REGISTER_VALUE]) -> Result<()> {
        assert_eq!(names.len(), values.len());
        // SAFETY: the handle is live, and both arrays hold `names.len()` elements.
        check("WHvGetVirtualProcessorRegisters", unsafe {
            (self.partition.api.get_registers)(self.partition.handle, self.index, names.as_ptr(), names.len() as u32, values.as_mut_ptr())
        })
    }

    fn set_raw(&mut self, names: &[WHV_REGISTER_NAME], values: &[WHV_REGISTER_VALUE]) -> Result<()> {
        assert_eq!(names.len(), values.len());
        // SAFETY: the handle is live, and both arrays hold `names.len()` elements.
        check("WHvSetVirtualProcessorRegisters", unsafe {
            (self.partition.api.set_registers)(self.partition.handle, self.index, names.as_ptr(), names.len() as u32, values.as_ptr())
        })
    }
}

/// The way to stop a [`Vcpu`] that is inside the guest: [`Vcpu::run`] takes `&mut self`, so the
/// thread that runs it holds the only reference, and a stop request needs a handle of its own.
/// Take one with [`Vcpu::canceler`] before the vCPU moves to its thread, and give it to whoever
/// stops the guest. It keeps the partition alive but not the vCPU, and names the vCPU by its
/// index: after the vCPU is dropped, [`Canceler::cancel`] fails with an `HRESULT`, unless a new
/// vCPU was made at the same index since, which it then cancels. Drop the canceler with the vCPU
/// it was taken from.
#[derive(Clone)]
pub struct Canceler {
    partition: Arc<Partition>,
    index: u32,
}

impl Canceler {
    /// Makes a [`Vcpu::run`] on another thread return [`Exit::Canceled`]: how a stop request
    /// reaches a vCPU that is inside the guest. Safe to call while `run` is going.
    pub fn cancel(&self) -> Result<()> {
        // SAFETY: the handle is a live partition (this holds an Arc to it); the platform documents
        // WHvCancelRunVirtualProcessor as callable from any thread while the vCPU runs.
        check("WHvCancelRunVirtualProcessor", unsafe {
            (self.partition.api.cancel_run_virtual_processor)(self.partition.handle, self.index, 0)
        })
    }
}

impl Drop for Vcpu {
    fn drop(&mut self) {
        // SAFETY: the vCPU exists and is deleted once; the partition outlives it. A failure leaves
        // nothing to do in a destructor.
        let _ = unsafe { (self.partition.api.delete_virtual_processor)(self.partition.handle, self.index) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One guest partition at a time in this crate's tests. Partitions made by tests on parallel
    /// threads failed `WHvMapGpaRange` on the hosted Windows runners (`cargo xtask check`, #2256),
    /// where one at a time (`--test-threads 1`) passed.
    pub(crate) fn one_partition() -> std::sync::MutexGuard<'static, ()> {
        static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
        ONE.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// A host with or without the platform answers; neither crashes the process (the point of
    /// looking the DLL up at runtime), and a missing platform says how to turn it on.
    #[test]
    fn the_probe_answers_on_any_windows_host() {
        match available() {
            Ok(()) => {}
            Err(Error::Unavailable(why)) => assert!(why.contains("Windows Hypervisor Platform") || why.contains("hypervisor"), "{why}"),
            Err(other) => panic!("{other}"),
        }
    }

    /// The `whpx:` line the `Windows hypervisor probe` workflow reports (#247): whether this host
    /// can run a WHPX guest, and if not, why. Ignored: a report for that workflow, not a check
    /// (`cancel_stops_a_run_in_progress` runs a vCPU where the platform is present).
    #[test]
    #[ignore = "a report for the Windows hypervisor probe workflow"]
    fn probe_report() {
        match available() {
            Ok(()) => println!("whpx: available"),
            Err(e) => println!("whpx: unavailable: {e}"),
        }
    }

    /// What makes the stop path writable: the canceler moves to, and is shared with, other threads.
    #[test]
    fn the_canceler_can_be_used_from_another_thread() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<Canceler>();
    }

    /// The vCPU moves to the thread that runs it.
    #[test]
    fn the_vcpu_moves_to_its_thread() {
        fn send<T: Send>() {}
        send::<Vcpu>();
    }

    /// `cancel` while `run` is going on another thread ends the run with `Canceled`. The guest is
    /// one `jmp $` at the reset vector, so `run` doesn't return until the cancel arrives. Skipped
    /// on a host without the platform.
    #[test]
    fn cancel_stops_a_run_in_progress() {
        use std::sync::atomic::{AtomicBool, Ordering};
        if let Err(e) = available() {
            println!("skipped: {e}");
            return;
        }
        #[repr(align(4096))]
        struct Page([u8; 4096]);
        // Leaked: the guest may read it until the partition is gone, and a failed assert below must
        // not free it first.
        let page = Box::leak(Box::new(Page([0xF4; 4096])));
        // The reset vector is at 0xFFFF_FFF0: `jmp $` there.
        page.0[0xFF0] = 0xEB;
        page.0[0xFF1] = 0xFE;
        let _one = one_partition();
        let partition = Partition::new(1, ApicMode::None).expect("partition");
        // SAFETY: the page is aligned, 4096 bytes and leaked, so it outlives the partition on every
        // path, a panic included.
        unsafe { partition.map(page.0.as_ptr(), 0xFFFF_F000, 4096, Access::RWX).expect("map") };
        let mut vcpu = Vcpu::new(&partition, 0).expect("vcpu");
        let canceler = vcpu.canceler();
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let runner = std::thread::spawn(move || {
            let exit = vcpu.run();
            flag.store(true, Ordering::SeqCst);
            exit
        });
        let start = std::time::Instant::now();
        while !done.load(Ordering::SeqCst) {
            assert!(start.elapsed() < std::time::Duration::from_secs(30), "run never returned");
            canceler.cancel().expect("cancel");
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(runner.join().expect("runner thread").expect("run"), Exit::Canceled);
        partition.unmap(0xFFFF_F000, 4096).expect("unmap");
    }

    #[test]
    fn access_flags_follow_the_platforms_bits() {
        assert_eq!(Access::RWX.flags(), 1 | 2 | 4);
        assert_eq!(Access { read: true, write: false, execute: false }.flags(), 1);
        assert_eq!(Access { read: false, write: false, execute: false }.flags(), 0);
    }

    /// winhvplatformdefs.h: Type in bits 0..8, DestinationMode 8..12, TriggerMode 12..16.
    #[test]
    fn interrupt_control_follows_the_platforms_bitfield() {
        let c = Interrupt::fixed(0x30, 2).control();
        assert_eq!((c._bitfield, c.Destination, c.Vector), (0, 2, 0x30));
        let c = Interrupt { delivery: Delivery::LowestPriority, vector: 0x41, destination: 0b11, logical: true, level: true }.control();
        assert_eq!(c._bitfield, 1 | (1 << 8) | (1 << 12));
        let c = Interrupt { delivery: Delivery::Nmi, ..Interrupt::fixed(0, 0) }.control();
        assert_eq!(c._bitfield, 4);
    }

    #[test]
    fn extended_exits_follow_the_platforms_bits() {
        let mut c = Config::new(1, ApicMode::XApic);
        assert_eq!(c.extended_exits(), 0b011);
        c.exception_exits = 1 << 6;
        assert_eq!(c.extended_exits(), 0b111);
        c.cpuid_exits.clear();
        c.msr_exits = false;
        assert_eq!(c.extended_exits(), 0b100);
    }
}
