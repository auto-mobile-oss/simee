//! The iPhone Duo (iOS 27.1 runtimes on): two built-in screens either side of a hinge. The outer
//! screen (`LCD`, the device type's main screen, 1398x2034) shows the device folded; the inner one
//! (`LCD-1`, 2007x2853, a landscape panel stored portrait) shows it unfolded, and whichever is not
//! in use stays black.
//!
//! The simulator has no hinge sensor and no simulator UI folds it. SpringBoard's display tool
//! service (`SBSDisplayToolService`, the service its internal `suiatool display swap` drives) sweeps
//! a synthetic hinge to a position and moves the content across when the sweep crosses the swap
//! boundary (about 85° opening from closed). simee runs a small in-device program that asks it to.
//! Each screen has its own digitizer, addressed by its screen ID with the screen bit set.

use crate::hid::Orientation;
use crate::rotation::Rotation;

/// The outer screen's pixels (`LCD`), the device type's main screen: what a folded Duo shows.
pub const OUTER_PX: (u32, u32) = (1398, 2034);
/// The inner screen's pixels as its framebuffer holds them (`LCD-1`): a landscape panel stored a
/// quarter turn from upright, so it lies unfolded at (2853, 2007).
pub const INNER_PX: (u32, u32) = (2007, 2853);

/// The quarter turn the inner screen's frames take to show upright (#880): its framebuffer holds
/// the landscape panel a quarter turn counter-clockwise from upright (the home screen's dock along
/// the frame's bottom, its home edge the frame's right), checked on iOS 27.2.
pub const INNER_TURN: Rotation = Rotation::Deg90;

/// How far a screen of a `device_type_id` device whose framebuffer is `raw` pixels is stored from
/// upright, before any orientation: an iPhone Duo's inner screen [`INNER_TURN`], anything else
/// (its outer screen, CarPlay's display, every other device) none.
pub fn stored_turn(device_type_id: &str, raw: (u32, u32)) -> Rotation {
    if folds(device_type_id) && raw == INNER_PX { INNER_TURN } else { Rotation::Deg0 }
}

/// One of a two-screen device's built-in screens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    /// The outer (cover) screen: the device type's main screen.
    Outer,
    /// The inner screen, in use unfolded.
    Inner,
}

impl Screen {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Outer => "outer",
            Self::Inner => "inner",
        }
    }
}

/// Whether a device type has two built-in screens and a hinge (the iPhone Duo), by its identifier
/// (`com.apple.CoreSimulator.SimDeviceType.iPhone-Duo`).
pub fn folds(device_type_id: &str) -> bool {
    device_type_id.rsplit('.').next() == Some("iPhone-Duo")
}

/// The first iOS runtime that has the iPhone Duo: 27.1.
pub const MIN_IOS: (u32, u32) = (27, 1);

/// Whether an iOS runtime identifier (`com.apple.CoreSimulator.SimRuntime.iOS-27-2`, with any
/// trailing build tag such as `iOS-27-2-iPhone19-4`) is 27.1 or later, so it carries the iPhone Duo.
pub fn runtime_has_duo(runtime_id: &str) -> bool {
    let last = runtime_id.rsplit('.').next().unwrap_or(runtime_id);
    let mut parts = last.split('-');
    if parts.next() != Some("iOS") {
        return false;
    }
    let mut num = || parts.next().and_then(|p| p.parse::<u32>().ok());
    match (num(), num()) {
        (Some(major), Some(minor)) => (major, minor) >= MIN_IOS,
        (Some(major), None) => major > MIN_IOS.0,
        _ => false,
    }
}

/// The screen a method's `display` parameter names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    /// The screen in use: the only one, or the lit one of an iPhone Duo's two.
    Active,
    /// A built-in screen by name (the iPhone Duo's `outer` or `inner`).
    Builtin(Screen),
    /// An iPhone's CarPlay screen.
    CarPlay,
    /// An iPhone's or iPad's external display, the same screen as a plain one ([`crate::external_display`]).
    External,
}

impl Display {
    /// The `display` parameter's value: `main` (or none, or `active`), `outer`, `inner`,
    /// `carplay` or `external`.
    pub fn parse(name: Option<&str>) -> Result<Self, String> {
        match name.unwrap_or("main") {
            "main" | "active" => Ok(Self::Active),
            "outer" => Ok(Self::Builtin(Screen::Outer)),
            "inner" => Ok(Self::Builtin(Screen::Inner)),
            "carplay" | "car" => Ok(Self::CarPlay),
            "external" => Ok(Self::External),
            other => Err(format!("unknown display `{other}` (main, outer, inner, carplay or external)")),
        }
    }

    /// Whether it is the external (TVOut) screen, CarPlay's or the plain one: looked up per call and never turned.
    pub fn on_tvout(self) -> bool {
        matches!(self, Self::CarPlay | Self::External)
    }
}

/// Whether the device type `device_type_id` has the built-in screen `which` names: `outer` and
/// `inner` are an iPhone Duo's two, so any other device type is refused them, as Android refuses a
/// display its device lacks. The main screen, CarPlay's and the external one (checked apart) pass.
pub fn check_builtin(which: Display, device_type_id: &str) -> Result<(), String> {
    match which {
        Display::Builtin(screen) if !folds(device_type_id) => {
            let name = screen.as_str();
            Err(format!("display={name} is an iPhone Duo's {name} screen; this device has one built-in screen (use `main`)"))
        }
        _ => Ok(()),
    }
}

/// The screen in use given whether each of a two-screen device's screens shows anything: the
/// inner one when only it is lit, else the outer one (folded, booting, or both black).
pub fn active(outer_lit: bool, inner_lit: bool) -> Screen {
    if inner_lit && !outer_lit { Screen::Inner } else { Screen::Outer }
}

/// The screen a sweep to `angle` ends on when the angle alone says: the outer one when closed, the
/// inner one when open flat, none in between (SpringBoard's swap boundary decides).
pub fn expected_screen(angle: f64) -> Option<Screen> {
    match posture(angle) {
        "closed" => Some(Screen::Outer),
        "opened" => Some(Screen::Inner),
        _ => None,
    }
}

/// The screen in use once a swap has landed, or `None` while it hasn't: exactly one screen is lit
/// and it is the `expected` one, or, when none is expected, not the one `before` the swap (one
/// screen is lit before the swap lands too, so lit alone is not enough).
pub fn settled(before: Screen, expected: Option<Screen>, outer_lit: bool, inner_lit: bool) -> Option<Screen> {
    if outer_lit == inner_lit {
        return None;
    }
    let now = active(outer_lit, inner_lit);
    match expected {
        Some(e) => (now == e).then_some(now),
        None => (now != before).then_some(now),
    }
}

/// The screen a live view keeps showing: the lit one when just one is, else (mid-swap, or a black
/// app) the one it showed.
pub fn follow(shown: Screen, outer_lit: bool, inner_lit: bool) -> Screen {
    if outer_lit == inner_lit { shown } else { active(outer_lit, inner_lit) }
}

/// How long a two-screen device's view holds the turn it shows against a new interface
/// orientation read on the same screen (#3054). A fold changes the interface orientation the
/// screens report, and the read and the swap land in either order: measured on an iPhone Duo
/// (iOS 27.2), an unfold set the outer screen's `uiOrientation` to landscape-right about 300 ms
/// before the inner screen lit. Turned by that read, the outer screen's last frames showed
/// sideways. A read that still disagrees once the hold has passed is the device really turning.
pub const TURN_HOLD: std::time::Duration = std::time::Duration::from_millis(600);

/// How long a two-screen device's view waits, once the other screen has lit, for the read to
/// change before showing it with the read it has (#3054): measured on an iPhone Duo (iOS 27.2),
/// a fold lit the outer screen about 50 ms before its read went from landscape-right back to
/// portrait. Meanwhile the old screen, black now, stays shown. A fold whose read doesn't change
/// (a home screen that stays portrait while the device is held landscape) shows the new screen
/// this much later.
pub const SWAP_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// How soon a view holding a read or waiting on a swap ([`TurnHold`]) looks at the screens
/// again: often enough to follow either within a few frames.
pub const TURN_RECHECK: std::time::Duration = std::time::Duration::from_millis(50);

/// [`TURN_HOLD`] and [`SWAP_WAIT`] while a fold is known to be under way ([`TurnHold::folding`]): no
/// real turn is delayed then, and on a busy Mac (iOS 27.2, load average 106) the screens took 0.7
/// to 1.2 s to swap after the read changed, and the read up to 0.6 s to follow a swap.
pub const FOLD_HOLDS: (std::time::Duration, std::time::Duration) =
    (std::time::Duration::from_millis(2500), std::time::Duration::from_millis(1500));

/// What a look at a two-screen device's screens found, for [`TurnHold::look`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Look {
    /// Nothing of the device's shown yet: the screen in use, and its read is its turn.
    First,
    /// The screen shown is still the one in use; the read is its own.
    Same,
    /// The other screen is the one in use now ([`follow`]); the read is the new screen's.
    Swap,
}

/// What the view does after a look ([`TurnHold::look`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Keep the screen and the turn shown.
    Keep,
    /// Show the screen the look was about (the new one, after a swap) at this turn.
    Turn(Rotation),
    /// Keep showing the old screen, at its turn: the swap waits for its read.
    Wait,
}

/// The turn a two-screen device's view shows with each look at its screens, so a frame is never
/// drawn with the turn of the other fold state (#3054). A read is the device's interface
/// orientation, which every screen reports alike, so a fold's new read can't be told from the
/// old screen's own: a read that changes while the old screen still shows waits [`TURN_HOLD`]
/// for the swap, and a swap whose read hasn't changed yet waits [`SWAP_WAIT`] for it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TurnHold {
    /// A read on the screen shown that differs from its turn, and when it was first seen.
    held: Option<(Rotation, std::time::Instant)>,
    /// When a swap was first seen waiting for its read.
    swap: Option<std::time::Instant>,
    /// A fold is known to be under way: wait [`FOLD_HOLDS`].
    folding: bool,
}

impl TurnHold {
    /// The hold for a caller that knows the device is being folded: it waits [`FOLD_HOLDS`].
    pub fn folding() -> Self {
        Self { folding: true, ..Self::default() }
    }

    /// One look: what it found (`look`), the turn shown now (`shown`) and the turn of the screen
    /// in use as read now (`read`).
    pub fn look(&mut self, look: Look, shown: Rotation, read: Rotation, now: std::time::Instant) -> Step {
        let (turn_hold, swap_wait) = if self.folding { FOLD_HOLDS } else { (TURN_HOLD, SWAP_WAIT) };
        let waited = |since: std::time::Instant, limit| now.saturating_duration_since(since) >= limit;
        match look {
            Look::First => {
                *self = Self { folding: self.folding, ..Self::default() };
                Step::Turn(read)
            }
            Look::Swap => {
                self.held = None;
                let since = *self.swap.get_or_insert(now);
                if read != shown || waited(since, swap_wait) {
                    self.swap = None;
                    Step::Turn(read)
                } else {
                    Step::Wait
                }
            }
            Look::Same => {
                self.swap = None;
                if read == shown {
                    self.held = None;
                    return Step::Keep;
                }
                match self.held {
                    Some((held, since)) if held == read => {
                        if !waited(since, turn_hold) {
                            return Step::Keep;
                        }
                        self.held = None;
                        Step::Turn(read)
                    }
                    _ => {
                        self.held = Some((read, now));
                        Step::Keep
                    }
                }
            }
        }
    }

    /// Whether a read is held or a swap waits: the view should look again within
    /// [`TURN_RECHECK`].
    pub fn holding(&self) -> bool {
        self.held.is_some() || self.swap.is_some()
    }
}

/// The screen and turn an iPhone Duo's pictures show. A fold changes the interface orientation both
/// screens report before or after they swap, so [`TurnHold`] says when a turn read counts, as in the
/// desktop's view (#3054): without it a fold shows sideways for up to a second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Facing {
    shown: Option<(Screen, Rotation)>,
    hold: TurnHold,
}

impl Facing {
    /// Goes on from the screen and turn last `shown`; with none, the first look counts as read.
    pub fn from(shown: Option<(Screen, Rotation)>) -> Self {
        Self { shown, hold: TurnHold::default() }
    }

    /// [`Facing::from`] while the device is known to be folding ([`TurnHold::folding`]).
    pub fn folding(shown: Option<(Screen, Rotation)>) -> Self {
        Self { shown, hold: TurnHold::folding() }
    }

    /// The screen and turn to show, with `screen` in use and `read` its turn as read now.
    pub fn look(&mut self, screen: Screen, read: Rotation, now: std::time::Instant) -> (Screen, Rotation) {
        let (look, shown) = match self.shown {
            None => (Look::First, (screen, read)),
            Some(shown) => (if shown.0 == screen { Look::Same } else { Look::Swap }, shown),
        };
        let next = match self.hold.look(look, shown.1, read, now) {
            Step::Keep | Step::Wait => shown,
            Step::Turn(turn) => (screen, turn),
        };
        self.shown = Some(next);
        next
    }

    /// Whether what it shows may be about to change: look again within [`TURN_RECHECK`]. When it
    /// isn't, it shows the screen and turn of the last look.
    pub fn holding(&self) -> bool {
        self.hold.holding()
    }
}

/// The bit SimulatorKit sets on a screen ID to address that screen's digitizer
/// (`IndigoHIDTargetForScreen`); the guest's HID service refuses a screen target without it.
pub const SCREEN_TARGET: u32 = 0x4000_0000;

/// The HID target of the digitizer on the screen `screen_id` (the `screenID` of its properties).
pub const fn digitizer_target(screen_id: u32) -> u32 {
    SCREEN_TARGET | screen_id
}

/// Whether a BGRA (or BGRX) frame shows anything: some pixel, of those on a `step`-pixel grid, is
/// not black. A screen not in use is exactly black; a dark app still draws its status bar.
pub fn lit(bgra: &[u8], width: usize, height: usize, stride: usize, step: usize) -> bool {
    let step = step.max(1);
    (0..height).step_by(step).any(|y| {
        let row = &bgra[(y * stride).min(bgra.len())..];
        (0..width).step_by(step).any(|x| row.get(x * 4..x * 4 + 3).is_some_and(|px| px.iter().any(|&c| c > 8)))
    })
}

/// The hinge angle of a closed device, degrees.
pub const CLOSED: f64 = 0.0;
/// The book posture (`suiatool`'s `book`, about 100°): open enough to unfold from closed.
pub const BOOK: f64 = 100.0;
/// The tent posture: an inward fold about 70° open, stood on its free edges, short of the swap
/// boundary so the outer (cover) screen stays in use, turned to landscape (StandBy).
pub const TENT: f64 = 70.0;
/// Open flat, degrees.
pub const OPEN: f64 = 180.0;

/// The postures `fold` takes on an iPhone Duo, by their stock (Android) names.
pub const POSTURES: &str = "closed, half-opened (the book posture, 100°), laptop (100°, hinge level), tent (70°), opened";

/// Where a `fold` request sends the hinge: an angle and, for the postures that stand the device a
/// particular way up, the orientation SpringBoard is told with it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub angle: f64,
    pub orientation: Option<Orientation>,
    /// The posture asked for by a name SpringBoard has no word for (`laptop`, `tent`): its angle
    /// alone reads `half-opened`, so [`Target::posture_at`] answers with this name instead.
    pub named: Option<&'static str>,
}

impl Target {
    /// The target with an `orientation` asked for over the posture's own. A laptop or tent is its
    /// angle held in the hinge-level orientation: stood another way up it is a book (or the
    /// angle's own name), so the posture's name is dropped.
    pub fn with_orientation(mut self, orientation: Orientation) -> Self {
        if self.orientation != Some(orientation) {
            self.named = None;
        }
        self.orientation = Some(orientation);
        self
    }

    /// The posture name `fold` reports for the hinge resting at `angle`: the posture asked for when
    /// the hinge reached it (within [`NAMED_SLACK`]), else the one SpringBoard calls that angle.
    pub fn posture_at(&self, angle: f64) -> &'static str {
        match self.named {
            Some(name) if (angle - self.angle).abs() <= NAMED_SLACK => name,
            _ => posture(angle),
        }
    }
}

/// How far from a named posture's angle the hinge may rest and still be reported as that posture, degrees.
pub const NAMED_SLACK: f64 = 5.0;

/// The orientation the laptop and tent postures stand the device in: the hinge level and on top.
/// Held closed, the hinge is the cover screen's left edge, so a quarter turn clockwise
/// (landscape-right, the device's top on the right) brings it to the top.
pub const HINGE_LEVEL: Orientation = Orientation::LandscapeRight;

/// The hinge angle a `fold` request asks for: `folded` (closed or open flat), an `angle`
/// (0-180°), or a `posture`; the first one given wins, as on Android.
pub fn hinge_angle(folded: Option<bool>, angle: Option<f64>, posture: Option<&str>) -> Result<f64, String> {
    target(folded, angle, posture).map(|t| t.angle)
}

/// A `fold` request's [`Target`]: [`hinge_angle`]'s angle, and the orientation of the laptop
/// (book angle, hinge level) and tent postures. A book and a laptop differ only in it.
pub fn target(folded: Option<bool>, angle: Option<f64>, posture: Option<&str>) -> Result<Target, String> {
    let at = |angle| Ok(Target { angle, orientation: None, named: None });
    match (folded, angle, posture) {
        (Some(folded), ..) => at(if folded { CLOSED } else { OPEN }),
        (None, Some(a), _) if (CLOSED..=OPEN).contains(&a) => at(a),
        (None, Some(a), _) => Err(format!("an iPhone Duo's hinge opens 0-180°, not {a}")),
        (None, None, Some(name)) => match name {
            "closed" | "1" => at(CLOSED),
            "half-opened" | "half_opened" | "book" | "2" => at(BOOK),
            "opened" | "open" | "3" => at(OPEN),
            "laptop" => Ok(Target { angle: BOOK, orientation: Some(HINGE_LEVEL), named: Some("laptop") }),
            "tent" | "5" => Ok(Target { angle: TENT, orientation: Some(HINGE_LEVEL), named: Some("tent") }),
            "flipped" | "4" => {
                Err(format!("`{name}` folds a dual-screen Android device back; an iPhone Duo folds inward only: {POSTURES}"))
            }
            _ => Err(format!("unknown posture `{name}` ({POSTURES})")),
        },
        (None, None, None) => Err(format!("give `folded` (true|false), `angle` (0-180) or `posture` ({POSTURES})")),
    }
}

/// Below this angle SpringBoard calls the hinge `fullyClosed` (4.0° and 4.4° settle there, 5.0° is
/// `closed`; measured on iOS 27.2 by sweeping 0-180° in 1-10° steps).
pub const CLOSED_BELOW: f64 = 5.0;
/// From this angle SpringBoard calls the hinge `openFlat` (176.0° settles there, 175.0° is
/// `partiallyOpen`), on a fixed sweep and a continuous angle alike.
pub const OPENED_FROM: f64 = 176.0;

/// The posture name for a hinge angle, as `fold` reports it, at SpringBoard's own boundaries:
/// `closed` below [`CLOSED_BELOW`] (`fullyClosed`), `opened` from [`OPENED_FROM`] (`openFlat`),
/// `half-opened` (its `partiallyOpen`) between. SpringBoard's `closed` pose above 5° is the cover
/// screen still in use on the way open (it swaps at about 85° opening, 20° closing), which an
/// angle alone can't tell from `partiallyOpen`, so it reads `half-opened`.
pub fn posture(angle: f64) -> &'static str {
    match angle {
        a if a < CLOSED_BELOW => "closed",
        a if a >= OPENED_FROM => "opened",
        _ => "half-opened",
    }
}

/// The display tool's hinge position for an angle: 0 closed, 1 open flat.
pub fn position(angle: f64) -> f64 {
    (angle / OPEN).clamp(0.0, 1.0)
}

/// The longest visible sweep `fold` asks for, seconds: each sweep holds SpringBoard's 10 s testing
/// lock, and a hand's slowest fold in SpringBoard's recording takes about 2.2 s.
pub const MAX_DURATION: f64 = 10.0;

/// The hinge profile SpringBoard draws a sweep with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Profile {
    /// The continuous fold: the inner screen lights mid-fold with the cover's content on the half
    /// the hand holds, as the real device does (the default).
    #[default]
    Continuous,
    /// The fade-out, fade-in profile: a cross-fade between the screens.
    Fade,
    /// Whatever profile SpringBoard has selected.
    Selected,
}

impl Profile {
    /// The `profile` parameter: `continuous` (or none), `fade` or `default` (SpringBoard's own).
    pub fn parse(name: Option<&str>) -> Result<Self, String> {
        match name.unwrap_or("continuous") {
            "continuous" => Ok(Self::Continuous),
            "fade" => Ok(Self::Fade),
            "default" | "selected" => Ok(Self::Selected),
            other => Err(format!("unknown fold profile `{other}` (continuous, fade or default)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Continuous => "continuous",
            Self::Fade => "fade",
            Self::Selected => "default",
        }
    }

    /// The display tool's flag for the profile (`suiatool display swap`'s), if any.
    pub fn flag(self) -> Option<&'static str> {
        match self {
            Self::Continuous => Some("-continuous"),
            Self::Fade => Some("-fade"),
            Self::Selected => None,
        }
    }
}

/// How the hinge moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Motion {
    /// SpringBoard's synthetic sweep to the target, over the hand-fold duration (the default).
    #[default]
    Sweep,
    /// A replay of SpringBoard's hand recording of the real device (`hinge-samples.csv`, 100 Hz):
    /// angle, velocity and hinge state as a hand opened or closed it.
    Hand,
}

impl Motion {
    /// The `motion` parameter: `sweep` (or none) or `hand`.
    pub fn parse(name: Option<&str>) -> Result<Self, String> {
        match name.unwrap_or("sweep") {
            "sweep" => Ok(Self::Sweep),
            "hand" | "replay" => Ok(Self::Hand),
            other => Err(format!("unknown fold motion `{other}` (sweep or hand)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sweep => "sweep",
            Self::Hand => "hand",
        }
    }
}

/// Which of the recording's hand speeds a replay picks from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Band {
    /// About 0.3 s.
    Fast,
    /// About 0.6 s, the median hand (the default).
    #[default]
    Medium,
    /// 1.1-2.3 s.
    Slow,
    Any,
}

impl Band {
    /// The `band` parameter: `fast`, `medium` (or none), `slow` or `any`.
    pub fn parse(name: Option<&str>) -> Result<Self, String> {
        match name.unwrap_or("medium") {
            "fast" => Ok(Self::Fast),
            "medium" => Ok(Self::Medium),
            "slow" => Ok(Self::Slow),
            "any" => Ok(Self::Any),
            other => Err(format!("unknown hand band `{other}` (fast, medium, slow or any)")),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Medium => "medium",
            Self::Slow => "slow",
            Self::Any => "any",
        }
    }
}

/// Which way a hand replay moves the hinge: SpringBoard's recording holds whole sweeps, closed to
/// open flat and back, so a replay goes to one end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Open,
    Close,
}

impl Direction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Close => "close",
        }
    }

    /// The way a replay goes to reach `angle`: open to open flat, close to closed, else none (a
    /// replay can't stop between: SpringBoard's `-landing` picks windows of its `party` motion,
    /// not where a sweep ends).
    pub fn to(angle: f64) -> Option<Self> {
        if angle >= OPEN {
            Some(Self::Open)
        } else if angle <= CLOSED {
            Some(Self::Close)
        } else {
            None
        }
    }
}

/// The name SpringBoard's display tool (`suiatool`) gives an orientation.
pub fn tool_orientation(o: Orientation) -> &'static str {
    match o {
        Orientation::Portrait => "portrait",
        Orientation::PortraitUpsideDown => "portraitUpsideDown",
        Orientation::LandscapeLeft => "landscapeLeft",
        Orientation::LandscapeRight => "landscapeRight",
    }
}

/// The orientation an iPhone Duo's screen shows, as simee names it (#3055): the screen's interface
/// orientation `ui` (its `uiOrientation`) with the turn it is stored at undone ([`stored_turn`]),
/// for a framebuffer `raw` pixels as stored. The cover screen's is its `ui`; the inner screen's,
/// a landscape panel, is a quarter turn back (its `ui` reads landscape-right in portrait). A bare
/// `rotate` steps on from it, as the desktop's Rotate does from the turn it shows.
pub fn shown_orientation(device_type_id: &str, raw: (u32, u32), ui: Orientation) -> Orientation {
    let shown = ui.rotation().then(stored_turn(device_type_id, raw).inverse());
    Orientation::ALL[shown.quarters() as usize % Orientation::ALL.len()]
}

/// `o` with its two landscapes swapped: what the screen on the device's other face calls it.
pub fn mirrored(o: Orientation) -> Orientation {
    match o {
        Orientation::LandscapeLeft => Orientation::LandscapeRight,
        Orientation::LandscapeRight => Orientation::LandscapeLeft,
        o => o,
    }
}

/// The orientation the display tool's sweep is told (`-deviceOrientation`) for `screen` to show
/// `o` ([`shown_orientation`]). The sweep names landscape from the inner screen's face, and the
/// cover screen faces the other way, so for the cover the two landscapes swap: told
/// `landscapeRight`, a folded Duo's cover screen shows landscape-left, its camera on the left
/// (iOS 27.2). The hinge relay names them from the screen in use ([`TurnPath::Relay`]).
pub fn sweep_orientation(screen: Screen, o: Orientation) -> Orientation {
    match screen {
        Screen::Outer => mirrored(o),
        Screen::Inner => o,
    }
}

/// The screen a fold from `before` to a hinge at `angle` leaves in use: the end's own at either
/// end ([`expected_screen`]); between, the cover screen until the hinge opens past about 85° and
/// the inner one until it closes below about 20° (SpringBoard's swap boundaries).
pub fn screen_after(before: Screen, angle: f64) -> Screen {
    expected_screen(angle).unwrap_or(match before {
        Screen::Outer if angle < SWAP_OPEN => Screen::Outer,
        Screen::Inner if angle > SWAP_CLOSE => Screen::Inner,
        Screen::Outer => Screen::Inner,
        Screen::Inner => Screen::Outer,
    })
}

/// A `fold`'s orientation as the display tool is told it and as simee names it on `screen`, the
/// screen the fold leaves in use ([`screen_after`]), in that order. An orientation `given` with
/// the fold names what that screen shows, as `rotate`'s does ([`sweep_orientation`]: the cover
/// screen swaps the sweep's landscapes); a posture's own (`posture`, [`HINGE_LEVEL`]) is the
/// tool's, so the name simee answers with is swapped instead.
pub fn fold_orientation(screen: Screen, given: Option<Orientation>, posture: Option<Orientation>) -> Option<(Orientation, Orientation)> {
    match (given, posture) {
        (Some(o), _) => Some((sweep_orientation(screen, o), o)),
        (None, Some(p)) => Some((p, sweep_orientation(screen, p))),
        (None, None) => None,
    }
}

/// A `rotate` ask the app in front of an iPhone Duo's lit screen refused: what the screen showed
/// then (`from`) and still shows, and the orientation asked for ([`refused_turn`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastTurn {
    pub from: Option<Orientation>,
    pub asked: Orientation,
}

/// What simee keeps of a `rotate` that asked for `asked` on a screen that showed `from` and
/// shows `after` once it is done: the ask where the screen didn't show it (the app in front
/// refused it), else nothing, so a screen that turned and later came back to `from` on its own
/// (Home, another app, a reboot) isn't read as a refusal ([`bare_step`]). An unread screen,
/// before or after, says nothing either way.
pub fn refused_turn(from: Option<Orientation>, asked: Orientation, after: Option<Orientation>) -> Option<LastTurn> {
    match (from, after) {
        (Some(from), Some(after)) if after != asked => Some(LastTurn { from: Some(from), asked }),
        _ => None,
    }
}

/// The refused turn kept for `key` in `kept`, [`turns_with`]'s lines (one per device, kept by
/// simee across processes: each CLI call is one). A line for another SpringBoard of the device
/// (a respring, a reboot, an erase) is no answer.
pub fn last_turn(kept: &str, key: &KeptPose) -> Option<LastTurn> {
    let want = key.fields();
    kept.lines().rev().find_map(|line| {
        let [udid, pid, started, from, asked] = line.split('\t').collect::<Vec<_>>()[..] else { return None };
        ([udid, pid, started] == want.each_ref().map(String::as_str)).then_some(())?;
        Some(LastTurn { from: Orientation::parse(from), asked: Orientation::parse(asked)? })
    })
}

/// Whether `kept` holds a refused turn for `udid` under any SpringBoard.
pub fn has_turn(kept: &str, udid: &str) -> bool {
    kept.lines().any(|line| line.split('\t').next() == Some(udid))
}

/// `kept` with `udid`'s line dropped and, given `turn`, one for its SpringBoard (`turn`'s key)
/// last, at most [`KEPT_POSES`] lines. `None` forgets the device: a turn that showed, or a fold
/// that moved the hinge.
pub fn turns_with(kept: &str, udid: &str, turn: Option<(&KeptPose, LastTurn)>) -> String {
    let mut lines: Vec<String> = kept
        .lines()
        .filter(|line| line.split('\t').count() == 5 && line.split('\t').next().is_some_and(|id| !id.is_empty() && id != udid))
        .map(|line| format!("{line}\n"))
        .collect();
    lines.extend(
        turn.filter(|(key, _)| key.udid == udid)
            .map(|(key, t)| format!("{}\t{}\t{}\n", key.fields().join("\t"), t.from.map_or("-", Orientation::as_str), t.asked.as_str())),
    );
    let drop = lines.len().saturating_sub(KEPT_POSES);
    lines.drain(..drop);
    lines.concat()
}

/// The orientation a bare `rotate` of an iPhone Duo asks for: one step clockwise of what the lit
/// screen shows (`shown`, [`shown_orientation`]), else of `cached` (what simee last set). `last`
/// is the last ask the app in front refused ([`refused_turn`]: most phone apps have no
/// upside-down; a portrait-only app or the home screen turns to none): where the screen still
/// shows what it showed then, one step on from that ask instead, so bare rotates go round rather
/// than asking for the refused one again. A screen that shows something else was turned since:
/// on from what it shows.
pub fn bare_step(shown: Option<Orientation>, last: Option<LastTurn>, cached: Option<Orientation>) -> Orientation {
    let from = match (shown, last) {
        (Some(s), Some(LastTurn { from: Some(f), asked })) if f == s && asked != s => asked,
        (Some(s), _) => s,
        (None, _) => cached.unwrap_or(Orientation::Portrait),
    };
    from.clockwise()
}

/// The path that turns an iPhone Duo (#3055).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnPath {
    /// The runtime's hinge relay (`orientation-picker-control`, [`crate::hinge_relay`]): the
    /// device-state orientation, the way Xcode's orientation picker sets it, in about 0.3 s.
    Relay,
    /// The display tool's sweep to where the hinge rests, carrying the orientation: seconds.
    Sweep,
}

impl TurnPath {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Relay => "relay",
            Self::Sweep => "sweep",
        }
    }
}

/// `rotate`'s `via` on an iPhone Duo: which [`TurnPath`] runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Via {
    /// The relay where it can turn the device, else the sweep (the default).
    #[default]
    Auto,
    Relay,
    Sweep,
}

impl Via {
    /// The parameter's choices.
    pub const CHOICES: &'static str = "auto|relay|sweep";

    /// `via`'s value; absent is [`Via::Auto`].
    pub fn parse(value: Option<&str>) -> Result<Self, String> {
        match value {
            None | Some("auto") => Ok(Self::Auto),
            Some("relay") => Ok(Self::Relay),
            Some("sweep") => Ok(Self::Sweep),
            Some(other) => Err(format!("via must be one of {}, not `{other}`", Self::CHOICES)),
        }
    }
}

/// How long after a display-tool sweep SpringBoard keeps following the sweep's pose and ignores
/// the relay's, seconds: the sweep's 10 s testing lock, and one more for the clock's whole seconds.
pub const SWEEP_LOCK_S: u64 = 11;

/// Whether the hinge relay holds SpringBoard's pose, so an orientation it sends turns the device
/// whether or not the app in front follows: `swept_at` is when simee's last sweep or fold under
/// this SpringBoard ended, `relay_at` when the relay last turned the device or moved its hinge
/// (Unix seconds). A SpringBoard no sweep has reached follows the relay; after a sweep it ignores
/// the relay until the relay's hinge moves ([`relay_takeover`]). A sweep by another tool leaves
/// no record, so it isn't seen here.
pub fn relay_holds(swept_at: Option<u64>, relay_at: Option<u64>) -> bool {
    match (swept_at, relay_at) {
        (None, _) => true,
        (Some(swept), Some(relay)) => relay >= swept,
        (Some(_), None) => false,
    }
}

/// Where the relay's hinge goes and comes back from to hand SpringBoard's pose back to the relay
/// after a sweep (an orientation alone is ignored until the relay's hinge moves): 4° in from the
/// end the hinge rests at, inside that end's posture (`fullyClosed` below [`CLOSED_BELOW`],
/// `openFlat` from [`OPENED_FROM`]), so nothing folds. `None` between the ends, where any move
/// can start a fold.
pub fn relay_nudge(rest: f64) -> Option<f64> {
    if rest <= CLOSED + 0.5 {
        Some(CLOSED + 4.0)
    } else if rest >= OPEN - 0.5 {
        Some(OPENED_FROM)
    } else {
        None
    }
}

/// Why the relay can't turn the device to `o`, or `None`: `runtime` is the relay's own refusal
/// for the device's runtime ([`crate::hinge_relay::refusal`]), `since_sweep_s` how long ago
/// simee's last sweep ended, if it knows. Where the hinge rests matters only to
/// [`relay_takeover`].
pub fn relay_refusal(o: Orientation, runtime: Option<String>, since_sweep_s: Option<u64>) -> Option<String> {
    if let Some(why) = runtime {
        return Some(why);
    }
    if crate::hinge_relay::orientation_name(o).is_none() {
        return Some(format!("the hinge relay has no {} (it names portrait, landscape-left and landscape-right)", o.as_str()));
    }
    match since_sweep_s {
        Some(s) if s < SWEEP_LOCK_S => Some(format!("a sweep {s} s ago still holds SpringBoard's pose (for {SWEEP_LOCK_S} s)")),
        _ => None,
    }
}

/// The paths a `rotate` of an iPhone Duo tries, in order, and why the relay was passed over: `via`
/// as asked, the relay's `refusal` ([`relay_refusal`]). `auto` tries the relay and then the sweep,
/// or only the sweep when the relay can't run; `relay` with a refusal is an error.
pub fn turn_plan(via: Via, refusal: Option<String>) -> Result<(Vec<TurnPath>, Option<String>), String> {
    match (via, refusal) {
        (Via::Auto, None) => Ok((vec![TurnPath::Relay, TurnPath::Sweep], None)),
        (Via::Auto, Some(why)) => Ok((vec![TurnPath::Sweep], Some(why))),
        (Via::Relay, None) => Ok((vec![TurnPath::Relay], None)),
        (Via::Relay, Some(why)) => Err(format!("via relay: {why}")),
        (Via::Sweep, _) => Ok((vec![TurnPath::Sweep], None)),
    }
}

/// One step of a turn through the hinge relay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RelayStep {
    /// Send this orientation ([`crate::hinge_relay::orientation_line`]).
    Orient(Orientation),
    /// Send this hinge angle.
    Angle(f64),
    /// Wait this long before the next step.
    Wait(std::time::Duration),
}

/// How long a hinge move takes to settle before the next relay step: the relay's 0.3 s
/// interpolation and SpringBoard's orientation deferral while the pose changes.
pub const RELAY_SETTLE: std::time::Duration = std::time::Duration::from_millis(400);

/// The end a hinge resting at `rest` is at, where [`relay_takeover`] brings the relay's hinge
/// back to (and where a takeover that fails partway puts it back).
pub fn relay_end(rest: f64) -> f64 {
    if rest <= CLOSED + 0.5 { CLOSED } else { OPEN }
}

/// The relay steps that take SpringBoard's pose back from a sweep and then turn the device to
/// `next`, for a hinge resting at `rest` with the screen showing `shown`: the shown orientation
/// first (a hinge move re-sends the relay's last one, which may be stale), the hinge out to
/// [`relay_nudge`] and back, and once SpringBoard has settled, `next`. Empty where the hinge
/// isn't at an end.
pub fn relay_takeover(shown: Orientation, rest: f64, next: Orientation) -> Vec<RelayStep> {
    let Some(nudge) = relay_nudge(rest) else {
        return Vec::new();
    };
    let end = relay_end(rest);
    vec![
        RelayStep::Orient(shown),
        RelayStep::Angle(nudge),
        RelayStep::Wait(RELAY_SETTLE),
        RelayStep::Angle(end),
        RelayStep::Wait(RELAY_SETTLE),
        RelayStep::Orient(next),
    ]
}

/// A whole `fold` request on an iPhone Duo: where the hinge goes and how it gets there.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fold {
    pub target: Target,
    /// The visible transition, seconds; `None` leaves SpringBoard's per-direction median hand fold
    /// (faster opening than closing). 0 is the instant swap, which only works from closed.
    pub duration: Option<f64>,
    pub profile: Profile,
    pub motion: Motion,
    pub band: Band,
}

impl Fold {
    /// Checks the options that need each other: a replay plays the recording's own timing and
    /// profile, so it takes no `duration`; a `band` only picks a recording.
    pub fn new(target: Target, duration: Option<f64>, profile: Profile, motion: Motion, band: Option<Band>) -> Result<Self, String> {
        if let Some(d) = duration
            && !(0.0..=MAX_DURATION).contains(&d)
        {
            return Err(format!("a fold's duration is 0-{MAX_DURATION} s, not {d}"));
        }
        if motion == Motion::Hand && duration.is_some() {
            return Err("motion `hand` replays the recording's own timing; give `duration` only to a sweep".into());
        }
        if motion == Motion::Hand && Direction::to(target.angle).is_none() {
            return Err(format!(
                "motion `hand` replays a whole recorded sweep, so it ends closed or opened, not at {}°; use motion `sweep` for the book, laptop and tent postures and other angles",
                target.angle
            ));
        }
        if motion == Motion::Sweep && band.is_some() {
            return Err("`band` picks a hand recording; give it with motion `hand`".into());
        }
        Ok(Self { target, duration, profile, motion, band: band.unwrap_or_default() })
    }

    /// A sweep to where the hinge already is that only tells SpringBoard `orientation`.
    pub fn turn(angle: f64, orientation: Orientation) -> Self {
        let target = Target { angle: angle.clamp(CLOSED, OPEN), orientation: Some(orientation), named: None };
        Self { target, duration: None, profile: Profile::default(), motion: Motion::Sweep, band: Band::default() }
    }

    /// The in-device display tool's arguments for a sweep: `suiatool display swap`'s flags, which
    /// the tool hands to SpringBoard's own parser.
    pub fn swap_args(&self) -> Vec<String> {
        let mut args = vec!["swap".to_string(), format!("-position={:.4}", position(self.target.angle))];
        if let Some(d) = self.duration {
            args.push(format!("-duration={d}"));
        }
        if let Some(o) = self.target.orientation {
            args.push(format!("-deviceOrientation={}", tool_orientation(o)));
        }
        args.extend(self.profile.flag().map(String::from));
        args.push("-wait".into());
        args
    }

    /// The in-device display tool's arguments for a hand replay: one sweep of SpringBoard's
    /// recording (`suiatool`'s hinge replay flags) of the band's speed, to the target end
    /// ([`Direction::to`]; [`Fold::new`] refused any other target).
    pub fn replay_args(&self) -> Vec<String> {
        let direction = Direction::to(self.target.angle).unwrap_or(Direction::Open);
        vec![
            "replay".to_string(),
            "-mode=swap".into(),
            format!("-direction={}", direction.as_str()),
            "-count=1".into(),
            format!("-band={}", self.band.as_str()),
            "-wait".into(),
        ]
    }

    /// The orientation to turn the device to before the hinge moves: a replay's settings carry
    /// none (a sweep's do), so a hand replay given an `orientation` turns the device first.
    pub fn turn_first(&self) -> Option<Orientation> {
        self.target.orientation.filter(|_| self.motion == Motion::Hand)
    }

    /// The display tool's flags for this fold: `swap ...` or `replay ...`, for its `parse`.
    pub fn args(&self) -> Vec<String> {
        match self.motion {
            Motion::Sweep => self.swap_args(),
            Motion::Hand => self.replay_args(),
        }
    }
}

/// The settings the display tool's `parse` printed (SpringBoard's own parser's, as hex), or the
/// error it printed (`unavailable: ...` and `invalid: ...` stay recognizable to callers).
pub fn parsed_settings(stdout: &str, stderr: &str) -> Result<String, String> {
    let line = last_line(stdout);
    match line.strip_prefix("settings ") {
        Some(hex) if !hex.is_empty() && hex.len() % 2 == 0 && hex.bytes().all(|b| b.is_ascii_hexdigit()) => Ok(hex.to_string()),
        _ => Err(said(line, stderr)),
    }
}

/// Whether the display tool's `swap` or `replay` finished (`swap ok`, `replay ok`), else what it
/// printed.
pub fn tool_finished(stdout: &str, stderr: &str) -> Result<(), String> {
    let line = last_line(stdout);
    if matches!(line, "swap ok" | "replay ok") { Ok(()) } else { Err(said(line, stderr)) }
}

fn last_line(stdout: &str) -> &str {
    stdout.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

fn said(line: &str, stderr: &str) -> String {
    if line.is_empty() { stderr.trim().to_string() } else { line.to_string() }
}

/// The settings struct's size, in bytes, for a display tool verb (`swap`, `replay`), as the tool
/// knows them (iOS 27.1 and 27.2); its `parse` refuses a runtime whose methods take another size.
pub fn settings_size(verb: &str) -> Option<usize> {
    match verb {
        "swap" => Some(64),
        "replay" => Some(120),
        _ => None,
    }
}

/// How many parsed settings simee keeps beside the tool, the least recently used dropped first.
pub const KEPT_ENTRIES: usize = 32;

/// What one kept settings line is for: the display tool build (its file name, which carries its
/// source hash), the runtime and its build (a respin keeps the identifier), and the flags.
#[derive(Clone, Copy, Debug)]
pub struct KeptKey<'a> {
    pub tool: &'a str,
    pub runtime: &'a str,
    pub build: &'a str,
    pub flags: &'a [String],
}

impl KeptKey<'_> {
    fn fields(&self) -> [String; 4] {
        [self.tool.to_owned(), self.runtime.to_owned(), self.build.to_owned(), self.flags.join(" ")]
    }

    /// The hex a kept line for these flags must hold: the verb's struct, two digits a byte.
    fn hex_ok(&self, hex: &str) -> bool {
        let size = self.flags.first().and_then(|verb| settings_size(verb));
        size.is_some_and(|n| hex.len() == n * 2) && hex.bytes().all(|b| b.is_ascii_hexdigit())
    }
}

/// The settings the display tool's `parse` printed for one [`KeptKey`], as simee keeps them beside
/// the tool (loading SpringBoard's parser takes seconds; sending takes 0.3 s): one line each, the
/// key's fields and the hex, tab-separated.
pub fn settings_line(key: &KeptKey, hex: &str) -> String {
    format!("{}\t{hex}\n", key.fields().join("\t"))
}

/// A kept line's key fields and hex, when it is one (five tab-separated fields).
fn kept_fields(line: &str) -> Option<([&str; 4], &str)> {
    let mut parts = line.split('\t');
    let fields = [parts.next()?, parts.next()?, parts.next()?, parts.next()?];
    let hex = parts.next()?;
    parts.next().is_none().then_some((fields, hex))
}

/// The kept settings for `key` in `kept` ([`settings_line`]'s lines), the last one written
/// winning; a line whose hex isn't the verb's struct size is no answer.
pub fn kept_settings(kept: &str, key: &KeptKey) -> Option<String> {
    let want = key.fields();
    kept.lines().rev().find_map(|line| {
        let (fields, hex) = kept_fields(line)?;
        (fields == want.each_ref().map(String::as_str) && key.hex_ok(hex)).then(|| hex.to_string())
    })
}

/// `kept` with `key`'s lines dropped and, given `hex`, one line for it last (the most recently
/// used), malformed lines dropped, and at most [`KEPT_ENTRIES`] lines (the oldest go).
pub fn kept_with(kept: &str, key: &KeptKey, hex: Option<&str>) -> String {
    let want = key.fields();
    let mut lines: Vec<String> = kept
        .lines()
        .filter(|line| kept_fields(line).is_some_and(|(fields, _)| fields != want.each_ref().map(String::as_str)))
        .map(|line| format!("{line}\n"))
        .collect();
    lines.extend(hex.map(|hex| settings_line(key, hex)));
    let drop = lines.len().saturating_sub(KEPT_ENTRIES);
    lines.drain(..drop);
    lines.concat()
}

/// A runtime's build (`ProductBuildVersion`) from its `System/Library/CoreServices/SystemVersion.plist`
/// (an XML property list).
pub fn runtime_build(plist: &str) -> Option<String> {
    let (_, rest) = plist.split_once("<key>ProductBuildVersion</key>")?;
    let (_, rest) = rest.split_once("<string>")?;
    let (build, _) = rest.split_once("</string>")?;
    let build = build.trim();
    (!build.is_empty() && !build.contains(['\t', '\n'])).then(|| build.to_owned())
}

/// The `log stream` / `log show` predicate for SpringBoard's hinge pose lines, which carry its
/// angle: `DCMPose: 88.8° (0.49 fold:0.49): ...`, `COMPLETED: ... | 180.0° (1.00 fold:1.00):
/// openFlat`, and, when a sweep stops short of either end, `Hinge stalled at 70.00°; swap boundary
/// ...`; where a sweep goes (`absoluteSweeping (100.0 -> 180.0 over 0.42s, ...)`); and its display
/// tool service's `swap request from <...; displaytool-...:<pid>; ...>`,
/// which says which request the lines after it belong to.
pub const POSE_LOG_PREDICATE: &str = "process == \"SpringBoard\" AND (eventMessage CONTAINS \"° (\" OR eventMessage CONTAINS \"stalled at\" \
     OR eventMessage CONTAINS \"absoluteSweeping (\" OR eventMessage CONTAINS \"request from\")";

/// How far back `rotate` reads SpringBoard's log for where the hinge rests (`log show --last`):
/// the running SpringBoard's life, `now_s - started_s` seconds rounded up to whole minutes plus one
/// (the log's own clock and the host's may differ by a moment), but at most [`REST_READ_MAX_S`]
/// back: a SpringBoard that has been up for days isn't read for days (a day's read takes about six
/// seconds). Past the cap with no pose in it, the caller reads the whole life once ([`log_window`])
/// before the lit screen decides. Reading takes about a second a few minutes back (iOS 27.2).
pub fn rest_window(now_s: u64, started_s: u64) -> String {
    log_window(now_s.saturating_sub(started_s).min(REST_READ_MAX_S))
}

/// `log show --last` for the past `secs` seconds, rounded up to whole minutes plus one.
pub fn log_window(secs: u64) -> String {
    format!("{}m", secs.div_ceil(60) + 1)
}

/// The most of SpringBoard's life [`rest_window`] reads: one hour.
pub const REST_READ_MAX_S: u64 = 3600;

/// Whether the lit screen ([`lit_rest`]) rules out a kept rest angle: the outer screen alone lit
/// can't be an angle past the opening boundary (85°), nor the inner one alone below the closing
/// boundary (20°). Between them either screen may be in use, so nothing is contradicted. It means
/// another tool moved the hinge since simee kept the angle.
pub fn contradicts_lit(kept: f64, lit: Option<f64>) -> bool {
    match lit {
        Some(l) if l <= CLOSED => kept > SWAP_OPEN,
        Some(_) => kept < SWAP_CLOSE,
        None => false,
    }
}

/// SpringBoard's swap boundaries: the hinge opening past one lands on the inner screen, closing
/// below the other on the outer.
const SWAP_OPEN: f64 = 85.0;
const SWAP_CLOSE: f64 = 20.0;

/// The SpringBoard process a compact log line came from (`SpringBoard[<pid>:<tid>]`).
fn springboard_pid(line: &str) -> Option<i32> {
    let (_, rest) = line.split_once("SpringBoard[")?;
    rest.split_once(':')?.0.parse().ok()
}

/// Whether `line` is SpringBoard's display tool service taking a request (`SBDisplayToolService:
/// swap request from ...`) from the process `pid`. Other services log `request from` too
/// (BulletinBoard's `connection request from`, at boot), and those aren't a request's start.
fn request_from(line: &str, pid: Option<i32>) -> bool {
    line.split_once("SBDisplayToolService: ")
        .and_then(|(_, rest)| rest.split_once(" request from "))
        .is_some_and(|(_, rest)| pid.is_none_or(|pid| rest.contains(&format!(":{pid};"))))
}

/// The pose lines of the display tool request the process `pid` made: from SpringBoard's line
/// taking it to the next request's (another fold's or turn's lines aren't this one's); none when
/// SpringBoard didn't log taking it.
pub fn request_lines(lines: &[String], pid: i32) -> &[String] {
    let Some(start) = lines.iter().position(|l| l.contains("SpringBoard") && request_from(l, Some(pid))) else {
        return &[];
    };
    let rest = &lines[start..];
    let end = rest.iter().skip(1).position(|l| l.contains("SpringBoard") && request_from(l, None)).map_or(rest.len(), |i| i + 1);
    &rest[..end]
}

/// How far one request's lines ([`request_lines`]) have got, in SpringBoard's order: it takes the
/// request, logs where the sweep goes (`absoluteSweeping`), then, when the sweep moves the content,
/// `STARTING` (30 ms later, 0.1 s or more on a slow sweep) and, when the transition ends,
/// `COMPLETED` or `CANCELLED` (0.6 s later for a close, 0.8 s for a tent).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestState {
    /// Nothing yet says where it ends: wait for more lines.
    Open,
    /// Only the sweep's start: no transition has started, and a `STARTING` may still follow. Done
    /// once a quiet gap passes with no line (a sweep that moves no content logs nothing more).
    Swept,
    /// The lines say where it ended: a transition that started has `COMPLETED` or been
    /// `CANCELLED`, or, with none started, the hinge stalled or reached an end.
    Ended,
}

/// [`RequestState`] of one request's lines.
pub fn request_state(lines: &[String]) -> RequestState {
    let sb = || lines.iter().filter(|l| l.contains("SpringBoard"));
    if sb().any(|l| l.contains("STARTING:") || l.contains("transitioning ")) {
        if sb().any(|l| l.contains("COMPLETED:") || l.contains("CANCELLED:")) { RequestState::Ended } else { RequestState::Open }
    } else if sb().any(|l| end_line(l)) {
        RequestState::Ended
    } else if sb().any(|l| l.contains(SWEEPING)) {
        RequestState::Swept
    } else {
        RequestState::Open
    }
}

/// The hinge angle SpringBoard logged last in `lines` (its compact log lines) where the hinge
/// stopped: the last `<degrees>° (` or `stalled at <degrees>°` on the last end line (`end_line`),
/// 0-180°. Where a sweep was going (`absoluteSweeping`) is the request echoed back, not where it
/// stopped, and an orientation deferral's `currentPose` can be logged mid-sweep: both are left out.
pub fn logged_angle<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<f64> {
    lines.into_iter().filter(|l| l.contains("SpringBoard") && end_line(l)).filter_map(angle_in).last()
}

/// Where the log of the SpringBoard process `springboard` says the hinge rests now: its last
/// settled pose, an orientation deferral's `currentPose` and a sweep's target included, 0-180°.
/// Another SpringBoard's lines (an earlier boot's or a respring's: the log outlives them) are
/// left out.
pub fn resting_angle<'a>(lines: impl IntoIterator<Item = &'a str>, springboard: i32) -> Option<f64> {
    rested(lines, springboard).map(|(angle, _)| angle)
}

/// [`resting_angle`], and whether the line that says so is one the hinge stopped at (a pose, a
/// transition's end or a stall) rather than a sweep's target or an orientation deferral's pose.
pub fn rested<'a>(lines: impl IntoIterator<Item = &'a str>, springboard: i32) -> Option<(f64, bool)> {
    lines
        .into_iter()
        .filter(|l| springboard_pid(l) == Some(springboard) && (l.contains("currentPose:") || settled_line(l)))
        .filter_map(|l| angle_in(l).map(|a| (a, end_line(l))))
        .last()
}

/// Where a fold to `target` left the hinge when no end for it was read as it moved, with what says so
/// (`fold`'s `angle_source`, #5916). `moved` is whether its sweep went anywhere ([`swept`]) and
/// `resting` what SpringBoard's log says after it ([`rested`]):
/// - `springboard`: the end SpringBoard logged for the sweep, read late;
/// - `springboard_sweep`: the sweep's own target. SpringBoard logs no pose for a sweep that crosses no
///   swap boundary, and answers once the sweep is over;
/// - `springboard_current`: the hinge was there already, by SpringBoard's own account;
/// - `screen`: SpringBoard's log holds no pose, no sweep went anywhere and the target is one of the two
///   ends, whose screen alone is lit (`lit`, [`lit_rest`]);
/// - `requested`: nothing read says so, and the angle is the request's.
pub fn unmoved(target: f64, moved: bool, resting: Option<(f64, bool)>, lit: Option<f64>) -> (f64, &'static str) {
    match resting {
        Some((at, ended)) if (at - target).abs() <= 1.0 => match (moved, ended) {
            (false, _) => (at, "springboard_current"),
            (true, true) => (at, "springboard"),
            (true, false) => (at, "springboard_sweep"),
        },
        Some(_) => (target, "requested"),
        None if !moved && expected_screen(target).is_some() && lit.and_then(expected_screen) == expected_screen(target) => {
            (target, "screen")
        }
        None => (target, "requested"),
    }
}

/// Whether `lines` say a sweep went anywhere: SpringBoard logs one from where the hinge is to where it
/// is, too (`absoluteSweeping (100.0 -> 100.0 ...`).
pub fn swept<'a>(lines: impl IntoIterator<Item = &'a str>) -> bool {
    lines.into_iter().any(|l| {
        let Some((_, sweep)) = l.split_once(SWEEPING) else { return false };
        let from = sweep.split_once(" -> ").and_then(|(from, _)| from.trim().parse::<f64>().ok());
        from.zip(angle_in(l)).is_none_or(|(from, to)| (from - to).abs() > 1.0)
    })
}

/// Where the hinge rests by the lit screen, for a SpringBoard whose log shows no pose (iOS 27.2
/// logs `fullyClosed` as it starts, so a log that dropped its lines or a runtime that doesn't): only
/// the inner screen lit is open flat, only the outer one closed; both or neither (mid-sweep,
/// booting) says nothing.
pub fn lit_rest(outer_lit: bool, inner_lit: bool) -> Option<f64> {
    match (outer_lit, inner_lit) {
        (false, true) => Some(OPEN),
        (true, false) => Some(CLOSED),
        _ => None,
    }
}

/// The file in the network shaper's cache directory that [`poses_with`]'s lines are kept in.
pub const POSES_FILE: &str = "duo-poses";

/// How many devices' rest angles simee keeps beside the display tool, the least recently used
/// dropped first.
pub const KEPT_POSES: usize = 32;

/// Where a device's hinge rests as simee left it, kept beside the display tool so a later
/// `rotate` (another process too) skips reading SpringBoard's log: one line per device, its UDID,
/// SpringBoard's pid and start time (a respring or a reboot is another SpringBoard, and its
/// hinge isn't where this one left it), the angle and when it was written (Unix seconds),
/// tab-separated.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct KeptPose<'a> {
    pub udid: &'a str,
    pub springboard: i32,
    pub started_s: u64,
}

impl KeptPose<'_> {
    fn fields(&self) -> [String; 3] {
        [self.udid.to_owned(), self.springboard.to_string(), self.started_s.to_string()]
    }
}

/// The kept angle for `key` in `kept` ([`poses_with`]'s lines); a line for another SpringBoard of
/// the same device is no answer.
pub fn kept_pose(kept: &str, key: &KeptPose) -> Option<f64> {
    kept_pose_at(kept, key).map(|(angle, _)| angle)
}

/// [`kept_pose`] with the Unix second it was written: a pose line SpringBoard logged since is newer.
pub fn kept_pose_at(kept: &str, key: &KeptPose) -> Option<(f64, u64)> {
    let want = key.fields();
    kept.lines()
        .rev()
        .find_map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            let [udid, pid, started, angle, at] = parts[..] else { return None };
            if [udid, pid, started] != want.each_ref().map(String::as_str) {
                return None;
            }
            Some((angle.parse::<f64>().ok()?, at.parse::<u64>().ok()?))
        })
        .filter(|(a, _)| (CLOSED..=OPEN).contains(a))
}

/// Seconds for which the last sweep of `udid` kept in `kept` still holds the pose against the relay ([`SWEEP_LOCK_S`]),
/// whichever SpringBoard it was told. `None` when none does.
pub fn held_s(kept: &str, udid: &str, now_s: u64) -> Option<u64> {
    let at = kept.lines().rev().find(|l| l.split('\t').next() == Some(udid))?.split('\t').nth(4)?.parse::<u64>().ok()?;
    SWEEP_LOCK_S.checked_sub(now_s.saturating_sub(at)).filter(|left| *left > 0)
}

/// `kept` with the device's line dropped and, given `angle`, one for `key` last (the most recently
/// used), malformed lines dropped, at most [`KEPT_POSES`] lines (the oldest go). `None` forgets the
/// device: a fold about to move its hinge.
pub fn poses_with(kept: &str, key: &KeptPose, angle: Option<f64>, at_s: u64) -> String {
    let mut lines: Vec<String> = kept
        .lines()
        .filter(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            parts.len() == 5 && parts[0] != key.udid && !parts[0].is_empty()
        })
        .map(|line| format!("{line}\n"))
        .collect();
    lines.extend(angle.map(|a| format!("{}\t{a}\t{at_s}\n", key.fields().join("\t"))));
    let drop = lines.len().saturating_sub(KEPT_POSES);
    lines.drain(..drop);
    lines.concat()
}

/// Whether a pose line says where the hinge stopped ([`end_line`]), or where a sweep goes
/// (`absoluteSweeping (100.0 -> 180.0 ...)`: a sweep that moves no content logs no pose at all,
/// only this). A mid-sweep pose (`DCMPose: 84.3° ... closed+toClosed`) isn't where it ended.
fn settled_line(line: &str) -> bool {
    end_line(line) || line.contains(SWEEPING)
}

/// Whether a pose line is one SpringBoard logs where the hinge stopped: a display transition that
/// ended (`COMPLETED`, `CANCELLED`), a stall, or a pose at either end (`fullyClosed`, `openFlat`),
/// but not an orientation deferral's `currentPose` (logged mid-sweep too).
fn end_line(line: &str) -> bool {
    !line.contains("currentPose:")
        && ["COMPLETED:", "CANCELLED:", "stalled at", "): fullyClosed", "): openFlat"].iter().any(|m| line.contains(m))
}

/// What SpringBoard's display tool coordinator logs as a sweep starts: `absoluteSweeping (<from> ->
/// <to> over <seconds>s, position=<0-1>)`.
const SWEEPING: &str = "absoluteSweeping (";

/// What the message of one of SpringBoard's pose lines ([`POSE_LOG_PREDICATE`]) says of the hinge.
#[derive(Clone, Debug, PartialEq)]
pub enum HingeLine {
    /// A sweep starts: the hinge goes from one angle to another at an even pace in this many seconds.
    Sweep { from: f64, to: f64, seconds: f64 },
    /// The hinge is at `angle`, in the pose SpringBoard calls `state` (`closed+toOpen`, `openFlat`);
    /// `None` where a stall names none.
    Pose { angle: f64, state: Option<String> },
}

impl HingeLine {
    /// `None` for a line that says no angle of its own time: a request, and an orientation
    /// deferral's `currentPose`, which is the pose SpringBoard logged last.
    pub fn parse(message: &str) -> Option<HingeLine> {
        if let Some((_, sweep)) = message.split_once(SWEEPING) {
            let (from, rest) = sweep.split_once(" -> ")?;
            let (to, rest) = rest.split_once(" over ")?;
            let number = |s: &str| s.trim().parse::<f64>().ok().filter(|v| v.is_finite());
            let angle = |s: &str| number(s).map(|a| a.clamp(CLOSED, OPEN));
            // A sweep of no stated length (or a nonsensical one) is over at once.
            let seconds = rest.split_once('s').and_then(|(s, _)| number(s)).unwrap_or(0.0).clamp(0.0, MAX_DURATION);
            return Some(HingeLine::Sweep { from: angle(from)?, to: angle(to)?, seconds });
        }
        if message.contains("currentPose:") {
            return None;
        }
        let angle = angle_in(message)?;
        let state = message.split_once("° (").and_then(|(_, rest)| rest.split_once("): ")).map(|(_, state)| {
            let end = state.find([' ', '[']).unwrap_or(state.len());
            state[..end].to_owned()
        });
        Some(HingeLine::Pose { angle, state: state.filter(|s| !s.is_empty()) })
    }
}

/// The screen SpringBoard's pose lines say the content moved to, for a device that showed `before`
/// when they started: the primary one of the last display transition that `COMPLETED`
/// (`.cover:pri .inner:off`), else `before` when SpringBoard logged a pose but no transition (the
/// hinge moved without crossing its swap boundary), else `None` (nothing logged).
pub fn logged_screen<'a>(before: Screen, lines: impl IntoIterator<Item = &'a str> + Clone) -> Option<Screen> {
    let posed = || lines.clone().into_iter().any(|l| l.contains("SpringBoard") && angle_in(l).is_some());
    moved_to(lines.clone()).or_else(|| posed().then_some(before))
}

/// The primary screen of the last display transition SpringBoard's lines say is over. One that was
/// canceled (the hinge stopped short) names the primary screen too.
pub fn moved_to<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<Screen> {
    let over = |line: &'a str| line.split_once("COMPLETED:").or_else(|| line.split_once("CANCELLED:"));
    lines
        .into_iter()
        .filter(|l| l.contains("SpringBoard"))
        .filter_map(|line| {
            let (_, transition) = over(line)?;
            let inner = transition.contains(".inner:pri").then_some(Screen::Inner);
            inner.or_else(|| transition.contains(".cover:pri").then_some(Screen::Outer))
        })
        .last()
}

/// The last `<degrees>° (` in a line, or where it says the hinge `stalled at <degrees>°`, clamped to
/// 0-180° (SpringBoard's poses stray a degree past either end).
fn angle_in(line: &str) -> Option<f64> {
    if let Some((_, rest)) = line.split_once(SWEEPING).and_then(|(_, sweep)| sweep.split_once("-> ")) {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        return digits.parse::<f64>().ok().filter(|a| a.is_finite()).map(|a| a.clamp(CLOSED, OPEN));
    }
    if let Some((_, rest)) = line.split_once("stalled at ") {
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit() || *c == '.').collect();
        if let Some(a) = digits.parse::<f64>().ok().filter(|a| (CLOSED..=OPEN).contains(a)) {
            return Some(a);
        }
    }
    line.match_indices("° (")
        .filter_map(|(at, _)| {
            let head = &line[..at];
            let start = head.rfind(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).map_or(0, |i| i + 1);
            head[start..].parse::<f64>().ok().filter(|a| a.is_finite() && (CLOSED - 1.0..=OPEN + 1.0).contains(a))
        })
        .last()
        .map(|a| a.clamp(CLOSED, OPEN))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_second_built_in_screen_is_the_duo_s_alone() {
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        let phone = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
        for which in [Display::Builtin(Screen::Outer), Display::Builtin(Screen::Inner)] {
            assert_eq!(check_builtin(which, duo), Ok(()));
            let e = check_builtin(which, phone).expect_err("one screen");
            assert!(e.contains("this device has one built-in screen"), "{e}");
        }
        assert!(check_builtin(Display::Builtin(Screen::Outer), phone).expect_err("outer").starts_with("display=outer"));
        assert_eq!(check_builtin(Display::Active, phone), Ok(()));
        assert_eq!(check_builtin(Display::CarPlay, phone), Ok(()));
    }

    use std::time::{Duration, Instant};

    #[test]
    fn a_fold_never_shows_a_screen_at_the_other_ones_turn() {
        let (start, ms) = (std::time::Instant::now(), std::time::Duration::from_millis);
        let (outer, inner) = ((Screen::Outer, Rotation::Deg0), (Screen::Inner, Rotation::Deg90));
        let mut f = Facing::default();
        assert_eq!(f.look(outer.0, outer.1, start), outer);
        // Unfolding: the new turn is read 300 ms before the inner screen lights.
        assert_eq!(f.look(Screen::Outer, Rotation::Deg90, start + ms(10)), outer);
        assert!(f.holding(), "looked at again though no frame comes");
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(310)), inner);
        assert!(!f.holding());
        // Folding: the outer screen lights first, and its turn follows.
        assert_eq!(f.look(Screen::Outer, Rotation::Deg90, start + ms(1000)), inner, "until the read settles");
        assert_eq!(f.look(Screen::Outer, Rotation::Deg0, start + ms(1050)), outer);
        // A swap whose turn stays, and a turn with no fold, show a little later.
        assert_eq!(f.look(Screen::Inner, Rotation::Deg0, start + ms(2000)), outer);
        assert_eq!(f.look(Screen::Inner, Rotation::Deg0, start + ms(2000) + SWAP_WAIT), (Screen::Inner, Rotation::Deg0));
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(3000)), (Screen::Inner, Rotation::Deg0));
        assert_eq!(f.look(Screen::Inner, Rotation::Deg90, start + ms(3000) + TURN_HOLD), inner);
    }

    #[test]
    fn a_picture_taken_on_its_own_goes_on_from_the_last_one() {
        let now = std::time::Instant::now();
        let mut first = Facing::from(None);
        assert_eq!(first.look(Screen::Inner, Rotation::Deg90, now), (Screen::Inner, Rotation::Deg90));
        assert!(!first.holding(), "nothing to compare with: as read");
        let last = Some((Screen::Outer, Rotation::Deg0));
        let mut turning = Facing::from(last);
        turning.look(Screen::Outer, Rotation::Deg90, now);
        assert!(turning.holding(), "a fold may be under way");
        let mut unfolded = Facing::from(last);
        assert_eq!(unfolded.look(Screen::Inner, Rotation::Deg90, now), (Screen::Inner, Rotation::Deg90));
        assert!(!unfolded.holding(), "folded long ago: at once");
        // A fold known to be under way is waited for longer than a turn that may be real.
        let mut folding = Facing::folding(last);
        folding.look(Screen::Outer, Rotation::Deg90, now);
        assert_eq!(folding.look(Screen::Outer, Rotation::Deg90, now + TURN_HOLD * 2), (Screen::Outer, Rotation::Deg0));
        assert!(folding.holding());
        assert_eq!(folding.look(Screen::Inner, Rotation::Deg90, now + TURN_HOLD * 3), (Screen::Inner, Rotation::Deg90));
        assert!(!folding.holding());
    }

    #[test]
    fn an_unfold_whose_read_lands_first_never_turns_the_outer_screen() {
        // Measured (#3054): the read turns landscape-right while the outer screen still shows; the
        // inner screen lights about 300 ms later, upright at that turn.
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::First, Rotation::Deg0, Rotation::Deg0, t0), Step::Turn(Rotation::Deg0));
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg90, ms(100)), Step::Keep, "the outer screen keeps its turn");
        assert!(hold.holding());
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg90, ms(350)), Step::Keep, "still within the hold");
        assert_eq!(
            hold.look(Look::Swap, Rotation::Deg0, Rotation::Deg90, ms(400)),
            Step::Turn(Rotation::Deg90),
            "the inner screen, upright"
        );
        assert!(!hold.holding());
    }

    #[test]
    fn a_fold_whose_swap_lands_first_waits_for_its_read() {
        // Measured (#3054): the outer screen lights while the read still says landscape-right,
        // and the read goes back to portrait about 50 ms later.
        let t0 = Instant::now();
        let ms = |n| t0 + Duration::from_millis(n);
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Swap, Rotation::Deg90, Rotation::Deg90, t0), Step::Wait, "the old, black screen stays");
        assert!(hold.holding());
        assert_eq!(hold.look(Look::Swap, Rotation::Deg90, Rotation::Deg90, ms(50)), Step::Wait);
        assert_eq!(hold.look(Look::Swap, Rotation::Deg90, Rotation::Deg0, ms(100)), Step::Turn(Rotation::Deg0), "the read caught up");
        assert!(!hold.holding());
    }

    #[test]
    fn a_fold_whose_read_lands_first_never_turns_the_inner_screen() {
        let t0 = Instant::now();
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Same, Rotation::Deg90, Rotation::Deg0, t0), Step::Keep, "the inner screen keeps its turn");
        assert_eq!(hold.look(Look::Swap, Rotation::Deg90, Rotation::Deg0, t0 + Duration::from_millis(180)), Step::Turn(Rotation::Deg0));
        assert!(!hold.holding());
    }

    #[test]
    fn a_swap_whose_read_never_changes_shows_once_its_wait_ends() {
        // Measured (#3054): held landscape-left, the home screen stays portrait folded and unfolded.
        let t0 = Instant::now();
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Swap, Rotation::Deg0, Rotation::Deg0, t0), Step::Wait);
        assert_eq!(hold.look(Look::Swap, Rotation::Deg0, Rotation::Deg0, t0 + SWAP_WAIT), Step::Turn(Rotation::Deg0));
        assert!(!hold.holding());
    }

    #[test]
    fn a_swap_that_goes_away_starts_its_wait_over() {
        // Both screens black mid-swap: the view keeps its screen, and the next swap waits anew.
        let t0 = Instant::now();
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Swap, Rotation::Deg0, Rotation::Deg0, t0), Step::Wait);
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg0, t0 + SWAP_WAIT), Step::Keep);
        assert!(!hold.holding());
        assert_eq!(hold.look(Look::Swap, Rotation::Deg0, Rotation::Deg0, t0 + SWAP_WAIT * 2), Step::Wait);
    }

    #[test]
    fn a_turn_with_no_swap_shows_once_the_hold_ends() {
        let t0 = Instant::now();
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg270, t0), Step::Keep);
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg270, t0 + TURN_HOLD), Step::Turn(Rotation::Deg270));
        assert!(!hold.holding());
    }

    #[test]
    fn a_read_that_changes_again_restarts_its_hold_and_one_that_returns_drops_it() {
        let t0 = Instant::now();
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg90, t0), Step::Keep);
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg270, t0 + TURN_HOLD), Step::Keep, "a different read starts over");
        assert_eq!(hold.look(Look::Same, Rotation::Deg0, Rotation::Deg0, t0 + TURN_HOLD * 2), Step::Keep, "back where it was");
        assert!(!hold.holding());
    }

    #[test]
    fn a_steady_screen_keeps_its_turn() {
        // Neighboring behavior: a read equal to the turn shown changes nothing.
        let mut hold = TurnHold::default();
        assert_eq!(hold.look(Look::Same, Rotation::Deg90, Rotation::Deg90, Instant::now()), Step::Keep);
        assert!(!hold.holding());
    }

    fn frame(w: usize, h: usize, px: [u8; 4]) -> Vec<u8> {
        px.repeat(w * h)
    }

    #[test]
    fn black_and_near_black_frames_are_not_lit_and_dark_ones_are() {
        assert!(!lit(&frame(64, 64, [0, 0, 0, 255]), 64, 64, 256, 16), "black");
        assert!(!lit(&frame(64, 64, [8, 6, 8, 255]), 64, 64, 256, 16), "the panel's own near-black");
        // A dark wallpaper is dark, not blank; alpha alone counts for nothing.
        assert!(lit(&frame(64, 64, [20, 20, 28, 255]), 64, 64, 256, 16), "dark wallpaper");
        assert!(!lit(&frame(64, 64, [0, 0, 0, 0xff]), 64, 64, 256, 1));
        // A status bar's few lit pixels on black: lit, wherever the grid meets them.
        let mut bar = frame(64, 64, [0, 0, 0, 255]);
        for x in 0..64 {
            bar[x * 4..x * 4 + 3].copy_from_slice(&[255, 255, 255]);
        }
        assert!(lit(&bar, 64, 64, 256, 16), "a lit row");
        // Any channel order: a pure blue (BGRA's first byte, RGBA's third) is lit.
        assert!(lit(&frame(8, 8, [200, 0, 0, 255]), 8, 8, 32, 1) && lit(&frame(8, 8, [0, 0, 200, 255]), 8, 8, 32, 1));
    }

    #[test]
    fn lit_reads_rows_by_their_stride_and_survives_a_short_buffer() {
        // Two rows of 2 pixels with 4 bytes of padding each: the padding is never read.
        let mut px = vec![0u8; 2 * 12];
        px[8..12].copy_from_slice(&[255, 255, 255, 255]);
        assert!(!lit(&px, 2, 2, 12, 1), "padding isn't a pixel");
        px[12..16].copy_from_slice(&[255, 0, 0, 255]);
        assert!(lit(&px, 2, 2, 12, 1), "the second row's first pixel");
        assert!(!lit(&[], 100, 100, 400, 16), "no pixels: nothing shows");
        assert!(!lit(&px[..4], 2, 2, 12, 1), "a short buffer reads what it has");
    }

    #[test]
    fn only_ios_27_1_and_later_runtimes_have_the_duo() {
        let rt = |v: &str| format!("com.apple.CoreSimulator.SimRuntime.{v}");
        for yes in ["iOS-27-1", "iOS-27-2", "iOS-27-2-iPhone19-4", "iOS-28-0", "iOS-28"] {
            assert!(runtime_has_duo(&rt(yes)), "{yes}");
        }
        for no in ["iOS-26-5", "iOS-27-0", "iOS-27", "watchOS-27-2", "tvOS-27-2", "xrOS-27-2"] {
            assert!(!runtime_has_duo(&rt(no)), "{no}");
        }
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        let fits = |id: &str| {
            crate::form_factor::runtime_fits_profile(crate::platform::Platform::Ios, crate::form_factor::FormFactor::Foldable, duo, &rt(id))
        };
        assert!(fits("iOS-27-1") && !fits("iOS-27-0") && !fits("watchOS-27-2"));
    }

    use super::*;

    const DUO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";

    /// What each screen's `uiOrientation` read after a sweep told `-deviceOrientation=t`, on an
    /// iPhone Duo (iOS 27.2, Safari in front, 2026-12-11): the cover swaps the landscapes, the
    /// inner screen reads a quarter on.
    fn measured_ui(screen: Screen, t: Orientation) -> Orientation {
        use Orientation::*;
        match (screen, t) {
            (Screen::Outer, Portrait) => Portrait,
            (Screen::Outer, LandscapeRight) => LandscapeLeft,
            (Screen::Outer, LandscapeLeft) => LandscapeRight,
            (Screen::Outer, PortraitUpsideDown) => PortraitUpsideDown,
            (Screen::Inner, Portrait) => LandscapeRight,
            (Screen::Inner, LandscapeRight) => PortraitUpsideDown,
            (Screen::Inner, PortraitUpsideDown) => LandscapeLeft,
            (Screen::Inner, LandscapeLeft) => Portrait,
        }
    }

    fn raw_of(screen: Screen) -> (u32, u32) {
        if screen == Screen::Inner { INNER_PX } else { OUTER_PX }
    }

    #[test]
    fn a_duo_turns_on_from_the_orientation_its_lit_screen_shows() {
        // The inner screen reads landscape-right in portrait: its panel is stored a quarter off.
        assert_eq!(shown_orientation(DUO, INNER_PX, Orientation::LandscapeRight), Orientation::Portrait);
        assert_eq!(shown_orientation(DUO, INNER_PX, Orientation::PortraitUpsideDown), Orientation::LandscapeRight);
        assert_eq!(shown_orientation(DUO, OUTER_PX, Orientation::LandscapeLeft), Orientation::LandscapeLeft);
        // Any other device reads its interface as it is.
        assert_eq!(
            shown_orientation("com.apple.CoreSimulator.SimDeviceType.iPhone-17", (1206, 2622), Orientation::LandscapeLeft),
            Orientation::LandscapeLeft
        );
    }

    #[test]
    fn a_sweep_rotate_lands_where_it_was_asked_on_either_screen() {
        for screen in [Screen::Outer, Screen::Inner] {
            for o in Orientation::ALL {
                let told = sweep_orientation(screen, o);
                let landed = shown_orientation(DUO, raw_of(screen), measured_ui(screen, told));
                assert_eq!(landed, o, "{} screen asked for {}", screen.as_str(), o.as_str());
            }
        }
    }

    #[test]
    fn the_cover_screen_swaps_the_sweeps_landscapes() {
        assert_eq!(sweep_orientation(Screen::Outer, Orientation::LandscapeRight), Orientation::LandscapeLeft);
        assert_eq!(sweep_orientation(Screen::Outer, Orientation::LandscapeLeft), Orientation::LandscapeRight);
        assert_eq!(sweep_orientation(Screen::Outer, Orientation::Portrait), Orientation::Portrait);
        for o in Orientation::ALL {
            assert_eq!(sweep_orientation(Screen::Inner, o), o);
        }
    }

    #[test]
    fn a_bare_rotate_steps_clockwise_on_the_lit_screen() {
        // Four bare rotates from portrait visit every orientation on either screen and come back.
        for screen in [Screen::Outer, Screen::Inner] {
            let mut ui = measured_ui(screen, sweep_orientation(screen, Orientation::Portrait));
            let mut seen = Vec::new();
            for _ in 0..4 {
                let next = shown_orientation(DUO, raw_of(screen), ui).clockwise();
                ui = measured_ui(screen, sweep_orientation(screen, next));
                seen.push(shown_orientation(DUO, raw_of(screen), ui));
            }
            use Orientation::*;
            assert_eq!(seen, [LandscapeRight, PortraitUpsideDown, LandscapeLeft, Portrait], "{}", screen.as_str());
        }
    }

    #[test]
    fn a_bare_rotate_walks_past_an_orientation_the_app_refuses() {
        use Orientation::*;
        // The cover screen with an app that has no upside-down: asked for it, the screen keeps
        // landscape-right. Bare rotates from portrait go on to landscape-left and portrait, never
        // stuck asking for upside-down again (#3191 review).
        let refuses = |shown: Orientation, asked: Orientation| if asked == PortraitUpsideDown { shown } else { asked };
        // `duo_rotate` keeps only an ask the screen didn't show (`refused_turn`).
        let (mut shown, mut last, mut cached) = (Portrait, None, None);
        let mut asked = Vec::new();
        for _ in 0..5 {
            let next = bare_step(Some(shown), last, cached);
            let after = refuses(shown, next);
            (last, cached) = (refused_turn(Some(shown), next, Some(after)), Some(next));
            shown = after;
            asked.push(next);
        }
        assert_eq!(asked, [LandscapeRight, PortraitUpsideDown, LandscapeLeft, Portrait, LandscapeRight]);
        // A portrait-only app (or the home screen) keeps portrait: the asks still go round.
        let (mut last, mut asked) = (None, Vec::new());
        for _ in 0..4 {
            let next = bare_step(Some(Portrait), last, None);
            last = refused_turn(Some(Portrait), next, Some(Portrait));
            asked.push(next);
        }
        assert_eq!(asked, [LandscapeRight, PortraitUpsideDown, LandscapeLeft, Portrait]);
    }

    #[test]
    fn a_fold_names_its_orientation_on_the_screen_it_lands_on() {
        use Orientation::*;
        assert_eq!(screen_after(Screen::Inner, CLOSED), Screen::Outer);
        assert_eq!(screen_after(Screen::Outer, OPEN), Screen::Inner);
        assert_eq!(screen_after(Screen::Outer, TENT), Screen::Outer, "a tent from closed keeps the cover");
        assert_eq!(screen_after(Screen::Inner, TENT), Screen::Inner, "and from open the inner screen");
        assert_eq!(screen_after(Screen::Outer, BOOK), Screen::Inner, "a book from closed swaps");
        // `fold closed --orientation landscape-right` lands where `rotate` means by the name.
        let (told, named) = fold_orientation(Screen::Outer, Some(LandscapeRight), None).expect("given");
        assert_eq!((told, named), (LandscapeLeft, LandscapeRight));
        assert_eq!(shown_orientation(DUO, OUTER_PX, measured_ui(Screen::Outer, told)), LandscapeRight);
        assert_eq!(fold_orientation(Screen::Inner, Some(LandscapeRight), None), Some((LandscapeRight, LandscapeRight)));
        // A tent's own orientation goes to the tool as it is; on the cover it's named swapped.
        assert_eq!(fold_orientation(Screen::Outer, None, Some(HINGE_LEVEL)), Some((HINGE_LEVEL, LandscapeLeft)));
        assert_eq!(fold_orientation(Screen::Inner, None, None), None);
    }

    #[test]
    fn the_last_turn_is_kept_per_device_across_processes() {
        use Orientation::*;
        let a = KeptPose { udid: "A", springboard: 41, started_s: 1_700_000_000 };
        let b = KeptPose { udid: "B", springboard: 42, started_s: 1_700_000_000 };
        let turn = LastTurn { from: Some(LandscapeRight), asked: PortraitUpsideDown };
        let kept = turns_with("", "A", Some((&a, turn)));
        let kept = turns_with(&kept, "B", Some((&b, LastTurn { from: None, asked: Portrait })));
        assert_eq!(last_turn(&kept, &a), Some(turn));
        assert_eq!(last_turn(&kept, &b), Some(LastTurn { from: None, asked: Portrait }));
        assert!(has_turn(&kept, "A") && !has_turn(&kept, "C"));
        let kept = turns_with(&kept, "A", None);
        assert_eq!((last_turn(&kept, &a), last_turn(&kept, &b).is_some()), (None, true));
        assert!(!has_turn(&kept, "A"));
        assert_eq!(last_turn("garbage\nA\t41\t1700000000\tportrait\n", &a), None);
    }

    #[test]
    fn a_springboard_restart_forgets_the_refused_turn() {
        use Orientation::*;
        // A respring, a reboot or an erase is another SpringBoard: its screen owes nothing to
        // the ask the last one refused (#3191 re-review).
        let duo = KeptPose { udid: "1F20", springboard: 4242, started_s: 1_700_000_000 };
        let refused = refused_turn(Some(Portrait), LandscapeRight, Some(Portrait)).expect("refused");
        let kept = turns_with("", "1F20", Some((&duo, refused)));
        assert_eq!(last_turn(&kept, &duo), Some(refused));
        assert_eq!(last_turn(&kept, &KeptPose { springboard: 5000, ..duo }), None, "a respring or reboot");
        assert_eq!(last_turn(&kept, &KeptPose { started_s: 1_700_000_100, ..duo }), None, "a reused pid");
        let after = KeptPose { springboard: 5000, ..duo };
        assert_eq!(bare_step(Some(Portrait), last_turn(&kept, &after), None), LandscapeRight);
    }

    #[test]
    fn a_turn_that_showed_then_came_back_steps_plainly() {
        use Orientation::*;
        // Portrait to landscape-right shows; Home brings portrait back. The next bare rotate is
        // the plain clockwise step, not the one past landscape-right (#3191 re-review).
        let first = bare_step(Some(Portrait), None, None);
        assert_eq!(first, LandscapeRight);
        let last = refused_turn(Some(Portrait), first, Some(LandscapeRight));
        assert_eq!(last, None, "a turn the screen showed isn't kept");
        assert_eq!(bare_step(Some(Portrait), last, Some(LandscapeRight)), LandscapeRight);
        // The same for an explicit orientation that showed, and nothing is said of an unread screen.
        assert_eq!(refused_turn(Some(Portrait), LandscapeLeft, Some(LandscapeLeft)), None);
        assert_eq!(refused_turn(Some(Portrait), LandscapeLeft, None), None);
        assert_eq!(refused_turn(None, LandscapeLeft, Some(Portrait)), None);
        assert_eq!(
            refused_turn(Some(LandscapeRight), PortraitUpsideDown, Some(LandscapeRight)),
            Some(LastTurn { from: Some(LandscapeRight), asked: PortraitUpsideDown })
        );
    }

    #[test]
    fn a_tent_is_hinge_level_in_its_own_screens_landscape() {
        use Orientation::*;
        // The hinge-level name: landscape-right on the inner screen, landscape-left on the cover.
        // A tent from closed (the cover) given landscape-right stands the other way up: a 70° book.
        let tent = target(None, None, Some("tent")).expect("tent");
        let on = |screen: Screen, given: Orientation| tent.with_orientation(sweep_orientation(screen, given)).posture_at(TENT);
        assert_eq!(sweep_orientation(Screen::Outer, LandscapeLeft), HINGE_LEVEL);
        assert_eq!(on(Screen::Outer, LandscapeLeft), "tent");
        assert_eq!(on(Screen::Outer, LandscapeRight), "half-opened");
        assert_eq!(on(Screen::Inner, LandscapeRight), "tent");
        assert_eq!(on(Screen::Inner, LandscapeLeft), "half-opened");
    }

    #[test]
    fn a_bare_rotate_steps_from_the_screen_when_something_else_turned_it() {
        use Orientation::*;
        // Another tool turned the screen since simee's last ask: step on from what it shows.
        let last = Some(LastTurn { from: Some(Portrait), asked: LandscapeRight });
        assert_eq!(bare_step(Some(LandscapeLeft), last, Some(LandscapeRight)), Portrait);
        // The turn showed: on from there.
        assert_eq!(bare_step(Some(LandscapeRight), last, Some(LandscapeRight)), PortraitUpsideDown);
        // Unreadable screen: on from what simee last set, else portrait.
        assert_eq!(bare_step(None, last, Some(LandscapeLeft)), Portrait);
        assert_eq!(bare_step(None, None, None), LandscapeRight);
    }

    #[test]
    fn via_picks_the_turn_path() {
        assert_eq!(Via::parse(None), Ok(Via::Auto));
        assert_eq!(Via::parse(Some("relay")), Ok(Via::Relay));
        assert_eq!(Via::parse(Some("sweep")), Ok(Via::Sweep));
        assert!(Via::parse(Some("native")).is_err_and(|e| e.contains("auto|relay|sweep")));
    }

    #[test]
    fn auto_prefers_the_relay_and_falls_back_to_the_sweep() {
        assert_eq!(turn_plan(Via::Auto, None), Ok((vec![TurnPath::Relay, TurnPath::Sweep], None)));
        assert_eq!(turn_plan(Via::Auto, Some("why".into())), Ok((vec![TurnPath::Sweep], Some("why".into()))));
        assert_eq!(turn_plan(Via::Relay, None), Ok((vec![TurnPath::Relay], None)));
        assert!(turn_plan(Via::Relay, Some("why".into())).is_err_and(|e| e.contains("why")));
        assert_eq!(turn_plan(Via::Sweep, None), Ok((vec![TurnPath::Sweep], None)));
        assert_eq!(turn_plan(Via::Sweep, Some("why".into())), Ok((vec![TurnPath::Sweep], None)), "an asked-for sweep reports no fallback");
    }

    #[test]
    fn a_sweep_holds_the_pose_for_a_while() {
        let key = KeptPose { udid: "A", springboard: 7, started_s: 1 };
        let kept = poses_with("B\t1\t1\t0\t100\n", &key, Some(180.0), 50);
        assert_eq!([50, 54, 60, 61, 900].map(|now| held_s(&kept, "A", now)), [Some(11), Some(7), Some(1), None, None]);
        assert_eq!((held_s(&kept, "C", 50), held_s("", "A", 50), held_s("A\tx\n", "A", 50)), (None, None, None));
    }

    #[test]
    fn the_relay_turns_only_where_it_can() {
        use Orientation::*;
        assert_eq!(relay_refusal(LandscapeLeft, None, None), None);
        assert_eq!(relay_refusal(Portrait, None, Some(SWEEP_LOCK_S)), None);
        assert!(relay_refusal(PortraitUpsideDown, None, None).is_some_and(|e| e.contains("portrait-upside-down")));
        assert!(relay_refusal(Portrait, Some("old runtime".into()), None).is_some_and(|e| e.contains("old runtime")));
        assert!(relay_refusal(Portrait, None, Some(3)).is_some_and(|e| e.contains("3 s ago")));
        assert_eq!(relay_nudge(BOOK), None, "between the ends the relay's hinge stays put");
    }

    #[test]
    fn the_relay_holds_the_pose_until_a_sweep_and_again_once_it_takes_it_back() {
        assert!(relay_holds(None, None), "no sweep since SpringBoard started");
        assert!(!relay_holds(Some(100), None), "a sweep took it");
        assert!(!relay_holds(Some(100), Some(90)), "a sweep since the relay's last turn");
        assert!(relay_holds(Some(100), Some(120)), "the relay took it back");
    }

    #[test]
    fn the_relay_takes_the_pose_back_without_leaving_the_end() {
        use Orientation::*;
        let wait = RelayStep::Wait(RELAY_SETTLE);
        assert_eq!(
            relay_takeover(Portrait, CLOSED, LandscapeLeft),
            [RelayStep::Orient(Portrait), RelayStep::Angle(4.0), wait, RelayStep::Angle(CLOSED), wait, RelayStep::Orient(LandscapeLeft)]
        );
        assert_eq!(relay_takeover(LandscapeRight, OPEN, Portrait)[1], RelayStep::Angle(OPENED_FROM));
        assert_eq!(posture(4.0), "closed", "the nudge stays fully closed");
        assert_eq!(posture(OPENED_FROM), "opened", "and open flat");
        assert!(relay_takeover(Portrait, BOOK, LandscapeLeft).is_empty());
    }

    #[test]
    fn the_display_parameter_names_a_screen() {
        assert_eq!(Display::parse(None), Ok(Display::Active));
        assert_eq!(Display::parse(Some("main")), Ok(Display::Active), "main is the screen in use, as before");
        assert_eq!(Display::parse(Some("outer")), Ok(Display::Builtin(Screen::Outer)));
        assert_eq!(Display::parse(Some("inner")), Ok(Display::Builtin(Screen::Inner)));
        assert_eq!(Display::parse(Some("carplay")), Ok(Display::CarPlay));
        assert_eq!(Display::parse(Some("external")), Ok(Display::External));
        assert!(Display::External.on_tvout() && Display::CarPlay.on_tvout() && !Display::Active.on_tvout());
        assert!(Display::parse(Some("hud")).expect_err("unknown").contains("main, outer, inner, carplay or external"));
        assert_eq!((Screen::Outer.as_str(), Screen::Inner.as_str()), ("outer", "inner"));
    }

    #[test]
    fn only_the_iphone_duo_folds() {
        assert!(folds("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo"));
        assert!(!folds("com.apple.CoreSimulator.SimDeviceType.iPhone-17-Pro"));
        assert!(!folds("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo-Max"));
        assert!(!folds(""));
    }

    #[test]
    fn the_inner_screen_is_in_use_only_when_it_alone_is_lit() {
        assert_eq!(active(true, false), Screen::Outer, "folded");
        assert_eq!(active(false, true), Screen::Inner, "unfolded");
        assert_eq!(active(false, false), Screen::Outer, "booting, or a black app: the device type's main screen");
        assert_eq!(active(true, true), Screen::Outer, "mid-sweep");
        // A live view switches only when one screen alone is lit.
        assert_eq!(follow(Screen::Inner, false, false), Screen::Inner);
        assert_eq!(follow(Screen::Inner, true, true), Screen::Inner);
        assert_eq!(follow(Screen::Inner, true, false), Screen::Outer);
        assert_eq!(follow(Screen::Outer, false, true), Screen::Inner);
    }

    #[test]
    fn a_swap_has_not_landed_while_the_old_screen_is_still_the_only_lit_one() {
        use Screen::{Inner, Outer};
        // Unfolding: the outer screen alone is lit before the swap lands.
        assert_eq!(settled(Outer, Some(Inner), true, false), None);
        assert_eq!(settled(Outer, Some(Inner), true, true), None, "mid-sweep");
        assert_eq!(settled(Outer, Some(Inner), false, false), None);
        assert_eq!(settled(Outer, Some(Inner), false, true), Some(Inner));
        // Folding.
        assert_eq!(settled(Inner, Some(Outer), false, true), None);
        assert_eq!(settled(Inner, Some(Outer), true, false), Some(Outer));
        // Already on the expected screen: done at once.
        assert_eq!(settled(Inner, Some(Inner), false, true), Some(Inner));
        // No expectation (an angle between): wait for a change.
        assert_eq!(settled(Outer, None, true, false), None);
        assert_eq!(settled(Outer, None, false, true), Some(Inner));
        assert_eq!(expected_screen(0.0), Some(Outer));
        assert_eq!(expected_screen(180.0), Some(Inner));
        assert_eq!(expected_screen(100.0), None);
    }

    #[test]
    fn each_screen_has_its_own_digitizer() {
        // The iPhone Duo's screen IDs: LCD 1, LCD-1 3 (TVOut is 2).
        assert_eq!(digitizer_target(3), 0x4000_0003);
        assert_eq!(digitizer_target(1), 0x4000_0001);
    }

    #[test]
    fn a_black_frame_is_unlit_and_one_lit_pixel_on_the_grid_lights_it() {
        let (w, h) = (64, 48);
        let stride = w * 4 + 16;
        let mut frame = vec![0u8; stride * h];
        assert!(!lit(&frame, w, h, stride, 8));
        // Alpha alone (BGRX's padding) isn't light.
        frame.iter_mut().skip(3).step_by(4).for_each(|a| *a = 0xff);
        assert!(!lit(&frame, w, h, stride, 8));
        frame[(16 * stride) + 24 * 4 + 1] = 200;
        assert!(lit(&frame, w, h, stride, 8));
        assert!(!lit(&frame, w, h, stride, 5), "off the grid");
        // Near-black noise doesn't count; a short buffer doesn't panic.
        let dim = vec![4u8; stride * h];
        assert!(!lit(&dim, w, h, stride, 1));
        assert!(!lit(&frame[..10], w, h, stride, 1));
    }

    #[test]
    fn fold_requests_become_hinge_angles() {
        assert_eq!(hinge_angle(Some(true), Some(90.0), None), Ok(CLOSED), "folded wins");
        assert_eq!(hinge_angle(Some(false), None, None), Ok(OPEN));
        assert_eq!(hinge_angle(None, Some(120.0), Some("closed")), Ok(120.0), "then angle");
        assert_eq!(hinge_angle(None, None, Some("half-opened")), Ok(BOOK));
        assert_eq!(hinge_angle(None, None, Some("opened")), Ok(OPEN));
        assert_eq!(hinge_angle(None, None, Some("closed")), Ok(CLOSED));
        assert!(hinge_angle(None, Some(200.0), None).expect_err("past flat").contains("0-180"));
        assert!(hinge_angle(None, None, Some("flipped")).expect_err("no fold-back").contains("folds inward only"));
        assert!(hinge_angle(None, None, Some("ajar")).expect_err("unknown").contains("unknown posture `ajar`"));
        assert!(hinge_angle(None, None, None).expect_err("nothing").starts_with("give `folded`"));
    }

    #[test]
    fn tent_and_laptop_stand_the_hinge_level_and_book_keeps_the_orientation() {
        let tent = target(None, None, Some("tent")).expect("tent");
        assert_eq!(tent, Target { angle: TENT, orientation: Some(Orientation::LandscapeRight), named: Some("tent") });
        assert_eq!(target(None, None, Some("5")), Ok(tent), "stock's posture number");
        assert_eq!(expected_screen(TENT), None, "short of the swap boundary, from closed the cover stays in use");
        assert_eq!(posture(TENT), "half-opened");
        let laptop = target(None, None, Some("laptop")).expect("laptop");
        let book = target(None, None, Some("book")).expect("book");
        assert_eq!(laptop.angle, book.angle, "a laptop is a book turned a quarter");
        assert_eq!((laptop.orientation, book.orientation), (Some(HINGE_LEVEL), None));
        assert_eq!(target(None, Some(42.0), None).map(|t| t.orientation), Ok(None), "an angle keeps the orientation");
    }

    #[test]
    fn a_fold_names_the_posture_asked_for_when_the_hinge_reached_it() {
        let named = |p| target(None, None, Some(p)).expect(p);
        let (laptop, tent, book) = (named("laptop"), named("tent"), named("half-opened"));
        assert_eq!((laptop.posture_at(BOOK), tent.posture_at(TENT)), ("laptop", "tent"));
        assert_eq!(laptop.posture_at(BOOK - NAMED_SLACK), "laptop", "SpringBoard's rest is a little off");
        assert_eq!(book.posture_at(BOOK), "half-opened", "a book has no other name");
        // The hinge stopped elsewhere: what SpringBoard calls that angle, not the one asked for.
        assert_eq!((laptop.posture_at(0.0), tent.posture_at(OPEN), tent.posture_at(BOOK)), ("closed", "opened", "half-opened"));
        assert_eq!(target(None, Some(BOOK), None).map(|t| t.posture_at(BOOK)), Ok("half-opened"), "an angle is no posture");
    }

    #[test]
    fn an_orientation_over_a_named_posture_drops_its_name() {
        let named = |p| target(None, None, Some(p)).expect(p);
        let (laptop, tent) = (named("laptop"), named("tent"));
        let turned = laptop.with_orientation(Orientation::Portrait);
        assert_eq!((turned.angle, turned.orientation), (BOOK, Some(Orientation::Portrait)));
        assert_eq!(turned.posture_at(BOOK), "half-opened", "a laptop stood upright is a book");
        assert_eq!(tent.with_orientation(Orientation::LandscapeLeft).posture_at(TENT), "half-opened");
        assert_eq!(laptop.with_orientation(HINGE_LEVEL).posture_at(BOOK), "laptop", "the posture's own orientation keeps it");
        assert_eq!(named("book").with_orientation(HINGE_LEVEL).posture_at(BOOK), "half-opened", "a book stays a book");
    }

    #[test]
    fn angles_map_to_postures_and_tool_positions() {
        assert_eq!([posture(0.0), posture(BOOK), posture(OPEN)], ["closed", "half-opened", "opened"]);
        // SpringBoard's own boundaries (iOS 27.2, swept on a device): fullyClosed to 4.4°, closed from
        // 5.0°, partiallyOpen to 175.0°, openFlat from 176.0°. 150° is SpringBoard's partiallyOpen.
        let table = [
            (0.0, "closed"),
            (4.4, "closed"),
            (5.0, "half-opened"),
            (10.0, "half-opened"),
            (90.0, "half-opened"),
            (150.0, "half-opened"),
            (170.0, "half-opened"),
            (175.0, "half-opened"),
            (176.0, "opened"),
            (177.0, "opened"),
            (180.0, "opened"),
        ];
        for (angle, name) in table {
            assert_eq!(posture(angle), name, "{angle}°");
        }
        assert_eq!((position(CLOSED), position(90.0), position(OPEN)), (0.0, 0.5, 1.0));
    }

    fn fold(posture: &str) -> Fold {
        Fold::new(target(None, None, Some(posture)).expect("posture"), None, Profile::default(), Motion::default(), None).expect("fold")
    }

    #[test]
    fn a_sweep_defaults_to_the_hand_fold_duration_and_the_continuous_profile() {
        // No -duration: SpringBoard's per-direction median hand fold; -continuous: the real device's look.
        assert_eq!(fold("book").swap_args(), ["swap", "-position=0.5556", "-continuous", "-wait"]);
        assert_eq!(fold("opened").args(), ["swap", "-position=1.0000", "-continuous", "-wait"]);
        assert_eq!(fold("tent").swap_args(), ["swap", "-position=0.3889", "-deviceOrientation=landscapeRight", "-continuous", "-wait"]);
        let t = target(None, Some(30.0), None).expect("angle");
        let fade = Fold::new(t, Some(0.5), Profile::Fade, Motion::Sweep, None).expect("fold");
        assert_eq!(fade.swap_args(), ["swap", "-position=0.1667", "-duration=0.5", "-fade", "-wait"]);
        let selected = Fold::new(t, Some(0.0), Profile::Selected, Motion::Sweep, None).expect("fold");
        assert_eq!(selected.swap_args(), ["swap", "-position=0.1667", "-duration=0", "-wait"], "the instant swap, SpringBoard's profile");
    }

    #[test]
    fn fold_options_parse_with_realistic_defaults() {
        assert_eq!(
            (Profile::parse(None), Motion::parse(None), Band::parse(None)),
            (Ok(Profile::Continuous), Ok(Motion::Sweep), Ok(Band::Medium))
        );
        assert_eq!(Profile::parse(Some("default")), Ok(Profile::Selected));
        assert_eq!(Profile::parse(Some("fade")).map(Profile::as_str), Ok("fade"));
        assert!(Profile::parse(Some("snap")).expect_err("unknown").contains("continuous, fade or default"));
        assert_eq!(Motion::parse(Some("hand")).map(Motion::as_str), Ok("hand"));
        assert!(Motion::parse(Some("teleport")).expect_err("unknown").contains("sweep or hand"));
        assert_eq!(Band::parse(Some("slow")).map(Band::as_str), Ok("slow"));
        assert!(Band::parse(Some("ludicrous")).is_err());
        let t = target(Some(false), None, None).expect("open");
        assert!(Fold::new(t, Some(-1.0), Profile::default(), Motion::Sweep, None).expect_err("negative").contains("0-10 s"));
        assert!(Fold::new(t, Some(11.0), Profile::default(), Motion::Sweep, None).is_err(), "past the testing lock");
        assert!(Fold::new(t, Some(0.5), Profile::default(), Motion::Hand, None).expect_err("replay timing").contains("own timing"));
        assert!(Fold::new(t, None, Profile::default(), Motion::Sweep, Some(Band::Fast)).expect_err("band").contains("motion `hand`"));
    }

    #[test]
    fn a_hand_replay_plays_one_recorded_sweep_to_either_end() {
        let hand = |posture: &str, band| {
            Fold::new(target(None, None, Some(posture)).expect("posture"), None, Profile::default(), Motion::Hand, band)
        };
        assert_eq!(
            hand("opened", None).expect("open").args(),
            ["replay", "-mode=swap", "-direction=open", "-count=1", "-band=medium", "-wait"]
        );
        assert_eq!(
            hand("closed", Some(Band::Fast)).expect("close").args(),
            ["replay", "-mode=swap", "-direction=close", "-count=1", "-band=fast", "-wait"]
        );
        // The recording's sweeps run end to end; SpringBoard's -landing doesn't stop one between.
        for between in ["tent", "book", "laptop"] {
            assert!(hand(between, None).expect_err(between).contains("ends closed or opened"), "{between}");
        }
        assert_eq!(
            (Direction::to(OPEN), Direction::to(CLOSED), Direction::to(TENT)),
            (Some(Direction::Open), Some(Direction::Close), None)
        );
        // A replay's settings carry no orientation: given one, the device turns first. A sweep's carry it.
        let turned = Target { angle: OPEN, orientation: Some(Orientation::LandscapeLeft), named: None };
        let replay = Fold::new(turned, None, Profile::default(), Motion::Hand, None).expect("fold");
        assert_eq!((replay.turn_first(), fold("tent").turn_first()), (Some(Orientation::LandscapeLeft), None));
        assert!(!replay.args().iter().any(|a| a.starts_with("-deviceOrientation")));
        // Turning a Duo is a sweep to where its hinge is, carrying the orientation (#880).
        assert_eq!(
            Fold::turn(OPEN, Orientation::LandscapeLeft).args(),
            ["swap", "-position=1.0000", "-deviceOrientation=landscapeLeft", "-continuous", "-wait"]
        );
        assert_eq!(Fold::turn(200.0, Orientation::Portrait).target.angle, OPEN);
    }

    #[test]
    fn the_tool_answers_with_springboard_s_settings_then_its_outcome() {
        assert_eq!(parsed_settings("settings 00ff10\n", ""), Ok("00ff10".into()));
        assert_eq!(parsed_settings("invalid: Unknown option: -bogus\n", ""), Err("invalid: Unknown option: -bogus".into()));
        assert_eq!(parsed_settings("settings xyz\n", ""), Err("settings xyz".into()), "not hex");
        assert_eq!(parsed_settings("", "usage: displaytool ...\n"), Err("usage: displaytool ...".into()));
        assert_eq!(tool_finished("swap ok\n", ""), Ok(()));
        assert_eq!(tool_finished("replay ok", ""), Ok(()));
        assert_eq!(
            tool_finished("refused: -file requires an internal build\n", ""),
            Err("refused: -file requires an internal build".into())
        );
        assert!(
            tool_finished("unavailable: this runtime has no SBSDisplayToolService\n", "")
                .expect_err("old runtime")
                .starts_with("unavailable: ")
        );
    }

    fn key<'a>(tool: &'a str, runtime: &'a str, build: &'a str, flags: &'a [String]) -> KeptKey<'a> {
        KeptKey { tool, runtime, build, flags }
    }

    #[test]
    fn parsed_settings_are_kept_per_tool_runtime_build_and_flags() {
        let (book, tent) = (fold("book").swap_args(), fold("tent").swap_args());
        let (aa, bb, cc) = ("aa".repeat(64), "bb".repeat(64), "cc".repeat(64));
        let here = key("displaytool-1", "iOS-27-2", "24B91016s", &book);
        let mut kept = settings_line(&here, &aa);
        kept += &settings_line(&key("displaytool-1", "iOS-27-1", "24A94401", &book), &bb);
        assert_eq!(kept_settings(&kept, &here), Some(aa.clone()));
        assert_eq!(kept_settings(&kept, &key("displaytool-1", "iOS-27-1", "24A94401", &book)), Some(bb.clone()));
        assert_eq!(kept_settings(&kept, &key("displaytool-1", "iOS-27-2", "24B91016s", &tent)), None, "other flags");
        // A respin keeps the runtime's identifier and changes its build; a rebuilt tool has another name.
        assert_eq!(kept_settings(&kept, &key("displaytool-1", "iOS-27-2", "24B91017", &book)), None, "another runtime build");
        assert_eq!(kept_settings(&kept, &key("displaytool-2", "iOS-27-2", "24B91016s", &book)), None, "another tool build");
        kept += &settings_line(&here, &cc);
        assert_eq!(kept_settings(&kept, &here), Some(cc.clone()), "the last written wins");
        assert_eq!(kept_settings("garbage\nx\ty\tz\tw\tnothex\n", &key("x", "y", "z", &["w".into()])), None);
    }

    #[test]
    fn kept_settings_of_the_wrong_size_are_no_answer_and_a_new_parse_replaces_them() {
        let book = fold("book").swap_args();
        let here = key("displaytool-1", "iOS-27-2", "24B91016s", &book);
        // An even-length hex string that isn't a 64-byte swap struct.
        let short = settings_line(&here, "00ff");
        assert_eq!(kept_settings(&short, &here), None);
        let replay =
            Fold::new(target(Some(false), None, None).expect("open"), None, Profile::default(), Motion::Hand, None).expect("hand").args();
        let replay_key = key("displaytool-1", "iOS-27-2", "24B91016s", &replay);
        assert_eq!(kept_settings(&settings_line(&replay_key, &"00".repeat(64)), &replay_key), None, "a replay's struct is 120 bytes");
        assert_eq!(kept_settings(&settings_line(&replay_key, &"00".repeat(120)), &replay_key), Some("00".repeat(120)));
        // Evicting: the bad line goes, the new parse is kept once.
        let healed = kept_with(&short, &here, Some(&"ab".repeat(64)));
        assert_eq!(healed.lines().count(), 1);
        assert_eq!(kept_settings(&healed, &here), Some("ab".repeat(64)));
        assert_eq!(kept_with(&healed, &here, None), "", "evicted without a replacement");
        assert_eq!((settings_size("swap"), settings_size("replay"), settings_size("parse")), (Some(64), Some(120), None));
    }

    #[test]
    fn the_kept_settings_stay_bounded_least_recently_used_first_out() {
        let flags: Vec<Vec<String>> = (0..KEPT_ENTRIES + 8).map(|i| vec!["swap".into(), format!("-position={i}")]).collect();
        let hex = "00".repeat(64);
        let mut kept = String::new();
        for f in &flags {
            kept = kept_with(&kept, &key("t", "r", "b", f), Some(&hex));
        }
        assert_eq!(kept.lines().count(), KEPT_ENTRIES);
        assert_eq!(kept_settings(&kept, &key("t", "r", "b", &flags[0])), None, "the oldest went");
        let oldest_kept = &flags[8];
        assert!(kept_settings(&kept, &key("t", "r", "b", oldest_kept)).is_some());
        // Using an entry makes it the newest: the next new one drops another.
        kept = kept_with(&kept, &key("t", "r", "b", oldest_kept), Some(&hex));
        kept = kept_with(&kept, &key("t", "r", "b", &flags[0]), Some(&hex));
        assert!(kept_settings(&kept, &key("t", "r", "b", oldest_kept)).is_some(), "recently used");
        assert_eq!(kept_settings(&kept, &key("t", "r", "b", &flags[9])), None, "now the least recently used, gone");
        assert!(kept_with("not a line\n", &key("t", "r", "b", &flags[0]), None).is_empty(), "malformed lines go");
    }

    #[test]
    fn the_runtime_build_comes_from_its_system_version() {
        let plist = "<?xml version=\"1.0\"?>\n<plist version=\"1.0\">\n<dict>\n\t<key>BuildID</key>\n\t<string>41880804</string>\n\t<key>ProductBuildVersion</key>\n\t<string>24B91016s</string>\n\t<key>ProductVersion</key>\n\t<string>27.2</string>\n</dict>\n</plist>\n";
        assert_eq!(runtime_build(plist), Some("24B91016s".into()));
        assert_eq!(runtime_build("<dict></dict>"), None);
        assert_eq!(runtime_build("<key>ProductBuildVersion</key><string></string>"), None);
    }

    #[test]
    fn springboard_s_last_logged_pose_is_where_the_hinge_ended() {
        let lines = [
            "2026-11-29 14:36:19.571 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] DCMPose: 166.6° (0.93 fold:0.95): partiallyOpen+toClosed (progress:0.05 toSwap:0.09 fromSwap:0.00) [device:Pu]",
            "2026-11-29 14:36:19.764 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] DCMPose: 84.3° (0.47 fold:0.47): closed+toClosed (progress:0.53 toSwap:1.00 fromSwap:0.01) [device:Pu]",
            "2026-11-29 14:36:20.145 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] COMPLETED:     .cover:pri .inner:off | 0.0° (0.00 fold:0.00): fullyClosed [device:Pu]",
            "Child process terminated with signal 15: Terminated",
        ];
        assert_eq!(logged_angle(lines), Some(0.0));
        assert_eq!(logged_angle(lines[..2].iter().copied()), None, "mid-sweep poses aren't where it ended");
        let deferral = "2026-11-29 14:35:07.663 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DeviceOrientationUpdateDeferral] Updated device orientation update to: portrait (1) animated: YES for reason: Device orientation update deferral state changed (surfaceType: .inner currentPose: 177.0° (0.98 fold:1.00): openFlat)";
        assert_eq!(logged_angle([deferral]), None, "a deferral's pose can be mid-sweep: not where a fold ended");
        assert_eq!(resting_angle([deferral], 59554), Some(177.0), "but it says where the hinge rests between folds");
        assert_eq!(resting_angle([deferral], 1234), None, "another SpringBoard's (an earlier boot's) isn't");
        assert_eq!(logged_angle(["Timestamp               Ty Process[PID:TID]", "Filtering the log data using ..."]), None);
        assert_eq!(logged_angle(["x Df backboardd[1:2] 90.0° (0.5)"]), None, "only SpringBoard's lines");
        // Which screen: the last completed transition's primary one; none crossed, the one before.
        assert_eq!(logged_screen(Screen::Inner, lines), Some(Screen::Outer));
        let opened = "2026-11-29 14:41:28.516 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] COMPLETED:     .cover:aux .inner:pri | 180.0° (1.00 fold:1.00): openFlat [device:Pu]";
        assert_eq!(logged_screen(Screen::Outer, [lines[0], opened]), Some(Screen::Inner));
        let tent = "2026-11-29 15:00:00.000 Df SpringBoard[1:2] [com.apple.SpringBoard:DevicePose] DCMPose: 70.0° (0.39 fold:0.39): closed+toOpen [device:Pu]";
        assert_eq!(logged_screen(Screen::Outer, [tent]), Some(Screen::Outer), "short of the boundary: no transition");
        assert_eq!(logged_screen(Screen::Outer, ["Timestamp               Ty Process[PID:TID]"]), None, "nothing logged");
        // A sweep to the tent: the last pose before the reply is mid-sweep; the stall says where it stopped.
        let tent_sweep = [
            "14:47:53.895 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] DCMPose: 21.8° (0.12 fold:0.10): partiallyOpen+toOpen (progress:0.10 toSwap:1.00 fromSwap:0.01) [device:Lr cover:Ll]",
            "14:47:53.903 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] transitioning  .cover:aux .inner:pri (interactive) ← noted swap | 21.8° (0.12 fold:0.10): partiallyOpen+toOpen [device:Lr cover:Ll]",
            "14:47:54.159 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] Hinge stalled at 70.00°; swap boundary 20.0° -> 85.0° for style .fade, so the settle may land on the other display",
        ];
        assert_eq!(logged_angle(tent_sweep), Some(70.0));
        assert_eq!(logged_screen(Screen::Outer, tent_sweep), Some(Screen::Outer), "a transition still in flight isn't a move");
        let canceled = "14:47:55.496 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed [device:Lr cover:Ll]";
        assert_eq!(logged_screen(Screen::Inner, [canceled]), Some(Screen::Outer));
    }

    fn owned(lines: &[&str]) -> Vec<String> {
        lines.iter().map(|l| (*l).to_owned()).collect()
    }

    const SB: &str = "14:47:5x.000 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard";

    #[test]
    fn a_fold_reads_only_the_lines_of_its_own_request() {
        let lines = owned(&[
            // The previous fold's late cancel, logged after this fold's stream started.
            &format!("{SB}:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed [device:Lr]"),
            &format!(
                "{SB}:Common] SBDisplayToolService: swap request from <BSProcessHandle: 0x1; displaytool-25aa2a849e1b50c7:72503; valid: YES> (duration=-1.00)"
            ),
            &format!(
                "{SB}:DisplayContentMode] STARTING:      .cover:pri→aux .inner:off→pri | style .continuousLive | 9.8° (0.05 fold:0.03): closed+toOpen"
            ),
            &format!("{SB}:DevicePose] DCMPose: 88.8° (0.49 fold:0.49): partiallyOpen+toOpen"),
        ]);
        let mine = request_lines(&lines, 72503);
        assert_eq!(mine.len(), 3, "from SpringBoard taking the request on");
        assert_eq!(logged_angle(mine.iter().map(String::as_str)), None, "not the old fold's 70°");
        assert_eq!(logged_screen(Screen::Inner, mine.iter().map(String::as_str)), Some(Screen::Inner), "posed, nothing completed yet");
        assert_eq!(request_state(mine), RequestState::Open, "a transition started and hasn't ended");
        assert!(request_lines(&lines, 1).is_empty(), "another process's request");
        assert!(request_lines(&lines, 7250).is_empty(), "a pid is matched whole");
        // Another service's `request from` (BulletinBoard's, at boot, iOS 27.2) neither starts nor ends a request.
        let bulletin = format!(
            "{SB}:Connection] BBRemoteDataProviderConnectionResolver received connection request from <NSXPCConnection: 0x10f6e3660> connection from pid 72503"
        );
        let mut noisy = lines.clone();
        noisy.insert(3, bulletin.clone());
        assert_eq!(request_lines(&noisy, 72503).len(), 4, "the bulletin line is just another line of this request");
        assert!(request_lines(&[bulletin], 72503).is_empty());
        let mut later = lines.clone();
        later
            .push(format!("{SB}:DisplayContentMode] COMPLETED:     .cover:aux .inner:pri | 180.0° (1.00 fold:1.00): openFlat [device:Pu]"));
        later.push(format!(
            "{SB}:Common] SBDisplayToolService: swap request from <BSProcessHandle: 0x2; displaytool-25aa2a849e1b50c7:72600; valid: YES>"
        ));
        later.push(format!(
            "{SB}:DisplayContentMode] COMPLETED:     .cover:pri .inner:off | 0.0° (0.00 fold:0.00): fullyClosed [device:Pu]"
        ));
        let mine = request_lines(&later, 72503);
        assert_eq!(request_state(mine), RequestState::Ended);
        assert_eq!(logged_angle(mine.iter().map(String::as_str)), Some(OPEN), "the next request's lines aren't this one's");
    }

    #[test]
    fn a_stall_with_no_transition_is_done_but_a_started_one_waits_for_its_end() {
        let request = format!("{SB}:Common] SBDisplayToolService: swap request from <BSProcessHandle: 0x1; displaytool:5; valid: YES>");
        let stall = format!("{SB}:DevicePose] Hinge stalled at 70.00°; swap boundary 20.0° -> 85.0° for style .fade");
        assert_eq!(request_state(&owned(&[&request, &stall])), RequestState::Ended, "no transition: the stall says where it ended");
        let started =
            format!("{SB}:DisplayContentMode] transitioning  .cover:aux .inner:pri (interactive) ← noted swap | 21.8° (0.12 fold:0.10)");
        assert_eq!(request_state(&owned(&[&request, &started, &stall])), RequestState::Open, "the screen isn't decided until the cancel");
        let canceled = format!("{SB}:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed");
        assert_eq!(request_state(&owned(&[&request, &started, &stall, &canceled])), RequestState::Ended);
        assert_eq!(request_state(&owned(&[&request])), RequestState::Open);
        let deferral = format!(
            "{SB}:DeviceOrientationUpdateDeferral] Updated device orientation (surfaceType: .inner currentPose: 177.0° (0.98 fold:1.00): openFlat)"
        );
        assert_eq!(request_state(&owned(&[&request, &deferral])), RequestState::Open, "a deferral's pose isn't where the request ended");
    }

    #[test]
    fn the_hinge_rests_where_springboard_last_logged_it_settled() {
        let book = format!("{SB}:DevicePose] Hinge stalled at 100.00°; swap boundary 20.0° -> 85.0°");
        let mid = format!("{SB}:DevicePose] DCMPose: 84.3° (0.47 fold:0.47): closed+toClosed (progress:0.53)");
        assert_eq!(resting_angle([book.as_str(), mid.as_str()], 59554), Some(BOOK), "a mid-sweep pose isn't a rest");
        let boot = format!(
            "{SB}:DeviceOrientationUpdateDeferral] Deferred device orientation update to: portrait (1) (surfaceType: .cover currentPose: 0.0° (0.00 fold:0.00): fullyClosed [device:Pu])"
        );
        assert_eq!(resting_angle([book.as_str(), boot.as_str()], 59554), Some(CLOSED), "a later pose of the same SpringBoard");
        let rebooted = boot.replace("SpringBoard[59554:", "SpringBoard[61000:");
        assert_eq!(resting_angle([book.as_str(), rebooted.as_str()], 61000), Some(CLOSED), "the running SpringBoard's own pose");
        assert_eq!(resting_angle([book.as_str()], 61000), None, "the hinge isn't where an earlier boot's SpringBoard left it");
        assert_eq!(resting_angle(["Timestamp               Ty Process[PID:TID]"], 59554), None);
        // Book to open flat crosses no swap boundary: SpringBoard logs no pose, only the sweep
        // (iOS 27.2, seen on the device: a turn read 100° here and swept the hinge back).
        let completed = format!(
            "{SB}:DisplayContentMode] COMPLETED:     .inner:pri .cover:aux | 100.0° (0.56 fold:1.00): partiallyOpen+foldAvoidance [device:Pu]"
        );
        let sweep =
            format!("{SB}:DevicePose] SBDisplayToolServiceCoordinator: absoluteSweeping (100.0 -> 180.0 over 0.42s, position=1.00)");
        assert_eq!(resting_angle([completed.as_str(), sweep.as_str()], 59554), Some(OPEN), "the turn after it sweeps to 180°");
        let request =
            format!("{SB}:Common] SBDisplayToolService: swap request from <BSProcessHandle: 0x1; displaytool-1c7:27142; valid: YES>");
        let mine = owned(&[&request, &sweep]);
        assert_eq!(logged_angle(mine.iter().map(String::as_str)), None, "the sweep's target is the request echoed back, not an end");
        assert_eq!(request_state(&mine), RequestState::Swept, "a STARTING may still follow the sweep's start");
    }

    #[test]
    fn reported_angles_stay_within_0_to_180() {
        let past = format!("{SB}:DisplayContentMode] COMPLETED:     .cover:aux .inner:pri | 180.6° (1.00 fold:1.00): openFlat");
        assert_eq!(logged_angle([past.as_str()]), Some(OPEN));
        let below = format!("{SB}:DisplayContentMode] COMPLETED:     .cover:pri .inner:off | -0.4° (0.00 fold:0.00): fullyClosed");
        assert_eq!(logged_angle([below.as_str()]), Some(CLOSED));
    }

    #[test]
    fn a_sweep_s_start_doesn_t_end_its_request_in_springboard_s_real_order() {
        // `fold closed` from open flat, iOS 27.2: the sweep's line comes before the transition's.
        let real = [
            "2026-11-29 14:36:19.432 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:Common] SBDisplayToolService: swap request from <BSProcessHandle: 0x10bef51d0; displaytool:72503; valid: YES> (duration=-1.00 orientation=0 profileOverride=2 wait=1)",
            "2026-11-29 14:36:19.538 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] SBDisplayToolServiceCoordinator: absoluteSweeping (180.0 -> 0.0 over 0.42s, position=0.00)",
            "2026-11-29 14:36:19.571 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] STARTING:      .cover:aux→pri .inner:pri→aux | style .continuousLive | 166.6° (0.93 fold:0.95): partiallyOpen+toClosed",
            "2026-11-29 14:36:19.955 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DevicePose] DCMPose: 2.2° (0.01 fold:0.00): fullyClosed [device:Pu]",
            "2026-11-29 14:36:20.145 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] COMPLETED:     .cover:pri .inner:off | 0.0° (0.00 fold:0.00): fullyClosed [device:Pu]",
        ];
        let states: Vec<RequestState> = (1..=real.len()).map(|n| request_state(&owned(&real[..n]))).collect();
        use RequestState::{Ended, Open, Swept};
        assert_eq!(states, [Open, Swept, Open, Open, Ended], "the sweep's start waits; the end pose before COMPLETED doesn't end it");
        let all = owned(&real);
        assert_eq!(logged_angle(all.iter().map(String::as_str)), Some(CLOSED));
        assert_eq!(logged_angle(all[..2].iter().map(String::as_str)), None, "the sweep's target alone is no end");
    }

    #[test]
    fn the_lit_screen_contradicts_only_a_kept_angle_past_a_swap_boundary() {
        assert!(contradicts_lit(100.0, Some(CLOSED)) && contradicts_lit(0.0, Some(OPEN)));
        assert!(!contradicts_lit(70.0, Some(CLOSED)) && !contradicts_lit(70.0, Some(OPEN)));
        assert!(!contradicts_lit(100.0, Some(OPEN)) && !contradicts_lit(0.0, Some(CLOSED)) && !contradicts_lit(100.0, None));
    }

    #[test]
    fn a_rest_read_covers_the_running_springboard_s_life_only() {
        assert_eq!(rest_window(1_000, 1_000), "1m");
        assert_eq!(rest_window(1_059, 1_000), "2m");
        assert_eq!(rest_window(1_000 + 3 * 3600, 1_000), "61m", "a SpringBoard up three hours: the last hour, not a day");
        assert_eq!(rest_window(1_000 + 5 * 86_400, 1_000), "61m");
        assert_eq!(rest_window(1_000 + 1800, 1_000), "31m");
        assert_eq!(rest_window(900, 1_000), "1m", "a clock behind SpringBoard's start");
        assert_eq!(log_window(5 * 86_400), "7201m", "the whole life of a SpringBoard up five days");
    }

    #[test]
    fn with_no_pose_logged_the_lit_screen_says_where_the_hinge_rests() {
        assert_eq!(lit_rest(false, true), Some(OPEN), "inner alone: open flat");
        assert_eq!(lit_rest(true, false), Some(CLOSED), "outer alone: closed");
        assert_eq!(lit_rest(true, true), None, "mid-sweep");
        assert_eq!(lit_rest(false, false), None, "booting");
    }

    #[test]
    fn a_kept_pose_belongs_to_one_springboard_of_one_device() {
        let duo = KeptPose { udid: "1F20", springboard: 4242, started_s: 1_700_000_000 };
        let kept = poses_with("", &duo, Some(BOOK), 50);
        assert_eq!(kept_pose(&kept, &duo), Some(BOOK));
        assert_eq!(kept_pose_at(&kept, &duo), Some((BOOK, 50)), "with the time it was written");
        assert_eq!(kept_pose(&kept, &KeptPose { springboard: 5000, ..duo }), None, "a respring");
        assert_eq!(kept_pose(&kept, &KeptPose { started_s: 1_700_000_100, ..duo }), None, "a reused pid");
        assert_eq!(kept_pose(&kept, &KeptPose { udid: "other", ..duo }), None);
        let other = KeptPose { udid: "other", springboard: 1, started_s: 1 };
        let both = poses_with(&kept, &other, Some(TENT), 50);
        assert_eq!((kept_pose(&both, &duo), kept_pose(&both, &other)), (Some(BOOK), Some(TENT)));
        let forgot = poses_with(&both, &duo, None, 50);
        assert_eq!((kept_pose(&forgot, &duo), kept_pose(&forgot, &other)), (None, Some(TENT)), "a fold forgets its device only");
        let moved = poses_with(&both, &KeptPose { springboard: 5000, ..duo }, Some(OPEN), 50);
        assert_eq!(moved.lines().filter(|l| l.starts_with("1F20\t")).count(), 1, "one line per device");
        assert_eq!(kept_pose("1F20\t4242\t1700000000\t999\t50\n", &duo), None, "out of range");
        assert_eq!(kept_pose("garbage\n1F20\t4242\n", &duo), None);
        let mut many = String::new();
        for n in 0..KEPT_POSES + 5 {
            many = poses_with(&many, &KeptPose { udid: &n.to_string(), springboard: 1, started_s: 1 }, Some(OPEN), 50);
        }
        assert_eq!(many.lines().count(), KEPT_POSES);
        assert_eq!(kept_pose(&many, &KeptPose { udid: "0", springboard: 1, started_s: 1 }), None, "the oldest went");
    }

    #[test]
    fn a_fold_to_where_the_hinge_is_says_what_confirms_it() {
        // A Duo just booted: SpringBoard logged `fullyClosed` as it started.
        assert_eq!(unmoved(CLOSED, false, Some((0.0, true)), Some(CLOSED)), (CLOSED, "springboard_current"));
        // `fold opened` again, and a repeated half-opened, whose screen would say nothing.
        assert_eq!(unmoved(OPEN, false, Some((179.6, true)), Some(OPEN)), (179.6, "springboard_current"));
        assert_eq!(unmoved(100.0, false, Some((100.0, true)), Some(OPEN)), (100.0, "springboard_current"));
        // No pose in the log: the lit screen, at the ends alone.
        assert_eq!(unmoved(OPEN, false, None, Some(OPEN)), (OPEN, "screen"));
        assert_eq!(unmoved(CLOSED, false, None, Some(CLOSED)), (CLOSED, "screen"));
        assert_eq!(unmoved(100.0, false, None, Some(OPEN)), (100.0, "requested"));
        assert_eq!(unmoved(OPEN, false, None, Some(CLOSED)), (OPEN, "requested"), "the other screen");
        assert_eq!(unmoved(OPEN, false, None, None), (OPEN, "requested"), "both or neither lit");
        // The hinge was sent off and no end was read: the last pose is where it came from.
        assert_eq!(unmoved(OPEN, true, Some((100.0, true)), Some(OPEN)), (OPEN, "requested"));
        assert_eq!(unmoved(OPEN, true, None, Some(OPEN)), (OPEN, "requested"));
        assert!(swept(["SpringBoard[1:2] absoluteSweeping (0 -> 180 over 0.5s, position=1)"]) && !swept(["SpringBoard[1:2] x"]));
        assert!(!swept(["SpringBoard[1:2] absoluteSweeping (100.0 -> 100.0 over 0.42s, position=0.56)"]), "it stayed put");
        // A sweep that crosses no swap boundary logs its target and no pose; an end read late is an end.
        let book_to_flat = [
            "2026-11-29 15:44:52.439 Df SpringBoard[46142:1bc3ece5] [com.apple.SpringBoard:DevicePose] SBDisplayToolServiceCoordinator: absoluteSweeping (100.0 -> 180.0 over 0.42s, position=0.56)",
        ];
        assert!(swept(book_to_flat));
        assert_eq!(rested(book_to_flat, 46142), Some((OPEN, false)));
        assert_eq!(unmoved(OPEN, true, rested(book_to_flat, 46142), Some(OPEN)), (OPEN, "springboard_sweep"));
        assert_eq!(unmoved(OPEN, true, Some((OPEN, true)), Some(OPEN)), (OPEN, "springboard"));
    }

    #[test]
    fn a_hinge_line_says_where_a_sweep_goes_or_the_pose_and_its_name() {
        let pose = |angle, state: &str| Some(HingeLine::Pose { angle, state: Some(state.to_owned()) });
        let sweep = "SBDisplayToolServiceCoordinator: absoluteSweeping (180.0 -> 0.0 over 0.42s, position=0.00)";
        assert_eq!(HingeLine::parse(sweep), Some(HingeLine::Sweep { from: 180.0, to: 0.0, seconds: 0.42 }));
        assert_eq!(
            HingeLine::parse("DCMPose: 5.7° (0.03 fold:0.00): closed+toOpen (progress:0.00 toSwap:0.01 fromSwap:0.00) [device:Pu]"),
            pose(5.7, "closed+toOpen")
        );
        assert_eq!(
            HingeLine::parse("COMPLETED:     .cover:aux .inner:pri | 180.0° (1.00 fold:1.00): openFlat [device:Pu]"),
            pose(180.0, "openFlat")
        );
        assert_eq!(HingeLine::parse("Hinge stalled at 70.00°; swap boundary 85"), Some(HingeLine::Pose { angle: 70.0, state: None }));
        for none in [
            "SBDisplayToolService: swap request from <BSProcessHandle: 0x1; displaytool:5; valid: YES> (duration=-1.00)",
            "Updated device orientation update to: portrait (1) (surfaceType: .inner currentPose: 36.4° (0.20 fold:0.18): closed+toOpen [device:Pu])",
            "absoluteSweeping (oops",
            "absoluteSweeping (x -> 3.0 over 1s)",
            "",
        ] {
            assert_eq!(HingeLine::parse(none), None, "{none}");
        }
        assert_eq!(
            HingeLine::parse("absoluteSweeping (0.0 -> 900.0 over infs"),
            Some(HingeLine::Sweep { from: 0.0, to: OPEN, seconds: 0.0 })
        );
    }
}
