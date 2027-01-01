//! The GPU's host-visible region on emu's own boards: which blob the VM has where, and what keeps the
//! memory behind it.
//!
//! The renderer frees a blob's memory when the guest frees the Vulkan allocation behind it, or when
//! the guest's process ends. The guest's unmap comes on another queue and may come later.
//!
//! - On Linux (both boards) [`BlobWindow`] maps each blob through its own descriptor, so that its
//!   memory lives as long as the guest can reach it (#5053, #5056). KVM follows the host's mapping:
//!   with the renderer's own pages in the VM, a touch after the free makes `KVM_RUN` answer `EFAULT`,
//!   which ends the VM, or reaches whatever emu has put at that address since.
//! - On macOS with a software Vulkan driver (lavapipe), or any whose memory isn't Metal's
//!   (`emu_gfxstream::metal_memory`), it is the same (#5219). The driver would take memory from `malloc`, which stays mapped in the process after a free and is given out again: at
//!   every size tried, 256 bytes to 64 MiB, the next allocation got it. So the renderer makes shared
//!   memory for the driver to import, and what it doesn't export isn't mapped.
//! - On macOS with a Metal driver [`HvWindow`] maps the renderer's own pages: a Metal allocation has no
//!   descriptor. Hypervisor.framework keeps the pages it mapped: a guest still read the old contents after a Metal
//!   buffer (16 KiB to 16 MiB) was released and a new one was written at its address, and it reads
//!   nothing after the unmap (M3 Max, macOS 26.6.2, 2026-12-25; the `probe_host_pages` tests of
//!   `emu-hvf/tests/discard_probe.rs`).
use std::collections::hash_map::Entry;
use std::collections::{BTreeMap, HashMap};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, Once, PoisonError};

use emu_hvf::{GuestRam, HostMemory, HostRange, RamRange};

use super::gpu::ShmWindow;

/// Exports a blob's memory as a descriptor (the renderer's `export_blob`).
pub type Exporter = Box<dyn Fn(u32) -> Result<OwnedFd, String> + Send + Sync>;

/// The renderer's own mapping of a blob (its `map`).
pub type HostPages = Box<dyn Fn(u32) -> Result<HostRange, String> + Send + Sync>;

/// Each blob's descriptor, exported once: the renderer hands its own over, and the guest may map a
/// blob again.
pub struct BlobFds {
    export: Exporter,
    fds: Mutex<HashMap<u32, OwnedFd>>,
}

impl BlobFds {
    pub fn new(export: Exporter) -> BlobFds {
        BlobFds { export, fds: Mutex::default() }
    }

    /// Has the renderer export blob `id`, unless it has: whether there is a descriptor to map.
    fn exported(&self, id: u32) -> Result<(), String> {
        if let Entry::Vacant(e) = held(&self.fds).entry(id) {
            e.insert((self.export)(id)?);
        }
        Ok(())
    }

    /// Has `map` map the first `len` bytes of blob `id`'s descriptor, once it is known to have them.
    pub fn map<T>(&self, id: u32, len: usize, map: impl FnOnce(BorrowedFd<'_>) -> Result<T, String>) -> Result<T, String> {
        self.exported(id)?;
        let fds = held(&self.fds);
        let fd = fds.get(&id).ok_or("the blob is gone")?;
        check_size(fd.as_fd(), len as u64)?;
        map(fd.as_fd())
    }

    /// Blob `id` is gone.
    pub fn forget(&self, id: u32) {
        held(&self.fds).remove(&id);
    }
}

/// Refuses a mapping of `len` bytes that `fd` doesn't back to its last page. `mmap` takes one of a
/// memfd at any length, and an access past the end then fails: in a KVM guest, `KVM_RUN` does.
///
/// On Linux the size is where `SEEK_END` lands, which the kernel documents for a dma-buf and which a
/// memfd answers too. That moves the file position, which no mapping uses. macOS can't seek in shared
/// memory, and `fstat` has its size.
fn check_size(fd: BorrowedFd<'_>, len: u64) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let size = rustix::fs::fstat(fd).map(|s| u64::try_from(s.st_size).unwrap_or(0));
    #[cfg(not(target_os = "macos"))]
    let size = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0));
    let size = size.map_err(|e| format!("the size of the blob's descriptor: {e}"))?;
    if size == 0 {
        return Err("the blob's descriptor reports no size".into());
    }
    // The page the memory ends in is mapped whole.
    match emu_peermem::round_up(size, rustix::param::page_size() as u64) {
        Some(end) if emu_peermem::fits_file(0, len, end) => Ok(()),
        _ => Err(format!("the blob's descriptor has {size:#x} bytes")),
    }
}

type Map = Box<dyn Fn(Arc<dyn HostMemory>, u64) -> Result<(), String> + Send + Sync>;
type MapPages = Box<dyn Fn(HostRange, u64) -> Result<(), String> + Send + Sync>;
type Unmap = Box<dyn Fn(u64, usize) -> Result<(), String> + Send + Sync>;

/// How the VM maps host memory at a guest address, and unmaps an address and length.
pub struct Slots {
    /// Maps memory that stays as long as its owner. A VM may keep that; the window keeps the memory
    /// in any case until `unmap` has succeeded.
    pub map: Map,
    /// Maps the renderer's own pages, which nobody here can keep. A VM that needs an owner refuses.
    pub pages: MapPages,
    pub unmap: Unmap,
}

/// A blob the VM has.
struct Mapped {
    len: usize,
    /// Emu's own mapping of its memory; none where the VM has the renderer's pages.
    memory: Option<Arc<GuestRam>>,
}

/// Blobs mapped into the VM at `base + offset`, each from the renderer's own pages.
pub struct HvWindow {
    base: u64,
    page: u32,
    slots: Slots,
    /// What the VM has, by offset. No two overlap.
    mapped: Mutex<BTreeMap<u64, Mapped>>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl HvWindow {
    /// `page` is the VM's stage-2 granule in bytes: 4 KiB on macOS 26, 16 KiB before; under KVM the
    /// host kernel's page size (4, 16 or 64 KiB).
    pub fn new(base: u64, page: u32, slots: Slots) -> HvWindow {
        HvWindow { base, page, slots, mapped: Mutex::default() }
    }

    /// Has `map` map `len` bytes at the guest address of `offset`, all of them or nothing, and keeps
    /// `memory` until the VM has let go of it.
    fn put(
        &self,
        offset: u64,
        len: usize,
        memory: Option<Arc<GuestRam>>,
        map: impl FnOnce(u64) -> Result<(), String>,
    ) -> Result<(), String> {
        let end = offset.checked_add(len as u64).ok_or("past the end of the address space")?;
        let mut mapped = held(&self.mapped);
        // The last one that starts before `end` reaches furthest, since none overlap.
        if mapped.range(..end).next_back().is_some_and(|(&at, m)| at + m.len as u64 > offset) {
            return Err("another blob is mapped there".into());
        }
        let at = self.base + offset;
        if let Err(e) = map(at) {
            // What it mapped before it failed: nothing else is there. A hypervisor that maps all or
            // nothing (KVM) has nothing to unmap and says so.
            return Err(match (self.slots.unmap)(at, len) {
                Err(undo) if cfg!(target_os = "macos") => format!("{e} (undoing it: {undo})"),
                _ => e,
            });
        }
        mapped.insert(offset, Mapped { len, memory });
        Ok(())
    }

    /// Maps the renderer's own pages at `offset`.
    fn put_pages(&self, offset: u64, host: HostRange) -> Result<(), String> {
        self.put(offset, host.len(), None, |at| (self.slots.pages)(host, at))
    }
}

impl ShmWindow for HvWindow {
    fn map(&self, _id: u32, host: Option<HostRange>, offset: u64, _len: usize) -> Result<(), String> {
        self.put_pages(offset, host.ok_or("no host mapping")?)
    }

    fn page(&self) -> u32 {
        self.page
    }

    /// The memory goes only once the VM has let go of it. Where this window mapped nothing there is
    /// nothing to remove: a machine reset makes a new VM and a new window, and the GPU then asks
    /// again for what the last VM wouldn't unmap, which went with that VM.
    fn unmap(&self, offset: u64, _len: usize) -> Result<(), String> {
        let mut mapped = held(&self.mapped);
        if let Some(m) = mapped.get(&offset) {
            (self.slots.unmap)(self.base + offset, m.len)?;
            mapped.remove(&offset);
        }
        Ok(())
    }
}

impl Drop for HvWindow {
    /// What the VM wouldn't unmap stays mapped here too: a leak, not a hole under a slot.
    fn drop(&mut self) {
        for memory in std::mem::take(&mut *held(&self.mapped)).into_values().filter_map(|m| m.memory) {
            std::mem::forget(memory);
        }
    }
}

/// Blobs mapped into the VM at `base + offset`, each through emu's own mapping of its descriptor.
///
/// A blob the renderer doesn't export it maps for the caller instead, and it goes in as [`HvWindow`]
/// has it. With its `ExternalBlob` feature off that is every blob but a color buffer's. simee's own
/// CPU refuses those: it keeps the owner of what it maps, and the renderer's pages have none.
pub struct BlobWindow {
    window: HvWindow,
    fds: BlobFds,
    pages: HostPages,
    /// Puts 2 MiB pages behind the blobs (#5900).
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    large: bool,
    /// Says once that blobs come without descriptors.
    told: Once,
    /// What to tell when a blob's descriptor can't be mapped: which driver made it, and what to run instead.
    unmappable: Option<Box<dyn Fn() -> String + Send + Sync>>,
    told_unmappable: Once,
}

impl BlobWindow {
    pub fn new(window: HvWindow, export: Exporter, pages: HostPages) -> BlobWindow {
        BlobWindow {
            window,
            fds: BlobFds::new(export),
            pages,
            large: false,
            told: Once::new(),
            unmappable: None,
            told_unmappable: Once::new(),
        }
    }

    /// Has `hint` say, once, what a blob's descriptor that can't be mapped means (a GPU driver's opaque descriptor may not be memory
    /// anyone else can map, as the NVIDIA driver's isn't): the guest's graphics memory is then lost, and Android boots to a black screen.
    pub fn with_unmappable_hint(self, hint: Box<dyn Fn() -> String + Send + Sync>) -> BlobWindow {
        BlobWindow { unmappable: Some(hint), ..self }
    }

    /// With 2 MiB pages behind the blobs, if `large` and the kernel can (Linux only).
    pub fn in_large_pages(self, large: bool) -> BlobWindow {
        BlobWindow { large, ..self }
    }

    /// `error`, told once with the driver's hint when there is one.
    fn unmappable(&self, error: String) -> String {
        let Some(hint) = &self.unmappable else { return error };
        let hint = hint();
        self.told_unmappable.call_once(|| eprintln!("emu: gpu: {hint} ({error})"));
        format!("{error}; {hint}")
    }

    fn map_pages(&self, id: u32, offset: u64, len: usize, why: &str) -> Result<(), String> {
        let host = (self.pages)(id).map_err(|e| format!("{why}; and {e}"))?;
        if host.len() != len {
            return Err(format!("the renderer has {:#x} bytes mapped", host.len()));
        }
        self.window.put_pages(offset, host).map_err(|e| format!("{why}; and {e}"))?;
        self.told.call_once(|| eprintln!("emu: gpu: the renderer exports no blobs ({why}): the guest gets its own pages of them"));
        Ok(())
    }
}

impl ShmWindow for BlobWindow {
    fn needs_host_mapping(&self) -> bool {
        false
    }

    fn map(&self, id: u32, _host: Option<HostRange>, offset: u64, len: usize) -> Result<(), String> {
        if let Err(why) = self.fds.exported(id) {
            return self.map_pages(id, offset, len, &why);
        }
        let at = self.window.base + offset;
        // The guest maps 4 KiB pages where this host's may be 16 KiB. The rest of the last one is the
        // blob's too, and the VM isn't given it.
        let whole = emu_peermem::round_up(len as u64, rustix::param::page_size() as u64).ok_or("past the end of the address space")?;
        let mapped = self.fds.map(id, len, |fd| GuestRam::map_shared(at, whole, fd, 0).map_err(|e| e.to_string()));
        let memory = Arc::new(mapped.map_err(|e| self.unmappable(e))?);
        #[cfg(target_os = "linux")]
        if self.large {
            memory.use_large_pages();
        }
        let host = Arc::new(RamRange::new(memory.clone(), at, len).ok_or("no host mapping")?);
        self.window.put(offset, len, Some(memory), |at| (self.window.slots.map)(host, at))
    }

    fn page(&self) -> u32 {
        self.window.page
    }

    fn unmap(&self, offset: u64, len: usize) -> Result<(), String> {
        self.window.unmap(offset, len)
    }

    fn forget(&self, id: u32) {
        self.fds.forget(id);
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    const BASE: u64 = 0x10_0000_0000;
    const LEN: usize = 0x4000;

    /// A file with nothing but `bytes` in it, already unlinked.
    fn file(bytes: &[u8]) -> OwnedFd {
        static N: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!("emu-blob-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        let mut f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("file");
        std::fs::remove_file(&path).expect("unlinked");
        f.write_all(bytes).expect("fill");
        f.into()
    }

    /// A window whose blobs are files of `LEN` bytes of their id, with how often one was exported
    /// and whether the VM refuses to unmap.
    fn window() -> (BlobWindow, Arc<AtomicU32>, Arc<AtomicBool>) {
        let (exports, refuse) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (count, refusing) = (exports.clone(), refuse.clone());
        let export: Exporter = Box::new(move |id| {
            count.fetch_add(1, Ordering::Relaxed);
            Ok(file(&vec![u8::try_from(id).expect("small"); LEN]))
        });
        let slots = Slots {
            map: Box::new(|_, _| Ok(())),
            pages: Box::new(|_, _| panic!("each has a descriptor")),
            unmap: Box::new(move |_, _| if refusing.load(Ordering::Relaxed) { Err("no memory".into()) } else { Ok(()) }),
        };
        let pages: HostPages = Box::new(|_| Err("external blob enabled".into()));
        (BlobWindow::new(HvWindow::new(BASE, 4096, slots), export, pages), exports, refuse)
    }

    /// A descriptor that isn't memory (as a driver's opaque one may not be) can't be mapped, and the error says which driver and what to run.
    #[test]
    fn a_descriptor_that_cannot_be_mapped_names_the_driver_and_what_to_run() {
        let (mut w, _, _) = window();
        w.fds = BlobFds::new(Box::new(|_| Ok(std::fs::File::open("/dev/null").map_err(|e| e.to_string())?.into())));
        let plain = w.map(7, None, 0x8000, LEN).expect_err("a device with no memory");
        assert!(!plain.contains("V3D"), "{plain}");
        let w = w.with_unmappable_hint(Box::new(|| "V3D 7.1.7's memory can't be mapped: -gpu lavapipe draws without the GPU".into()));
        let told = w.map(7, None, 0x8000, LEN).expect_err("a device with no memory");
        assert!(told.contains("V3D 7.1.7's memory can't be mapped") && told.contains("-gpu lavapipe"), "{told}");
    }

    /// A VM that has the pages it was told to map, and maps `room` more before it fails.
    struct Vm {
        pages: Mutex<BTreeMap<u64, usize>>,
        room: AtomicU32,
    }

    const PAGE: usize = 4096;

    impl Vm {
        fn new() -> Arc<Vm> {
            Arc::new(Vm { pages: Mutex::default(), room: u32::MAX.into() })
        }

        fn map(&self, host: HostRange, at: u64) -> Result<(), String> {
            for i in (0..host.len()).step_by(PAGE) {
                let room = self.room.load(Ordering::Relaxed);
                self.room.store(room.checked_sub(1).ok_or("no memory")?, Ordering::Relaxed);
                held(&self.pages).insert(at + i as u64, host.as_ptr() as usize + i);
            }
            Ok(())
        }

        fn slots(self: &Arc<Vm>) -> Slots {
            let (map, pages, unmap) = (self.clone(), self.clone(), self.clone());
            Slots {
                map: Box::new(move |host, at| map.map(host.range(), at)),
                pages: Box::new(move |host, at| pages.map(host, at)),
                unmap: Box::new(move |at, len| {
                    let mut pages = held(&unmap.pages);
                    let before = pages.len();
                    pages.retain(|a, _| !(at..at + len as u64).contains(a));
                    if pages.len() == before { Err("no guest memory mapped there".into()) } else { Ok(()) }
                }),
            }
        }

        fn window(self: &Arc<Vm>) -> HvWindow {
            HvWindow::new(BASE, PAGE as u32, self.slots())
        }

        /// Where the page at `offset` comes from.
        fn at(&self, offset: u64) -> Option<usize> {
            held(&self.pages).get(&(BASE + offset)).copied()
        }

        fn len(&self) -> usize {
            held(&self.pages).len()
        }
    }

    /// Guest RAM standing in for what the renderer has mapped.
    fn renderers(len: usize) -> (GuestRam, HostRange) {
        let ram = GuestRam::new(0, len as u64).expect("ram");
        let host = ram.host_range(0, len).expect("all of it");
        (ram, host)
    }

    /// What the VM's slot at `offset` points at.
    fn first_byte(w: &BlobWindow, offset: u64) -> Option<u8> {
        let mut b = [0];
        held(&w.window.mapped).get(&offset)?.memory.as_ref()?.read(BASE + offset, &mut b).expect("in the blob");
        Some(b[0])
    }

    /// The renderer's side of the blob is gone by the time the guest reads it: its descriptor was
    /// handed over and the device has forgotten the resource.
    #[test]
    fn a_blob_outlives_the_renderers_memory_until_the_vm_lets_go() {
        let (w, _, refuse) = window();
        w.map(7, None, 0x8000, LEN).expect("mapped");
        w.forget(7);
        assert_eq!(first_byte(&w, 0x8000), Some(7));
        refuse.store(true, Ordering::Relaxed);
        w.unmap(0x8000, LEN).expect_err("refused");
        assert_eq!(first_byte(&w, 0x8000), Some(7), "the guest still reaches it");
        refuse.store(false, Ordering::Relaxed);
        w.unmap(0x8000, LEN).expect("unmapped");
        assert_eq!(first_byte(&w, 0x8000), None);
    }

    /// A blob of one guest page, on a host whose pages may be larger.
    #[test]
    fn a_blob_ends_where_the_guest_was_told() {
        let (mut w, _, _) = window();
        w.window.slots.map = Box::new(|host, at| {
            assert_eq!((at, host.range().len()), (BASE + 0x1000, PAGE));
            Ok(())
        });
        w.map(7, None, 0x1000, PAGE).expect("mapped");
        assert_eq!(first_byte(&w, 0x1000), Some(7));
    }

    /// A VM that keeps the memory's owner lets go of it when it unmaps, and then nobody has it.
    #[test]
    fn a_vm_that_keeps_the_memory_is_given_its_owner() {
        let kept = Arc::new(Mutex::new(None::<Arc<dyn HostMemory>>));
        let (mut w, _, _) = window();
        let (at_map, at_unmap) = (kept.clone(), kept.clone());
        w.window.slots.map = Box::new(move |host, at| {
            assert_eq!((at, host.range().len()), (BASE + 0x8000, LEN));
            *held(&at_map) = Some(host);
            Ok(())
        });
        w.window.slots.unmap = Box::new(move |_, _| {
            *held(&at_unmap) = None;
            Ok(())
        });
        w.map(7, None, 0x8000, LEN).expect("mapped");
        let memory = Arc::downgrade(held(&w.window.mapped)[&0x8000].memory.as_ref().expect("its own mapping"));
        assert_eq!(memory.strong_count(), 2, "the window's and the VM's");
        w.unmap(0x8000, LEN).expect("unmapped");
        assert_eq!(memory.strong_count(), 0);
    }

    #[test]
    fn a_blob_mapped_again_is_exported_once() {
        let (w, exports, _) = window();
        for offset in [0, 0x8000] {
            w.map(3, None, offset, LEN).expect("mapped");
            assert_eq!(first_byte(&w, offset), Some(3));
            w.unmap(offset, LEN).expect("unmapped");
        }
        assert_eq!(exports.load(Ordering::Relaxed), 1, "the renderer keeps no descriptor to export again");
        w.forget(3);
        w.map(3, None, 0, LEN).expect("a new blob under the same id");
        assert_eq!(exports.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn a_mapping_ends_with_the_page_its_blob_ends_in() {
        let page = rustix::param::page_size();
        let fds = BlobFds::new(Box::new(move |id| {
            Ok(match id {
                1 => file(&vec![1; 2 * page]),
                2 => file(&vec![2; page + 1]),
                3 => file(&[]),
                _ => std::io::pipe().expect("pipe").0.into(),
            })
        }));
        let map = |id, len| fds.map(id, len, |_| Ok(()));
        for id in [1, 2] {
            assert_eq!(map(id, page), Ok(()), "part of blob {id}");
            assert_eq!(map(id, 2 * page), Ok(()), "all of blob {id}");
            assert!(map(id, 2 * page + 1).is_err(), "a byte more than blob {id}");
            assert!(map(id, 3 * page).is_err(), "a page more than blob {id}");
        }
        assert!(map(3, page).is_err(), "an empty descriptor");
        assert!(map(4, page).is_err(), "a descriptor without a size");
    }

    #[test]
    fn a_blob_shorter_than_its_mapping_never_reaches_the_vm() {
        let (mut w, _, _) = window();
        w.window.slots.map = Box::new(|_, _| panic!("mapped"));
        w.pages = Box::new(|_| panic!("it has a descriptor"));
        w.map(5, None, 0, 2 * LEN).expect_err("longer than the blob");
        assert_eq!(first_byte(&w, 0), None);
    }

    /// The GPU of the boot after a reset asks its own window, over a new VM, to unmap what the last
    /// VM wouldn't.
    #[test]
    fn a_window_has_nothing_to_unmap_where_it_mapped_nothing() {
        let (last, _, refuse) = window();
        last.map(7, None, 0x8000, LEN).expect("mapped");
        refuse.store(true, Ordering::Relaxed);
        last.unmap(0x8000, LEN).expect_err("refused");
        drop(last);
        let (mut next, _, _) = window();
        next.window.slots.unmap = Box::new(|_, _| Err("no guest memory mapped there".into()));
        next.unmap(0x8000, LEN).expect("nothing there");
        next.map(7, None, 0x8000, LEN).expect("mapped");
        next.unmap(0x8000, LEN).expect_err("the VM has this one");
    }

    /// The renderer's own pages, on macOS and where it exports no blobs.
    #[test]
    fn a_window_of_the_renderers_pages_asks_the_vm_only_for_what_it_mapped() {
        let vm = Vm::new();
        let (_ram, host) = renderers(LEN);
        let last = vm.window();
        last.map(7, Some(host), 0x8000, LEN).expect("mapped");
        assert_eq!(vm.at(0x8000), Some(host.as_ptr() as usize));
        // The machine resets with the blob mapped: another VM, and the GPU asks again.
        let next = Vm::new().window();
        next.unmap(0x8000, LEN).expect("it went with the last VM");
        last.unmap(0x8000, LEN).expect("unmapped");
        assert_eq!(vm.len(), 0);
        last.unmap(0x8000, LEN).expect("nothing left there");
        last.map(7, None, 0x8000, LEN).expect_err("no host mapping");
    }

    #[test]
    fn a_map_that_fails_half_way_leaves_nothing_mapped() {
        let vm = Vm::new();
        let w = vm.window();
        let (_ram, host) = renderers(LEN);
        w.map(1, Some(host), 0, LEN).expect("mapped");
        vm.room.store(2, Ordering::Relaxed);
        w.map(2, Some(host), LEN as u64, LEN).expect_err("no memory");
        assert_eq!((vm.len(), vm.at(LEN as u64)), (LEN / PAGE, None), "only the first blob");
        vm.room.store(u32::MAX, Ordering::Relaxed);
        w.map(2, Some(host), LEN as u64, LEN).expect("the guest's second try");
        assert_eq!(vm.len(), 2 * LEN / PAGE);
    }

    #[test]
    fn a_blob_never_takes_another_ones_place() {
        let vm = Vm::new();
        let w = vm.window();
        let ((_one, first), (_two, second)) = (renderers(LEN), renderers(LEN));
        w.map(1, Some(first), 0x8000, LEN).expect("mapped");
        for offset in [0x8000, 0x8000 - PAGE as u64, 0xb000] {
            w.map(2, Some(second), offset, LEN).expect_err("overlaps the first");
        }
        w.map(2, Some(second), u64::MAX - 1, LEN).expect_err("wraps");
        assert_eq!((vm.len(), vm.at(0x8000)), (LEN / PAGE, Some(first.as_ptr() as usize)), "the first, whole");
        for offset in [0x8000 - LEN as u64, 0x8000 + LEN as u64] {
            w.map(2, Some(second), offset, LEN).expect("beside it");
        }
    }

    /// `ExternalBlob` off: the renderer exports nothing and maps its blobs for the caller.
    #[test]
    fn a_blob_without_a_descriptor_is_mapped_from_the_renderers_pages() {
        let vm = Vm::new();
        let (_ram, host) = renderers(LEN);
        let w = BlobWindow::new(vm.window(), Box::new(|_| Err("no blob to export".into())), Box::new(move |_| Ok(host)));
        w.map(7, None, 0x8000, 2 * LEN).expect_err("longer than what the renderer has");
        assert_eq!(vm.len(), 0);
        w.map(7, None, 0x8000, LEN).expect("mapped");
        assert_eq!(vm.at(0x8000), Some(host.as_ptr() as usize));
        w.unmap(0x8000, LEN).expect("unmapped");
        assert_eq!(vm.len(), 0);
        // A VM that keeps the owner of what it maps: these pages have none.
        let mut w = BlobWindow::new(vm.window(), Box::new(|_| Err("no blob to export".into())), Box::new(move |_| Ok(host)));
        w.window.slots.map = Box::new(|_, _| panic!("nobody owns the renderer's pages"));
        w.window.slots.pages = Box::new(|_, _| Err("no owner".into()));
        let said = w.map(7, None, 0x8000, LEN).expect_err("refused");
        assert!(said.starts_with("no blob to export; and no owner"), "{said}");
        assert!(held(&w.window.mapped).is_empty());
        // Neither: the reasons are both told.
        let (mut w, _, _) = window();
        w.fds = BlobFds::new(Box::new(|_| Err("no descriptor".into())));
        assert_eq!(w.map(7, None, 0, LEN), Err("no descriptor; and external blob enabled".into()));
    }
}
