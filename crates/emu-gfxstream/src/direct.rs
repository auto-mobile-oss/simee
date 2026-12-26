//! Vulkan memory the guest maps at an address of its own choosing (gfxstream's `GlDirectMem`, how API
//! 34 and older map host memory): the renderer asks the VM to put its pages at a guest-physical
//! address, through a table of functions it has no C API for. Its defaults do nothing and it reports
//! success all the same (#5317).
//!
//! The renderer frees such memory in one of two ways. simee's fork unmaps it first. Google's 37.3.10
//! says nothing: it registers a callback with its address space device for the address, and unmaps
//! when that device runs it because the guest has freed the block there. emu has a device of its own,
//! which runs them with [`Renderer::direct_block_freed`]. The fork registers one too, and refuses the
//! address to anyone else until it has run.
//!
//! So with Google's build the guest still has the pages after the driver has freed them, and only a
//! driver whose memory is Metal's will do ([`metal_memory`]).
// Only a host whose VM can do it hands the renderer the functions here (`enable_direct_memory`); the
// tests run them everywhere.
#![cfg_attr(not(all(target_os = "macos", target_arch = "aarch64")), allow(dead_code))]
use std::ffi::{OsStr, c_char, c_void};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use emu_hvf::HostRange;

use crate::{Error, Icd, Renderer, Result};

/// The VM's side: where the guest has memory of its own that the renderer's can take the place of.
/// Called on the renderer's threads, which hold its locks.
pub trait DirectMemory: Send + Sync {
    /// Has the guest see `host` at the guest-physical address `gpa`. The guest chose the address.
    fn map(&self, gpa: u64, host: HostRange) -> std::result::Result<(), String>;
    /// Takes away what the guest sees at `gpa`; nothing may be there.
    fn unmap(&self, gpa: u64);
}

/// Whether the guest may still have a page of this boot's Vulkan driver after the driver has freed it:
/// the memory is Metal's, which Hypervisor.framework keeps as it was. `Err` says why not. Software
/// drivers take theirs from `malloc`, and so does MoltenVK without heaps; there emu itself gets the
/// pages next (`emu-hvf/tests/discard_probe.rs`).
///
/// Read from the environment the driver gets ([`crate::configure_environment`]), and from `features`,
/// the list the renderer gets ([`Renderer::init_with_features`]). emu turns MoltenVK's heaps on only
/// where the user hasn't set the variable.
pub fn metal_memory(features: &str) -> std::result::Result<(), String> {
    is_metal_memory(std::env::var_os(DRIVER).as_deref(), std::env::var_os(HEAPS).as_deref())?;
    drivers_own_memory(features)
}

/// The renderer features that take the memory an app maps from somewhere else than a plain
/// `vkAllocateMemory`: the heap, shared memory, or an export.
const OTHER_MEMORY: [&str; 5] =
    ["VulkanAllocateHostMemory", "SystemBlob", "VulkanAllocateHostVisibleAsUdmabuf", "ExternalBlob", "VulkanExternalMemoryMode"];

/// `Err` when `features` has one of [`OTHER_MEMORY`] in any form but `Name:disabled`.
fn drivers_own_memory(features: &str) -> std::result::Result<(), String> {
    for entry in features.split([',', ';']).map(str::trim) {
        let name = entry.split([':', '=']).next().unwrap_or_default().trim();
        if OTHER_MEMORY.contains(&name) && entry != format!("{name}:disabled") {
            return Err(format!("the renderer feature {entry} takes it from elsewhere than Metal"));
        }
    }
    Ok(())
}

const DRIVER: &str = "ANDROID_EMU_VK_ICD";
const HEAPS: &str = "MVK_CONFIG_USE_MTLHEAP";

fn is_metal_memory(driver: Option<&OsStr>, heaps: Option<&OsStr>) -> std::result::Result<(), String> {
    let name = driver.map(OsStr::to_string_lossy).unwrap_or_default();
    match Icd::from_name(&name) {
        Some(Icd::KosmicKrisp) => Ok(()),
        // 1 is what was tried (37.3.10's MoltenVK).
        Some(Icd::MoltenVk) if heaps.is_some_and(|v| v == "1") => Ok(()),
        Some(Icd::MoltenVk) => Err(format!("MoltenVK runs without {HEAPS}=1, so its memory isn't Metal's")),
        Some(Icd::Lavapipe | Icd::SwiftShader) => Err(format!("{name} is a software driver, whose memory isn't Metal's")),
        None => Err("the Vulkan driver is unknown".into()),
    }
}

static DIRECT: RwLock<Option<Arc<dyn DirectMemory>>> = RwLock::new(None);

/// The renderer's `run_deallocation_callbacks`, once [`Renderer::enable_direct_memory`] has found it.
static BLOCK_FREED: OnceLock<extern "C" fn(u64)> = OnceLock::new();

/// Maps that failed: the renderer isn't told, and the app reads and writes memory the GPU never sees.
static REFUSED: AtomicU64 = AtomicU64::new(0);

fn direct() -> Option<Arc<dyn DirectMemory>> {
    DIRECT.read().unwrap_or_else(PoisonError::into_inner).clone()
}

extern "C" fn map_user_memory(gpa: u64, hva: *mut c_void, size: u64) {
    // Nobody is there between two boots: the guest that asked is gone.
    let Some(vm) = direct() else { return };
    let done = match usize::try_from(size) {
        Ok(len) if !hva.is_null() => {
            // SAFETY: the renderer has mapped `size` bytes at `hva`, from the page they start in to the
            // page they end in, and they are Metal's (`enable_direct_memory`), as `GuestRam::cover` wants.
            vm.map(gpa, unsafe { HostRange::from_raw(hva.cast(), len) })
        }
        _ => Err("no such memory".into()),
    };
    if let Err(why) = done
        && REFUSED.fetch_add(1, Ordering::Relaxed).is_power_of_two()
    {
        eprintln!("emu: gpu: an app's Vulkan memory ({size:#x} bytes at {gpa:#x}) isn't shared with the GPU: {why}");
    }
}

extern "C" fn unmap_user_memory(gpa: u64, _size: u64) {
    if let Some(vm) = direct() {
        vm.unmap(gpa);
    }
}

/// For memory of a buffer or color buffer (`rcMapGpaToBufferHandle`), which may be freed long after
/// its block was: another owner's memory may be at the address by then. It goes with the block.
extern "C" fn unmap_user_memory_async(_gpa: u64, _size: u64) {}

/// gfxstream's `gfxstream_vm_ops`: what the renderer asks of the VM.
#[repr(C)]
#[derive(Clone, Copy)]
struct VmOps {
    map_user_memory: Option<extern "C" fn(u64, *mut c_void, u64)>,
    unmap_user_memory: Option<extern "C" fn(u64, u64)>,
    unmap_user_memory_async: Option<extern "C" fn(u64, u64)>,
    lookup_user_memory: Option<extern "C" fn(u64) -> *mut c_void>,
    register_vulkan_instance: Option<extern "C" fn(u64, *const c_char)>,
    unregister_vulkan_instance: Option<extern "C" fn(u64)>,
    set_skip_snapshot_save: Option<extern "C" fn(bool)>,
    set_skip_snapshot_save_reason: Option<extern "C" fn(u32)>,
    set_snapshot_uses_vulkan: Option<extern "C" fn()>,
    add_crash_reporter_log: Option<extern "C" fn(*const c_char)>,
}

/// gfxstream's `address_space_device_control_ops`, of which emu only reads one entry.
#[repr(C)]
struct AddressSpaceOps {
    /// From `gen_handle` to `register_deallocation_callback`.
    before: [Option<extern "C" fn()>; 13],
    run_deallocation_callbacks: Option<extern "C" fn(u64)>,
    /// `control_get_hw_funcs` and `create_instance`.
    after: [Option<extern "C" fn()>; 2],
}

type GetVmOps = unsafe extern "C" fn() -> *const VmOps;
type SetVmOps = unsafe extern "C" fn(*const VmOps);
type GetAddressSpaceOps = unsafe extern "C" fn() -> *const AddressSpaceOps;

/// The renderer's three functions: exported by Google's build, private in the fork's.
const SYMBOLS: [&str; 3] = [
    "_ZN9gfxstream4host27get_gfxstream_vm_operationsEv",
    "_ZN9gfxstream4host27set_gfxstream_vm_operationsERK16gfxstream_vm_ops",
    "_ZN9gfxstream4host31get_gfxstream_address_space_opsEv",
];

impl Renderer {
    /// Has the renderer put the memory the guest maps where the guest wants it, through whatever
    /// [`Renderer::set_direct_memory`] installed. Before [`Renderer::init`], once a process.
    ///
    /// `features` is the list [`Renderer::init_with_features`] will get.
    ///
    /// Fails, changing nothing, on a host whose VM can't do it, with a Vulkan driver or a feature whose
    /// memory the guest can't be given ([`metal_memory`]), and for a renderer whose tables aren't
    /// known to be `VmOps` and `AddressSpaceOps`. Those are the builds whose window ops are known
    /// (`FORK_BUILDS` and `WINDOW_OPS_REVISIONS`): in each, `set_gfxstream_vm_operations` copies 80
    /// bytes, `set_gfxstream_address_space_ops` 128, and the fork's headers at the releases' tags have
    /// the entries in this order.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub fn enable_direct_memory(&self, features: &str) -> Result<()> {
        metal_memory(features).map_err(Error::Unavailable)?;
        crate::window_ops_known(self.revision.as_deref(), self.loaded_build()).map_err(Error::Unavailable)?;
        let [get, set, get_address_space] =
            crate::image_symbols(self.handle, &self.backend, SYMBOLS).ok_or(Error::Symbol("set_gfxstream_vm_operations"))?;
        // SAFETY: the three functions in the loaded image, by their names in the same build's symbol
        // table, which spell these signatures.
        let (get, set, get_address_space) = unsafe {
            (
                std::mem::transmute::<usize, GetVmOps>(get),
                std::mem::transmute::<usize, SetVmOps>(set),
                std::mem::transmute::<usize, GetAddressSpaceOps>(get_address_space),
            )
        };
        // SAFETY: both answer a reference to a static table of the renderer's, whose layout is known for
        // this build (above); null is checked for all the same.
        let (ops, freed) = unsafe { (get().as_ref(), get_address_space().as_ref().and_then(|o| o.run_deallocation_callbacks)) };
        let (Some(ops), Some(freed)) = (ops, freed) else { return Err(Error::Call("get_gfxstream_vm_operations", 0)) };
        let ops = VmOps {
            map_user_memory: Some(map_user_memory),
            unmap_user_memory: Some(unmap_user_memory),
            unmap_user_memory_async: Some(unmap_user_memory_async),
            ..*ops
        };
        let _ = BLOCK_FREED.set(freed);
        // SAFETY: it copies the table, and our functions stay valid for the process.
        unsafe { set(&ops) };
        Ok(())
    }

    /// Only Hypervisor.framework can put other memory in place of part of the guest's
    /// (`GuestRam::cover`).
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub fn enable_direct_memory(&self, _features: &str) -> Result<()> {
        Err(Error::Unavailable("emu can't share it on this host yet".into()))
    }

    /// Installs the running guest's side, or takes it away with the guest: what the renderer asks for
    /// after that goes nowhere.
    pub fn set_direct_memory(&self, vm: Option<Arc<dyn DirectMemory>>) {
        let last = std::mem::replace(&mut *DIRECT.write().unwrap_or_else(PoisonError::into_inner), vm);
        // Out here: it may own the last hold on guest memory.
        drop(last);
    }

    /// The guest has freed the block at `gpa`, which the renderer had mapped memory into. The renderer
    /// may unmap it from in here. Call with no lock held that [`DirectMemory`] takes.
    pub fn direct_block_freed(&self, gpa: u64) {
        if let Some(freed) = BLOCK_FREED.get() {
            freed(gpa);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::mem::{offset_of, size_of};
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn the_tables_match_the_renderers() {
        // 37.2.13, 37.3.10 and the fork's builds: set_gfxstream_vm_operations copies 80 bytes,
        // set_gfxstream_address_space_ops 128, and get_gfxstream_guest_page_size calls
        // control_get_hw_funcs at 0x70, the entry after run_deallocation_callbacks.
        const P: usize = size_of::<usize>();
        assert_eq!(size_of::<VmOps>(), 10 * P);
        assert_eq!([offset_of!(VmOps, unmap_user_memory), offset_of!(VmOps, unmap_user_memory_async)], [P, 2 * P]);
        assert_eq!(size_of::<AddressSpaceOps>(), 16 * P);
        assert_eq!(offset_of!(AddressSpaceOps, run_deallocation_callbacks), 13 * P);
        assert_eq!(offset_of!(AddressSpaceOps, after), 14 * P);
    }

    #[test]
    fn a_feature_that_takes_memory_from_elsewhere_is_refused() {
        for plain in ["", "GlDirectMem:enabled,RefCountPipe:enabled", "SystemBlob:disabled;VulkanAllocateHostMemory:disabled"] {
            assert_eq!(drivers_own_memory(plain), Ok(()), "{plain}");
        }
        for name in OTHER_MEMORY {
            // The renderer splits at both signs.
            for list in [format!("{name}:enabled"), format!("GlDirectMem:enabled,{name}:enabled"), format!("A:enabled;{name}:enabled;B:x")]
            {
                assert!(drivers_own_memory(&list).is_err_and(|e| e.contains(name)), "{list}");
            }
        }
        assert!(drivers_own_memory(" SystemBlob : enabled").is_err());
        assert!(drivers_own_memory("SystemBlob=enabled").is_err());
    }

    #[test]
    fn only_metals_memory_is_shared() {
        let ok = |driver: &str, heaps: Option<&str>| is_metal_memory(Some(OsStr::new(driver)), heaps.map(OsStr::new));
        assert_eq!(ok("moltenvk", Some("1")), Ok(()));
        assert_eq!([ok("kosmickrisp", None), ok("kosmickrisp", Some("0"))], [Ok(()), Ok(())]);
        for heaps in [None, Some("0"), Some(""), Some("2"), Some("true")] {
            assert!(ok("moltenvk", heaps).is_err_and(|e| e.contains(HEAPS)), "{heaps:?}");
        }
        for driver in ["lavapipe", "swiftshader"] {
            assert!(ok(driver, Some("1")).is_err_and(|e| e.contains(driver)));
        }
        assert!(ok("bogus", Some("1")).is_err() && is_metal_memory(None, Some(OsStr::new("1"))).is_err());
        // What emu gives each driver, as long as the user set nothing.
        for (icd, metal) in [(Icd::MoltenVk, true), (Icd::KosmicKrisp, true), (Icd::Lavapipe, false), (Icd::SwiftShader, false)] {
            let env = crate::environment(std::path::Path::new("/sdk/emulator"), icd);
            let get = |k: &str| env.iter().find(|(name, _)| *name == k).map(|(_, v)| v.as_os_str());
            assert_eq!(is_metal_memory(get(DRIVER), get(HEAPS)).is_ok(), metal, "{icd:?}");
        }
    }

    #[derive(Default)]
    struct Vm(Mutex<Vec<(u64, usize)>>);

    impl DirectMemory for Vm {
        fn map(&self, gpa: u64, host: HostRange) -> std::result::Result<(), String> {
            self.0.lock().expect("lock").push((gpa, host.len()));
            Ok(())
        }
        fn unmap(&self, gpa: u64) {
            self.0.lock().expect("lock").push((gpa, 0));
        }
    }

    #[test]
    fn what_the_renderer_asks_reaches_the_guest_that_is_there() {
        let (r, vm) = (crate::fake::renderer(), Arc::new(Vm::default()));
        let mut page = [0u8; 16];
        let at = page.as_mut_ptr().cast();
        map_user_memory(0x1000, at, 16);
        r.set_direct_memory(Some(vm.clone()));
        map_user_memory(0x2000, at, 16);
        map_user_memory(0x3000, std::ptr::null_mut(), 16);
        unmap_user_memory(0x2000, 16);
        unmap_user_memory_async(0x2000, 16);
        r.set_direct_memory(None);
        map_user_memory(0x4000, at, 16);
        unmap_user_memory(0x4000, 16);
        assert_eq!(*vm.0.lock().expect("lock"), [(0x2000, 16), (0x2000, 0)]);
        assert_eq!(Arc::strong_count(&vm), 1, "let go with the guest");
    }
}
