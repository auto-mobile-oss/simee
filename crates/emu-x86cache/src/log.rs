//! TEMPORARY, for counting: every block that is made and every one that goes, in order, and why. `EMU_X86_LOG` names the file.
use std::cell::Cell;
use std::fs::File;
use std::hash::Hasher;
use std::io::{BufWriter, Write};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// What a record says.
#[derive(Clone, Copy)]
pub enum Kind {
    Made,
    /// Another vCPU had made it meanwhile.
    Raced,
    /// The bytes changed meanwhile, or the page's number.
    Changed,
    /// No room: the same comes again after an eviction.
    Full,
    Evicted,
    /// A store to its lines.
    Written,
    /// The oldest region is empty now.
    Emptied,
}

#[derive(Clone, Copy, Default)]
struct Making {
    hash: u64,
    first: u64,
    since: Option<Instant>,
    cpu: u8,
}

thread_local! {
    static MAKING: Cell<Making> = const { Cell::new(Making { hash: 0, first: 0, since: None, cpu: 255 }) };
}
/// All vCPUs' time from the start of a translation to its end, whatever came of it, and how often the generator ran.
static SPENT: AtomicU64 = AtomicU64::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);

pub fn begin(cpu: usize) {
    MAKING.set(Making { since: Some(Instant::now()), cpu: cpu as u8, ..Making::default() });
}

/// The guest's bytes of the block that this thread is about to publish.
pub fn source(bytes: &[u8]) {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    h.write(bytes);
    let mut first = [0; 8];
    let n = bytes.len().min(8);
    first[..n].copy_from_slice(&bytes[..n]);
    MAKING.set(Making { hash: h.finish(), first: u64::from_le_bytes(first), ..MAKING.get() });
    GENERATED.fetch_add(1, Relaxed);
}

pub fn end() {
    if let Some(since) = MAKING.get().since {
        SPENT.fetch_add(since.elapsed().as_nanos() as u64, Relaxed);
    }
}

pub struct Log(Option<BufWriter<File>>);

impl std::fmt::Debug for Log {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Log")
    }
}

impl Log {
    pub fn new() -> Log {
        Log(std::env::var_os("EMU_X86_LOG").and_then(|p| File::create(p).ok()).map(|f| BufWriter::with_capacity(1 << 20, f)))
    }

    /// `pc` and `place` as the cache packs a key: the page's number in the top 40 bits, the mode below.
    pub fn say(&mut self, kind: Kind, id: u32, (pc, place): (u64, u64), (at, len): (u32, u32), source_len: u16) {
        let Some(file) = &mut self.0 else { return };
        let m = MAKING.get();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        let words = [
            now,
            pc,
            place,
            m.hash,
            m.first,
            u64::from(id) | u64::from(at) << 32,
            u64::from(len) | u64::from(source_len) << 32 | (kind as u64) << 48 | u64::from(m.cpu) << 56,
            m.since.map_or(0, |s| s.elapsed().as_nanos() as u64),
            SPENT.load(Relaxed),
            GENERATED.load(Relaxed),
        ];
        for w in words {
            let _ = file.write_all(&w.to_le_bytes());
        }
    }
}
