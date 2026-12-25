//! The screenshot cache (#114): a screen that hasn't changed isn't captured or encoded again.
//!
//! A framebuffer surface carries a seed (`IOSurfaceGetSeed`) that changes whenever its contents
//! change, so the last encoded image of each display is kept with the seed it was read at, and a
//! screenshot whose seed is the same answers with those bytes. A seed can move without a visible
//! change (iOS 26.5 ticks it 10 times a second on a still screen): then the contents are hashed
//! ([`hash_rows`]) and compared with the kept image's, so an unchanged picture is still not
//! encoded again. Either way a stale image is never returned: what isn't proven unchanged is
//! captured and encoded.

use std::sync::Arc;

use sim_png::strips;

use crate::frame::Frame;

/// What identifies a surface's contents without reading them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    /// The surface's ID (`IOSurfaceGetID`): another surface is another picture.
    pub surface: u32,
    /// Changes whenever the contents change (`IOSurfaceGetSeed`).
    pub seed: u32,
    pub width: u32,
    pub height: u32,
}

/// A display's surface, as the cache reads it.
pub trait Source {
    /// The surface's identity and seed now. Cheap: no pixels are read.
    fn stamp(&mut self) -> Result<Stamp, String>;
    /// The contents' [`hash_rows`] and the [`Stamp`] of the surface they were read from: one
    /// fetch of the surface, one lock, so the stamp describes exactly those pixels.
    fn hash(&mut self) -> Result<(Stamp, u64), String>;
    /// The contents as a frame, with the [`Stamp`] of the surface they were read from and their
    /// [`hash_rows`] (one fetch, one lock).
    fn capture(&mut self) -> Result<(Frame, Stamp, u64), String>;
}

/// An encoded screenshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shot {
    /// The image's own size.
    pub width: u32,
    pub height: u32,
    /// The size of the surface it was read from, before any turn or resize.
    pub surface: (u32, u32),
    pub bytes: Arc<Vec<u8>>,
    /// Answered from the cache: nothing was encoded.
    pub cached: bool,
}

/// What [`ShotCache::lookup`] found: the kept image, or a frame to encode and [`ShotCache::store`].
#[derive(Debug)]
pub enum Lookup<K> {
    Hit(Shot),
    Miss(Frame, Ticket<K>),
}

/// What a missed lookup read, to keep beside the bytes encoded from its frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket<K> {
    key: K,
    stamp: Stamp,
    turns: u64,
    hash: u64,
}

#[derive(Debug)]
struct Entry<K> {
    ticket: Ticket<K>,
    shot: Shot,
}

/// The last encoded image of each key (a display and a format, say), at most one per key.
#[derive(Debug)]
pub struct ShotCache<K> {
    entries: Vec<Entry<K>>,
}

impl<K> Default for ShotCache<K> {
    fn default() -> Self {
        Self { entries: Vec::new() }
    }
}

impl<K: PartialEq + Clone> ShotCache<K> {
    /// The image for `key` if the surface still shows what it was encoded from, else the frame
    /// to encode. `turns` counts the rotations and folds sent so far: a kept image from before
    /// one is dropped, as is one from another surface or of another size.
    pub fn lookup(&mut self, key: K, turns: u64, source: &mut impl Source) -> Result<Lookup<K>, String> {
        let stamp = source.stamp()?;
        if let Some(i) = self.entries.iter().position(|e| e.ticket.key == key) {
            let kept = &mut self.entries[i];
            let same = |a: &Stamp, b: &Stamp| (a.surface, a.width, a.height) == (b.surface, b.width, b.height);
            if !same(&kept.ticket.stamp, &stamp) || kept.ticket.turns != turns {
                self.entries.swap_remove(i);
            } else if kept.ticket.stamp.seed == stamp.seed {
                return Ok(Lookup::Hit(Shot { cached: true, ..kept.shot.clone() }));
            } else {
                // The seed moved: the picture may not have. The hash and its seed come from one
                // read, so a later change moves the seed past the one kept here.
                // The surface read may not be the one stamped: it counts only if it is the kept one.
                let (read, hash) = source.hash()?;
                if same(&kept.ticket.stamp, &read) && hash == kept.ticket.hash {
                    kept.ticket.stamp.seed = read.seed;
                    return Ok(Lookup::Hit(Shot { cached: true, ..kept.shot.clone() }));
                }
            }
        }
        // The whole stamp is the surface the pixels were read from, not the one fetched above: a
        // device that swapped its surface in between can't pair one's identity with the other's
        // picture.
        let (frame, stamp, hash) = source.capture()?;
        Ok(Lookup::Miss(frame, Ticket { key, stamp, turns, hash }))
    }

    /// Keeps `bytes`, encoded from a missed lookup's frame, for its key (replacing what it had).
    pub fn store(&mut self, ticket: Ticket<K>, width: u32, height: u32, bytes: Vec<u8>) -> Shot {
        self.store_replacing(ticket, width, height, bytes, |a, b| a == b)
    }

    /// [`ShotCache::store`], dropping every kept image whose key `replaces` says the new one's
    /// stands in for: a screen's image at another turn, say, so a device turned through all four
    /// orientations keeps one image per screen, not four.
    pub fn store_replacing(
        &mut self,
        ticket: Ticket<K>,
        width: u32,
        height: u32,
        bytes: Vec<u8>,
        replaces: impl Fn(&K, &K) -> bool,
    ) -> Shot {
        let shot = Shot { width, height, surface: (ticket.stamp.width, ticket.stamp.height), bytes: Arc::new(bytes), cached: false };
        self.entries.retain(|e| e.ticket.key != ticket.key && !replaces(&e.ticket.key, &ticket.key));
        self.entries.push(Entry { ticket, shot: shot.clone() });
        shot
    }

    /// [`ShotCache::lookup`], encoding a miss with `encode` and storing it.
    pub fn get(
        &mut self,
        key: K,
        turns: u64,
        source: &mut impl Source,
        encode: impl FnOnce(&Frame) -> Result<Vec<u8>, String>,
    ) -> Result<Shot, String> {
        match self.lookup(key, turns, source)? {
            Lookup::Hit(shot) => Ok(shot),
            Lookup::Miss(frame, ticket) => {
                let bytes = encode(&frame)?;
                Ok(self.store(ticket, frame.width, frame.height, bytes))
            }
        }
    }

    /// How many images are kept.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

const P1: u64 = 0x9e37_79b1_85eb_ca87;
const P2: u64 = 0xc2b2_ae3d_27d4_eb4f;
const P3: u64 = 0x1656_67b1_9e37_79f9;
const P4: u64 = 0x85eb_ca77_c2b2_ae63;

/// Four independent xxHash64-style lanes over rows of bytes. It is not cryptographic: it tells a
/// frame from the one before it, of the same size.
struct Lanes([u64; 4]);

impl Lanes {
    fn new() -> Self {
        Self([P1.wrapping_add(P2), P2, 0, P1.wrapping_neg()])
    }

    #[inline(always)]
    fn round(acc: u64, word: &[u8; 8]) -> u64 {
        acc.wrapping_add(u64::from_le_bytes(*word).wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
    }

    #[inline(always)]
    fn row(&mut self, row: &[u8]) {
        let mut lanes = self.0;
        let (blocks, rest) = row.as_chunks::<32>();
        for block in blocks {
            for (lane, word) in lanes.iter_mut().zip(block.as_chunks::<8>().0) {
                *lane = Self::round(*lane, word);
            }
        }
        let (words, tail) = rest.as_chunks::<8>();
        for (lane, word) in lanes.iter_mut().zip(words) {
            *lane = Self::round(*lane, word);
        }
        if !tail.is_empty() {
            let mut word = [0u8; 8];
            word[..tail.len()].copy_from_slice(tail);
            lanes[3] = Self::round(lanes[3], &word);
        }
        self.0 = lanes;
    }

    /// The hash of `height` rows of `row` bytes.
    fn finish(self, row: usize, height: usize) -> u64 {
        let [a, b, c, d] = self.0;
        let mut h = a.rotate_left(1).wrapping_add(b.rotate_left(7)).wrapping_add(c.rotate_left(12)).wrapping_add(d.rotate_left(18));
        h = (h ^ (row as u64).wrapping_mul(P3)).wrapping_mul(P1) ^ (height as u64).wrapping_mul(P4);
        // xxHash64's avalanche.
        h ^= h >> 33;
        h = h.wrapping_mul(P2);
        h ^= h >> 29;
        h = h.wrapping_mul(P3);
        h ^ (h >> 32)
    }
}

/// The strips' hashes, top first, as one: a single strip's is the picture's.
fn joined(hashes: &[u64], row: usize) -> u64 {
    if let [one] = hashes {
        return *one;
    }
    let bytes: Vec<u8> = hashes.iter().flat_map(|h| h.to_le_bytes()).collect();
    let mut all = Lanes::new();
    all.row(&bytes);
    all.finish(row, hashes.len())
}

/// A 64-bit hash of `height` rows of `row` bytes each, `stride` bytes apart: the bytes past each
/// row's pixels don't count. `None` when `bytes` is too short. A large picture is hashed in strips on
/// several threads ([`strips`]); how it is cut depends on its size alone, so the hash does too.
pub fn hash_rows(bytes: &[u8], row: usize, height: usize, stride: usize) -> Option<u64> {
    let rows = strips::rows_per_strip(row / 4, height);
    let cut = cut(bytes, row, height, stride, rows)?;
    let hashes = strips::each(cut, strips::threads(), |strip| {
        let (mut lanes, mut height) = (Lanes::new(), 0);
        for bytes in strip.chunks(stride.max(1)) {
            lanes.row(&bytes[..row]);
            height += 1;
        }
        lanes.finish(row, height)
    });
    Some(joined(&hashes, row))
}

/// A BGRA framebuffer as tightly packed opaque RGBA (as [`crate::pixels::bgra_to_rgba`]) and the
/// [`hash_rows`] of its own bytes, both from one read of each row: the framebuffer is locked
/// meanwhile, and at 12.6 MB for a phone the reading is most of the work (#2739).
pub fn rgba_and_hash(bgra: &[u8], width: usize, height: usize, stride: usize) -> Option<(Vec<u8>, u64)> {
    let row = width.checked_mul(4)?;
    let rows = strips::rows_per_strip(width, height);
    let cut = cut(bgra, row, height, stride, rows)?;
    // A zeroed Vec this size comes straight from the allocator's zeroed pages: no fill pass.
    let mut rgba = vec![0u8; row.checked_mul(height)?];
    if row == 0 {
        return Some((rgba, hash_rows(bgra, row, height, stride)?));
    }
    let jobs = cut.into_iter().zip(rgba.chunks_mut(rows * row)).collect();
    let hashes = strips::each(jobs, strips::threads(), |(strip, out): (&[u8], &mut [u8])| {
        let mut lanes = Lanes::new();
        for (from, to) in strip.chunks(stride).zip(out.chunks_exact_mut(row)) {
            let from = &from[..row];
            lanes.row(from);
            for (to, p) in to.as_chunks_mut::<4>().0.iter_mut().zip(from.as_chunks::<4>().0) {
                *to = [p[2], p[1], p[0], 0xff];
            }
        }
        lanes.finish(row, out.len() / row)
    });
    Some((rgba, joined(&hashes, row)))
}

/// `height` rows of `row` bytes, `stride` apart, as strips of `rows` rows: each ends with its last
/// row's pixels or later. `None` when `bytes` is too short; empty for no rows.
fn cut(bytes: &[u8], row: usize, height: usize, stride: usize, rows: usize) -> Option<Vec<&[u8]>> {
    let end = if height == 0 { 0 } else { stride.checked_mul(height - 1)?.checked_add(row)? };
    if stride < row {
        return None;
    }
    let bytes = bytes.get(..end)?;
    Some((0..height).step_by(rows).map(|y| &bytes[y * stride..end.min((y + rows).saturating_mul(stride))]).collect())
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use super::*;
    use crate::frame::encode_png;
    use crate::reuse::{BootKey, Reuse};

    /// A display whose surface the test changes, counting what the cache reads.
    struct Fake {
        stamp: Stamp,
        /// The seed `stamp` reports moves without the picture changing (iOS 26.5).
        frame: Frame,
        captures: u32,
        hashes: u32,
        /// A surface the device switches to after the next `stamp`, before the next read.
        swap: Option<(Stamp, Frame)>,
    }

    impl Fake {
        fn new() -> Self {
            Self { stamp: Stamp { surface: 7, seed: 1, width: 2, height: 1 }, frame: frame(0), captures: 0, hashes: 0, swap: None }
        }

        /// The surface a read gets: the one `stamp` reports, unless the device swaps it first.
        fn read(&mut self) -> Stamp {
            if let Some((stamp, frame)) = self.swap.take() {
                (self.stamp, self.frame) = (stamp, frame);
            }
            self.stamp
        }

        /// The device renders a new picture.
        fn draw(&mut self, shade: u8) {
            self.frame = frame(shade);
            self.stamp.seed += 1;
        }
    }

    fn frame(shade: u8) -> Frame {
        Frame { width: 2, height: 1, rgba: vec![shade, 2, 3, 255, 4, shade, 6, 255] }
    }

    fn hash_of(f: &Frame) -> u64 {
        hash_rows(&f.rgba, f.width as usize * 4, f.height as usize, f.width as usize * 4).expect("fits")
    }

    impl Source for Fake {
        fn stamp(&mut self) -> Result<Stamp, String> {
            Ok(self.stamp)
        }
        fn hash(&mut self) -> Result<(Stamp, u64), String> {
            self.hashes += 1;
            let read = self.read();
            Ok((read, hash_of(&self.frame)))
        }
        fn capture(&mut self) -> Result<(Frame, Stamp, u64), String> {
            self.captures += 1;
            let read = self.read();
            Ok((self.frame.clone(), read, hash_of(&self.frame)))
        }
    }

    /// An encoder that counts its calls and encodes for real.
    fn counting(n: &Cell<u32>) -> impl FnOnce(&Frame) -> Result<Vec<u8>, String> + '_ {
        move |f| {
            n.set(n.get() + 1);
            encode_png(f)
        }
    }

    const MAIN: (usize, &str) = (0, "png");

    #[test]
    fn an_unchanged_seed_answers_from_the_cache_without_encoding() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        let first = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("first");
        let second = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("second");
        assert_eq!(encodes.get(), 1, "the second screenshot of an unchanged screen isn't encoded");
        assert_eq!(d.captures, 1, "nor captured");
        assert!(!first.cached && second.cached);
        assert_eq!(first.bytes, second.bytes);
    }

    #[test]
    fn a_new_seed_with_a_new_picture_encodes_again() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        let before = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("before");
        assert!(cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("kept").cached);
        d.draw(9);
        let after = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("after");
        assert!(!after.cached);
        assert_eq!(encodes.get(), 2);
        assert_ne!(before.bytes, after.bytes);
        assert_eq!(*after.bytes, encode_png(&frame(9)).expect("png"), "the new picture, not the kept one");
    }

    #[test]
    fn a_seed_that_moves_on_a_still_screen_is_hashed_not_encoded() {
        // iOS 26.5 ticks the seed 10 times a second whether or not anything changed.
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("first");
        d.stamp.seed += 1;
        let again = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("again");
        assert_eq!((encodes.get(), d.captures, d.hashes), (1, 1, 1), "hashed once, not captured or encoded");
        assert!(again.cached);
        // The seed it was hashed at is kept: the next call with it reads nothing.
        cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("third");
        assert_eq!((encodes.get(), d.captures, d.hashes), (1, 1, 1));
    }

    #[test]
    fn a_surface_swapped_between_the_stamp_and_the_read_is_kept_as_the_surface_read() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        // The stamp says surface 7; by the time of the read the device shows surface 8 (seed 1 too).
        d.swap = Some((Stamp { surface: 8, seed: 1, width: 2, height: 1 }, frame(9)));
        let first = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("first");
        assert_eq!(*first.bytes, encode_png(&frame(9)).expect("png"));
        // A lookup on surface 8 at that seed is answered with surface 8's picture. Were the key
        // surface 7's, it would be dropped (and re-encoded); were it 7's with 8's seed, a later
        // surface 7 at seed 1 would be served surface 8's picture.
        let again = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("again");
        assert!(again.cached, "the kept image is keyed by the surface it was read from");
        assert_eq!(encodes.get(), 1);
        d.stamp.surface = 7;
        assert!(!cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("surface 7").cached, "another surface's seed is no proof");
    }

    #[test]
    fn a_surface_swapped_before_the_hash_is_not_a_match_for_the_kept_image() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("first");
        // The seed moves; before the hash is read the device swaps to surface 8 showing the same pixels.
        d.stamp.seed += 1;
        d.swap = Some((Stamp { surface: 8, seed: 5, width: 2, height: 1 }, frame(0)));
        let after = cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("after");
        assert!(!after.cached, "equal pixels on another surface don't vouch for the kept image");
        assert_eq!(encodes.get(), 2);
        assert!(cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("kept").cached);
    }

    #[test]
    fn a_rotation_drops_the_kept_image() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("before");
        assert!(cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("kept").cached);
        // Rotating turns the picture, not the surface: same ID, size and (here) seed.
        let turned = cache.get(MAIN, 1, &mut d, counting(&encodes)).expect("after a rotation");
        assert_eq!(encodes.get(), 2);
        assert!(!turned.cached);
        assert_eq!(cache.len(), 1, "replaced, not added");
    }

    #[test]
    fn another_surface_or_size_drops_the_kept_image() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        assert!(!cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("first").cached);
        assert!(cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("kept").cached);
        d.stamp.surface = 8;
        assert!(!cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("new surface").cached);
        d.stamp.width = 4;
        assert!(!cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("new size").cached);
        assert_eq!(encodes.get(), 3, "no hash can stand in for another surface: each is encoded");
        assert_eq!(d.hashes, 0);
    }

    #[test]
    fn a_cache_kept_in_a_reuse_is_dropped_with_the_boot() {
        // A property of `Reuse`, which `ios::Screens` keeps its cache in (made in `Screens::open`,
        // so a new boot starts empty). The wiring itself needs a device: reboot, then screenshot.
        let mut kept: Reuse<BootKey, Cell<ShotCache<(usize, &str)>>> = Reuse::default();
        let (mut d, encodes) = (Fake::new(), Cell::new(0));
        let shoot = |kept: &mut Reuse<_, Cell<ShotCache<_>>>, key: Option<BootKey>, d: &mut Fake| {
            kept.with(
                key,
                || Ok::<_, String>(Cell::default()),
                |c| {
                    let mut cache = c.take();
                    let shot = cache.get(MAIN, 0, d, counting(&encodes));
                    c.set(cache);
                    shot
                },
            )
        };
        let boot = |n| BootKey::of(true, Some(n), None);
        assert!(!shoot(&mut kept, boot(1), &mut d).expect("first").cached);
        assert!(shoot(&mut kept, boot(1), &mut d).expect("same boot").cached);
        assert!(!shoot(&mut kept, boot(2), &mut d).expect("rebooted").cached, "a new boot encodes again");
        assert_eq!(encodes.get(), 2);
    }

    #[test]
    fn one_image_is_kept_per_display_and_format() {
        let (mut cache, mut d, encodes) = (ShotCache::default(), Fake::new(), Cell::new(0));
        for shade in 0..5 {
            d.draw(shade);
            cache.get(MAIN, 0, &mut d, counting(&encodes)).expect("main");
            cache.get((1, "png"), 0, &mut d, counting(&encodes)).expect("inner");
        }
        assert_eq!(cache.len(), 2);
        assert!(cache.get((1, "png"), 0, &mut d, counting(&encodes)).expect("inner").cached, "keys don't evict each other");
    }

    /// A screen turned through every orientation keeps one image, the last turn's, not one per
    /// turn (review of #913): `store_replacing` drops the screen's image at another turn, and
    /// leaves the other screen's alone.
    #[test]
    fn a_screen_turned_through_every_orientation_keeps_one_image() {
        let (mut cache, mut d) = (ShotCache::default(), Fake::new());
        let same_screen = |a: &(usize, u32), b: &(usize, u32)| a.0 == b.0;
        let mut shoot = |cache: &mut ShotCache<(usize, u32)>, key: (usize, u32)| match cache.lookup(key, 0, &mut d).expect("lookup") {
            Lookup::Hit(shot) => shot,
            Lookup::Miss(frame, ticket) => {
                let png = encode_png(&frame).expect("png");
                cache.store_replacing(ticket, frame.width, frame.height, png, same_screen)
            }
        };
        shoot(&mut cache, (1, 0));
        for turn in 0..4 {
            assert!(!shoot(&mut cache, (0, turn)).cached, "turn {turn}");
            assert_eq!(cache.len(), 2, "turn {turn}: the main screen's image and the inner one's");
        }
        assert!(shoot(&mut cache, (0, 3)).cached, "the current turn's image is kept");
        assert!(shoot(&mut cache, (1, 0)).cached, "the other screen's image is kept");
        assert!(!shoot(&mut cache, (0, 0)).cached, "an earlier turn's was dropped");
    }

    #[test]
    fn a_screenshot_is_the_same_png_bytes_cached_or_not() {
        let (mut cache, mut d) = (ShotCache::default(), Fake::new());
        let direct = encode_png(&frame(0)).expect("png");
        let first = cache.get(MAIN, 0, &mut d, encode_png).expect("first");
        let second = cache.get(MAIN, 0, &mut d, encode_png).expect("second");
        assert_eq!((*first.bytes).clone(), direct);
        assert_eq!((*second.bytes).clone(), direct);
        assert_eq!((first.width, first.height, first.surface), (2, 1, (2, 1)));
        // An image smaller than its surface still says how big that was (#5152).
        let Ok(Lookup::Miss(_, ticket)) = cache.lookup((0, "small"), 0, &mut d) else { panic!("nothing kept") };
        assert_eq!(cache.store(ticket, 1, 1, vec![0]).surface, (2, 1));
    }

    #[test]
    fn a_failed_encode_keeps_nothing() {
        let (mut cache, mut d) = (ShotCache::default(), Fake::new());
        assert!(cache.get(MAIN, 0, &mut d, |_| Err("no".into())).is_err());
        assert!(cache.is_empty());
    }

    #[test]
    fn the_row_hash_reads_only_each_rows_pixels() {
        // Two rows of 4 bytes, 6 bytes apart: the padding doesn't count, the pixels do.
        let a = [1, 2, 3, 4, 0xaa, 0xaa, 5, 6, 7, 8];
        let b = [1, 2, 3, 4, 0xbb, 0xbb, 5, 6, 7, 8];
        let c = [1, 2, 3, 4, 0xaa, 0xaa, 5, 6, 7, 9];
        assert_eq!(hash_rows(&a, 4, 2, 6), hash_rows(&b, 4, 2, 6));
        assert_ne!(hash_rows(&a, 4, 2, 6), hash_rows(&c, 4, 2, 6));
        assert_eq!(hash_rows(&a, 4, 2, 7), None, "too short");
        // Every byte of a long row counts, in blocks, words and the tail alike.
        let base: Vec<u8> = (0..77u8).collect();
        let h = hash_rows(&base, 77, 1, 77);
        for i in 0..base.len() {
            let mut changed = base.clone();
            changed[i] ^= 1;
            assert_ne!(hash_rows(&changed, 77, 1, 77), h, "byte {i}");
        }
        assert_ne!(hash_rows(&base, 76, 1, 77), h, "the row length counts");
    }

    /// #2739: a phone's screen is cut in strips, and converted in the read that hashes it.
    #[test]
    fn a_picture_read_in_strips_is_the_same_picture_and_every_strip_counts() {
        for (w, h, pad) in [(601usize, 1201usize, 12usize), (640, 1200, 0), (33, 5, 8), (1, 1, 0), (4, 0, 0)] {
            let stride = w * 4 + pad;
            // The last row ends with its pixels, as short as a surface may be.
            let len = (stride * h).saturating_sub(pad);
            let bytes: Vec<u8> = (0..len).map(|i| (i * 31 % 251) as u8).collect();
            let (rgba, hash) = rgba_and_hash(&bytes, w, h, stride).expect("fits");
            assert_eq!(Some(rgba), crate::pixels::bgra_to_rgba(&bytes, w, h, stride), "{w}x{h}");
            assert_eq!(Some(hash), hash_rows(&bytes, w * 4, h, stride), "{w}x{h}");
            for y in (0..h).step_by(97) {
                let mut changed = bytes.clone();
                changed[y * stride + w * 2] ^= 1;
                assert_ne!(rgba_and_hash(&changed, w, h, stride).expect("fits").1, hash, "{w}x{h} row {y}");
                assert_ne!(hash_rows(&changed, w * 4, h, stride), Some(hash), "{w}x{h} row {y}");
            }
            if h > 0 {
                assert_eq!(rgba_and_hash(&bytes[..len - 1], w, h, stride), None, "too short");
            }
            assert_eq!(rgba_and_hash(&bytes, w, h, w * 4 - 1), None, "rows overlap");
        }
        // Two strips that change places are another picture.
        let (w, h) = (512usize, 512usize);
        let (top, bottom) = (vec![1u8; w * h * 2], vec![2u8; w * h * 2]);
        let hash = |a: &[u8], b: &[u8]| hash_rows(&[a, b].concat(), w * 4, h, w * 4);
        assert_eq!(strips::rows_per_strip(w, h), h / 2);
        assert_ne!(hash(&top, &bottom), hash(&bottom, &top));
        assert_eq!(rgba_and_hash(&[], usize::MAX, 2, 8), None);
    }

    /// What reading an iPhone 17 Pro's surface costs (1206x2622 BGRA, 4864 bytes a row): a hash is the
    /// price of a moved seed on a still screen, a hash and a conversion that of a changed one. `cargo test --release -p simee-core --lib hash_speed --
    /// --ignored --nocapture`.
    #[test]
    #[ignore = "a timing, not a check"]
    fn hash_speed() {
        let (w, h, stride) = (1206usize, 2622usize, 4864usize);
        let bytes: Vec<u8> = (0..stride * h).map(|i| (i * 31 % 251) as u8).collect();
        let time = |name: &str, run: &dyn Fn(&[u8])| {
            let mut took: Vec<_> = (0..40)
                .map(|_| {
                    let t = std::time::Instant::now();
                    run(std::hint::black_box(&bytes));
                    t.elapsed()
                })
                .collect();
            took.sort_unstable();
            eprintln!("{name}: best {:?}, median {:?} of 40", took[0], took[20]);
        };
        time("hash_rows", &|b| {
            std::hint::black_box(hash_rows(b, w * 4, h, stride));
        });
        time("rgba_and_hash", &|b| {
            std::hint::black_box(rgba_and_hash(b, w, h, stride));
        });
        time("one thread, two passes", &|b| {
            let mut lanes = Lanes::new();
            b.chunks(stride).for_each(|r| lanes.row(&r[..w * 4]));
            std::hint::black_box((lanes.finish(w * 4, h), crate::pixels::bgra_to_rgba(b, w, h, stride)));
        });
    }
}
