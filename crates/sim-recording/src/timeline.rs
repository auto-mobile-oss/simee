//! The shared cursor of a recording (docs/design/record-playback.md "One shared cursor"): one
//! [`Cursor`] per open recording is the only place a playback time lives. Panes read it, and
//! selecting a row, dragging the timeline or playing moves it.
//!
//! A track's rows are passed as a slice of timestamps in nanoseconds, sorted ascending; a row's
//! `line` is its index in that slice. Rows may share a timestamp (a burst of log lines in one
//! millisecond, a tap's down and up), which is why the cursor also carries an [`Anchor`].
//!
//! [`lanes`] is the timeline's render model: what each lane draws for the span on screen, [`client`] the
//! lanes of the program that drove the device.
//! [`list`] is that as shapes, which the desktop and the web player paint.

pub mod client;
pub mod lanes;
pub mod list;

/// The lanes of a recording's timeline, top to bottom.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Track {
    Video,
    Input,
    Device,
    App,
    Network,
    Logs,
    Signposts,
    Perf,
    Attachments,
    Markers,
    /// A track of the program that drove the device (#6296), by its place in the manifest's
    /// `tracks.client`. Which there are is the recording's: [`lanes::Data::clients`] has them.
    Client(u8),
}

impl Track {
    /// Every track that isn't a client's, in lane order. The clients' lanes come after them.
    pub const ALL: [Track; 10] = [
        Track::Video,
        Track::Input,
        Track::Device,
        Track::App,
        Track::Network,
        Track::Logs,
        Track::Signposts,
        Track::Perf,
        Track::Attachments,
        Track::Markers,
    ];

    /// Its name. All clients' tracks are `client` here: [`lanes::Data::lane_name`] tells them apart.
    pub fn name(self) -> &'static str {
        match self {
            Track::Video => "video",
            Track::Input => "input",
            Track::Device => "device",
            Track::App => "app",
            Track::Network => "network",
            Track::Logs => "logs",
            Track::Signposts => "signposts",
            Track::Perf => "perf",
            Track::Attachments => "attachments",
            Track::Markers => "marker",
            Track::Client(_) => "client",
        }
    }

    /// Its number: the place in [`Track::ALL`], and after those a client's by its own.
    pub fn index(self) -> usize {
        match self {
            Track::Client(i) => Track::ALL.len() + usize::from(i),
            own => Track::ALL.iter().position(|t| *t == own).unwrap_or(0),
        }
    }

    /// The track of [`Track::name`]. A client's name is in its recording: [`lanes::Data::lane_named`].
    pub fn parse(name: &str) -> Option<Track> {
        Track::ALL.into_iter().find(|t| t.name() == name)
    }
}

/// The row the user selected: a track and a line in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Anchor {
    pub track: Track,
    pub line: usize,
}

/// Which way a step goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dir {
    Back,
    Forward,
}

/// The slowest and fastest playback speeds.
pub const MIN_SPEED: f64 = 0.25;
pub const MAX_SPEED: f64 = 4.0;

/// The last row at or before `t`: with several rows at one `t`, the last of them.
pub fn row_at(rows: &[u64], t: u64) -> Option<usize> {
    rows.partition_point(|&r| r <= t).checked_sub(1)
}

/// The time of a row.
pub fn t_of(rows: &[u64], line: usize) -> Option<u64> {
    rows.get(line).copied()
}

/// Up to `n` rows on each side of the playhead: the row at `t` and the `n` before and after it
/// (or, before the first row, the first `n` after `t`).
pub fn window(rows: &[u64], t: u64, n: usize) -> std::ops::Range<usize> {
    let next = rows.partition_point(|&r| r <= t);
    let center = next.saturating_sub(1);
    center.saturating_sub(n)..(center + n + 1).min(rows.len())
}

/// The first row strictly after `t`.
pub fn next_after(rows: &[u64], t: u64) -> Option<usize> {
    let i = rows.partition_point(|&r| r <= t);
    (i < rows.len()).then_some(i)
}

/// The last row strictly before `t`.
pub fn prev_before(rows: &[u64], t: u64) -> Option<usize> {
    rows.partition_point(|&r| r < t).checked_sub(1)
}

/// The playhead of one open recording.
#[derive(Clone, Debug, PartialEq)]
pub struct Cursor {
    pub t_ns: u64,
    pub anchor: Option<Anchor>,
    pub playing: bool,
    pub speed: f64,
    /// The selected range `(start, end)`, `start <= end`.
    pub range: Option<(u64, u64)>,
    /// Play the selected range over and over.
    pub loop_range: bool,
    duration_ns: u64,
}

impl Cursor {
    /// A paused cursor at the start of a recording `duration_ns` long.
    pub fn new(duration_ns: u64) -> Cursor {
        Cursor { t_ns: 0, anchor: None, playing: false, speed: 1.0, range: None, loop_range: false, duration_ns }
    }

    pub fn duration_ns(&self) -> u64 {
        self.duration_ns
    }

    /// The recording is `duration_ns` long now, as one that is still being made is again and again. The playhead, its
    /// anchor and the range stay, as far as they are still in it.
    pub fn set_duration(&mut self, duration_ns: u64) {
        self.duration_ns = duration_ns;
        if self.t_ns > duration_ns {
            self.seek(duration_ns);
        }
        if let Some((a, b)) = self.range {
            self.select_range(a, b);
        }
    }

    /// Move to `t` from the timeline or playback: the anchor is cleared. Clamped to the recording.
    pub fn seek(&mut self, t: u64) {
        self.t_ns = t.min(self.duration_ns);
        self.anchor = None;
    }

    /// Move to a row the user selected: the time follows the row, and the row stays the anchor.
    /// False (and no change) when the row does not exist.
    pub fn seek_row(&mut self, track: Track, rows: &[u64], line: usize) -> bool {
        let Some(t) = t_of(rows, line) else {
            return false;
        };
        self.t_ns = t.min(self.duration_ns);
        self.anchor = Some(Anchor { track, line });
        true
    }

    /// The row a pane of `track` highlights: the anchored row while the cursor is still at its
    /// time, else the last row at or before the cursor.
    pub fn highlighted(&self, track: Track, rows: &[u64]) -> Option<usize> {
        self.highlighted_among(&[track], rows)
    }

    /// [`Cursor::highlighted`] for a pane that lists several tracks' rows in one time-ordered
    /// list (the Events pane: input, device, app and markers): the anchor holds when it is on any
    /// of `tracks`, its line being the row's place in that list.
    pub fn highlighted_among(&self, tracks: &[Track], rows: &[u64]) -> Option<usize> {
        match self.anchor {
            Some(a) if tracks.contains(&a.track) && rows.get(a.line) == Some(&self.t_ns) => Some(a.line),
            _ => row_at(rows, self.t_ns),
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = if speed.is_nan() { 1.0 } else { speed.clamp(MIN_SPEED, MAX_SPEED) };
    }

    /// Select a range (ends in either order, clamped to the recording). An empty range clears it.
    pub fn select_range(&mut self, a: u64, b: u64) {
        let (a, b) = (a.min(b).min(self.duration_ns), a.max(b).min(self.duration_ns));
        self.range = (a < b).then_some((a, b));
        if self.range.is_none() {
            self.loop_range = false;
        }
    }

    /// Start playing; at the end, from the start of the range or of the recording.
    pub fn play(&mut self) {
        if self.t_ns >= self.duration_ns {
            self.t_ns = self.range.map_or(0, |(s, _)| s);
            self.anchor = None;
        }
        self.playing = self.duration_ns > 0;
    }

    pub fn pause(&mut self) {
        self.playing = false;
    }

    pub fn toggle(&mut self) {
        if self.playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Advance by `wall_ns` of wall-clock time while playing. Time moves `speed` times as fast and
    /// clears the anchor; the end of the recording pauses, the end of a looped range wraps to its
    /// start. Returns whether the cursor moved.
    pub fn advance(&mut self, wall_ns: u64) -> bool {
        if !self.playing || wall_ns == 0 {
            return false;
        }
        let step = (wall_ns as f64 * self.speed).round() as u64;
        let mut t = self.t_ns.saturating_add(step);
        if let (true, Some((start, end))) = (self.loop_range, self.range)
            && self.t_ns <= end
            && t >= end
        {
            t = start + (t - start) % (end - start);
        } else if t >= self.duration_ns {
            t = self.duration_ns;
            self.playing = false;
        }
        let moved = t != self.t_ns;
        self.t_ns = t;
        if moved {
            self.anchor = None;
        }
        moved
    }

    /// Step to the previous or next frame (`frames`: the video's frame times). Pauses.
    pub fn step_frame(&mut self, dir: Dir, frames: &[u64]) -> bool {
        self.playing = false;
        let i = match dir {
            Dir::Forward => next_after(frames, self.t_ns),
            Dir::Back => prev_before(frames, self.t_ns),
        };
        match i {
            Some(i) => {
                self.seek(frames[i]);
                true
            }
            None => false,
        }
    }

    /// Step to the previous or next row of the focused track, and anchor it. Pauses. Rows that
    /// share a time are stepped one by one while the anchor is on this track; otherwise the step
    /// goes to the nearest row strictly before or after the cursor's time. Also the jump to a
    /// marker (`Track::Markers`).
    pub fn step_row(&mut self, track: Track, rows: &[u64], dir: Dir) -> bool {
        self.step_among(&[track], |_| track, rows, dir)
    }

    /// [`Cursor::step_row`] over a list of several tracks' rows (see
    /// [`Cursor::highlighted_among`]); `track_of` names each row's track, which the anchor takes.
    pub fn step_among(&mut self, tracks: &[Track], track_of: impl Fn(usize) -> Track, rows: &[u64], dir: Dir) -> bool {
        self.playing = false;
        let line = match self.anchor {
            Some(a) if tracks.contains(&a.track) && rows.get(a.line) == Some(&self.t_ns) => match dir {
                Dir::Forward => (a.line + 1 < rows.len()).then_some(a.line + 1),
                Dir::Back => a.line.checked_sub(1),
            },
            _ => match dir {
                Dir::Forward => next_after(rows, self.t_ns),
                Dir::Back => prev_before(rows, self.t_ns),
            },
        };
        line.is_some_and(|l| self.seek_row(track_of(l), rows, l))
    }
}

/// Whether a pane scrolls with the cursor. Scrolling by hand detaches it (the pane shows a
/// "Follow" chip); the chip, or a seek from the pane itself, attaches it again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Follow {
    attached: bool,
}

impl Default for Follow {
    fn default() -> Follow {
        Follow { attached: true }
    }
}

impl Follow {
    pub fn attached(&self) -> bool {
        self.attached
    }

    pub fn detach(&mut self) {
        self.attached = false;
    }

    pub fn attach(&mut self) {
        self.attached = true;
    }

    /// The row to scroll into view: the highlighted row while attached. A detached pane still
    /// highlights (see [`Cursor::highlighted`]) but never scrolls.
    pub fn scroll_to(&self, cursor: &Cursor, track: Track, rows: &[u64]) -> Option<usize> {
        if self.attached { cursor.highlighted(track, rows) } else { None }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROWS: [u64; 6] = [10, 20, 20, 20, 20, 40];

    fn line_of(c: &Cursor) -> usize {
        c.anchor.map_or(usize::MAX, |a| a.line)
    }

    #[test]
    fn a_new_length_keeps_the_anchor_and_the_range_that_are_in_it() {
        let mut c = Cursor::new(100);
        c.step_row(Track::Input, &ROWS, Dir::Forward);
        c.step_row(Track::Input, &ROWS, Dir::Forward);
        c.step_row(Track::Input, &ROWS, Dir::Forward);
        c.select_range(5, 60);
        (c.loop_range, c.playing) = (true, true);
        let was = c.clone();
        c.set_duration(200);
        assert_eq!((c.duration_ns(), c.t_ns, line_of(&c)), (200, 20, 2));
        assert_eq!((c.range, c.loop_range, c.playing), (was.range, true, true));
        c.set_duration(15);
        assert_eq!((c.t_ns, c.anchor, c.range, c.loop_range), (15, None, Some((5, 15)), true));
        c.set_duration(3);
        assert_eq!((c.t_ns, c.range, c.loop_range), (3, None, false));
    }

    #[test]
    fn track_names_round_trip() {
        for t in Track::ALL {
            assert_eq!(Track::parse(t.name()), Some(t));
        }
        assert_eq!(Track::ALL.map(Track::index), [0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!((Track::Client(2).index(), Track::parse(Track::Client(2).name())), (12, None));
        assert_eq!(Track::parse("nope"), None);
        // Event rows name the track "marker".
        assert_eq!(Track::parse("marker"), Some(Track::Markers));
    }

    #[test]
    fn a_list_of_several_tracks_keeps_its_anchor_on_any_of_them() {
        // The Events pane: a tap and a rotate at 20, a marker at 30.
        let rows = [10, 20, 20, 30];
        let tracks = [Track::Input, Track::Input, Track::Device, Track::Markers];
        let events = [Track::Input, Track::Device, Track::App, Track::Markers];
        let mut c = Cursor::new(100);
        assert!(c.seek_row(Track::Input, &rows, 1));
        assert_eq!(c.highlighted_among(&events, &rows), Some(1), "the first of the two at 20 stays");
        assert_eq!(c.highlighted(Track::Logs, &rows), Some(2), "another track's pane takes the last at 20");
        assert!(c.step_among(&events, |i| tracks[i], &rows, Dir::Forward));
        assert_eq!(c.anchor, Some(Anchor { track: Track::Device, line: 2 }), "the step anchors the row's own track");
        assert!(c.step_among(&events, |i| tracks[i], &rows, Dir::Forward));
        assert_eq!((c.t_ns, c.anchor.map(|a| a.track)), (30, Some(Track::Markers)));
        assert!(!c.step_among(&events, |i| tracks[i], &rows, Dir::Forward), "no row after the last");
        c.seek(15);
        assert_eq!(c.highlighted_among(&events, &rows), Some(0));
        assert!(c.step_among(&events, |i| tracks[i], &rows, Dir::Back));
        assert_eq!(c.t_ns, 10);
    }

    #[test]
    fn row_at_takes_the_last_of_equal_times() {
        assert_eq!(row_at(&ROWS, 9), None);
        assert_eq!(row_at(&ROWS, 10), Some(0));
        assert_eq!(row_at(&ROWS, 19), Some(0));
        assert_eq!(row_at(&ROWS, 20), Some(4));
        assert_eq!(row_at(&ROWS, 99), Some(5));
        assert_eq!(row_at(&[], 5), None);
        assert_eq!(t_of(&ROWS, 5), Some(40));
        assert_eq!(t_of(&ROWS, 6), None);
    }

    #[test]
    fn window_clamps_at_both_ends() {
        assert_eq!(window(&ROWS, 20, 1), 3..6);
        assert_eq!(window(&ROWS, 10, 2), 0..3);
        assert_eq!(window(&ROWS, 5, 2), 0..3);
        assert_eq!(window(&ROWS, 99, 2), 3..6);
        assert_eq!(window(&[], 5, 2), 0..0);
    }

    #[test]
    fn next_and_prev_are_strict() {
        assert_eq!(next_after(&ROWS, 20), Some(5));
        assert_eq!(next_after(&ROWS, 40), None);
        assert_eq!(next_after(&ROWS, 0), Some(0));
        assert_eq!(prev_before(&ROWS, 20), Some(0));
        assert_eq!(prev_before(&ROWS, 10), None);
        assert_eq!(prev_before(&ROWS, 99), Some(5));
    }

    #[test]
    fn seek_clamps_and_clears_the_anchor() {
        let mut c = Cursor::new(100);
        assert!(c.seek_row(Track::Logs, &ROWS, 3));
        assert_eq!(c.anchor, Some(Anchor { track: Track::Logs, line: 3 }));
        c.seek(500);
        assert_eq!((c.t_ns, c.anchor), (100, None));
        assert!(!c.seek_row(Track::Logs, &ROWS, 9));
        assert_eq!(c.t_ns, 100);
    }

    #[test]
    fn anchor_keeps_the_third_of_five_rows_selected() {
        let mut c = Cursor::new(100);
        c.seek_row(Track::Logs, &ROWS, 3);
        assert_eq!(c.t_ns, 20);
        // The logs pane keeps the selected row; another pane follows by time.
        assert_eq!(c.highlighted(Track::Logs, &ROWS), Some(3));
        assert_eq!(c.highlighted(Track::Network, &ROWS), Some(4));
        // Moving off the time drops the claim.
        c.t_ns = 25;
        assert_eq!(c.highlighted(Track::Logs, &ROWS), Some(4));
    }

    #[test]
    fn play_advances_by_speed_and_pauses_at_the_end() {
        let mut c = Cursor::new(100);
        assert!(!c.advance(10), "paused");
        c.play();
        c.set_speed(2.0);
        assert!(c.advance(10));
        assert_eq!(c.t_ns, 20);
        assert!(c.advance(1000));
        assert_eq!((c.t_ns, c.playing), (100, false));
        c.play();
        assert_eq!((c.t_ns, c.playing), (0, true), "play at the end restarts");
    }

    #[test]
    fn playback_clears_the_anchor() {
        let mut c = Cursor::new(100);
        c.seek_row(Track::Logs, &ROWS, 2);
        c.play();
        c.advance(1);
        assert_eq!(c.anchor, None);
    }

    #[test]
    fn speed_is_clamped() {
        let mut c = Cursor::new(100);
        c.set_speed(100.0);
        assert_eq!(c.speed, MAX_SPEED);
        c.set_speed(0.0);
        assert_eq!(c.speed, MIN_SPEED);
        c.set_speed(f64::NAN);
        assert_eq!(c.speed, 1.0);
    }

    #[test]
    fn empty_recording_never_plays() {
        let mut c = Cursor::new(0);
        c.play();
        assert!(!c.playing);
    }

    #[test]
    fn looped_range_wraps() {
        let mut c = Cursor::new(1000);
        c.select_range(300, 200);
        assert_eq!(c.range, Some((200, 300)));
        c.loop_range = true;
        c.seek(290);
        c.play();
        c.advance(25);
        assert_eq!(c.t_ns, 215);
        assert!(c.playing);
        // Without the loop the range does not stop playback.
        c.loop_range = false;
        c.seek(290);
        c.advance(25);
        assert_eq!(c.t_ns, 315);
    }

    #[test]
    fn looped_range_wraps_from_its_end() {
        let mut c = Cursor::new(1000);
        c.select_range(200, 300);
        c.loop_range = true;
        c.seek(300);
        c.playing = true;
        c.advance(25);
        assert_eq!(c.t_ns, 225);
        assert!(c.playing);
    }

    #[test]
    fn empty_range_clears_the_selection_and_loop() {
        let mut c = Cursor::new(100);
        c.select_range(10, 50);
        c.loop_range = true;
        c.select_range(30, 30);
        assert_eq!((c.range, c.loop_range), (None, false));
        c.select_range(10, 500);
        assert_eq!(c.range, Some((10, 100)));
    }

    #[test]
    fn step_frame_pauses_and_stops_at_the_ends() {
        let frames = [0, 33, 66, 100];
        let mut c = Cursor::new(100);
        c.seek(40);
        c.play();
        assert!(c.step_frame(Dir::Forward, &frames));
        assert_eq!((c.t_ns, c.playing), (66, false));
        assert!(c.step_frame(Dir::Back, &frames));
        assert_eq!(c.t_ns, 33);
        c.seek(0);
        assert!(!c.step_frame(Dir::Back, &frames));
        c.seek(100);
        assert!(!c.step_frame(Dir::Forward, &frames));
    }

    #[test]
    fn step_row_walks_equal_times_one_by_one() {
        let mut c = Cursor::new(100);
        c.seek_row(Track::Logs, &ROWS, 0);
        let mut seen = vec![];
        while c.step_row(Track::Logs, &ROWS, Dir::Forward) {
            seen.push(line_of(&c));
        }
        assert_eq!(seen, [1, 2, 3, 4, 5]);
        while c.step_row(Track::Logs, &ROWS, Dir::Back) {}
        assert_eq!((line_of(&c), c.t_ns), (0, 10));
    }

    #[test]
    fn step_row_from_the_timeline_skips_rows_at_the_cursor_time() {
        let mut c = Cursor::new(100);
        c.seek(20);
        assert!(c.step_row(Track::Logs, &ROWS, Dir::Forward));
        assert_eq!(line_of(&c), 5);
        c.seek(20);
        assert!(c.step_row(Track::Logs, &ROWS, Dir::Back));
        assert_eq!(line_of(&c), 0);
    }

    #[test]
    fn step_row_with_another_tracks_anchor_goes_by_time() {
        let mut c = Cursor::new(100);
        c.seek_row(Track::Network, &ROWS, 1);
        assert!(c.step_row(Track::Logs, &ROWS, Dir::Forward));
        assert_eq!(c.anchor, Some(Anchor { track: Track::Logs, line: 5 }));
    }

    #[test]
    fn marker_jump_is_a_row_step() {
        let markers = [30, 70];
        let mut c = Cursor::new(100);
        c.seek(30);
        assert!(c.step_row(Track::Markers, &markers, Dir::Forward));
        assert_eq!(c.t_ns, 70);
        assert!(!c.step_row(Track::Markers, &markers, Dir::Forward));
        assert!(c.step_row(Track::Markers, &markers, Dir::Back));
        assert_eq!(c.t_ns, 30);
    }

    #[test]
    fn follow_scrolls_only_while_attached() {
        let mut c = Cursor::new(100);
        c.seek(20);
        let mut f = Follow::default();
        assert_eq!(f.scroll_to(&c, Track::Logs, &ROWS), Some(4));
        f.detach();
        assert_eq!(f.scroll_to(&c, Track::Logs, &ROWS), None);
        assert_eq!(c.highlighted(Track::Logs, &ROWS), Some(4), "still highlights");
        f.attach();
        assert!(f.attached());
        assert_eq!(f.scroll_to(&c, Track::Logs, &ROWS), Some(4));
    }
}
