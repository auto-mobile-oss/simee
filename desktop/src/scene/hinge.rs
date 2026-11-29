//! The 3D view's hinge (#154): one path for every foldable the view draws (an iPhone Duo, a Pixel
//! Fold, a flip or any AVD whose hinge config says it folds). The body's hinge model is data: its
//! axis, range and pivots (`sim_core::body::HingeAxis`), its panels and which display is on which
//! face (the panel without the cover screen holds still, `super::fixed_panel`), and here its
//! motion [`Profile`] (how a sweep moves, where open rests, how the device takes an angle). Nothing in the path below asks which device it is.
//!
//! - **One target angle.** The slider and the open/closed toggle both set it ([`Track::go`]); the
//!   drawn hinge sweeps to it along the hinge's own rotation, from wherever it is: a sweep from
//!   rest follows the profile's curve for its direction, and a retarget mid-motion (a drag) leaves
//!   at speed, so the hand is followed with no jump and the toggle animates the same way.
//! - **View → device.** The target goes to the device through the API's `fold` method, at most
//!   one call in flight and one every [`SEND_EVERY`] ([`Throttle`]). A device that takes any angle
//!   ([`Sync::Angles`]: simee's emulator) gets them as a drag goes; one that only sweeps to fixed
//!   postures ([`Sync::Postures`]: the iPhone Duo's display tool, which also holds a 10 s testing
//!   lock per sweep) gets the nearest posture when the slider is let go.
//! - **Device → view.** A device that reports its angle moves the drawn hinge to it
//!   ([`follow_angle`]); one that only shows which screen is in use moves it to the end on that
//!   screen's side of its swap boundary ([`follow_screen`]). Neither follows while the view's own
//!   angle is on its way to the device.

use sim_core::body::{Display, HingeAxis};

/// The least time between two angles sent to the device, seconds.
pub const SEND_EVERY: f64 = 0.05;
/// How often the view asks a device that reports its hinge for it, seconds.
pub const POLL_EVERY: f64 = 1.0;
/// After an angle went to the device, how long the device's own reports aren't followed, seconds:
/// a sweep and the swap of screens it ends with (the iPhone Duo's takes up to about 3.5 s).
pub const QUIET_AFTER_SEND: f64 = 4.0;
/// A reported angle this close to the target is the target (degrees).
pub const FOLLOW_SLACK: f32 = 2.0;
/// How long a retarget mid-motion takes to land (a drag's every move), seconds.
pub const RETARGET_SECONDS: f64 = 0.15;
/// A sweep over a short arc takes this share of a full sweep's time at least.
pub const SHORTEST_SHARE: f64 = 0.35;
/// The slider's keyboard step, degrees.
pub const STEP: f32 = 5.0;
/// Posture names by angle (as stock's names): closed below the first, opened around flat
/// (within [`OPENED_SLACK`]), tent past it, flipped (folded back to back) above the last.
pub const CLOSED_BELOW: f32 = 10.0;
pub const OPENED_SLACK: f32 = 10.0;
pub const FLIPPED_ABOVE: f32 = 350.0;

/// How one direction of a sweep moves: how long a full sweep (closed to flat) takes, and its
/// progress over time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sweep {
    pub seconds: f64,
    /// Progress at evenly spaced times strictly between start and end (0 and 1 implied), joined
    /// straight; none is a cubic ease in and out.
    pub progress: Option<&'static [f32]>,
}

impl Sweep {
    /// Progress at time share `t` (0 to 1).
    pub fn at(&self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        let Some(points) = self.progress else {
            return if t < 0.5 { 4.0 * t * t * t } else { 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0 };
        };
        let n = points.len() + 1;
        let x = t * n as f32;
        let i = (x.floor() as usize).min(n - 1);
        let p = |k: usize| {
            if k == 0 {
                0.0
            } else if k >= n {
                1.0
            } else {
                points[k - 1]
            }
        };
        p(i) + (p(i + 1) - p(i)) * (x - i as f32)
    }
}

/// How a device takes the angle the view asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sync {
    /// Any angle, as often as [`SEND_EVERY`]: the API's `fold {angle}`.
    Angles,
    /// Named postures only, by their angle: the nearest goes when a drag ends (`fold {posture}`).
    Postures(&'static [(&'static str, f32)]),
}

/// A body's hinge motion: data, one per kind of hinge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Profile {
    /// Where open rests, degrees: a hand-held device stops a little short of flat.
    pub opened: f32,
    pub open: Sweep,
    pub close: Sweep,
    pub sync: Sync,
    /// The angle the device moves its content between the screens at, when it does so on its own
    /// and shows only which screen is in use (no angle to read).
    pub swap: Option<f32>,
}

/// Any foldable without a profile of its own: a 0.3 s cubic each way, angles as they go.
pub const GENERIC: Profile = Profile {
    opened: HingeAxis::FLAT,
    open: Sweep { seconds: 0.3, progress: None },
    close: Sweep { seconds: 0.3, progress: None },
    sync: Sync::Angles,
    swap: None,
};

/// The iPhone Duo's medium hand open, from the hinge recording its runtime ships
/// (SpringBoardFoundation's `hinge-samples.csv`): progress at t = 0.1 … 0.9, accelerating into a
/// hard stop at flat.
pub const DUO_OPEN: [f32; 9] = [0.08, 0.14, 0.22, 0.28, 0.36, 0.46, 0.55, 0.65, 0.76];
/// Its medium hand close: a fast start easing into closed.
pub const DUO_CLOSE: [f32; 9] = [0.12, 0.26, 0.38, 0.49, 0.59, 0.67, 0.74, 0.82, 0.90];
/// Its postures as the API's `fold` names them (`sim_core::duo`): closed, the book, open.
pub const DUO_POSTURES: [(&str, f32); 3] = [("closed", 0.0), ("half-opened", 100.0), ("opened", 180.0)];

/// The iPhone Duo: about 0.6 s each way on the recorded curves; open rests at 177°; its display tool sweeps to
/// postures, and its content swaps screens at about 85°.
pub const IPHONE_DUO: Profile = Profile {
    opened: 177.0,
    open: Sweep { seconds: 0.6, progress: Some(&DUO_OPEN) },
    close: Sweep { seconds: 0.6, progress: Some(&DUO_CLOSE) },
    sync: Sync::Postures(&DUO_POSTURES),
    swap: Some(85.0),
};

/// The motion profile of the body `id` (`sim_core::body::Body::id`).
pub fn profile(id: &str) -> &'static Profile {
    match id {
        "iPhone-Duo" => &IPHONE_DUO,
        _ => &GENERIC,
    }
}

/// The share of the hinge's travel over which a display turning off fades out.
pub const FADE_SHARE: f32 = 0.15;

/// How lit `display`'s faces are with the hinge at `angle`: both displays are lit anywhere
/// between closed and open; the inner screen fades out over the last [`FADE_SHARE`] of travel
/// into closed (unlit only shut), the cover over the last of travel into open (where it faces
/// away). 0 dark, 1 full.
pub fn face_light(display: Display, angle: f32, range: (f32, f32), opened: f32) -> f32 {
    let fade = (FADE_SHARE * (range.1 - range.0)).max(1e-3);
    match display {
        Display::Outer => ((opened - angle) / fade).clamp(0.0, 1.0),
        _ => ((angle - range.0) / fade).clamp(0.0, 1.0),
    }
}

/// `angle` held to `range`; the range's start for a number that isn't one.
pub fn clamp(angle: f32, (lo, hi): (f32, f32)) -> f32 {
    let hi = hi.max(lo);
    if angle.is_finite() { angle.clamp(lo, hi) } else { lo }
}

/// The posture an angle names, as the slider says it.
pub fn posture(angle: f32) -> &'static str {
    match angle {
        a if a < CLOSED_BELOW => "closed",
        a if a < HingeAxis::FLAT - OPENED_SLACK => "half-opened",
        a if a <= HingeAxis::FLAT + OPENED_SLACK => "opened",
        a if a <= FLIPPED_ABOVE => "tent",
        _ => "flipped",
    }
}

/// The posture of `postures` nearest `angle`.
pub fn nearest(angle: f32, postures: &[(&'static str, f32)]) -> Option<(&'static str, f32)> {
    postures.iter().copied().min_by(|a, b| (a.1 - angle).abs().total_cmp(&(b.1 - angle).abs()))
}

/// Where open rests for `profile` in `range`.
pub fn opened(profile: &Profile, range: (f32, f32)) -> f32 {
    clamp(profile.opened, range)
}

/// Whether a hinge at `angle` reads as shut (what the toggle shows).
pub fn shut(angle: f32, range: (f32, f32)) -> bool {
    angle <= range.0 + CLOSED_BELOW / 2.0
}

/// Where the open/closed toggle sends a hinge whose target is `target`: shut when it is open at
/// all, else open where open rests.
pub fn toggled(target: f32, range: (f32, f32), profile: &Profile) -> f32 {
    if shut(target, range) { opened(profile, range) } else { range.0 }
}

/// Where the drawn hinge goes when the device reports `reported`: there, held to the range, when
/// it is farther than [`FOLLOW_SLACK`] from the target.
pub fn follow_angle(target: f32, reported: f32, range: (f32, f32)) -> Option<f32> {
    let reported = clamp(reported, range);
    ((reported - target).abs() > FOLLOW_SLACK).then_some(reported)
}

/// Where the drawn hinge goes when a device that swaps its content between screens at `swap`
/// shows `shown` while the target rests on the other screen's side: closed for the outer screen,
/// open (where it rests) for the inner one. Any other display says nothing.
pub fn follow_screen(target: f32, shown: Display, swap: f32, range: (f32, f32), profile: &Profile) -> Option<f32> {
    match shown {
        Display::Outer if target >= swap => Some(range.0),
        Display::Inner if target < swap => Some(opened(profile, range)),
        _ => None,
    }
}

/// The slider's angle at a pointer `x` points across a track `w` wide.
pub fn angle_at(x: f32, w: f32, range: (f32, f32)) -> f32 {
    let t = if w > 0.0 && x.is_finite() { (x / w).clamp(0.0, 1.0) } else { 0.0 };
    clamp(range.0 + t * (range.1 - range.0), range)
}

/// How far along the track `angle` is, 0 to 1.
pub fn fraction(angle: f32, range: (f32, f32)) -> f32 {
    let span = range.1 - range.0;
    if span > 0.0 { ((clamp(angle, range) - range.0) / span).clamp(0.0, 1.0) } else { 0.0 }
}

/// How a motion's progress follows time.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Shape {
    Sweep(Sweep),
    /// Fast out, slow in: a retarget leaves at once instead of pausing.
    OutCubic,
}

/// One device's drawn hinge: its target and the motion toward it.
#[derive(Clone, Debug, PartialEq)]
pub struct Track {
    /// The device it is the hinge of (UDID or AVD name).
    pub device: String,
    pub range: (f32, f32),
    pub profile: &'static Profile,
    from: f32,
    to: f32,
    start: f64,
    seconds: f64,
    shape: Shape,
    /// The slider is held.
    pub dragging: bool,
}

impl Track {
    /// Resting at `angle`.
    pub fn new(device: &str, range: (f32, f32), profile: &'static Profile, angle: f32) -> Track {
        let at = clamp(angle, range);
        Track {
            device: device.to_owned(),
            range,
            profile,
            from: at,
            to: at,
            start: 0.0,
            seconds: 0.0,
            shape: Shape::OutCubic,
            dragging: false,
        }
    }

    /// The drawn angle at clock `now`.
    pub fn at(&self, now: f64) -> f32 {
        if self.seconds <= 0.0 || now >= self.start + self.seconds {
            return self.to;
        }
        let t = (((now - self.start) / self.seconds) as f32).max(0.0);
        let p = match self.shape {
            Shape::Sweep(s) => s.at(t),
            Shape::OutCubic => 1.0 - (1.0 - t).powi(3),
        };
        self.from + (self.to - self.from) * p
    }

    /// Where it is going.
    pub fn target(&self) -> f32 {
        self.to
    }

    pub fn moving(&self, now: f64) -> bool {
        self.seconds > 0.0 && now < self.start + self.seconds
    }

    /// How long the motion under way takes, seconds.
    pub fn seconds(&self) -> f64 {
        self.seconds
    }

    /// Sets off toward `angle` (held to the range) at `now`, from wherever it is: the one way the
    /// slider, the toggle and the device move it. From rest it sweeps on the profile's curve for
    /// its direction (a short arc in a share of the time); mid-motion it retargets at speed.
    /// Returns the target, or `None` when it already was that.
    pub fn go(&mut self, angle: f32, now: f64) -> Option<f32> {
        let to = clamp(angle, self.range);
        if (to - self.to).abs() < 1e-3 {
            return None;
        }
        let from = self.at(now);
        let (seconds, shape) = if self.moving(now) {
            (RETARGET_SECONDS, Shape::OutCubic)
        } else {
            let sweep = if to > from { self.profile.open } else { self.profile.close };
            let share = f64::from((to - from).abs() / HingeAxis::FLAT).clamp(SHORTEST_SHARE, 1.0);
            (sweep.seconds * share, Shape::Sweep(sweep))
        };
        *self = Track { from, to, start: now, seconds, shape, ..self.clone() };
        Some(to)
    }
}

/// The angles on their way to the device: the latest wanted, at most one call in flight, calls
/// at least [`SEND_EVERY`] apart. Nothing wanted is ever dropped but for a newer angle.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Throttle {
    pending: Option<f32>,
    /// The last angle sent and when.
    sent: Option<(f32, f64)>,
    in_flight: bool,
}

impl Throttle {
    /// The device should get `angle` (replacing one not sent yet).
    pub fn want(&mut self, angle: f32) {
        self.pending = Some(angle);
    }

    /// The angle to send at `now`, if one is due: then it is in flight until [`Throttle::done`].
    pub fn take(&mut self, now: f64) -> Option<f32> {
        if self.in_flight {
            return None;
        }
        let angle = self.pending?;
        if let Some((last, at)) = self.sent {
            if (angle - last).abs() < 1e-3 {
                self.pending = None;
                return None;
            }
            if now - at < SEND_EVERY {
                return None;
            }
        }
        self.pending = None;
        self.sent = Some((angle, now));
        self.in_flight = true;
        Some(angle)
    }

    /// `angle` went to the device another way at `now` (a toolbar posture): the device's reports
    /// wait as for an angle sent here, and nothing wanted before it goes after it.
    pub fn note(&mut self, angle: f32, now: f64) {
        self.pending = None;
        self.sent = Some((angle, now));
    }

    /// The call in flight returned.
    pub fn done(&mut self) {
        self.in_flight = false;
    }

    /// How long until a wanted angle may go, when one waits on the clock alone.
    pub fn wake_in(&self, now: f64) -> Option<f64> {
        if self.in_flight || self.pending.is_none() {
            return None;
        }
        Some(self.sent.map_or(0.0, |(_, at)| (at + SEND_EVERY - now).max(0.0)))
    }

    /// The view's own angle is still on its way to the device (wanted, in flight, or sent less
    /// than [`QUIET_AFTER_SEND`] ago): the device's reports aren't followed.
    pub fn busy(&self, now: f64) -> bool {
        self.in_flight || self.pending.is_some() || self.sent.is_some_and(|(_, at)| now - at < QUIET_AFTER_SEND)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOOK: (f32, f32) = (0.0, 180.0);
    const DUAL: (f32, f32) = (0.0, 360.0);

    #[test]
    fn angles_are_held_to_the_hinge_range() {
        assert_eq!(clamp(-20.0, BOOK), 0.0);
        assert_eq!(clamp(270.0, BOOK), 180.0);
        assert_eq!(clamp(270.0, DUAL), 270.0);
        assert_eq!(clamp(f32::NAN, BOOK), 0.0);
        assert_eq!(clamp(50.0, (30.0, 10.0)), 30.0, "a backwards range is its start");
    }

    #[test]
    fn postures_are_named_by_angle_and_the_nearest_one_found() {
        let names: Vec<_> = [0.0, 9.0, 100.0, 175.0, 180.0, 185.0, 270.0, 355.0, 360.0].into_iter().map(posture).collect();
        assert_eq!(names, ["closed", "closed", "half-opened", "opened", "opened", "opened", "tent", "flipped", "flipped"]);
        assert_eq!(nearest(30.0, &DUO_POSTURES), Some(("closed", 0.0)));
        assert_eq!(nearest(60.0, &DUO_POSTURES), Some(("half-opened", 100.0)));
        assert_eq!(nearest(150.0, &DUO_POSTURES), Some(("opened", 180.0)));
        assert_eq!(nearest(150.0, &[]), None);
    }

    #[test]
    fn profiles_are_data_by_body() {
        assert_eq!(profile("iPhone-Duo"), &IPHONE_DUO);
        assert_eq!(profile("pixel_fold"), &GENERIC);
        assert_eq!(profile("anything"), &GENERIC);
        // Every curve starts at 0, ends at 1 and never goes back.
        for sweep in [GENERIC.open, GENERIC.close, IPHONE_DUO.open, IPHONE_DUO.close] {
            assert_eq!((sweep.at(0.0), sweep.at(1.0)), (0.0, 1.0));
            let mut last = 0.0;
            for i in 1..=100 {
                let p = sweep.at(i as f32 / 100.0);
                assert!(p >= last, "{sweep:?} at {i}");
                last = p;
            }
        }
        // The recorded open accelerates into flat; the close starts fast and eases into closed.
        assert!((IPHONE_DUO.open.at(0.5) - 0.36).abs() < 1e-6 && (IPHONE_DUO.close.at(0.5) - 0.59).abs() < 1e-6);
        assert!(IPHONE_DUO.open.at(1.0) - IPHONE_DUO.open.at(0.9) > IPHONE_DUO.open.at(0.1), "fastest at the end");
        assert!(IPHONE_DUO.close.at(0.1) > IPHONE_DUO.close.at(1.0) - IPHONE_DUO.close.at(0.9), "fastest at the start");
    }

    #[test]
    fn the_toggle_shuts_an_open_hinge_and_opens_a_shut_one_where_open_rests() {
        assert_eq!(toggled(180.0, BOOK, &GENERIC), 0.0);
        assert_eq!(toggled(100.0, BOOK, &GENERIC), 0.0, "half open is open");
        assert_eq!(toggled(300.0, DUAL, &GENERIC), 0.0, "a tent is open");
        assert_eq!(toggled(0.0, BOOK, &GENERIC), 180.0);
        assert_eq!(toggled(0.0, DUAL, &GENERIC), 180.0, "open is flat, not folded back");
        assert_eq!(toggled(0.0, BOOK, &IPHONE_DUO), 177.0, "a little short of flat");
        assert_eq!(toggled(0.0, (0.0, 120.0), &GENERIC), 120.0, "as far as a short range goes");
        assert!(shut(0.0, BOOK) && shut(4.0, BOOK) && !shut(30.0, BOOK));
    }

    #[test]
    fn the_slider_maps_its_track_onto_the_range_both_ways() {
        assert_eq!(angle_at(0.0, 200.0, BOOK), 0.0);
        assert_eq!(angle_at(100.0, 200.0, BOOK), 90.0);
        assert_eq!(angle_at(500.0, 200.0, DUAL), 360.0, "past the end is the end");
        assert_eq!(angle_at(-5.0, 200.0, DUAL), 0.0);
        assert_eq!(angle_at(10.0, 0.0, BOOK), 0.0, "an unlaid track");
        assert_eq!(fraction(90.0, BOOK), 0.5);
        assert_eq!(fraction(90.0, DUAL), 0.25);
        assert_eq!(fraction(400.0, DUAL), 1.0);
    }

    #[test]
    fn a_sweep_follows_its_directions_curve_and_a_retarget_never_jumps() {
        for profile in [&GENERIC, &IPHONE_DUO] {
            let mut t = Track::new("d", BOOK, profile, 180.0);
            assert_eq!((t.at(0.0), t.moving(0.0)), (180.0, false));
            assert_eq!(t.go(0.0, 1.0), Some(0.0));
            assert_eq!(t.seconds(), profile.close.seconds, "a full sweep takes the profile's time");
            assert_eq!(t.at(1.0), 180.0, "it sets off from where it was");
            let half = t.at(1.0 + t.seconds() / 2.0);
            assert!((half - 180.0 * (1.0 - profile.close.at(0.5))).abs() < 0.5, "{half}");
            // A drag retargets it mid-way: no jump, and it keeps moving the same way at once.
            let now = 1.0 + t.seconds() / 4.0;
            let before = t.at(now);
            t.go(60.0, now);
            assert_eq!(t.at(now), before, "no jump");
            assert!(t.at(now + 0.02) < before, "leaves at speed");
            assert_eq!(t.at(now + RETARGET_SECONDS), 60.0);
            assert!(!t.moving(now + RETARGET_SECONDS));
            assert_eq!(t.go(60.0, 5.0), None, "already there");
            // Open from rest: the open curve, a short arc in a share of the time.
            t.go(80.0, 5.0);
            assert!((t.seconds() - profile.open.seconds * SHORTEST_SHARE).abs() < 1e-9);
            assert_eq!(t.go(500.0, 9.0), Some(180.0), "held to the range");
        }
    }

    #[test]
    fn one_call_in_flight_at_most_one_per_interval_and_the_last_angle_lands() {
        let mut th = Throttle::default();
        assert_eq!(th.take(0.0), None, "nothing wanted");
        th.want(170.0);
        assert_eq!(th.take(0.0), Some(170.0));
        // A drag goes on while the call is out: only the newest waits.
        th.want(160.0);
        th.want(150.0);
        assert_eq!(th.take(0.01), None, "one in flight");
        assert_eq!(th.wake_in(0.01), None, "the reply wakes it, not the clock");
        th.done();
        assert_eq!(th.take(0.02), None, "too soon after the last");
        assert!((th.wake_in(0.02).unwrap() - 0.03).abs() < 1e-9);
        assert_eq!(th.take(0.05), Some(150.0), "the newest, never the stale one");
        th.done();
        // The same angle again isn't sent twice.
        th.want(150.0);
        assert_eq!(th.take(1.0), None);
        assert!(th.busy(1.0), "just sent: the device's reports wait");
        assert!(!th.busy(0.05 + QUIET_AFTER_SEND + 0.01));
        th.note(0.0, 20.0);
        assert!(th.busy(20.5), "a toolbar posture quiets reports too");
    }

    #[test]
    fn a_reported_angle_moves_the_hinge_only_when_it_differs() {
        assert_eq!(follow_angle(180.0, 179.0, BOOK), None);
        assert_eq!(follow_angle(180.0, 90.0, BOOK), Some(90.0));
        assert_eq!(follow_angle(180.0, 300.0, BOOK), None, "held to the range first: 180");
        assert_eq!(follow_angle(180.0, 300.0, DUAL), Some(300.0));
    }

    #[test]
    fn both_displays_are_lit_between_closed_and_open_and_fade_at_the_ends() {
        let light = |d, a| face_light(d, a, BOOK, 177.0);
        for a in [17.0, 45.0, 90.0, 150.0] {
            assert!(light(Display::Outer, a) > 0.5 && light(Display::Inner, a) > 0.5, "{a}");
        }
        assert_eq!((light(Display::Inner, 0.0), light(Display::Outer, 0.0)), (0.0, 1.0), "shut: the inner faces are dark");
        assert_eq!((light(Display::Inner, 177.0), light(Display::Outer, 177.0)), (1.0, 0.0), "open: the cover is dark");
        assert!((light(Display::Inner, 13.5) - 0.5).abs() < 1e-6, "halfway through the last 15%");
        assert!(light(Display::Outer, 170.0) > 0.0 && light(Display::Outer, 170.0) < 1.0, "fading, not cut");
    }

    #[test]
    fn the_screen_in_use_moves_the_hinge_to_its_side_of_the_swap() {
        let follow = |target, shown| follow_screen(target, shown, 85.0, BOOK, &IPHONE_DUO);
        assert_eq!(follow(177.0, Display::Inner), None);
        assert_eq!(follow(100.0, Display::Inner), None, "the book posture shows the inner screen");
        assert_eq!(follow(30.0, Display::Outer), None, "a little open still shows the outer one");
        assert_eq!(follow(177.0, Display::Outer), Some(0.0), "folded elsewhere (the API, a script)");
        assert_eq!(follow(0.0, Display::Inner), Some(177.0), "unfolded elsewhere: where open rests");
        assert_eq!(follow(0.0, Display::Main), None);
    }
}
