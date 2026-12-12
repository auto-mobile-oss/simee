//! The platform's instruction emulator (`winhvemulation.dll`): what finishes an MMIO exit (the
//! exit names the address but not the width or value, which come from decoding the instruction)
//! and a string port instruction. The emulator calls back for the device access, the vCPU's
//! registers and guest address translation; the device access goes to the caller's handler.
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

use windows_sys::Win32::System::Hypervisor::{
    WHV_EMULATOR_CALLBACKS, WHV_EMULATOR_IO_ACCESS_INFO, WHV_EMULATOR_MEMORY_ACCESS_INFO, WHV_EMULATOR_STATUS, WHV_PARTITION_HANDLE,
    WHV_REGISTER_NAME, WHV_REGISTER_VALUE, WHV_TRANSLATE_GVA_FLAGS, WHV_TRANSLATE_GVA_RESULT, WHV_TRANSLATE_GVA_RESULT_CODE,
};
use windows_sys::core::HRESULT;

use crate::exit::{EXIT_IO_PORT, EXIT_MEMORY};
use crate::{Api, Error, Result, Vcpu, check};

const E_FAIL: HRESULT = 0x8000_4005_u32 as i32;

/// One device access of an emulated MMIO instruction. For a write, `data` is the value stored;
/// for a read, the handler's answer is the value loaded (its low `size` bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MmioAccess {
    pub gpa: u64,
    pub size: u8,
    pub write: bool,
    pub data: u64,
}

/// One port access of an emulated string port instruction, as [`MmioAccess`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoAccess {
    pub port: u16,
    pub size: u8,
    pub write: bool,
    pub data: u32,
}

type MmioHandler<'a> = &'a mut dyn FnMut(&MmioAccess) -> u64;
type IoHandler<'a> = &'a mut dyn FnMut(&IoAccess) -> u32;

/// What the callbacks see through the emulator's context pointer: the vCPU and the handler.
struct Context<'a> {
    api: &'static Api,
    partition: WHV_PARTITION_HANDLE,
    index: u32,
    mmio: Option<MmioHandler<'a>>,
    io: Option<IoHandler<'a>>,
}

static CALLBACKS: WHV_EMULATOR_CALLBACKS = WHV_EMULATOR_CALLBACKS {
    Size: size_of::<WHV_EMULATOR_CALLBACKS>() as u32,
    Reserved: 0,
    WHvEmulatorIoPortCallback: Some(io_port),
    WHvEmulatorMemoryCallback: Some(memory),
    WHvEmulatorGetVirtualProcessorRegisters: Some(get_registers),
    WHvEmulatorSetVirtualProcessorRegisters: Some(set_registers),
    WHvEmulatorTranslateGvaPage: Some(translate_gva_page),
};

/// One emulator instance, destroyed on drop.
pub(crate) struct Emulator {
    api: &'static Api,
    handle: *mut c_void,
}

// SAFETY: the emulator handle is the emulator's own heap state, used by one thread at a time
// (the vCPU's, through `&mut Vcpu`); nothing ties it to the thread that created it.
unsafe impl Send for Emulator {}

impl Emulator {
    pub(crate) fn new(api: &'static Api) -> Result<Emulator> {
        let mut handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: CALLBACKS is a static WHV_EMULATOR_CALLBACKS with its own size in `Size`, and
        // `handle` is a valid out-pointer.
        check("WHvEmulatorCreateEmulator", unsafe { (api.emulator_create)(&CALLBACKS, &mut handle) })?;
        Ok(Emulator { api, handle })
    }
}

impl Drop for Emulator {
    fn drop(&mut self) {
        // SAFETY: the handle is a live emulator, destroyed once. A failure leaves nothing to do in
        // a destructor.
        let _ = unsafe { (self.api.emulator_destroy)(self.handle) };
    }
}

/// The handler's answer, or `None` if it panicked (the panic must not cross the emulator's frames).
fn guarded<T>(f: impl FnOnce() -> T) -> Option<T> {
    catch_unwind(AssertUnwindSafe(f)).ok()
}

/// # Safety
///
/// `context` is the `Context` [`Vcpu::emulate_mmio`] or [`Vcpu::emulate_io`] passed, live for
/// the emulator call; `access` is the emulator's valid access record.
unsafe extern "system" fn io_port(context: *const c_void, access: *mut WHV_EMULATOR_IO_ACCESS_INFO) -> HRESULT {
    // SAFETY: the context is the caller's `Context`, borrowed mutably for the call (above).
    let ctx = unsafe { &mut *context.cast_mut().cast::<Context<'_>>() };
    // SAFETY: the emulator passes a valid, exclusive access record.
    let a = unsafe { &mut *access };
    let Some(handler) = ctx.io.as_mut() else { return E_FAIL };
    let acc = IoAccess { port: a.Port, size: a.AccessSize as u8, write: a.Direction == 1, data: a.Data };
    match guarded(|| handler(&acc)) {
        Some(v) => {
            if !acc.write {
                a.Data = v;
            }
            0
        }
        None => E_FAIL,
    }
}

/// # Safety
///
/// As [`io_port`].
unsafe extern "system" fn memory(context: *const c_void, access: *mut WHV_EMULATOR_MEMORY_ACCESS_INFO) -> HRESULT {
    // SAFETY: the context is the caller's `Context`, borrowed mutably for the call.
    let ctx = unsafe { &mut *context.cast_mut().cast::<Context<'_>>() };
    // SAFETY: the emulator passes a valid, exclusive access record.
    let a = unsafe { &mut *access };
    let Some(handler) = ctx.mmio.as_mut() else { return E_FAIL };
    let n = usize::from(a.AccessSize).min(8);
    let mut bytes = [0u8; 8];
    bytes[..n].copy_from_slice(&a.Data[..n]);
    let acc = MmioAccess { gpa: a.GpaAddress, size: a.AccessSize, write: a.Direction == 1, data: u64::from_le_bytes(bytes) };
    match guarded(|| handler(&acc)) {
        Some(v) => {
            if !acc.write {
                a.Data[..n].copy_from_slice(&v.to_le_bytes()[..n]);
            }
            0
        }
        None => E_FAIL,
    }
}

/// # Safety
///
/// `context` as [`io_port`]; the arrays hold `count` elements (the emulator's contract).
unsafe extern "system" fn get_registers(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *mut WHV_REGISTER_VALUE,
) -> HRESULT {
    // SAFETY: the context is the caller's `Context`, live for the call.
    let ctx = unsafe { &*context.cast::<Context<'_>>() };
    // SAFETY: the partition is live (the vCPU that started the emulation holds it) and the
    // emulator's arrays hold `count` elements.
    unsafe { (ctx.api.get_registers)(ctx.partition, ctx.index, names, count, values) }
}

/// # Safety
///
/// As [`get_registers`].
unsafe extern "system" fn set_registers(
    context: *const c_void,
    names: *const WHV_REGISTER_NAME,
    count: u32,
    values: *const WHV_REGISTER_VALUE,
) -> HRESULT {
    // SAFETY: the context is the caller's `Context`, live for the call.
    let ctx = unsafe { &*context.cast::<Context<'_>>() };
    // SAFETY: as in `get_registers`.
    unsafe { (ctx.api.set_registers)(ctx.partition, ctx.index, names, count, values) }
}

/// # Safety
///
/// `context` as [`io_port`]; `result` and `gpa` are valid out-pointers.
unsafe extern "system" fn translate_gva_page(
    context: *const c_void,
    gva: u64,
    flags: WHV_TRANSLATE_GVA_FLAGS,
    result: *mut WHV_TRANSLATE_GVA_RESULT_CODE,
    gpa: *mut u64,
) -> HRESULT {
    // SAFETY: the context is the caller's `Context`, live for the call.
    let ctx = unsafe { &*context.cast::<Context<'_>>() };
    let mut full = WHV_TRANSLATE_GVA_RESULT::default();
    // SAFETY: the partition is live; `full` is a local and `gpa` the emulator's out-pointer.
    let hr = unsafe { (ctx.api.translate_gva)(ctx.partition, ctx.index, gva, flags, &mut full, gpa) };
    if hr >= 0 {
        // SAFETY: the emulator's out-pointer.
        unsafe { *result = full.ResultCode };
    }
    hr
}

fn finished(status: WHV_EMULATOR_STATUS) -> Result<()> {
    // SAFETY: AsUINT32 overlays the status bitfield: bit 0 EmulationSuccessful.
    let s = unsafe { status.AsUINT32 };
    if s & 1 != 0 { Ok(()) } else { Err(Error::Emulation { status: s }) }
}

impl Vcpu {
    /// Finishes an [`Exit::Memory`](crate::Exit::Memory): decodes the instruction, calls
    /// `handler` for each device access it makes (a write's value in `data`; a read loads the
    /// handler's answer), writes the registers it changes and moves `rip` past it. A handler that
    /// panics fails the emulation ([`Error::Emulation`]), with nothing written.
    pub fn emulate_mmio(&mut self, handler: &mut dyn FnMut(&MmioAccess) -> u64) -> Result<()> {
        if self.last.ExitReason != EXIT_MEMORY {
            return Err(Error::Invalid("emulate_mmio after an exit that isn't an unmapped memory access"));
        }
        // SAFETY: the exit reason says the MemoryAccess member is the one filled.
        let access = unsafe { self.last.Anonymous.MemoryAccess };
        let vp = self.last.VpContext;
        let mut ctx =
            Context { api: self.partition.api, partition: self.partition.handle, index: self.index, mmio: Some(handler), io: None };
        let mut status = WHV_EMULATOR_STATUS::default();
        // SAFETY: the emulator is live; `ctx` outlives the call and nothing else touches it
        // during it; the exit records are copies of the last exit's.
        let hr = unsafe {
            (self.partition.api.emulator_try_mmio)(self.emulator.handle, (&raw mut ctx).cast_const().cast(), &vp, &access, &mut status)
        };
        check("WHvEmulatorTryMmioEmulation", hr)?;
        finished(status)
    }

    /// Finishes an [`Exit::IoPort`](crate::Exit::IoPort) through the emulator: what a string
    /// instruction (`ins`, `outs`, with or without `rep`) needs, and correct for a plain `in` or
    /// `out` too. `handler` serves each port access, as in [`Vcpu::emulate_mmio`].
    pub fn emulate_io(&mut self, handler: &mut dyn FnMut(&IoAccess) -> u32) -> Result<()> {
        if self.last.ExitReason != EXIT_IO_PORT {
            return Err(Error::Invalid("emulate_io after an exit that isn't port I/O"));
        }
        // SAFETY: the exit reason says the IoPortAccess member is the one filled.
        let access = unsafe { self.last.Anonymous.IoPortAccess };
        let vp = self.last.VpContext;
        let mut ctx =
            Context { api: self.partition.api, partition: self.partition.handle, index: self.index, mmio: None, io: Some(handler) };
        let mut status = WHV_EMULATOR_STATUS::default();
        // SAFETY: as in `emulate_mmio`.
        let hr = unsafe {
            (self.partition.api.emulator_try_io)(self.emulator.handle, (&raw mut ctx).cast_const().cast(), &vp, &access, &mut status)
        };
        check("WHvEmulatorTryIoEmulation", hr)?;
        finished(status)
    }
}
