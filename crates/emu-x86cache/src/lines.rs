//! Which lines of guest RAM hold code, a word for each page, and whether a page may have write tags. Read
//! without a lock on every slow store and TLB fill.

use std::sync::OnceLock;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release, SeqCst};
use std::sync::atomic::{AtomicU32, AtomicU64, fence};

/// Pages a chunk: 2 MiB of RAM.
const CHUNK: usize = 512;

/// Counters of [`Lines::begin_store`]. Pages that share one only refuse each other's blocks now and then.
const STORING: usize = 64;

/// Alone in its lines: an experiment.
#[derive(Debug, Default)]
#[repr(align(128))]
struct Alone<T>(T);

#[derive(Debug)]
struct Chunk {
    lines: [AtomicU64; CHUNK],
    /// A bit for each page: some vCPU's TLB may have a write tag for it, or a store that used one may be on its way. Such a
    /// store is over by its vCPU's next [`crate::Inside::point`], or when it leaves: [`crate::Cache::allow_writes`] asks for that.
    tagged: [AtomicU64; CHUNK / 64],
}

/// A page's word, and where its `tagged` bit is.
struct Page<'a> {
    lines: &'a AtomicU64,
    tagged: &'a AtomicU64,
    bit: u64,
}

/// Chunks are made when a page of theirs is first asked for, so RAM the guest never touches costs nothing.
#[derive(Debug)]
pub struct Lines {
    chunks: Box<[OnceLock<Box<Chunk>>]>,
    /// How often [`Lines::keep`] ran, in any page.
    kept: Alone<AtomicU64>,
    /// Stores that are being made without a write tag, by page number.
    storing: [Alone<AtomicU32>; STORING],
}

impl Lines {
    /// For RAM that ends below page `pages`.
    pub fn new(pages: usize) -> Lines {
        Lines {
            chunks: (0..pages.div_ceil(CHUNK)).map(|_| OnceLock::new()).collect(),
            kept: Alone(AtomicU64::new(0)),
            storing: [const { Alone(AtomicU32::new(0)) }; STORING],
        }
    }

    /// `None` past the end of RAM.
    fn page(&self, frame: u64) -> Option<Page<'_>> {
        let i = usize::try_from(frame / 4096).ok()?;
        let new = || Box::new(Chunk { lines: [const { AtomicU64::new(0) }; CHUNK], tagged: [const { AtomicU64::new(0) }; CHUNK / 64] });
        let chunk = self.chunks.get(i / CHUNK)?.get_or_init(new);
        let i = i % CHUNK;
        Some(Page { lines: &chunk.lines[i], tagged: &chunk.tagged[i / 64], bit: 1 << (i % 64) })
    }

    /// The page's lines that hold code. All of them past the end of RAM: no page there ever has a write tag, and every
    /// store asks the cache.
    pub fn get(&self, frame: u64) -> u64 {
        self.page(frame).map_or(!0, |p| p.lines.load(Acquire))
    }

    /// Sets `lines`, with the cache's lock held. The fence is one half of two pairs:
    ///
    /// - with [`Lines::get_after_store`]: the translator marks, then reads the bytes; a slow store stores, then
    ///   reads the marks. Whichever fence is second in their single order, its side sees the other: the
    ///   translator has the new bytes, or the store finds the mark;
    /// - with [`Lines::allow_writes`]: the translator marks, then looks for tags; a vCPU sets a tag, then reads the
    ///   marks. The translator finds the tag, or the vCPU takes it away again.
    pub fn mark(&self, frame: u64, lines: u64) {
        if let Some(p) = self.page(frame) {
            // Release, for `keep`'s sake: who reads this word instead of the one `keep` left has to see as much.
            p.lines.store(p.lines.load(Relaxed) | lines, Release);
        }
        fence(SeqCst);
    }

    /// Leaves only `lines`, with the cache's lock held. Release: whoever sees that a line holds no code
    /// (and lets a vCPU have a write tag) also sees that its blocks are gone, the requests to forget them, and
    /// `kept` one higher.
    pub fn keep(&self, frame: u64, lines: u64) {
        if let Some(p) = self.page(frame) {
            self.kept.0.store(self.kept.0.load(Relaxed) + 1, Relaxed);
            p.lines.store(p.lines.load(Relaxed) & lines, Release);
        }
    }

    /// [`Lines::get`] after a store to the page that didn't use a write tag. See [`Lines::mark`].
    pub fn get_after_store(&self, frame: u64) -> u64 {
        fence(SeqCst);
        self.get(frame)
    }

    fn storing(&self, frame: u64) -> &AtomicU32 {
        &self.storing[(frame / 4096) as usize % STORING].0
    }

    /// Before a slow store to the page first reads its marks. The fence pairs with the one in [`Lines::mark`]: the translator marks, then
    /// asks [`Lines::is_being_stored_to`]; the store says so here, then reads the marks. One of them sees the other, or both do.
    pub fn begin_store(&self, frame: u64) {
        self.storing(frame).fetch_add(1, SeqCst);
        fence(SeqCst);
    }

    /// After the store has read the marks again. Release: who no longer sees it sees what it removed.
    pub fn end_store(&self, frame: u64) {
        self.storing(frame).fetch_sub(1, Release);
    }

    /// Whether a slow store to the page is under way, for all that who marked it can tell.
    pub fn is_being_stored_to(&self, frame: u64) -> bool {
        self.storing(frame).load(Acquire) != 0
    }

    /// See [`crate::Cache::allow_writes`].
    ///
    /// When the page has no mark before and after, and `kept` is the same, then it had none in between. So any
    /// translator's fence comes after the one here, and it finds the tag and the `tagged` bit. Without
    /// `kept`, a whole translation and the end of its block could pass in between: that translator may
    /// have missed the tag and cleared the bit.
    pub fn allow_writes(&self, frame: u64, insert: impl FnOnce()) -> bool {
        let Some(p) = self.page(frame) else { return false };
        let kept = self.kept.0.load(Acquire);
        // A page of code stays untagged, so that its next translation needn't clear anything.
        if p.lines.load(Acquire) != 0 {
            return false;
        }
        if p.tagged.load(Relaxed) & p.bit == 0 {
            p.tagged.fetch_or(p.bit, Relaxed);
        }
        insert();
        fence(SeqCst);
        p.lines.load(Acquire) == 0 && self.kept.0.load(Relaxed) == kept
    }

    /// After [`Lines::mark`]: whether a vCPU may have a write tag for the page, or a store on its way that used one.
    /// Acquire: with a "no" comes what [`Lines::untagged`]'s caller waited for.
    pub fn tagged(&self, frame: u64) -> bool {
        self.page(frame).is_some_and(|p| p.tagged.load(Acquire) & p.bit != 0)
    }

    /// Every tag was taken away, and every store that used one has landed, since the page was marked. Called with
    /// the cache's lock held, when the page has been marked all that time: a vCPU that set a tag meanwhile
    /// found the mark.
    pub fn untagged(&self, frame: u64) {
        if let Some(p) = self.page(frame) {
            p.tagged.fetch_and(!p.bit, Release);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{ROUNDS, both_missed};
    use std::sync::atomic::AtomicBool;

    #[test]
    fn a_tag_or_a_mark_is_seen_by_the_other_side() {
        let lines = Lines::new(ROUNDS);
        let frame = |i: usize| i as u64 * 4096;
        let tags: Vec<AtomicBool> = (0..ROUNDS).map(|_| AtomicBool::new(false)).collect();
        // The `tagged` bit is there already: setting it would be a fence of its own on x86.
        assert!((0..ROUNDS).all(|i| lines.allow_writes(frame(i), || ())));
        let translator = |i| {
            lines.mark(frame(i), 1);
            (tags[i].load(Relaxed), ())
        };
        let vcpu = |i| (!lines.allow_writes(frame(i), || tags[i].store(true, Relaxed)), ());
        assert_eq!(both_missed(translator, vcpu), 0, "tags stayed on pages of code");
    }

    #[test]
    fn a_store_or_a_mark_is_seen_by_the_other_side() {
        let lines = Lines::new(ROUNDS);
        let frame = |i: usize| i as u64 * 4096;
        let ram: Vec<AtomicBool> = (0..ROUNDS).map(|_| AtomicBool::new(false)).collect();
        lines.get(frame(ROUNDS - 1));
        let translator = |i| {
            lines.mark(frame(i), 1);
            (ram[i].load(Relaxed), ())
        };
        let vcpu = |i: usize| {
            ram[i].store(true, Relaxed);
            (lines.get_after_store(frame(i)) != 0, ())
        };
        assert_eq!(both_missed(translator, vcpu), 0, "stores went unseen");
    }
}
