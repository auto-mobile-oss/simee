//! Device thumbnails (#1351): each device's last frame at low resolution, for the desktop's grid
//! and the `thumbnail` method. Pure logic: the downscale, the bounded in-memory cache, which
//! device the one capture worker looks at next, which grid rows are in view, the freshness label
//! and where a thumbnail is kept on disk. `simee-api`'s `thumbnail.rs` reads and writes the files.
//!
//! A thumbnail is at most [`LONG_EDGE`] pixels on its long side, shrunk by a whole factor with each
//! block averaged ([`crate::pixels::downscale_into`]): an iPhone's 1206 x 2622 screen becomes
//! 109 x 238, about 100 KB of RGBA, so the [`BUDGET`] holds well over a hundred of them.

use std::ops::Range;
use std::path::{Path, PathBuf};

/// The longest side of a thumbnail, in pixels.
pub const LONG_EDGE: u32 = 240;

/// The least time between two captures of one device, in milliseconds (about 1 Hz at most).
pub const REFRESH_MS: u64 = 1_000;

/// Captures per second across every device: with more devices in view than this, each one's
/// refresh slows down so the host's cost stays the same (`n / MAX_PER_S` seconds apart).
pub const MAX_PER_S: u64 = 4;

/// The bytes of thumbnails kept in memory: the least recently shown go first past it.
pub const BUDGET: usize = 24 << 20;

/// An Android device's thumbnail file, in simee's own directory beside the AVD (`<avd>/simee/`).
pub const FILE: &str = "thumbnail.png";

/// iOS devices' thumbnails, a directory in simee's state directory (`<UDID>.png` in it).
pub const IOS_DIR: &str = "thumbnails";

/// The whole factor that brings a `width` x `height` frame's long side to at most `long_edge`.
pub fn factor(width: u32, height: u32, long_edge: u32) -> u32 {
    crate::pixels::downscale_factor(width.max(height), long_edge)
}

/// The size [`shrink_into`] makes of a `width` x `height` frame.
pub fn size(width: u32, height: u32, long_edge: u32) -> (u32, u32) {
    crate::pixels::downscaled_size(width, height, factor(width, height, long_edge))
}

/// Shrinks tightly packed RGBA rows to a thumbnail in `out`, reusing its allocation (it grows only
/// for a bigger thumbnail than it held). Returns the thumbnail's size; `out` holds exactly its rows.
pub fn shrink_into(width: u32, height: u32, rgba: &[u8], long_edge: u32, out: &mut Vec<u8>) -> (u32, u32) {
    let (w, h) = size(width, height, long_edge);
    let len = w as usize * h as usize * 4;
    if rgba.len() < width as usize * height as usize * 4 {
        out.clear();
        return (0, 0);
    }
    out.resize(len, 0);
    crate::pixels::downscale_into(width, height, rgba, factor(width, height, long_edge), out)
}

/// A [`crate::frame::Frame`] as a thumbnail.
pub fn shrink(frame: &crate::frame::Frame, long_edge: u32) -> crate::frame::Frame {
    let mut rgba = Vec::new();
    let (width, height) = shrink_into(frame.width, frame.height, &frame.rgba, long_edge, &mut rgba);
    crate::frame::Frame { width, height, rgba }
}

/// What a tile says about its frame's age: "no frame yet", "just now", "12 s ago", "4 min ago",
/// "3 h ago", "2 d ago". A time ahead of `now_ms` (a clock that moved back) is "just now".
pub fn age_label(captured_ms: Option<u64>, now_ms: u64) -> String {
    let Some(at) = captured_ms else { return "no frame yet".into() };
    let s = now_ms.saturating_sub(at) / 1000;
    match s {
        0..5 => "just now".into(),
        5..60 => format!("{s} s ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..86_400 => format!("{} h ago", s / 3600),
        _ => format!("{} d ago", s / 86_400),
    }
}

/// Whether `thumbnail` captures the screen before it answers: when asked to (`refresh`), and when
/// the device runs but has no kept frame yet, so a running device always answers with a frame
/// rather than "no frame yet". Never for a device that is off: a thumbnail never boots one.
pub fn captures(refresh: bool, running: bool, kept: bool) -> bool {
    running && (refresh || !kept)
}

/// Where an Android device's thumbnail lives: `state_dir` is its `<avd>/simee/`.
pub fn android_path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

/// Where an iOS device's thumbnail lives under simee's state directory: `thumbnails/<UDID>.png`,
/// the UDID upper-cased. `None` for anything that isn't a UDID, so no name reaches outside it.
pub fn ios_path(state_dir: &Path, udid: &str) -> Option<PathBuf> {
    crate::device::is_udid(udid).then(|| state_dir.join(IOS_DIR).join(format!("{}.png", udid.to_ascii_uppercase())))
}

/// Thumbnails in memory, bounded by bytes: past the budget the least recently used go (never the
/// one just put). A few hundred devices at most, so a linear scan to evict is cheap.
pub struct Cache<T> {
    budget: usize,
    used: usize,
    tick: u64,
    slots: Vec<(String, Slot<T>)>,
}

struct Slot<T> {
    value: T,
    bytes: usize,
    used_at: u64,
}

impl<T> Default for Cache<T> {
    fn default() -> Self {
        Cache::new(BUDGET)
    }
}

impl<T> Cache<T> {
    pub fn new(budget: usize) -> Self {
        Cache { budget, used: 0, tick: 0, slots: Vec::new() }
    }

    fn index(&self, key: &str) -> Option<usize> {
        self.slots.iter().position(|(k, _)| k == key)
    }

    /// The value for `key`.
    pub fn get(&self, key: &str) -> Option<&T> {
        self.index(key).map(|i| &self.slots[i].1.value)
    }

    /// The value for `key`, to update in place (its size stays what [`Cache::put`] was told).
    pub fn get_mut(&mut self, key: &str) -> Option<&mut T> {
        let i = self.index(key)?;
        Some(&mut self.slots[i].1.value)
    }

    /// Keeps `value` for `key`, `bytes` in size, as the most recently used; returns the keys
    /// evicted to stay within the budget.
    pub fn put(&mut self, key: &str, value: T, bytes: usize) -> Vec<String> {
        self.tick += 1;
        let slot = Slot { value, bytes, used_at: self.tick };
        match self.index(key) {
            Some(i) => {
                self.used = self.used - self.slots[i].1.bytes + bytes;
                self.slots[i].1 = slot;
            }
            None => {
                self.used += bytes;
                self.slots.push((key.to_owned(), slot));
            }
        }
        let mut evicted = Vec::new();
        while self.used > self.budget {
            let oldest = self.slots.iter().enumerate().filter(|(_, (k, _))| k != key).min_by_key(|(_, (_, s))| s.used_at).map(|(i, _)| i);
            let Some(i) = oldest else { break };
            let (k, s) = self.slots.swap_remove(i);
            self.used -= s.bytes;
            evicted.push(k);
        }
        evicted
    }

    /// Marks `key` as just used (a tile in view), so it outlives those that aren't.
    pub fn touch(&mut self, key: &str) {
        self.tick += 1;
        if let Some(i) = self.index(key) {
            self.slots[i].1.used_at = self.tick;
        }
    }

    pub fn remove(&mut self, key: &str) -> Option<T> {
        let i = self.index(key)?;
        let (_, s) = self.slots.swap_remove(i);
        self.used -= s.bytes;
        Some(s.value)
    }

    /// Bytes held.
    pub fn used(&self) -> usize {
        self.used
    }

    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }
}

/// A device in view, as the capture worker weighs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub id: String,
    /// Running: a capture may refresh it. A device that is shut down, booting or parked is never
    /// captured (that would mean booting or waking it), only read from disk.
    pub live: bool,
    /// The window holds a thumbnail for it already.
    pub have: bool,
}

/// What the capture worker does next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    /// Read the device's kept thumbnail from disk (once per device in view).
    Load(String),
    /// Capture the running device's screen now.
    Refresh(String),
    /// Nothing is due for this many milliseconds.
    Wait(u64),
    /// Nothing to do until the devices in view change.
    Idle,
}

/// The least time between two captures of one device with `live` running devices in view.
pub fn interval_ms(live: usize) -> u64 {
    REFRESH_MS.max(live as u64 * 1000 / MAX_PER_S)
}

/// What to do next, from the devices in view (in view order) and when each was last looked at
/// (`attempted(id)`: loaded or captured, successfully or not, in ms on `now_ms`'s clock). A device
/// that isn't running and has no thumbnail is read from disk first, in view order, so the grid
/// fills before any capture; then the running device looked at longest ago is captured (one never
/// looked at at once), once its [`interval_ms`] has passed. A capture that fails answers with what
/// is on disk, so a running device needs no load of its own.
pub fn plan(view: &[Candidate], attempted: impl Fn(&str) -> Option<u64>, now_ms: u64) -> Plan {
    if let Some(c) = view.iter().find(|c| !c.live && !c.have && attempted(&c.id).is_none()) {
        return Plan::Load(c.id.clone());
    }
    let live: Vec<&Candidate> = view.iter().filter(|c| c.live).collect();
    let every = interval_ms(live.len());
    // Never captured since it came into view: at once, first in view order.
    let oldest = live.iter().min_by_key(|c| attempted(&c.id).unwrap_or(0));
    match oldest {
        None => Plan::Idle,
        Some(c) => {
            let due = attempted(&c.id).map_or(0, |at| at + every);
            if due <= now_ms { Plan::Refresh(c.id.clone()) } else { Plan::Wait(due - now_ms) }
        }
    }
}

/// The rows of a grid in view: `offset` points scrolled down a `viewport`-tall view of `rows` rows
/// each `row_h` tall (gap included), plus `overscan` rows either side.
pub fn visible_rows(offset: f32, viewport: f32, row_h: f32, rows: usize, overscan: usize) -> Range<usize> {
    if rows == 0 || row_h <= 0.0 {
        return 0..0;
    }
    let first = (offset.max(0.0) / row_h).floor() as usize;
    let last = ((offset.max(0.0) + viewport.max(0.0)) / row_h).ceil() as usize;
    first.saturating_sub(overscan).min(rows)..(last + overscan).min(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::Frame;

    #[test]
    fn a_phone_screen_shrinks_under_the_long_edge() {
        assert_eq!(size(1206, 2622, LONG_EDGE), (109, 238));
        assert_eq!(size(1080, 2400, LONG_EDGE), (108, 240));
        // A TV, landscape: its width is the long side.
        assert_eq!(size(3840, 2160, LONG_EDGE), (240, 135));
        // Already small enough: unchanged.
        assert_eq!(size(200, 100, LONG_EDGE), (200, 100));
    }

    #[test]
    fn shrinking_averages_blocks_and_reuses_the_buffer() {
        // 4 x 2 frame, two 2 x 2 blocks: black and white on the left, all white on the right.
        let px = |v: u8| [v, v, v, 255];
        let rows = [px(0), px(255), px(255), px(255), px(255), px(0), px(255), px(255)].concat();
        let mut out = Vec::with_capacity(64);
        let ptr = out.as_ptr();
        assert_eq!(shrink_into(4, 2, &rows, 2, &mut out), (2, 1));
        assert_eq!(out, [px(127), px(255)].concat());
        assert_eq!(out.as_ptr(), ptr, "no new allocation");
        let f = shrink(&Frame { width: 4, height: 2, rgba: rows }, 2);
        assert_eq!((f.width, f.height, f.rgba.len()), (2, 1, 8));
    }

    #[test]
    fn a_short_buffer_is_no_thumbnail() {
        let mut out = vec![1, 2, 3];
        assert_eq!(shrink_into(10, 10, &[0; 8], 4, &mut out), (0, 0));
        assert!(out.is_empty());
    }

    #[test]
    fn ages_read_as_people_say_them() {
        let now = 100_000_000;
        assert_eq!(age_label(None, now), "no frame yet");
        assert_eq!(age_label(Some(now), now), "just now");
        assert_eq!(age_label(Some(now + 5_000), now), "just now", "a clock that moved back");
        assert_eq!(age_label(Some(now - 4_999), now), "just now");
        assert_eq!(age_label(Some(now - 12_000), now), "12 s ago");
        assert_eq!(age_label(Some(now - 4 * 60_000 - 59_000), now), "4 min ago");
        assert_eq!(age_label(Some(now - 3 * 3_600_000), now), "3 h ago");
        assert_eq!(age_label(Some(0), 2 * 86_400_000 + 5), "2 d ago");
    }

    #[test]
    fn a_running_device_without_a_kept_frame_is_captured() {
        // (refresh, running, kept) -> captures
        assert!(captures(false, true, false), "running, nothing kept: take one");
        assert!(!captures(false, true, true), "running, one kept: read it");
        assert!(captures(true, true, true), "refresh: a fresh one over the kept");
        assert!(captures(true, true, false));
        for (refresh, kept) in [(false, false), (false, true), (true, false), (true, true)] {
            assert!(!captures(refresh, false, kept), "off: never a boot ({refresh}, {kept})");
        }
    }

    #[test]
    fn paths_stay_inside_their_directories() {
        assert_eq!(android_path(Path::new("/avd/pixel.avd/simee")), Path::new("/avd/pixel.avd/simee/thumbnail.png"));
        let udid = "8d3a5c4e-1b2f-4c6d-9e8f-0a1b2c3d4e5f";
        assert_eq!(ios_path(Path::new("/state"), udid), Some(PathBuf::from("/state/thumbnails/8D3A5C4E-1B2F-4C6D-9E8F-0A1B2C3D4E5F.png")));
        assert_eq!(ios_path(Path::new("/state"), "../../etc/passwd"), None);
        assert_eq!(ios_path(Path::new("/state"), "booted"), None);
    }

    #[test]
    fn the_cache_evicts_the_least_recently_used_past_its_budget() {
        let mut c = Cache::new(300);
        assert!(c.put("a", 1, 100).is_empty());
        assert!(c.put("b", 2, 100).is_empty());
        assert!(c.put("c", 3, 100).is_empty());
        c.touch("a");
        // "b" is the least recently used now.
        assert_eq!(c.put("d", 4, 100), ["b"]);
        assert_eq!((c.get("a"), c.get("b"), c.used(), c.len()), (Some(&1), None, 300, 3));
        // Replacing keeps one slot and counts its new size.
        assert_eq!(c.put("a", 5, 50), Vec::<String>::new());
        assert_eq!((c.get("a"), c.used()), (Some(&5), 250));
        // One value over the whole budget stays (it is the one just put); the rest go.
        let mut gone = c.put("big", 6, 1000);
        gone.sort();
        assert_eq!(gone, ["a", "c", "d"]);
        assert_eq!((c.len(), c.used()), (1, 1000));
        assert_eq!(c.remove("big"), Some(6));
        assert!(c.is_empty() && c.used() == 0);
        c.put("x", 1, 10);
        *c.get_mut("x").expect("kept") += 1;
        assert!(c.get_mut("y").is_none());
        assert_eq!(c.get("x"), Some(&2));
    }

    fn cand(id: &str, live: bool, have: bool) -> Candidate {
        Candidate { id: id.into(), live, have }
    }

    #[test]
    fn devices_that_are_off_are_read_from_disk_once() {
        let view = [cand("off", false, false), cand("on", true, false)];
        assert_eq!(plan(&view, |_| None, 0), Plan::Load("off".into()));
        // Loaded (nothing on disk is still an attempt): the running one is captured at once.
        assert_eq!(plan(&view, |id| (id == "off").then_some(0), 0), Plan::Refresh("on".into()));
        // Off and looked at: never again until it leaves the view and comes back.
        assert_eq!(plan(&view[..1], |_| Some(0), 99_000), Plan::Idle);
    }

    #[test]
    fn a_running_device_is_captured_about_once_a_second() {
        let view = [cand("a", true, true), cand("b", true, true)];
        let at = |a: u64, b: u64| move |id: &str| Some(if id == "a" { a } else { b });
        // Never captured: at once, in view order.
        assert_eq!(plan(&view, |_| None, 100), Plan::Refresh("a".into()));
        // The one captured longest ago, once its second has passed.
        assert_eq!(plan(&view, at(1_000, 600), 1_600), Plan::Refresh("b".into()));
        assert_eq!(plan(&view, at(1_000, 900), 1_600), Plan::Wait(300));
    }

    #[test]
    fn devices_that_are_off_or_parked_are_never_captured() {
        let view = [cand("off", false, true), cand("parked", false, true)];
        assert_eq!(plan(&view, |_| None, 0), Plan::Idle);
        assert_eq!(plan(&[], |_| None, 0), Plan::Idle);
    }

    #[test]
    fn many_running_devices_share_the_capture_rate() {
        assert_eq!(interval_ms(0), REFRESH_MS);
        assert_eq!(interval_ms(4), 1_000);
        assert_eq!(interval_ms(30), 7_500);
        assert_eq!(interval_ms(100), 25_000);
        let view: Vec<Candidate> = (0..30).map(|i| cand(&i.to_string(), true, true)).collect();
        // All captured at 0: the next is due 7.5 s on, not 1 s.
        assert_eq!(plan(&view, |_| Some(0), 1_000), Plan::Wait(6_500));
    }

    #[test]
    fn rows_in_view_with_overscan() {
        // 290-point rows, 870 points of view, scrolled to the top.
        assert_eq!(visible_rows(0.0, 870.0, 290.0, 34, 1), 0..4);
        // Scrolled to the 10th row.
        assert_eq!(visible_rows(2900.0, 870.0, 290.0, 34, 1), 9..14);
        // Past the end, clamped.
        assert_eq!(visible_rows(99_999.0, 870.0, 290.0, 34, 1), 34..34);
        assert_eq!(visible_rows(0.0, 870.0, 290.0, 0, 1), 0..0);
        assert_eq!(visible_rows(-40.0, 870.0, 0.0, 10, 1), 0..0);
    }
}
