//! TEMPORARY, for counting: what the bytes of each block are for, how often it ran, and which of its paths out of line ever did.
//! `EMU_X86_SIZE` names the file.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Part {
    /// What the guest's instructions do themselves.
    Work,
    Address,
    Table,
    Fixed,
    Stack,
    Poll,
    Flags,
    Exit,
    /// Before a displacement.
    Pad,
    /// Behind a returned call.
    Returned,
    /// A canonical address, a mode, the jump to a stub.
    Indirect,
    SharedStart,
    Outer,
    ColdMiss,
    ColdPoll,
    ColdLanding,
    ColdOther,
    /// This count's own.
    Counting,
}
pub const PARTS: usize = 18;
/// Words of 4 bytes a block: the parts, then what `Block` has.
pub const WORDS: usize = PARTS + 22;
const BLOCKS: usize = 6 << 20;
const PATHS: usize = 80 << 20;
const SAVES: usize = 16 << 20;

/// A path out of line that can be marked as used.
#[derive(Clone, Copy)]
pub(crate) enum Path {
    MissTable = 1,
    MissFixed,
    MissStack,
    Poll,
    Landing,
    /// After the call that it lands behind.
    LandingReturned,
    OuterWrong,
    ReturnedElsewhere,
    Interpret,
    /// The entry from another page.
    Outer,
}

struct Logs {
    runs: Box<[AtomicU64]>,
    words: Box<[AtomicU32]>,
    /// What each path is, and 0x80 more once it ran.
    paths: Box<[AtomicU8]>,
    block: AtomicU32,
    path: AtomicU32,
    saves: Box<[AtomicU64]>,
    save: AtomicU32,
}

fn logs() -> Option<&'static Logs> {
    static LOGS: OnceLock<Option<Logs>> = OnceLock::new();
    LOGS.get_or_init(|| {
        std::env::var_os("EMU_X86_SIZE")?;
        Some(Logs {
            runs: (0..BLOCKS).map(|_| AtomicU64::new(0)).collect(),
            words: (0..BLOCKS * WORDS).map(|_| AtomicU32::new(0)).collect(),
            paths: (0..PATHS).map(|_| AtomicU8::new(0)).collect(),
            block: AtomicU32::new(0),
            path: AtomicU32::new(0),
            saves: (0..SAVES).map(|_| AtomicU64::new(0)).collect(),
            save: AtomicU32::new(0),
        })
    })
    .as_ref()
}

/// A number for a block, and where its runs are counted.
pub(crate) fn block() -> Option<(u32, u64)> {
    let l = logs()?;
    let n = l.block.fetch_add(1, Relaxed);
    Some((n, l.runs.get(n as usize)?.as_ptr().addr() as u64))
}

/// Where a path is to store its byte, and which one.
pub(crate) fn path(what: Path) -> Option<(u64, u8)> {
    let l = logs()?;
    let to = l.paths.get(l.path.fetch_add(1, Relaxed) as usize)?;
    to.store(what as u8, Relaxed);
    Some((to.as_ptr().addr() as u64, what as u8 | 0x80))
}

/// Flags saved in block `block - 1`, set by the instruction `by`, because of `why`.
pub(crate) fn saved(block: u32, by: u32, why: u32) {
    if block == 0 {
        return;
    }
    let Some(l) = logs() else { return };
    if let Some(to) = l.saves.get(l.save.fetch_add(1, Relaxed) as usize) {
        to.store(u64::from(block - 1) << 32 | u64::from(why) << 24 | u64::from(by & 0xff_ffff), Relaxed);
    }
}

pub(crate) fn describe(n: u32, words: &[u32; WORDS]) {
    let Some(l) = logs() else { return };
    let at = n as usize * WORDS;
    for (to, w) in l.words[at..at + WORDS].iter().zip(words) {
        to.store(*w, Relaxed);
    }
}

/// The runs, 8 bytes a block, the words, and then the paths.
pub fn dump() {
    use std::io::Write;
    let (Some(l), Some(name)) = (logs(), std::env::var_os("EMU_X86_SIZE")) else { return };
    let Ok(file) = std::fs::File::create(name) else { return };
    let mut to = std::io::BufWriter::with_capacity(1 << 20, file);
    let blocks = (l.block.load(Relaxed) as usize).min(BLOCKS);
    let paths = (l.path.load(Relaxed) as usize).min(PATHS);
    let mut put = |b: &[u8]| {
        let _ = to.write_all(b);
    };
    put(&(blocks as u64).to_le_bytes());
    put(&(paths as u64).to_le_bytes());
    l.runs[..blocks].iter().for_each(|r| put(&r.load(Relaxed).to_le_bytes()));
    l.words[..blocks * WORDS].iter().for_each(|w| put(&w.load(Relaxed).to_le_bytes()));
    l.paths[..paths].iter().for_each(|p| put(&[p.load(Relaxed)]));
    let saves = (l.save.load(Relaxed) as usize).min(SAVES);
    l.saves[..saves].iter().for_each(|s| put(&s.load(Relaxed).to_le_bytes()));
}
