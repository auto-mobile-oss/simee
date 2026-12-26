//! TEMPORARY, the benchmark's: which guest code is where in the code cache, and from when on. `EMU_X86_LOG` names the file.
use std::cell::Cell;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// Bytes a record: time, address, physical address, then where, how long, the guest's bytes and the vCPU, 4 bytes each.
const RECORD: usize = 40;

thread_local! {
    static NOW: Cell<(u64, u64, u32, u32)> = const { Cell::new((0, 0, 0, 0)) };
}

fn file() -> Option<&'static File> {
    static FILE: OnceLock<Option<File>> = OnceLock::new();
    FILE.get_or_init(|| File::create(std::env::var_os("EMU_X86_LOG")?).ok()).as_ref()
}

/// What the next [`stored`] of this thread is about.
pub fn making(pc: u64, physical: u64, source: u32, cpu: usize) {
    NOW.set((pc, physical, source, cpu as u32));
}

pub fn stored(at: u32, len: usize) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let Some(file) = file() else { return };
    let (pc, physical, source, cpu) = NOW.get();
    let mut record = [0; RECORD];
    let words = [sim_hostclock::mono_ns(), pc, physical, u64::from(at) | (len as u64) << 32, u64::from(source) | u64::from(cpu) << 32];
    for (to, word) in record.chunks_exact_mut(8).zip(words) {
        to.copy_from_slice(&word.to_le_bytes());
    }
    let _ = file.write_all_at(&record, NEXT.fetch_add(RECORD as u64, Relaxed));
}
