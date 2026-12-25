//! The GPU's host-visible region on emu's own x86 board: each blob mapped into the VM through its
//! own descriptor, so that its memory lives as long as the guest can reach it (#5053).
//!
//! The renderer frees a blob's memory when the guest frees the Vulkan allocation behind it, or when
//! the guest's process ends. The guest's unmap comes on another queue and may come later. With the
//! renderer's own pages in the VM, the guest could touch the blob in between: `KVM_RUN` then answers
//! `EFAULT`, which ends the VM, or the guest reaches whatever emu has put at that address since.
//!
//! [`BlobFds`], the descriptors and the check of their size, also serves the window a vhost-user
//! frontend owns (`crate::vhost_user::ShmemWindow`).
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use emu_hvf::{GuestRam, HostMemory, HostRange, RamRange};

use super::gpu::ShmWindow;

/// Exports a blob's memory as a descriptor (the renderer's `export_blob`).
pub type Exporter = Box<dyn Fn(u32) -> Result<OwnedFd, String> + Send + Sync>;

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

    /// Has `map` map the first `len` bytes of blob `id`'s descriptor, once it is known to have them.
    pub fn map<T>(&self, id: u32, len: usize, map: impl FnOnce(BorrowedFd<'_>) -> Result<T, String>) -> Result<T, String> {
        let mut fds = held(&self.fds);
        let fd = match fds.entry(id) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => e.insert((self.export)(id)?),
        };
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
/// The size is where `SEEK_END` lands, which the kernel documents for a dma-buf and which a memfd
/// answers too. That moves the file position, which no mapping uses.
fn check_size(fd: BorrowedFd<'_>, len: u64) -> Result<(), String> {
    let size = rustix::fs::seek(fd, rustix::fs::SeekFrom::End(0)).map_err(|e| format!("the size of the blob's descriptor: {e}"))?;
    if size == 0 {
        return Err("the blob's descriptor reports no size".into());
    }
    // The page the memory ends in is mapped whole.
    match emu_peermem::round_up(size, rustix::param::page_size() as u64) {
        Some(end) if emu_peermem::fits_file(0, len, end) => Ok(()),
        _ => Err(format!("the blob's descriptor has {size:#x} bytes")),
    }
}

/// Maps host memory, which it may keep, at a guest address.
type MapHost = dyn Fn(Arc<dyn HostMemory>, u64) -> Result<(), String> + Send + Sync;

/// How the VM maps host memory at a guest address, and unmaps an address and length. A VM may keep the memory's owner; the
/// window keeps the memory in any case until `unmap` has succeeded.
pub struct Slots {
    pub map: Box<MapHost>,
    pub unmap: Box<dyn Fn(u64, usize) -> Result<(), String> + Send + Sync>,
}

/// Blobs mapped into the VM at `base + offset`, each through emu's own mapping of its descriptor.
pub struct BlobWindow {
    base: u64,
    page: u32,
    slots: Slots,
    fds: BlobFds,
    /// What the VM's slots point at, by offset.
    mapped: Mutex<HashMap<u64, Arc<GuestRam>>>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl BlobWindow {
    pub fn new(base: u64, page: u32, export: Exporter, slots: Slots) -> BlobWindow {
        BlobWindow { base, page, slots, fds: BlobFds::new(export), mapped: Mutex::default() }
    }
}

impl ShmWindow for BlobWindow {
    fn needs_host_mapping(&self) -> bool {
        false
    }

    fn map(&self, id: u32, _host: Option<HostRange>, offset: u64, len: usize) -> Result<(), String> {
        let at = self.base + offset;
        let memory = Arc::new(self.fds.map(id, len, |fd| GuestRam::map_shared(at, len as u64, fd, 0).map_err(|e| e.to_string()))?);
        let host = RamRange::new(memory.clone(), at, len).ok_or("no host mapping")?;
        (self.slots.map)(Arc::new(host), at)?;
        held(&self.mapped).insert(offset, memory);
        Ok(())
    }

    fn page(&self) -> u32 {
        self.page
    }

    /// The memory goes only once the VM has let go of it. Where this window mapped nothing there is
    /// nothing to remove: a machine reset makes a new VM and a new window, and the GPU then asks
    /// again for what the last VM wouldn't unmap, which went with that VM.
    fn unmap(&self, offset: u64, len: usize) -> Result<(), String> {
        let mut mapped = held(&self.mapped);
        if mapped.contains_key(&offset) {
            (self.slots.unmap)(self.base + offset, len)?;
            mapped.remove(&offset);
        }
        Ok(())
    }

    fn forget(&self, id: u32) {
        self.fds.forget(id);
    }
}

impl Drop for BlobWindow {
    /// What the VM wouldn't unmap stays mapped here too: a leak, not a hole under a slot.
    fn drop(&mut self) {
        for (_, memory) in held(&self.mapped).drain() {
            std::mem::forget(memory);
        }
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
            unmap: Box::new(move |_, _| if refusing.load(Ordering::Relaxed) { Err("no memory".into()) } else { Ok(()) }),
        };
        (BlobWindow::new(BASE, 4096, export, slots), exports, refuse)
    }

    /// What the VM's slot at `offset` points at.
    fn first_byte(w: &BlobWindow, offset: u64) -> Option<u8> {
        let mut b = [0];
        held(&w.mapped).get(&offset)?.read(BASE + offset, &mut b).expect("in the blob");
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

    /// A VM that keeps the memory's owner lets go of it when it unmaps, and then nobody has it.
    #[test]
    fn a_vm_that_keeps_the_memory_is_given_its_owner() {
        let kept = Arc::new(Mutex::new(None::<Arc<dyn HostMemory>>));
        let (mut w, _, _) = window();
        let (at_map, at_unmap) = (kept.clone(), kept.clone());
        w.slots.map = Box::new(move |host, at| {
            assert_eq!((at, host.range().len()), (BASE + 0x8000, LEN));
            *held(&at_map) = Some(host);
            Ok(())
        });
        w.slots.unmap = Box::new(move |_, _| {
            *held(&at_unmap) = None;
            Ok(())
        });
        w.map(7, None, 0x8000, LEN).expect("mapped");
        let memory = Arc::downgrade(held(&w.mapped).get(&0x8000).expect("mapped"));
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
        w.slots.map = Box::new(|_, _| panic!("mapped"));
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
        next.slots.unmap = Box::new(|_, _| Err("no guest memory mapped there".into()));
        next.unmap(0x8000, LEN).expect("nothing there");
        next.map(7, None, 0x8000, LEN).expect("mapped");
        next.unmap(0x8000, LEN).expect_err("the VM has this one");
    }
}
