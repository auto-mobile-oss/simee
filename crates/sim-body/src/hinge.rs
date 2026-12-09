//! A foldable's hinge as a view draws and drives it (#154): one path for every foldable (an iPhone
//! Duo, a Pixel Fold, a flip or any AVD whose hinge config says it folds). The body's hinge model
//! is data: its axis, range and pivots ([`crate::body::HingeAxis`]), its panels and which display
//! is on which face, and here its motion [`Profile`] (how a sweep moves, where open rests, how the
//! device takes an angle). Nothing below asks which device it is. Pure logic: the desktop's 3D
//! view wires it to its slider, its toggle, the API's `fold` and the device's reports.
//!
//! - **One target angle.** The slider and the open/closed toggle both set it ([`Track::go`]); the
//!   drawn hinge sweeps to it along the hinge's own rotation, from wherever it is: a sweep from
//!   rest follows the profile's curve for its direction, and a retarget mid-motion (a drag) leaves
//!   at speed, so the hand is followed with no jump and the toggle animates the same way.
//! - **View → device.** The target goes to the device through the API's `fold` method, at most
//!   one call in flight and one every [`SEND_EVERY`] ([`Throttle`]); a failed call is tried once
//!   more before its error shows. A device that takes any angle ([`Sync::Angles`]: simee's
//!   emulator, and the iPhone Duo on a runtime its continuous hinge is verified on, through
//!   `fold {angle, continuous}`) gets them as a drag goes; one that only sweeps to fixed postures
//!   ([`Sync::Postures`]: the iPhone Duo's display tool on any other runtime, which also holds a
//!   10 s testing lock per sweep) gets the nearest posture when the slider is let go, or once keyboard steps settle
//!   ([`STEP_SETTLE`]), and the drawn hinge sweeps to that posture's angle ([`resting`]): the
//!   drawn angle and the device's always agree.
//! - **Device → view.** A device that reports its angle moves the drawn hinge to it
//!   ([`follow_angle`]); one that only shows which screen is in use moves it to the end on that
//!   screen's side of its swap boundary ([`follow_screen`]). Neither follows while the view's own
//!   angle is on its way to the device. A device is asked for its angle ([`Poller`]) only while
//!   someone watches (the view shown, its window focused), or after an angle went to it until its
//!   reports settle.

use crate::body::{Display, HingeAxis, Role};

/// The least time between two angles sent to the device, seconds.
pub const SEND_EVERY: f64 = 0.05;
/// How often the view asks a device that reports its hinge for it while someone watches, seconds.
pub const POLL_EVERY: f64 = 1.0;
/// How often it asks after an angle went to the device, until two reports agree, seconds.
pub const SETTLE_POLL_EVERY: f64 = 0.5;
/// The most asks after an angle went out, when the reports never agree.
pub const SETTLE_POLLS: u32 = 10;
/// How long keyboard steps on a posture device wait for the next before the posture goes, seconds.
pub const STEP_SETTLE: f64 = 0.4;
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
/// Its postures as the API's `fold` names them ([`sim_core::duo`]), at the angles the view draws them
/// at: closed, the book, and open where open rests ([`IPHONE_DUO`]'s `opened`).
pub const DUO_POSTURES: [(&str, f32); 3] = [("closed", 0.0), ("half-opened", sim_core::duo::BOOK as f32), ("opened", 177.0)];

/// The iPhone Duo: about 0.6 s each way on the recorded curves; open rests at 177°; it takes any
/// angle as a drag goes (`fold {angle, continuous}`: the runtime's device-state relay, which
/// SpringBoard's continuous fold follows; [`sim_core::hinge_relay`]), and its content swaps screens
/// at about 85°.
pub const IPHONE_DUO: Profile = Profile {
    opened: 177.0,
    open: Sweep { seconds: 0.6, progress: Some(&DUO_OPEN) },
    close: Sweep { seconds: 0.6, progress: Some(&DUO_CLOSE) },
    sync: Sync::Angles,
    swap: Some(85.0),
};

/// The iPhone Duo on a runtime its continuous hinge isn't verified on
/// ([`sim_core::hinge_relay::refusal`]): its display tool sweeps to postures.
pub const IPHONE_DUO_POSTURES: Profile = Profile { sync: Sync::Postures(&DUO_POSTURES), ..IPHONE_DUO };

/// The motion profile of the body `id` (`sim_body::body::Body::id`).
pub fn profile(id: &str) -> &'static Profile {
    match id {
        "iPhone-Duo" => &IPHONE_DUO,
        _ => &GENERIC,
    }
}

/// The motion profile of the body `id` on a device of `runtime_id`: [`profile`], except an iPhone
/// Duo whose runtime the continuous hinge isn't verified on, which takes postures
/// ([`IPHONE_DUO_POSTURES`]).
pub fn profile_on(id: &str, runtime_id: &str) -> &'static Profile {
    match profile(id) {
        p if *p == IPHONE_DUO && sim_core::hinge_relay::refusal(runtime_id).is_some() => &IPHONE_DUO_POSTURES,
        p => p,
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

/// Where the drawn hinge rests once `angle` has gone to a device of `profile`: the angle itself for
/// a device that takes any angle, else the angle of the posture it is sent as.
pub fn resting(profile: &Profile, angle: f32) -> f32 {
    match profile.sync {
        Sync::Angles => angle,
        Sync::Postures(postures) => nearest(angle, postures).map_or(angle, |(_, a)| a),
    }
}

/// The posture one step from `from` toward `toward` (the next one that way, however small the
/// step asked for): what a keyboard or VoiceOver step on a device that only takes postures means.
/// `None` at the end of the list in that direction, or when `toward` is `from`.
pub fn step_posture(postures: &[(&'static str, f32)], from: f32, toward: f32) -> Option<f32> {
    let up = toward > from;
    let beyond = |a: f32| if up { a > from + 1e-3 } else { a < from - 1e-3 };
    if (toward - from).abs() < 1e-3 {
        return None;
    }
    let angles = postures.iter().map(|p| p.1).filter(|&a| beyond(a));
    if up { angles.min_by(f32::total_cmp) } else { angles.max_by(f32::total_cmp) }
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
        if self.moving(now) {
            let from = self.at(now);
            *self = Track { from, to, start: now, seconds: RETARGET_SECONDS, shape: Shape::OutCubic, ..self.clone() };
            Some(to)
        } else {
            self.sweep(to, now)
        }
    }

    /// Sweeps toward `angle` (held to the range) at `now` on the profile's curve for its direction,
    /// from the angle drawn now, moving or not: how the hinge lands on a posture sent to the device
    /// and follows the device's own changes. Returns the target, or `None` when it already was that.
    pub fn sweep(&mut self, angle: f32, now: f64) -> Option<f32> {
        let to = clamp(angle, self.range);
        if (to - self.to).abs() < 1e-3 {
            return None;
        }
        let from = self.at(now);
        let sweep = if to > from { self.profile.open } else { self.profile.close };
        let share = f64::from((to - from).abs() / HingeAxis::FLAT).clamp(SHORTEST_SHARE, 1.0);
        *self = Track { from, to, start: now, seconds: sweep.seconds * share, shape: Shape::Sweep(sweep), ..self.clone() };
        Some(to)
    }
}

/// The angles on their way to the device: the latest wanted, at most one call in flight, calls
/// at least [`SEND_EVERY`] apart, a failed call tried once more. Nothing wanted is ever dropped but
/// for a newer angle (or one the device already has).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Throttle {
    pending: Option<f32>,
    /// The pending angle waits until this clock time (keyboard steps settling).
    due: f64,
    /// The angle the device was last sent (or seen at); `None` after a call failed.
    last: Option<f32>,
    /// When an angle last went out.
    at: Option<f64>,
    in_flight: bool,
    /// The call in flight is the retry of one that failed.
    retrying: bool,
}

impl Throttle {
    /// The device should get `angle` as soon as it may (replacing one not sent yet).
    pub fn want(&mut self, angle: f32) {
        self.want_after(angle, f64::NEG_INFINITY);
    }

    /// The device should get `angle`, not before clock time `due` (replacing one not sent yet,
    /// and its wait): keyboard steps coalesce into the last one.
    pub fn want_after(&mut self, angle: f32, due: f64) {
        self.pending = Some(angle);
        self.due = due;
    }

    /// The angle waiting to go, sent or not yet due: what a view tearing down still owes the device.
    pub fn pending(&self) -> Option<f32> {
        self.pending
    }

    /// The pending angle once its wait is over (in flight or not).
    pub fn settled(&self, now: f64) -> Option<f32> {
        self.pending.filter(|_| now >= self.due)
    }

    /// The angle to send at `now`, if one is due: then it is in flight until [`Throttle::done`].
    pub fn take(&mut self, now: f64) -> Option<f32> {
        if self.in_flight || now < self.due {
            return None;
        }
        let angle = self.pending?;
        if self.last.is_some_and(|last| (angle - last).abs() < 1e-3) {
            self.pending = None;
            return None;
        }
        if self.at.is_some_and(|at| now - at < SEND_EVERY) {
            return None;
        }
        self.pending = None;
        (self.last, self.at, self.in_flight) = (Some(angle), Some(now), true);
        Some(angle)
    }

    /// `angle` went to the device another way at `now` (a toolbar posture): the device's reports
    /// wait as for an angle sent here, and nothing wanted before it goes after it.
    pub fn note(&mut self, angle: f32, now: f64) {
        self.pending = None;
        (self.last, self.at) = (Some(angle), Some(now));
    }

    /// The device was seen at `angle` (its own report): the same angle wanted later isn't skipped
    /// as already sent, and a different one is.
    pub fn seen(&mut self, angle: f32) {
        self.last = Some(angle);
    }

    /// The call in flight returned, `ok` or failed. A first failure queues the same angle again
    /// (unless a newer one waits); a second one gives up. True when the failure should show.
    pub fn done(&mut self, ok: bool) -> bool {
        self.in_flight = false;
        if ok {
            self.retrying = false;
            return false;
        }
        let failed = self.last.take();
        if self.retrying {
            self.retrying = false;
            return true;
        }
        self.retrying = true;
        if self.pending.is_none() {
            self.pending = failed;
            self.due = f64::NEG_INFINITY;
        }
        false
    }

    /// When an angle last went out (or was noted as sent another way): which call is the latest.
    pub fn sent_at(&self) -> Option<f64> {
        self.at
    }

    /// A call is out.
    pub fn in_flight(&self) -> bool {
        self.in_flight
    }

    /// How long until a wanted angle may go, when one waits on the clock alone.
    pub fn wake_in(&self, now: f64) -> Option<f64> {
        if self.in_flight || self.pending.is_none() {
            return None;
        }
        let spaced = self.at.map_or(f64::NEG_INFINITY, |at| at + SEND_EVERY);
        Some((spaced.max(self.due) - now).max(0.0))
    }

    /// The view's own angle is still on its way to the device (wanted, in flight, or sent less
    /// than [`QUIET_AFTER_SEND`] ago): the device's reports aren't followed.
    pub fn busy(&self, now: f64) -> bool {
        self.in_flight || self.pending.is_some() || self.at.is_some_and(|at| now - at < QUIET_AFTER_SEND)
    }

    /// When [`Throttle::busy`] ends by the clock alone: `None` while an angle waits or a call is out
    /// (a reply or the send ends that), else when the last send's quiet is over.
    pub fn quiet_until(&self) -> Option<f64> {
        if self.in_flight || self.pending.is_some() {
            return None;
        }
        Some(self.at.map_or(f64::NEG_INFINITY, |at| at + QUIET_AFTER_SEND))
    }
}

/// When to ask a device that reports its hinge for its angle: every [`POLL_EVERY`] while someone
/// watches (the view shown and its window focused), and after an angle went out every
/// [`SETTLE_POLL_EVERY`] until two reports agree (at most [`SETTLE_POLLS`]), never while the
/// view's own angle is on its way. Otherwise never: an idle window doesn't wake for it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Poller {
    /// The clock time of the next ask.
    next: f64,
    /// Asks left until the device's angle settles after a send.
    settling: u32,
    /// The last angle reported.
    last: Option<f32>,
}

impl Poller {
    /// An angle went to the device: ask until its reports settle.
    pub fn sent(&mut self) {
        (self.settling, self.last) = (SETTLE_POLLS, None);
    }

    /// Whether the device's angle is still being waited for after a send.
    pub fn settling(&self) -> bool {
        self.settling > 0
    }

    /// Whether to ask now, `watched` or not, while the view's own angle is (`quiet`) or isn't on
    /// its way; when it is, the next ask is scheduled.
    pub fn due(&mut self, now: f64, watched: bool, quiet: bool) -> bool {
        if quiet || !(watched || self.settling > 0) || now < self.next {
            return false;
        }
        self.next = now + if watched { POLL_EVERY } else { SETTLE_POLL_EVERY };
        self.settling = self.settling.saturating_sub(1);
        true
    }

    /// The device reported `angle`: two reports in a row within [`FOLLOW_SLACK`] end the settling.
    pub fn reported(&mut self, angle: f32) {
        if self.last.is_some_and(|l| (l - angle).abs() <= FOLLOW_SLACK) {
            self.settling = 0;
        }
        self.last = Some(angle);
    }

    /// How long until the next ask, when one will come: `quiet_until` is when the view's own angle
    /// stops being on its way by the clock ([`Throttle::quiet_until`]; `None`: not by the clock,
    /// so nothing to wake for).
    pub fn wake_in(&self, now: f64, watched: bool, quiet_until: Option<f64>) -> Option<f64> {
        if !(watched || self.settling > 0) {
            return None;
        }
        Some((self.next.max(quiet_until?) - now).max(0.0))
    }
}

/// Where a screen face's picture comes from: its display live, else that display's last frame
/// when one is kept (`kept`), else, for a display not shown yet this session (an inactive Duo
/// screen reads black on the device, so there is nothing to fetch), the live display's frame as
/// a placeholder: never a black face. `None` for any part that isn't a screen.
pub fn face_source(role: Role, live: Display, kept: &[Display]) -> Option<Display> {
    match role {
        Role::Screen(d) if d == live || kept.contains(&d) => Some(d),
        Role::Screen(_) => Some(live),
        _ => None,
    }
}

/// A column-major 4x4 transform (`m[c][r]` is row r of column c), as a hinge's
/// ([`HingeAxis::transform`]).
pub type Mat4 = [[f32; 4]; 4];

/// The inverse of a rotation and translation: the rotation's transpose, and the translation turned
/// back by it. A panel that swings the other way about the hinge (the fixed one being panel 1).
pub fn rigid_inverse(m: &Mat4) -> Mat4 {
    // The inverse's column c is the rotation's row c.
    let t = [m[3][0], m[3][1], m[3][2]];
    let back = |i: usize| -(m[i][0] * t[0] + m[i][1] * t[1] + m[i][2] * t[2]);
    [[m[0][0], m[1][0], m[2][0], 0.0], [m[0][1], m[1][1], m[2][1], 0.0], [m[0][2], m[1][2], m[2][2], 0.0], [back(0), back(1), back(2), 1.0]]
}

#[cfg(test)]
mod tests {
    /// One step moves one posture in its direction, from each posture and from between two.
    #[test]
    fn a_step_on_a_posture_device_moves_one_posture() {
        let p = &DUO_POSTURES;
        assert_eq!(step_posture(p, 177.0, 172.0), Some(100.0));
        assert_eq!(step_posture(p, 100.0, 95.0), Some(0.0));
        assert_eq!(step_posture(p, 0.0, -5.0), None, "nothing below closed");
        assert_eq!(step_posture(p, 0.0, 5.0), Some(100.0));
        assert_eq!(step_posture(p, 100.0, 105.0), Some(177.0));
        assert_eq!(step_posture(p, 177.0, 180.0), None, "nothing above opened");
        assert_eq!(step_posture(p, 130.0, 135.0), Some(177.0), "from between: the next one that way");
        assert_eq!(step_posture(p, 130.0, 125.0), Some(100.0));
        assert_eq!(step_posture(p, 100.0, 100.0), None);
        let with_laptop = [("closed", 0.0), ("laptop", 110.0), ("tent", 270.0)];
        assert_eq!(step_posture(&with_laptop, 0.0, 5.0), Some(110.0));
        assert_eq!(step_posture(&with_laptop, 110.0, 115.0), Some(270.0));
        assert_eq!(step_posture(&with_laptop, 270.0, 265.0), Some(110.0));
    }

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
        assert_eq!(nearest(150.0, &DUO_POSTURES), Some(("opened", 177.0)));
        assert_eq!(nearest(150.0, &[]), None);
    }

    #[test]
    fn profiles_are_data_by_body() {
        assert_eq!(profile("iPhone-Duo"), &IPHONE_DUO);
        assert_eq!(profile("pixel_fold"), &GENERIC);
        assert_eq!(profile("anything"), &GENERIC);
        assert_eq!(IPHONE_DUO.sync, Sync::Angles, "the Duo takes angles as a drag goes");
        let rt = "com.apple.CoreSimulator.SimRuntime.";
        assert_eq!(profile_on("iPhone-Duo", &format!("{rt}iOS-27-2-iPhone19-4")), &IPHONE_DUO);
        assert_eq!(profile_on("iPhone-Duo", &format!("{rt}iOS-27-1")), &IPHONE_DUO_POSTURES, "unverified: postures");
        assert_eq!(profile_on("iPhone-Duo", ""), &IPHONE_DUO_POSTURES);
        assert_eq!(profile_on("pixel_fold", "system-images;android-36;google_apis;arm64-v8a"), &GENERIC);
        assert_eq!((IPHONE_DUO_POSTURES.opened, IPHONE_DUO_POSTURES.swap), (IPHONE_DUO.opened, IPHONE_DUO.swap), "the same motion");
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
        th.done(true);
        assert_eq!(th.take(0.02), None, "too soon after the last");
        assert!((th.wake_in(0.02).expect("a wake") - 0.03).abs() < 1e-9);
        assert_eq!(th.take(0.05), Some(150.0), "the newest, never the stale one");
        th.done(true);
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

    #[test]
    fn a_posture_device_rests_on_the_posture_it_is_sent_and_others_where_asked() {
        // Let go at 60°: the book; at 40°: closed; at 90°: the book; past 140°: open where it rests.
        assert_eq!([60.0, 40.0, 90.0, 150.0, 180.0].map(|a| resting(&IPHONE_DUO_POSTURES, a)), [100.0, 0.0, 100.0, 177.0, 177.0]);
        assert_eq!(resting(&IPHONE_DUO, 60.0), 60.0, "the continuous Duo stands at any angle");
        assert_eq!(resting(&GENERIC, 60.0), 60.0, "any angle stands");
        // The posture sent is the one drawn: each rest names itself.
        for (name, angle) in DUO_POSTURES {
            assert_eq!(nearest(angle, &DUO_POSTURES), Some((name, angle)));
        }
        assert_eq!(DUO_POSTURES[2].1, IPHONE_DUO_POSTURES.opened, "open is where the toggle rests it");
    }

    #[test]
    fn a_sweep_sets_off_from_the_drawn_angle_on_the_profiles_curve_even_mid_motion() {
        let mut t = Track::new("d", BOOK, &IPHONE_DUO, 0.0);
        t.go(60.0, 0.0);
        // Mid-way (a drag's last retarget, or a sweep), a sweep starts from where it is drawn.
        let now = t.seconds() / 2.0;
        let drawn = t.at(now);
        assert_eq!(t.sweep(100.0, now), Some(100.0));
        assert_eq!(t.at(now), drawn, "no jump");
        assert!((t.seconds() - IPHONE_DUO.open.seconds * f64::from((100.0 - drawn) / 180.0).max(SHORTEST_SHARE)).abs() < 1e-9);
        let half = t.at(now + t.seconds() / 2.0);
        assert!((half - (drawn + (100.0 - drawn) * IPHONE_DUO.open.at(0.5))).abs() < 1e-3, "the open curve: {half}");
        assert_eq!(t.at(now + t.seconds()), 100.0);
        assert_eq!(t.sweep(100.0, 9.0), None, "already there");
        assert_eq!(t.sweep(-5.0, 9.0), Some(0.0), "held to the range");
        assert!((t.seconds() - IPHONE_DUO.close.seconds * f64::from(100.0f32 / 180.0)).abs() < 1e-9, "the close curve's time");
    }

    #[test]
    fn keyboard_steps_wait_to_settle_and_only_the_last_goes() {
        let mut th = Throttle::default();
        th.want_after(105.0, 0.4);
        th.want_after(110.0, 0.5);
        th.want_after(115.0, 0.6);
        assert_eq!(th.settled(0.55), None, "still stepping");
        assert_eq!(th.take(0.55), None);
        assert!((th.wake_in(0.55).expect("a wake") - 0.05).abs() < 1e-9, "wakes when the last step settles");
        assert_eq!(th.settled(0.6), Some(115.0));
        // The view swaps in the posture it stands for, which goes at once.
        th.want(100.0);
        assert_eq!(th.take(0.6), Some(100.0), "one call for three steps");
        assert_eq!(th.take(0.7), None);
    }

    #[test]
    fn a_failed_send_is_tried_once_more_then_shows() {
        let mut th = Throttle::default();
        th.want(100.0);
        assert_eq!(th.take(0.0), Some(100.0));
        assert!(!th.done(false), "the first failure retries quietly");
        assert_eq!(th.take(0.01), None, "spaced like any send");
        assert_eq!(th.take(0.1), Some(100.0), "the same angle again: a failure doesn't count as sent");
        assert!(th.done(false), "the second failure shows");
        assert_eq!(th.take(1.0), None, "and isn't tried again");
        // Wanted again later, it goes: the device never got it.
        th.want(100.0);
        assert_eq!(th.take(1.0), Some(100.0));
        assert!(!th.done(true));
        // A newer angle wanted while the failed call was out wins over the retry.
        th.want(0.0);
        assert_eq!(th.take(2.0), Some(0.0));
        th.want(177.0);
        assert!(!th.done(false));
        assert_eq!(th.take(3.0), Some(177.0));
        assert!(!th.done(true), "a success clears the retry");
        th.want(0.0);
        assert_eq!(th.take(4.0), Some(0.0));
        assert!(!th.done(false), "a new first failure retries again");
    }

    #[test]
    fn what_the_device_was_seen_at_counts_as_sent() {
        let mut th = Throttle::default();
        th.want(100.0);
        th.take(0.0);
        th.done(true);
        // The device was folded elsewhere: the book wanted again must go.
        th.seen(0.0);
        th.want(100.0);
        assert_eq!(th.take(1.0), Some(100.0));
        th.done(true);
        th.seen(100.0);
        th.want(100.0);
        assert_eq!(th.take(2.0), None, "it is there already");
        assert_eq!(th.pending(), None);
    }

    #[test]
    fn quiet_ends_by_the_clock_only_once_nothing_waits_or_is_out() {
        let mut th = Throttle::default();
        assert_eq!(th.quiet_until(), Some(f64::NEG_INFINITY), "never sent: never quiet");
        th.want(30.0);
        assert_eq!((th.quiet_until(), th.pending()), (None, Some(30.0)));
        th.take(1.0);
        assert!(th.in_flight() && th.quiet_until().is_none(), "the reply ends it");
        th.done(true);
        assert_eq!(th.quiet_until(), Some(1.0 + QUIET_AFTER_SEND));
    }

    #[test]
    fn a_device_is_asked_only_while_watched_or_until_a_send_settles() {
        let mut p = Poller::default();
        // Nobody watching and nothing sent: never asked, never woken for.
        assert!(!p.due(0.0, false, false) && p.wake_in(0.0, false, Some(f64::NEG_INFINITY)).is_none());
        // Watched: once a second.
        assert!(p.due(0.0, true, false));
        assert!(!p.due(0.5, true, false));
        assert_eq!(p.wake_in(0.5, true, Some(f64::NEG_INFINITY)), Some(0.5));
        assert!(p.due(1.0, true, false));
        // While the view's angle is on its way: no asks, and a wake when its quiet ends.
        assert!(!p.due(2.0, true, true));
        assert_eq!(p.wake_in(2.0, true, Some(5.0)), Some(3.0), "not at 20 Hz meanwhile");
        assert_eq!(p.wake_in(2.0, true, None), None, "a reply wakes it, not the clock");
        // Unwatched after a send: every half second until two reports agree.
        p.sent();
        assert!(p.settling());
        assert!(p.due(6.0, false, false));
        p.reported(60.0);
        assert!(p.due(6.5, false, false));
        p.reported(90.0);
        assert!(p.settling(), "still moving");
        assert!(p.due(7.0, false, false));
        p.reported(100.5);
        assert!(p.due(7.5, false, false));
        p.reported(100.0);
        assert!(!p.settling(), "settled");
        assert!(!p.due(9.0, false, false) && p.wake_in(9.0, false, Some(0.0)).is_none(), "and no more wake-ups");
        // A device that never settles is asked a bounded number of times.
        p.sent();
        let asks = (0..100).filter(|i| p.due(10.0 + f64::from(*i), false, false)).count();
        assert_eq!(asks, SETTLE_POLLS as usize);
    }

    #[test]
    fn each_screen_face_has_a_picture_and_other_parts_none() {
        use crate::body::Role;
        assert_eq!(face_source(Role::Screen(Display::Inner), Display::Inner, &[]), Some(Display::Inner));
        assert_eq!(face_source(Role::Screen(Display::Outer), Display::Inner, &[Display::Outer]), Some(Display::Outer), "its last frame");
        assert_eq!(face_source(Role::Screen(Display::Outer), Display::Inner, &[]), Some(Display::Inner), "the live one meanwhile");
        assert_eq!(face_source(Role::Back, Display::Inner, &[]), None);
    }

    #[test]
    fn a_rigid_inverse_undoes_a_hinge_turn() {
        let duo = crate::body::get("iPhone-Duo").expect("the Duo's body");
        let axis = duo.fold.expect("folds").hinge;
        for angle in [0.0, 17.0, 100.0, 177.0] {
            let m = axis.transform(angle);
            let inv = rigid_inverse(&m);
            // m * inv, column-major.
            for (c, col) in inv.iter().enumerate() {
                for r in 0..4 {
                    let v: f32 = m.iter().zip(col).map(|(mk, ik)| mk[r] * ik).sum();
                    let want = if c == r { 1.0 } else { 0.0 };
                    assert!((v - want).abs() < 1e-4, "{angle}: [{c}][{r}] = {v}");
                }
            }
        }
    }
}
