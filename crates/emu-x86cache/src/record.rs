//! TEMPORARY, never for main: what a boot asks of the translator's tables, for benchmarks that ask the same again. On when
//! `SIMEE_X86_RECORD` names a directory: each [`Channel`] is a file there, through `zstd`. A record is an operation's letter and its
//! words, 8 bytes each, little endian; the operation says how many.

use std::io::{BufWriter, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Mutex, OnceLock, PoisonError};

#[derive(Clone, Copy, Debug)]
pub enum Channel {
    Table,
    Area,
    Mmu,
    Read,
}

const NAMES: [&str; 4] = ["table", "area", "mmu", "read"];

type Out = Option<(BufWriter<ChildStdin>, Child)>;

fn channels() -> Option<&'static [Mutex<Out>; 4]> {
    static ALL: OnceLock<Option<[Mutex<Out>; 4]>> = OnceLock::new();
    ALL.get_or_init(|| {
        let dir = std::env::var("SIMEE_X86_RECORD").ok()?;
        Some(NAMES.map(|name| {
            let zstd = Command::new("zstd").args(["-q", "-3", "-f", "-o", &format!("{dir}/{name}.zst")]).stdin(Stdio::piped()).spawn();
            Mutex::new(zstd.ok().and_then(|mut child| Some((BufWriter::with_capacity(1 << 20, child.stdin.take()?), child))))
        }))
    })
    .as_ref()
}

pub fn record(channel: Channel, op: u8, words: &[u64]) {
    let Some(all) = channels() else { return };
    let mut bytes = [op; 1 + 8 * 4];
    for (to, w) in bytes[1..].chunks_exact_mut(8).zip(words) {
        to.copy_from_slice(&w.to_le_bytes());
    }
    if let Some((out, _)) = &mut *all[channel as usize].lock().unwrap_or_else(PoisonError::into_inner) {
        let _ = out.write_all(&bytes[..1 + 8 * words.len()]);
    }
}

/// Ends the files.
pub fn finish() {
    for out in channels().into_iter().flatten() {
        if let Some((mut out, mut child)) = out.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = out.flush();
            drop(out);
            let _ = child.wait();
        }
    }
}
