//! Reads `getevent -lt` text into gesture samples (#3576): the stock half of recording input
//! gestures on Android (#2521), ported from AutoMobile's `TouchFrameReconstructor` and
//! `AxisRanges.buildScaler`.
//!
//! The text is Linux multi-touch Protocol B: `ABS_MT_SLOT` selects a slot, `ABS_MT_TRACKING_ID`
//! starts a contact (any id but `ffffffff`) or ends it (`ffffffff`), `ABS_MT_POSITION_X/Y` set the
//! slot's raw coordinates, and `EV_SYN SYN_REPORT` closes a frame. A slot keeps its coordinates
//! between contacts, because the kernel sends only the axes whose value changed: a contact with no
//! `POSITION` line sits where its slot last was. A contact whose slot never reported an axis has
//! no known position and its samples carry `NaN` coordinates (which `gesture_classify` drops),
//! never an invented 0. `BTN_TOUCH` is not read: touch screens without it (the emulator's) still
//! start and end contacts on the tracking id. Pen axes and keys are not read.
//!
//! Each frame emits one sample per slot in contact (`Down` on the frame the contact starts, `Move`
//! after) and an `Up` for each slot released, at the slot's last coordinates. Times are the
//! kernel's `[ seconds]` stamp in milliseconds; the pointer is the slot. Raw values scale to
//! pixels from the touch node's axis ranges (`getevent -p`), the display's natural size and its
//! rotation, as Android maps a touch device: a contact is mapped with the geometry in force when
//! it went down.

use std::collections::BTreeMap;

use crate::gesture_classify::{Phase, Sample};

/// The raw axis ranges, the display's natural (portrait) size in pixels and its rotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Geometry {
    /// `(min, max)` of `ABS_MT_POSITION_X`.
    pub x_range: (i64, i64),
    /// `(min, max)` of `ABS_MT_POSITION_Y`.
    pub y_range: (i64, i64),
    pub width: u32,
    pub height: u32,
    /// Quarter turns: 0 portrait, 1 landscape 90, 2 reverse portrait, 3 landscape 270. Larger
    /// values wrap.
    pub rotation: u8,
}

impl Geometry {
    /// Maps raw digitizer values to display pixels. Android's touch mapping: at rotation 1 the raw
    /// Y is the screen X and the inverted raw X the screen Y; rotation 3 swaps the inversions. A
    /// result is rounded and clamped to `0..size-1` (the axis maximum scales to exactly the size).
    pub fn to_screen(&self, raw_x: i64, raw_y: i64) -> (f64, f64) {
        let sx = |v: i64, inv: bool| scale(v, self.x_range, inv, self.width);
        let sy = |v: i64, inv: bool| scale(v, self.y_range, inv, self.height);
        match self.rotation % 4 {
            1 => (sy(raw_y, false), sx(raw_x, true)),
            2 => (sx(raw_x, true), sy(raw_y, true)),
            3 => (sy(raw_y, true), sx(raw_x, false)),
            _ => (sx(raw_x, false), sy(raw_y, false)),
        }
    }
}

fn scale(raw: i64, (min, max): (i64, i64), inverted: bool, size: u32) -> f64 {
    let span = (max - min + 1).max(1) as f64;
    let offset = if inverted { max - raw } else { raw - min } as f64;
    let top = size.saturating_sub(1) as f64;
    (offset / span * f64::from(size)).round().clamp(0.0, top)
}

#[derive(Clone, Copy, Default)]
struct Slot {
    /// In contact (tracking id set).
    tracking: Option<u32>,
    x: Option<i64>,
    y: Option<i64>,
    /// Geometry captured at the contact's down.
    geometry: Option<Geometry>,
    /// The contact began or ended since the last frame.
    went_down: bool,
    released: bool,
}

/// Incremental reader: feed `getevent -lt` lines, collect samples as frames close.
pub struct Reader {
    geometry: Geometry,
    slots: BTreeMap<u32, Slot>,
    current: u32,
    t_ms: u64,
}

impl Reader {
    pub fn new(geometry: Geometry) -> Self {
        Reader { geometry, slots: BTreeMap::new(), current: 0, t_ms: 0 }
    }

    /// Changes the geometry for contacts that go down after this call (a rotation).
    pub fn set_geometry(&mut self, geometry: Geometry) {
        self.geometry = geometry;
    }

    /// Feeds one line; returns the samples of the frame it closes (empty for any other line).
    /// Lines that aren't `[ stamp] TYPE CODE VALUE` (headers, blanks) are ignored.
    pub fn feed_line(&mut self, line: &str) -> Vec<Sample> {
        let Some((t_ms, ty, code, value)) = parse_line(line) else { return Vec::new() };
        self.t_ms = t_ms;
        match ty {
            "EV_ABS" => self.abs(code, value),
            "EV_SYN" if code == "SYN_REPORT" && value == "00000000" => return self.frame(),
            _ => {}
        }
        Vec::new()
    }

    fn abs(&mut self, code: &str, value: &str) {
        let Ok(v) = u32::from_str_radix(value, 16) else { return };
        match code {
            "ABS_MT_SLOT" => self.current = v,
            "ABS_MT_TRACKING_ID" => {
                let geometry = self.geometry;
                let slot = self.slots.entry(self.current).or_default();
                if v == u32::MAX {
                    if slot.tracking.take().is_some() {
                        slot.released = true;
                    }
                } else if slot.tracking != Some(v) {
                    if slot.tracking.is_some() {
                        // A new id written into a live slot with no -1 between: the old contact
                        // ended there.
                        slot.released = true;
                    }
                    slot.tracking = Some(v);
                    slot.went_down = true;
                    slot.geometry = Some(geometry);
                }
            }
            "ABS_MT_POSITION_X" => self.slots.entry(self.current).or_default().x = Some(i64::from(v as i32)),
            "ABS_MT_POSITION_Y" => self.slots.entry(self.current).or_default().y = Some(i64::from(v as i32)),
            _ => {}
        }
    }

    fn frame(&mut self) -> Vec<Sample> {
        let mut out = Vec::new();
        let t_ms = self.t_ms;
        for (&pointer, slot) in &mut self.slots {
            let (x, y) = match (slot.x, slot.y, slot.geometry) {
                (Some(x), Some(y), Some(g)) => g.to_screen(x, y),
                _ => (f64::NAN, f64::NAN),
            };
            if slot.released {
                out.push(Sample { t_ms, pointer, phase: Phase::Up, x, y });
                slot.released = false;
            }
            if slot.tracking.is_some() {
                let phase = if slot.went_down { Phase::Down } else { Phase::Move };
                out.push(Sample { t_ms, pointer, phase, x, y });
                slot.went_down = false;
            }
        }
        out
    }
}

/// Reads a whole capture (`#` header lines and all) with a fixed geometry.
pub fn read(text: &str, geometry: Geometry) -> Vec<Sample> {
    let mut reader = Reader::new(geometry);
    text.lines().flat_map(|l| reader.feed_line(l)).collect()
}

/// `[ 78826.389007] EV_ABS    ABS_MT_POSITION_X    000001a4`: the stamp in milliseconds and the
/// three fields.
fn parse_line(line: &str) -> Option<(u64, &str, &str, &str)> {
    let rest = line.strip_prefix('[')?;
    let (stamp, rest) = rest.split_once(']')?;
    let secs: f64 = stamp.trim().parse().ok()?;
    let mut fields = rest.split_whitespace();
    let (ty, code, value) = (fields.next()?, fields.next()?, fields.next()?);
    if fields.next().is_some() || !secs.is_finite() || secs < 0.0 {
        return None;
    }
    Some(((secs * 1000.0).round() as u64, ty, code, value))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gesture_classify::{Kind, Thresholds, classify};

    const PORTRAIT: Geometry = Geometry { x_range: (0, 32767), y_range: (0, 32767), width: 1080, height: 2400, rotation: 0 };
    const ROT90: Geometry = Geometry { rotation: 1, ..PORTRAIT };

    // Literal paths: ci-scope reads an include_str! to scope CI, and it can't follow a macro.
    const TAP: &str = include_str!("../testdata/getevent/getevent-lt-tap-portrait-emulator-5600.txt");
    const SWIPE: &str = include_str!("../testdata/getevent/getevent-lt-swipe-portrait-emulator-5600.txt");
    const TAP_ROT: &str = include_str!("../testdata/getevent/getevent-lt-tap-landscape-rot90-emulator-5600.txt");
    const SWIPE_ROT: &str = include_str!("../testdata/getevent/getevent-lt-swipe-landscape-rot90-emulator-5600.txt");
    const TAP_ALL: &str = include_str!("../testdata/getevent/getevent-lt-tap-portrait-all-axes-emulator-5600.txt");
    const SWIPE_ALL: &str = include_str!("../testdata/getevent/getevent-lt-swipe-portrait-all-axes-emulator-5600.txt");
    const TAP_ROT_ALL: &str = include_str!("../testdata/getevent/getevent-lt-tap-landscape-rot90-all-axes-emulator-5600.txt");
    const SWIPE_ROT_ALL: &str = include_str!("../testdata/getevent/getevent-lt-swipe-landscape-rot90-all-axes-emulator-5600.txt");
    const REPEATED: &str = include_str!("../testdata/getevent/repeated-axes-no-position-api36.txt");
    const SAME_COORD: &str = include_str!("../testdata/getevent/same-coordinate-taps-api36.txt");

    fn near(actual: f64, expected: f64) {
        assert!((actual - expected).abs() <= 1.0, "{actual} is not within 1 px of {expected}");
    }

    fn phases(samples: &[Sample]) -> Vec<Phase> {
        samples.iter().map(|s| s.phase).collect()
    }

    /// Reads captures in order through one reader, as one recording session.
    fn session(parts: &[(&str, Geometry)]) -> Vec<Sample> {
        let mut reader = Reader::new(PORTRAIT);
        let mut out = Vec::new();
        let mut shift = 0;
        for (text, g) in parts {
            // The captures come from different boots; place each after the last, as one stream.
            reader.set_geometry(*g);
            let mut part: Vec<Sample> = text.lines().flat_map(|l| reader.feed_line(l)).collect();
            let first = part.first().map_or(0, |s| s.t_ms);
            for s in &mut part {
                s.t_ms = s.t_ms - first + shift;
            }
            shift = part.last().map_or(shift, |s| s.t_ms) + 5_000;
            out.extend(part);
        }
        out
    }

    fn gestures(samples: &[Sample]) -> Vec<crate::gesture_classify::Gesture> {
        classify(samples, &Thresholds::default())
    }

    #[test]
    fn a_contact_starts_and_ends_on_the_tracking_id_without_btn_touch() {
        for text in [TAP, SWIPE, TAP_ROT, SWIPE_ROT, TAP_ALL, SWIPE_ALL] {
            assert!(!text.lines().filter(|l| l.starts_with('[')).any(|l| l.contains("EV_KEY")));
            let samples = read(text, PORTRAIT);
            assert_eq!(samples.first().map(|s| s.phase), Some(Phase::Down));
            assert_eq!(samples.last().map(|s| s.phase), Some(Phase::Up));
            assert_eq!(samples.iter().filter(|s| s.phase == Phase::Down).count(), 1);
            assert_eq!(samples.iter().filter(|s| s.phase == Phase::Up).count(), 1);
            assert!(samples.iter().all(|s| s.pointer == 0));
        }
    }

    #[test]
    fn a_stream_that_never_saw_x_has_no_coordinates() {
        // The captures without all-axes carry no POSITION_X on any event: X stays unknown.
        for (text, g) in [(TAP, PORTRAIT), (SWIPE, PORTRAIT), (TAP_ROT, ROT90), (SWIPE_ROT, ROT90)] {
            let samples = read(text, g);
            assert!(!samples.is_empty());
            assert!(samples.iter().all(|s| s.x.is_nan() && s.y.is_nan()));
            assert!(gestures(&samples).is_empty());
        }
        // The all-axes portrait tap reports X but not Y.
        assert!(read(TAP_ALL, PORTRAIT).iter().all(|s| s.x.is_nan()));
    }

    #[test]
    fn all_axes_swipe_maps_to_pixels() {
        let g = gestures(&read(SWIPE_ALL, PORTRAIT));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].kind, Kind::Drag, "600 px over a second is too slow at release for a swipe");
        near(g[0].from.0, 700.0);
        near(g[0].from.1, 1600.0);
        near(g[0].to.0, 700.0);
        near(g[0].to.1, 1000.0);
    }

    #[test]
    fn a_rotated_swipe_maps_with_the_rotated_geometry() {
        let g = gestures(&read(SWIPE_ROT_ALL, ROT90));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].kind, Kind::Drag);
        near(g[0].from.0, 1600.0);
        near(g[0].from.1, 380.0);
        near(g[0].to.0, 1000.0);
        near(g[0].to.1, 380.0);
    }

    #[test]
    fn a_session_maps_each_contact_with_the_geometry_at_its_down() {
        let samples = session(&[(TAP_ALL, PORTRAIT), (SWIPE_ALL, PORTRAIT), (TAP_ROT_ALL, ROT90), (SWIPE_ROT_ALL, ROT90)]);
        let g = gestures(&samples);
        let kinds: Vec<_> = g.iter().map(|g| g.kind).collect();
        // The first tap has no Y (the kernel dropped a repeat) and so is dropped; the rest classify.
        assert_eq!(kinds, [Kind::Drag, Kind::Tap, Kind::Drag]);
        near(g[0].from.1, 1600.0);
        near(g[1].from.0, 900.0);
        near(g[1].from.1, 780.0);
        near(g[2].from.0, 1600.0);
        near(g[2].from.1, 380.0);
    }

    #[test]
    fn a_dropped_x_contact_reuses_its_slots_x() {
        // tap-all supplies X (0x238d) and leaves Y unknown; the dropped-X tap supplies Y (0x2555).
        let g = gestures(&session(&[(TAP_ALL, PORTRAIT), (TAP, PORTRAIT)]));
        assert_eq!(g.len(), 1);
        assert_eq!(g[0].kind, Kind::Tap);
        near(g[0].from.0, 300.0);
        near(g[0].from.1, 700.0);
        // After an all-axes swipe it keeps the swipe's X and classifies as an upward swipe.
        let g = gestures(&session(&[(SWIPE_ALL, PORTRAIT), (SWIPE, PORTRAIT)]));
        assert_eq!(g.len(), 2);
        assert_eq!(g[1].kind, Kind::Drag);
        near(g[1].from.0, 700.0);
        near(g[1].from.1, 1500.0);
        near(g[1].to.1, 900.0);
        // And after a rotated one maps through the rotated geometry: raw X 0x52f5 is y 380.
        let g = gestures(&session(&[(SWIPE_ROT_ALL, ROT90), (TAP_ROT, ROT90)]));
        assert_eq!(g.last().map(|g| g.kind), Some(Kind::Tap));
        near(g[1].from.0, 700.0);
        near(g[1].from.1, 380.0);
    }

    #[test]
    fn a_contact_with_no_position_lines_keeps_its_slots_coordinates() {
        let samples = read(SAME_COORD, PORTRAIT);
        assert_eq!(phases(&samples), [Phase::Down, Phase::Up, Phase::Down, Phase::Up], "one down and one up per tap");
        // Raw (0x6ccc, 0x3f25) = (27852, 16165) on both taps, though the second has no POSITION.
        let want = PORTRAIT.to_screen(27852, 16165);
        for s in &samples {
            assert_eq!((s.x, s.y), want);
        }
        assert_eq!(samples[0].t_ms, 808_395);
        assert_eq!(samples[2].t_ms, 811_064);
        let g = gestures(&samples);
        assert_eq!(g.len(), 2);
        assert!(g.iter().all(|g| g.kind == Kind::Tap));
    }

    #[test]
    fn a_capture_of_repeated_axes_has_no_position_to_keep() {
        // Both taps repeat a pre-recording position, so a fresh reader cannot place them.
        let samples = read(REPEATED, PORTRAIT);
        assert_eq!(phases(&samples), [Phase::Down, Phase::Up, Phase::Down, Phase::Up]);
        assert!(samples.iter().all(|s| s.x.is_nan() && s.y.is_nan()));
        // A reader that saw the position first (the node's pre-recording state) keeps it.
        let seed = "[ 1.0] EV_ABS ABS_MT_POSITION_X 00002454\n[ 1.0] EV_ABS ABS_MT_POSITION_Y 00005820\n";
        let samples = read(&format!("{seed}{REPEATED}"), PORTRAIT);
        let want = PORTRAIT.to_screen(9300, 22560);
        assert!(samples.iter().all(|s| (s.x, s.y) == want));
        assert_eq!(gestures(&samples).len(), 2);
    }

    #[test]
    fn two_slots_are_two_pointers_and_a_replaced_id_ends_the_old_contact() {
        let text = "\
[ 1.000] EV_ABS ABS_MT_SLOT 00000000
[ 1.000] EV_ABS ABS_MT_TRACKING_ID 00000001
[ 1.000] EV_ABS ABS_MT_POSITION_X 00000000
[ 1.000] EV_ABS ABS_MT_POSITION_Y 00000000
[ 1.000] EV_ABS ABS_MT_SLOT 00000001
[ 1.000] EV_ABS ABS_MT_TRACKING_ID 00000002
[ 1.000] EV_ABS ABS_MT_POSITION_X 00007fff
[ 1.000] EV_ABS ABS_MT_POSITION_Y 00007fff
[ 1.000] EV_SYN SYN_REPORT 00000000
[ 1.100] EV_ABS ABS_MT_SLOT 00000000
[ 1.100] EV_ABS ABS_MT_TRACKING_ID 00000003
[ 1.100] EV_SYN SYN_REPORT 00000000
";
        let s = read(text, PORTRAIT);
        let pairs: Vec<_> = s.iter().map(|s| (s.t_ms, s.pointer, s.phase)).collect();
        assert_eq!(
            pairs,
            [(1000, 0, Phase::Down), (1000, 1, Phase::Down), (1100, 0, Phase::Up), (1100, 0, Phase::Down), (1100, 1, Phase::Move),]
        );
        assert_eq!((s[0].x, s[0].y), (0.0, 0.0));
        assert_eq!((s[1].x, s[1].y), (1079.0, 2399.0), "the axis maximum lands on size - 1");
    }

    #[test]
    fn rotations_follow_androids_touch_mapping() {
        let g = |rotation| Geometry { rotation, ..PORTRAIT }.to_screen(8192, 16384);
        assert_eq!(g(0), (270.0, 1200.0));
        assert_eq!(g(1), (1200.0, 810.0));
        assert_eq!(g(2), (810.0, 1200.0));
        assert_eq!(g(3), (1200.0, 270.0));
        assert_eq!(g(4), g(0));
        // A nonzero axis minimum is subtracted.
        let off = Geometry { x_range: (100, 1123), y_range: (0, 1023), width: 1024, height: 1024, rotation: 0 };
        assert_eq!(off.to_screen(100, 0), (0.0, 0.0));
    }

    #[test]
    fn other_lines_and_syn_values_are_ignored() {
        let mut r = Reader::new(PORTRAIT);
        for line in [
            "",
            "# header",
            "[ x] EV_SYN SYN_REPORT 00000000",
            "[ 1.0] EV_SYN SYN_MT_REPORT 00000000",
            "[ 1.0] EV_SYN SYN_REPORT 00000002",
            "[ 1.0] EV_KEY KEY_BACK DOWN",
            "[ 1.0] EV_ABS ABS_MT_TRACKING_ID zz",
        ] {
            assert!(r.feed_line(line).is_empty(), "{line}");
        }
    }
}
