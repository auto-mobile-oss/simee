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

/// The outer screen's pixels (`LCD`), the device type's main screen: what a folded Duo shows.
pub const OUTER_PX: (u32, u32) = (1398, 2034);
/// The inner screen's pixels as its framebuffer holds them (`LCD-1`): a landscape panel stored a
/// quarter turn from upright, so it lies unfolded at (2853, 2007).
pub const INNER_PX: (u32, u32) = (2007, 2853);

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

/// The screen a method's `display` parameter names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Display {
    /// The screen in use: the only one, or the lit one of an iPhone Duo's two.
    Active,
    /// A built-in screen by name (the iPhone Duo's `outer` or `inner`).
    Builtin(Screen),
    /// An iPhone's CarPlay screen.
    CarPlay,
}

impl Display {
    /// The `display` parameter's value: `main` (or none, or `active`), `outer`, `inner` or
    /// `carplay`.
    pub fn parse(name: Option<&str>) -> Result<Self, String> {
        match name.unwrap_or("main") {
            "main" | "active" => Ok(Self::Active),
            "outer" => Ok(Self::Builtin(Screen::Outer)),
            "inner" => Ok(Self::Builtin(Screen::Inner)),
            "carplay" | "car" => Ok(Self::CarPlay),
            other => Err(format!("unknown display `{other}` (main, outer, inner or carplay)")),
        }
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
}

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
    let at = |angle| Ok(Target { angle, orientation: None });
    match (folded, angle, posture) {
        (Some(folded), ..) => at(if folded { CLOSED } else { OPEN }),
        (None, Some(a), _) if (CLOSED..=OPEN).contains(&a) => at(a),
        (None, Some(a), _) => Err(format!("an iPhone Duo's hinge opens 0-180°, not {a}")),
        (None, None, Some(name)) => match name {
            "closed" | "1" => at(CLOSED),
            "half-opened" | "half_opened" | "book" | "2" => at(BOOK),
            "opened" | "open" | "3" => at(OPEN),
            "laptop" => Ok(Target { angle: BOOK, orientation: Some(HINGE_LEVEL) }),
            "tent" | "5" => Ok(Target { angle: TENT, orientation: Some(HINGE_LEVEL) }),
            "flipped" | "4" => {
                Err(format!("`{name}` folds a dual-screen Android device back; an iPhone Duo folds inward only: {POSTURES}"))
            }
            _ => Err(format!("unknown posture `{name}` ({POSTURES})")),
        },
        (None, None, None) => Err(format!("give `folded` (true|false), `angle` (0-180) or `posture` ({POSTURES})")),
    }
}

/// The posture name for a hinge angle, as `fold` reports it.
pub fn posture(angle: f64) -> &'static str {
    match angle {
        a if a < 10.0 => "closed",
        a if a > 170.0 => "opened",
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
        let target = Target { angle: angle.clamp(CLOSED, OPEN), orientation: Some(orientation) };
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
/// error it printed (`unavailable: ...` and `invalid: ...` stay recognisable to callers).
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

/// The settings the display tool's `parse` printed for one set of flags on one runtime, as simee
/// keeps them beside the tool (loading SpringBoard's parser takes seconds; sending takes 0.3 s):
/// one line each, `runtime`, the flags and the hex, tab-separated.
pub fn settings_line(runtime: &str, flags: &[String], hex: &str) -> String {
    format!("{runtime}\t{}\t{hex}\n", flags.join(" "))
}

/// The kept settings for `flags` on `runtime` in `kept` ([`settings_line`]'s lines), the last
/// one written winning.
pub fn kept_settings(kept: &str, runtime: &str, flags: &[String]) -> Option<String> {
    let flags = flags.join(" ");
    kept.lines().rev().find_map(|line| {
        let mut parts = line.split('\t');
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(r), Some(f), Some(hex), None)
                if r == runtime && f == flags && parsed_settings(&format!("settings {hex}"), "").is_ok() =>
            {
                Some(hex.to_string())
            }
            _ => None,
        }
    })
}

/// The `log stream` predicate for SpringBoard's hinge pose lines, which carry its angle:
/// `DCMPose: 88.8° (0.49 fold:0.49): ...`, `COMPLETED: ... | 180.0° (1.00 fold:1.00): openFlat`,
/// and, when a sweep stops short of either end, `Hinge stalled at 70.00°; swap boundary ...`.
pub const POSE_LOG_PREDICATE: &str =
    "process == \"SpringBoard\" AND (eventMessage CONTAINS \"° (\" OR eventMessage CONTAINS \"stalled at\")";

/// The hinge angle SpringBoard logged last in `lines` (its compact log lines): the last
/// `<degrees>° (` or `stalled at <degrees>°` on the last line that has one, the pose it settled in.
/// (A sweep that stops between the ends logs its last pose about a second after it answers, but
/// where it stalled as it answers.)
pub fn logged_angle<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<f64> {
    lines.into_iter().filter(|l| l.contains("SpringBoard") && settled_line(l)).filter_map(angle_in).last()
}

/// Whether a pose line says where the hinge stopped, not where it passed: a display transition
/// that ended (`COMPLETED`, `CANCELLED`), a stall, or a pose at either end (`fullyClosed`,
/// `openFlat`). A mid-sweep pose (`DCMPose: 84.3° ... closed+toClosed`) is the last line logged
/// when the transition's end comes after simee stops listening, and isn't where it ended.
fn settled_line(line: &str) -> bool {
    ["COMPLETED:", "CANCELLED:", "stalled at", "): fullyClosed", "): openFlat"].iter().any(|m| line.contains(m))
}

/// The screen SpringBoard's pose lines say the content moved to, for a device that showed `before`
/// when they started: the primary one of the last display transition that `COMPLETED`
/// (`.cover:pri .inner:off`), else `before` when SpringBoard logged a pose but no transition (the
/// hinge moved without crossing its swap boundary), else `None` (nothing logged).
pub fn logged_screen<'a>(before: Screen, lines: impl IntoIterator<Item = &'a str>) -> Option<Screen> {
    let mut posed = false;
    let mut moved = None;
    for line in lines.into_iter().filter(|l| l.contains("SpringBoard")) {
        posed |= angle_in(line).is_some();
        // A transition SpringBoard cancelled (the hinge stopped short) names the primary screen too.
        if let Some((_, transition)) = line.split_once("COMPLETED:").or_else(|| line.split_once("CANCELLED:")) {
            if transition.contains(".inner:pri") {
                moved = Some(Screen::Inner);
            } else if transition.contains(".cover:pri") {
                moved = Some(Screen::Outer);
            }
        }
    }
    moved.or(posed.then_some(before))
}

/// The last `<degrees>° (` in a line, or where it says the hinge `stalled at <degrees>°`.
fn angle_in(line: &str) -> Option<f64> {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_display_parameter_names_a_screen() {
        assert_eq!(Display::parse(None), Ok(Display::Active));
        assert_eq!(Display::parse(Some("main")), Ok(Display::Active), "main is the screen in use, as before");
        assert_eq!(Display::parse(Some("outer")), Ok(Display::Builtin(Screen::Outer)));
        assert_eq!(Display::parse(Some("inner")), Ok(Display::Builtin(Screen::Inner)));
        assert_eq!(Display::parse(Some("carplay")), Ok(Display::CarPlay));
        assert!(Display::parse(Some("hud")).expect_err("unknown").contains("main, outer, inner or carplay"));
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
        assert_eq!(tent, Target { angle: TENT, orientation: Some(Orientation::LandscapeRight) });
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
    fn angles_map_to_postures_and_tool_positions() {
        assert_eq!([posture(0.0), posture(BOOK), posture(OPEN)], ["closed", "half-opened", "opened"]);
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
        let turned = Target { angle: OPEN, orientation: Some(Orientation::LandscapeLeft) };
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

    #[test]
    fn parsed_settings_are_kept_per_runtime_and_flags() {
        let flags = fold("book").swap_args();
        let mut kept = settings_line("iOS-27-2", &flags, "00aa");
        kept += &settings_line("iOS-27-1", &flags, "00bb");
        assert_eq!(kept_settings(&kept, "iOS-27-2", &flags), Some("00aa".into()));
        assert_eq!(kept_settings(&kept, "iOS-27-1", &flags), Some("00bb".into()));
        assert_eq!(kept_settings(&kept, "iOS-27-2", &fold("tent").swap_args()), None, "other flags");
        kept += &settings_line("iOS-27-2", &flags, "00cc");
        assert_eq!(kept_settings(&kept, "iOS-27-2", &flags), Some("00cc".into()), "the last written wins");
        assert_eq!(kept_settings("garbage\nx\ty\tnothex\n", "x", &["y".into()]), None);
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
        assert_eq!(logged_angle([deferral]), Some(177.0), "an end pose");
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
        let cancelled = "14:47:55.496 Df SpringBoard[59554:1b92e9b5] [com.apple.SpringBoard:DisplayContentMode] CANCELLED:     .cover:pri .inner:aux | 70.0° (0.39 fold:0.00): closed [device:Lr cover:Ll]";
        assert_eq!(logged_screen(Screen::Inner, [cancelled]), Some(Screen::Outer));
    }
}
