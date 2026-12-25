//! The GPU's host-visible region on emu's own x86 board: each blob mapped into the VM through its
//! own descriptor, so that its memory lives as long as the guest can reach it (#5053).
//!
//! The renderer frees a blob's memory when the guest frees the Vulkan allocation behind it, or when
//! the guest's process ends. The guest's unmap comes on another queue and may come later. With the
//! renderer's own pages in the VM, the guest could touch the blob in between: `KVM_RUN` then answers
//! `EFAULT`, which ends the VM, or the guest reaches whatever emu has put at that address since.
use std::collections::HashMap;
use std::os::fd::{AsFd, OwnedFd};
use std::sync::{Mutex, MutexGuard, PoisonError};

use emu_hvf::{GuestRam, HostRange};

use super::gpu::ShmWindow;

/// Exports a blob's memory as a descriptor (the renderer's `export_blob`).
pub type Exporter = Box<dyn Fn(u32) -> Result<OwnedFd, String> + Send + Sync>;

/// How the VM maps a host range at a guest address, and unmaps an address and length.
pub struct Slots {
    pub map: Box<dyn Fn(HostRange, u64) -> Result<(), String> + Send + Sync>,
    pub unmap: Box<dyn Fn(u64, usize) -> Result<(), String> + Send + Sync>,
}

/// Blobs mapped into the VM at `base + offset`, each through emu's own mapping of its descriptor.
pub struct BlobWindow {
    base: u64,
    page: u32,
    export: Exporter,
    slots: Slots,
    /// Each blob's descriptor: the renderer hands it over once, and the guest may map a blob again.
    fds: Mutex<HashMap<u32, OwnedFd>>,
    /// What the VM's slots point at, by offset.
    mapped: Mutex<HashMap<u64, GuestRam>>,
}

fn held<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl BlobWindow {
    pub fn new(base: u64, page: u32, export: Exporter, slots: Slots) -> BlobWindow {
        BlobWindow { base, page, export, slots, fds: Mutex::default(), mapped: Mutex::default() }
    }
}

impl ShmWindow for BlobWindow {
    fn needs_host_mapping(&self) -> bool {
        false
    }

    fn map(&self, id: u32, _host: Option<HostRange>, offset: u64, len: usize) -> Result<(), String> {
        let at = self.base + offset;
        let mut fds = held(&self.fds);
        let fd = match fds.entry(id) {
            std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
            std::collections::hash_map::Entry::Vacant(e) => e.insert((self.export)(id)?),
        };
        let memory = GuestRam::map_shared(at, len as u64, fd.as_fd(), 0).map_err(|e| e.to_string())?;
        let host = memory.host_range(at, len).ok_or("no host mapping")?;
        (self.slots.map)(host, at)?;
        held(&self.mapped).insert(offset, memory);
        Ok(())
    }

    fn page(&self) -> u32 {
        self.page
    }

    /// The memory goes only once the VM has let go of it.
    fn unmap(&self, offset: u64, len: usize) -> Result<(), String> {
        (self.slots.unmap)(self.base + offset, len)?;
        held(&self.mapped).remove(&offset);
        Ok(())
    }

    fn forget(&self, id: u32) {
        held(&self.fds).remove(&id);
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
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

    use super::*;

    const BASE: u64 = 0x10_0000_0000;
    const LEN: usize = 0x4000;

    /// A window whose blobs are files of `LEN` bytes of their id, with how often one was exported
    /// and whether the VM refuses to unmap.
    fn window() -> (BlobWindow, Arc<AtomicU32>, Arc<AtomicBool>) {
        static N: AtomicU32 = AtomicU32::new(0);
        let (exports, refuse) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicBool::new(false)));
        let (count, refusing) = (exports.clone(), refuse.clone());
        let export: Exporter = Box::new(move |id| {
            count.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("emu-blob-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            let mut f = std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&path).expect("file");
            std::fs::remove_file(&path).expect("unlinked");
            f.write_all(&vec![u8::try_from(id).expect("small"); LEN]).expect("fill");
            Ok(f.into())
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
}
