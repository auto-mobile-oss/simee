#![cfg(windows)]
//! The Windows Hypervisor Platform (WHPX) behind safe types: the one `unsafe` boundary the x86_64
//! Windows backend of `emu-vmm` crosses (#247). The machine model it runs, the local APIC aside,
//! is `emu-vmm`'s backend-neutral `x86` module; this crate is the hypervisor half only.
//!
//! `winhvplatform.dll` is only on a host that has the "Windows Hypervisor Platform" feature
//! switched on, and a static import of it would stop the whole process from starting without it.
//! So the entry points are looked up at runtime ([`Api`], through `LoadLibraryW` and
//! `GetProcAddress`), and a host without the platform gets [`Error::Unavailable`] saying how to
//! turn it on, never a loader failure.
//!
//! What is here is the skeleton the backend grows from: the probe ([`available`]), a [`Partition`]
//! (create, processor count, the local APIC mode, setup, guest memory mappings) and its [`Vcpu`]s
//! (create, run, and a [`Canceler`] to stop a run from another thread) with the exits decoded into [`Exit`]. Register access, the interrupt
//! injection calls and the run loop's device dispatch come with the first boot (#247).
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Hypervisor::{
    WHV_CAPABILITY, WHV_CAPABILITY_CODE, WHV_MAP_GPA_RANGE_FLAGS, WHV_PARTITION_HANDLE, WHV_PARTITION_PROPERTY,
    WHV_PARTITION_PROPERTY_CODE, WHV_RUN_VP_EXIT_CONTEXT, WHvCapabilityCodeHypervisorPresent, WHvMapGpaRangeFlagExecute,
    WHvMapGpaRangeFlagRead, WHvMapGpaRangeFlagWrite, WHvPartitionPropertyCodeLocalApicEmulationMode,
    WHvPartitionPropertyCodeProcessorCount, WHvRunVpExitReasonCanceled, WHvRunVpExitReasonMemoryAccess, WHvRunVpExitReasonX64Halt,
    WHvRunVpExitReasonX64IoPortAccess, WHvX64LocalApicEmulationModeNone, WHvX64LocalApicEmulationModeX2Apic,
    WHvX64LocalApicEmulationModeXApic,
};
use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows_sys::core::{HRESULT, w};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The platform isn't there: its DLL didn't load, or the hypervisor isn't running.
    #[error("the Windows Hypervisor Platform is unavailable: {0}")]
    Unavailable(String),
    /// A WHPX call failed with this `HRESULT`.
    #[error("{call} failed: HRESULT {code:#010x}")]
    Hresult { call: &'static str, code: u32 },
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

/// The entry points of `winhvplatform.dll` this crate calls, resolved once.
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
}

/// Looks `$name` up in `$dll` as a function pointer of type `$ty`.
macro_rules! symbol {
    ($dll:expr, $name:literal, $ty:ty) => {{
        // SAFETY: `$dll` is a loaded module and the name is a NUL-terminated literal.
        let p = unsafe { GetProcAddress($dll, concat!($name, "\0").as_ptr()) };
        match p {
            // SAFETY: the symbol is documented with this signature (winhvplatform.h); the cast
            // changes only the pointer's type.
            Some(f) => unsafe { std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f) },
            None => return Err(Error::Unavailable(format!("winhvplatform.dll has no {}; {HOW_TO_ENABLE}", $name))),
        }
    }};
}

impl Api {
    /// The platform's entry points, loading its DLL on first use; the same answer after.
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
        Ok(Api {
            get_capability: symbol!(dll, "WHvGetCapability", GetCapability),
            create_partition: symbol!(dll, "WHvCreatePartition", CreatePartition),
            setup_partition: symbol!(dll, "WHvSetupPartition", PartitionCall),
            delete_partition: symbol!(dll, "WHvDeletePartition", PartitionCall),
            set_partition_property: symbol!(dll, "WHvSetPartitionProperty", SetPartitionProperty),
            map_gpa_range: symbol!(dll, "WHvMapGpaRange", MapGpaRange),
            unmap_gpa_range: symbol!(dll, "WHvUnmapGpaRange", UnmapGpaRange),
            create_virtual_processor: symbol!(dll, "WHvCreateVirtualProcessor", CreateVirtualProcessor),
            delete_virtual_processor: symbol!(dll, "WHvDeleteVirtualProcessor", DeleteVirtualProcessor),
            run_virtual_processor: symbol!(dll, "WHvRunVirtualProcessor", RunVirtualProcessor),
            cancel_run_virtual_processor: symbol!(dll, "WHvCancelRunVirtualProcessor", CancelRunVirtualProcessor),
        })
    }
}

/// Whether this host can run a WHPX guest: the DLL loads and the hypervisor is present. `Err` is
/// [`Error::Unavailable`] saying what to turn on; a host that has the platform answers `Ok(())`.
pub fn available() -> Result<()> {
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
    if unsafe { present.HypervisorPresent } == 0 {
        return Err(Error::Unavailable(format!("the hypervisor isn't running; {HOW_TO_ENABLE}")));
    }
    Ok(())
}

/// Who emulates the local APIC: the platform in the kernel (the fast path, and the one the x86
/// machine model assumes), or the VMM.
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

/// A WHPX partition: one guest's address space and its virtual processors. Deleted on drop, after
/// every [`Vcpu`] made from it (they hold an `Arc` to it).
pub struct Partition {
    api: &'static Api,
    handle: WHV_PARTITION_HANDLE,
}

impl Partition {
    /// A new partition with `cpus` virtual processors and the given local APIC mode, set up and
    /// ready for memory and vCPUs.
    pub fn new(cpus: u32, apic: ApicMode) -> Result<Arc<Partition>> {
        let api = Api::get()?;
        let mut handle: WHV_PARTITION_HANDLE = 0;
        // SAFETY: `handle` is a valid out-pointer.
        check("WHvCreatePartition", unsafe { (api.create_partition)(&mut handle) })?;
        // From here the guard deletes the partition on an early return.
        let p = Partition { api, handle };
        let mut prop = WHV_PARTITION_PROPERTY::default();
        prop.ProcessorCount = cpus;
        p.set_property("WHvSetPartitionProperty(ProcessorCount)", WHvPartitionPropertyCodeProcessorCount, &prop)?;
        let mut prop = WHV_PARTITION_PROPERTY::default();
        prop.LocalApicEmulationMode = match apic {
            ApicMode::None => WHvX64LocalApicEmulationModeNone,
            ApicMode::XApic => WHvX64LocalApicEmulationModeXApic,
            ApicMode::X2Apic => WHvX64LocalApicEmulationModeX2Apic,
        };
        p.set_property("WHvSetPartitionProperty(LocalApicEmulationMode)", WHvPartitionPropertyCodeLocalApicEmulationMode, &prop)?;
        // SAFETY: the handle is a live partition.
        check("WHvSetupPartition", unsafe { (api.setup_partition)(p.handle) })?;
        Ok(Arc::new(p))
    }

    fn set_property(&self, call: &'static str, code: WHV_PARTITION_PROPERTY_CODE, prop: &WHV_PARTITION_PROPERTY) -> Result<()> {
        // SAFETY: the handle is a live partition and `prop` is a WHV_PARTITION_PROPERTY of the
        // size passed.
        let hr = unsafe {
            (self.api.set_partition_property)(
                self.handle,
                code,
                (prop as *const WHV_PARTITION_PROPERTY).cast(),
                size_of::<WHV_PARTITION_PROPERTY>() as u32,
            )
        };
        check(call, hr)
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

    /// Removes the mapping of `size` bytes at guest address `gpa`.
    pub fn unmap(&self, gpa: u64, size: u64) -> Result<()> {
        // SAFETY: the handle is live; unmapping takes no host pointer.
        check("WHvUnmapGpaRange", unsafe { (self.api.unmap_gpa_range)(self.handle, gpa, size) })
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
}

// `WHV_RUN_VP_EXIT_REASON` values, under names a `match` can use.
const EXIT_HALT: i32 = WHvRunVpExitReasonX64Halt;
const EXIT_IO_PORT: i32 = WHvRunVpExitReasonX64IoPortAccess;
const EXIT_MEMORY: i32 = WHvRunVpExitReasonMemoryAccess;
const EXIT_CANCELED: i32 = WHvRunVpExitReasonCanceled;

/// Why [`Vcpu::run`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The guest executed `hlt` with interrupts the platform can't deliver yet.
    Halt,
    /// An `in` or `out` the VMM serves: the port, direction, width in bytes and `rax`.
    IoPort { port: u16, write: bool, size: u8, rax: u64 },
    /// A load or store to unmapped guest memory (a device's registers): the guest address and
    /// the access (0 read, 1 write, 2 execute).
    Memory { gpa: u64, access: u8 },
    /// [`Canceler::cancel`] (or the platform) interrupted the run.
    Canceled,
    /// An exit reason this skeleton doesn't decode yet.
    Other(i32),
}

impl Vcpu {
    pub fn new(partition: &Arc<Partition>, index: u32) -> Result<Vcpu> {
        let p = &partition.api;
        // SAFETY: the handle is a live partition.
        check("WHvCreateVirtualProcessor", unsafe { (p.create_virtual_processor)(partition.handle, index, 0) })?;
        Ok(Vcpu { partition: Arc::clone(partition), index })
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
        Ok(match ctx.ExitReason {
            EXIT_HALT => Exit::Halt,
            EXIT_IO_PORT => {
                // SAFETY: the exit reason says the IoPortAccess member is the one filled.
                let io = unsafe { ctx.Anonymous.IoPortAccess };
                // SAFETY: AsUINT32 overlays the bitfield: bit 0 IsWrite, bits 1..4 AccessSize.
                let info = unsafe { io.AccessInfo.AsUINT32 };
                Exit::IoPort { port: io.PortNumber, write: info & 1 != 0, size: ((info >> 1) & 0x7) as u8, rax: io.Rax }
            }
            EXIT_MEMORY => {
                // SAFETY: the exit reason says the MemoryAccess member is the one filled.
                let m = unsafe { ctx.Anonymous.MemoryAccess };
                // SAFETY: AsUINT32 overlays the bitfield: bits 0..2 AccessType.
                let info = unsafe { m.AccessInfo.AsUINT32 };
                Exit::Memory { gpa: m.Gpa, access: (info & 0x3) as u8 }
            }
            EXIT_CANCELED => Exit::Canceled,
            other => Exit::Other(other),
        })
    }

    /// A handle that stops this vCPU's runs from another thread; see [`Canceler`].
    pub fn canceler(&self) -> Canceler {
        Canceler { partition: Arc::clone(&self.partition), index: self.index }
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

    /// `cancel` while `run` is going on another thread ends the run with `Canceled`. The guest is
    /// one `jmp $` at the reset vector, so `run` doesn't return until the cancel arrives. Skipped
    /// on a host without the platform.
    #[test]
    fn cancel_stops_a_run_in_progress() {
        use std::sync::atomic::{AtomicBool, Ordering};
        if available().is_err() {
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
}
