//! How far a device's display is rotated from its natural orientation, in quarter turns
//! clockwise, and what that does to its frames and touches.
//!
//! The panel never turns: an Android guest that rotates its display draws its turned layout
//! into the same scanout, sideways on it. Here a [`Rotation`] says how far to turn a panel frame
//! clockwise to show that layout upright (the *screen*, what `adb screencap` and uiautomator's
//! bounds are in), and maps points both ways: a touch at screen pixels lands on the panel pixel
//! shown there, which is what the touch screen (fixed to the panel) reports.
//!
//! The turn is the guest's own display rotation, not the accelerometer's: the guest decides
//! whether to follow gravity (auto-rotate, an app's orientation lock, a phone's refusal to turn
//! upside down, a device lying flat), and its window manager logs each rotation it makes
//! ([`guest_rotation`]), which emu reads from the guest's logcat stream. Only the form factors
//! whose guests rotate ([`turns`]) are followed.

use crate::form_factor::FormFactor;
use crate::gesture::ScreenEdge;
use crate::hid::Orientation;

/// What a cached screen property (a framebuffer size, where the iPad's pointer is) was read
/// under: the caller's count of rotations it made itself, and the interface orientation the
/// screen showed then. A rotation made by anyone else (the desktop, Simulator.app) moves the
/// second, so a value kept under another epoch is stale.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Epoch {
    pub turns: u64,
    /// `None` where the screen doesn't say ([`crate::hid`]'s `Display::ui_orientation`).
    pub ui: Option<Orientation>,
}

impl Epoch {
    pub fn new(turns: u64, ui: Option<Orientation>) -> Self {
        Self { turns, ui }
    }
}

impl From<u64> for Epoch {
    fn from(turns: u64) -> Self {
        Self { turns, ui: None }
    }
}

/// Quarter turns clockwise, from the device's natural orientation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Rotation {
    #[default]
    Deg0,
    Deg90,
    Deg180,
    Deg270,
}

impl Rotation {
    pub const ALL: [Rotation; 4] = [Self::Deg0, Self::Deg90, Self::Deg180, Self::Deg270];

    /// `quarters` quarter turns clockwise (any count; four make a whole turn).
    pub fn from_quarters(quarters: u32) -> Rotation {
        Self::ALL[(quarters % 4) as usize]
    }

    pub fn quarters(self) -> u32 {
        self as u32
    }

    pub fn degrees(self) -> u32 {
        self.quarters() * 90
    }

    /// `0`, `90`, `180` or `270` (other multiples of 90 wrap).
    pub fn from_degrees(degrees: u32) -> Option<Rotation> {
        degrees.is_multiple_of(90).then(|| Self::from_quarters(degrees / 90))
    }

    /// The turn for Android's display rotation `surface` (`Surface.ROTATION_0..270`, 0 to 3:
    /// quarter turns the layout is rotated counter-clockwise on the panel). A phone turned with
    /// its top to the right is at `ROTATION_270`, and its panel's frames turn a quarter clockwise
    /// to show it upright (checked on the stock emulator 37.2.13: after one `rotate` its guest
    /// reports `ROTATION_270` and `adb screencap` is the panel turned so). None past 3.
    pub fn from_surface(surface: u32) -> Option<Rotation> {
        (surface < 4).then(|| Self::from_quarters(surface).inverse())
    }

    /// How far a device is held turned clockwise, by its accelerometer's `x` and `y` (m/s²): the
    /// console's `rotate` moves gravity from +y (upright) to -x, -y, then +x. None for a device lying
    /// flat or held between two sides.
    pub fn from_gravity(x: f64, y: f64) -> Option<Rotation> {
        const HELD: f64 = 6.0;
        match (x, y) {
            _ if x.abs() < HELD && y >= HELD => Some(Self::Deg0),
            _ if y.abs() < HELD && x <= -HELD => Some(Self::Deg90),
            _ if x.abs() < HELD && y <= -HELD => Some(Self::Deg180),
            _ if y.abs() < HELD && x >= HELD => Some(Self::Deg270),
            _ => None,
        }
    }

    /// A further quarter turn clockwise (what Android's `rotate` console command does).
    pub fn clockwise(self) -> Rotation {
        Self::from_quarters(self.quarters() + 1)
    }

    /// This turn, then `next` on top of it: an iPhone Duo's inner screen, stored a quarter from
    /// upright, on a device turned to landscape shows its frames turned by both.
    pub fn then(self, next: Rotation) -> Rotation {
        Self::from_quarters(self.quarters() + next.quarters())
    }

    /// The turn that undoes this one.
    pub fn inverse(self) -> Rotation {
        Self::from_quarters(4 - self.quarters())
    }

    /// Whether width and height trade places.
    pub fn is_sideways(self) -> bool {
        matches!(self, Self::Deg90 | Self::Deg270)
    }

    /// The screen's size for a `width` x `height` panel.
    pub fn turned(self, (width, height): (u32, u32)) -> (u32, u32) {
        if self.is_sideways() { (height, width) } else { (width, height) }
    }

    /// Where pixel `(x, y)` of a `width` x `height` panel shows on the screen.
    pub fn panel_to_screen(self, (x, y): (u32, u32), (width, height): (u32, u32)) -> (u32, u32) {
        let (w, h) = (width.max(1) - 1, height.max(1) - 1);
        match self {
            Self::Deg0 => (x, y),
            Self::Deg90 => (h - y.min(h), x),
            Self::Deg180 => (w - x.min(w), h - y.min(h)),
            Self::Deg270 => (y, w - x.min(w)),
        }
    }

    /// The panel pixel shown at screen point `(x, y)`, for a `width` x `height` panel: a point
    /// in pixel `(i, j)` of the screen lands in the panel pixel shown there. Points off the
    /// screen are clamped onto its edge.
    pub fn screen_to_panel(self, (x, y): (f64, f64), (width, height): (u32, u32)) -> (u32, u32) {
        let (sw, sh) = self.turned((width, height));
        let pixel = |v: f64, n: u32| if v.is_finite() { v.floor().clamp(0.0, f64::from(n.max(1) - 1)) as u32 } else { 0 };
        let (sx, sy) = (pixel(x, sw), pixel(y, sh));
        // Undoing the turn on the screen's own size gives the panel pixel.
        self.inverse().panel_to_screen((sx, sy), (sw, sh))
    }

    /// Where point `(x, y)` of the upright screen lies on the `raw` panel (its pixels as stored),
    /// as a continuous position: what an API touch in upright pixels becomes before it is
    /// normalized against the panel (#943). Unlike [`Rotation::screen_to_panel`] it keeps the
    /// fraction (a point at a pixel's center stays at the center of the panel pixel shown there);
    /// points off the screen are clamped onto its edge.
    pub fn upright_to_panel(self, (x, y): (f64, f64), raw: (u32, u32)) -> (f64, f64) {
        let (w, h) = (f64::from(raw.0), f64::from(raw.1));
        let (sw, sh) = if self.is_sideways() { (h, w) } else { (w, h) };
        let along = |v: f64, n: f64| if v.is_finite() { v.clamp(0.0, n) } else { 0.0 };
        let (x, y) = (along(x, sw), along(y, sh));
        match self {
            Self::Deg0 => (x, y),
            Self::Deg90 => (y, h - x),
            Self::Deg180 => (w - x, h - y),
            Self::Deg270 => (w - y, x),
        }
    }

    /// A point of the `raw` panel and a distance on it, as the upright screen has them: the other way
    /// around from [`Rotation::upright_to_panel`]. A stream's viewer sees the panel as stored, and
    /// what moves in the interface's frame (an iPad's pointer) needs the upright screen's (#1243).
    pub fn panel_to_upright(self, at: (f64, f64), (dx, dy): (f64, f64), raw: (u32, u32)) -> ((f64, f64), (f64, f64)) {
        let distance = match self {
            Self::Deg0 => (dx, dy),
            Self::Deg90 => (-dy, dx),
            Self::Deg180 => (-dx, -dy),
            Self::Deg270 => (dy, -dx),
        };
        (self.inverse().upright_to_panel(at, self.turned(raw)), distance)
    }

    /// The edge of a panel turned this far clockwise to show upright that shows as the screen's
    /// `edge`: a drag from the screen's edge starts on that edge of the panel (an iPhone Duo's
    /// inner home edge, the screen's bottom, is its stored frame's right).
    pub fn panel_edge(self, edge: ScreenEdge) -> ScreenEdge {
        use ScreenEdge::{Bottom, Left, Right, Top};
        let order = [Top, Right, Bottom, Left];
        let at = order.iter().position(|e| *e == edge).unwrap_or(0);
        order[(at + 4 - self.quarters() as usize) % 4]
    }

    /// A touch at point `p` of the upright screen as the `raw` panel (its pixels as stored) takes
    /// it, with the screen edge a drag from the bezel starts on: unchanged unturned.
    pub fn touch_on_panel(self, (x, y): (f32, f32), edge: Option<ScreenEdge>, raw: (u32, u32)) -> ((f32, f32), Option<ScreenEdge>) {
        if self == Self::Deg0 {
            return ((x, y), edge);
        }
        let (px, py) = self.screen_to_panel((f64::from(x), f64::from(y)), raw);
        ((px as f32, py as f32), edge.map(|e| self.panel_edge(e)))
    }
}

/// Whether a device of `form_factor` turns its display: phones, tablets and foldables. A TV, a
/// car's display, a watch and an XR headset or glasses keep their panel's orientation (their
/// guests don't rotate, and simee never turns their frames).
pub fn turns(form_factor: FormFactor) -> bool {
    matches!(form_factor, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable)
}

/// How far an iOS device's screen frames (`raw` pixels, as its framebuffer stores them) turn
/// clockwise to show upright (#913, #899).
///
/// `screen` is the screen's own interface orientation (`uiOrientation`, [`Orientation::from_ui`]),
/// what simctl's screenshot turns by. It is the whole turn: it already counts an iPhone Duo's inner
/// screen's stored quarter (that screen reports landscape-left's value in portrait, checked on iOS
/// 27.2), and it stays put where the interface doesn't follow the device (an iPhone held upside
/// down keeps its last interface orientation). Where the screen doesn't say, the turn is the
/// screen's stored turn ([`crate::duo::stored_turn`]) then the `device`'s interface orientation
/// (backboardd's through [`ios_interface`], read only then), as the desktop composes them, so an
/// iPhone held upside down doesn't turn by 180° there either. A device
/// whose form factor doesn't turn ([`turns`]: a watch, a TV, a headset) shows its panel as stored.
pub fn ios_upright(
    device_type_id: &str,
    form_factor: Option<FormFactor>,
    raw: (u32, u32),
    screen: Option<Orientation>,
    device: impl FnOnce() -> Orientation,
) -> Rotation {
    if !form_factor.is_none_or(turns) {
        return Rotation::Deg0;
    }
    match screen {
        Some(ui) => ui.rotation(),
        None => crate::duo::stored_turn(device_type_id, raw).then(device().rotation()),
    }
}

/// The interface orientation an iOS device of `form_factor` shows while backboardd reports the
/// device at `device`, for [`ios_upright`]'s fallback: an iPhone's interface doesn't follow the
/// device upside down (simctl's screenshot of an iPhone 17 turned landscape-right then upside down
/// stays 2622x1206 on iOS 27.2), so there it stays at `last`, the interface orientation last
/// known, or portrait without one. Every other orientation, and every other form factor, is the
/// device's.
pub fn ios_interface(form_factor: Option<FormFactor>, device: Orientation, last: Option<Orientation>) -> Orientation {
    if device == Orientation::PortraitUpsideDown && form_factor == Some(FormFactor::Phone) {
        return last.filter(|o| *o != Orientation::PortraitUpsideDown).unwrap_or(Orientation::Portrait);
    }
    device
}

/// The interface orientation [`ios_upright`]'s fallback takes when the screen doesn't say: from
/// backboardd's `device` orientation through [`ios_interface`]; with none (the device lying face up
/// or down, or unreadable) the interface stays where it was last known (`last`), else where this
/// process last sent the device (`sent`), else portrait. Face up keeps the turn (#912 review).
pub fn ios_fallback_interface(
    form_factor: Option<FormFactor>,
    device: Option<Orientation>,
    last: Option<Orientation>,
    sent: Option<Orientation>,
) -> Orientation {
    match device {
        Some(d) => ios_interface(form_factor, d, last),
        None => last.or_else(|| sent.map(|s| ios_interface(form_factor, s, None))).unwrap_or(Orientation::Portrait),
    }
}

/// The logcat tags whose lines say the guest rotated its display ([`guest_rotation`]), and the
/// priority they're logged at.
pub const ROTATION_TAGS: [(&str, char); 2] = [("WindowManager", 'I'), ("ActivityTaskManager", 'I')];

/// The default display's new rotation, if logcat `line` (`threadtime`) reports one. The guest's
/// window manager logs it two ways, both at info: `Display id=0 rotation changed to 3 from 0, ...`
/// (`WindowManager`, API 36 and later) and the global configuration it then applies, `Config
/// changes=... winConfig={ ... mDisplayRotation=ROTATION_270 ... mRotation=ROTATION_270}`
/// (`ActivityTaskManager`, API 31 and later: `mDisplayRotation` from API 33, the configuration's
/// own `mRotation`, the same turn, before it). Only lines under those tags
/// ([`ROTATION_TAGS`]) count, so an app logging the same words under its own tag turns nothing.
/// Other displays' lines and anything else are None.
pub fn guest_rotation(line: &str) -> Option<Rotation> {
    const CHANGED: &str = "Display id=0 rotation changed to ";
    // Capitalized: WindowManager's per-display `Override config changes=` is the same change.
    const CONFIG: &str = "Config changes=";
    let (_, tag, message) = crate::logcat::parse_line(line)?;
    match tag {
        "WindowManager" => {
            let n = message.strip_prefix(CHANGED)?.chars().next()?.to_digit(10)?;
            Rotation::from_surface(n)
        }
        "ActivityTaskManager" => {
            let config = message.strip_prefix(CONFIG)?;
            surface_rotation(config, " mDisplayRotation=").or_else(|| surface_rotation(config, " mRotation="))
        }
        _ => None,
    }
}

/// What a logcat line says of the default display's layout: its turn ([`guest_rotation`]) and,
/// from a configuration change, the size the guest lays out at as turned (`mMaxBounds`, the
/// display's own bounds: a folded Pixel Fold's `wm size 1080x2092` turned a quarter is 2092x1080).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuestLayout {
    pub rotation: Rotation,
    pub bounds: Option<(u32, u32)>,
}

/// [`guest_rotation`] with the display's size when the line gives it (#3056).
pub fn guest_layout(line: &str) -> Option<GuestLayout> {
    let rotation = guest_rotation(line)?;
    let bounds = line.split_once(" mMaxBounds=Rect(0, 0 - ").and_then(|(_, rest)| {
        let (w, rest) = rest.split_once(", ")?;
        let h = rest.split_once(')')?.0;
        Some((w.parse().ok()?, h.parse().ok()?))
    });
    Some(GuestLayout { rotation, bounds })
}

/// The logcat tag and priority of the guest's window transitions ([`guest_transition`]):
/// WindowManager's verbose protolog, a few lines per transition. Followed on foldables only.
pub const TRANSITION_TAGS: [(&str, char); 1] = [("WindowManager", 'V')];

/// A window transition the guest's log reports ([`guest_transition`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestTransition {
    /// `Sent Transition (#14) ... type = CHANGE ...`: transition `id` is ready to play; `change`
    /// when it is a `CHANGE` (a display's size or turn), not an app's.
    Sent { id: u32, change: bool },
    /// `Finish Transition (#14): ...`: transition `id` is over; the frames after it show the new
    /// layout.
    Finished { id: u32 },
}

/// The window transition logcat `line` reports, if any (WindowManager's protolog, API 34 and
/// later, at [`TRANSITION_TAGS`]).
pub fn guest_transition(line: &str) -> Option<GuestTransition> {
    let (_, tag, message) = crate::logcat::parse_line(line)?;
    if tag != "WindowManager" {
        return None;
    }
    let id = |rest: &str| rest.strip_prefix("(#")?.split(')').next()?.parse::<u32>().ok();
    if let Some(rest) = message.strip_prefix("Sent Transition ") {
        let id = id(rest)?;
        return Some(GuestTransition::Sent { id, change: rest.contains(" type = CHANGE,") });
    }
    let rest = message.strip_prefix("Finish Transition ")?;
    Some(GuestTransition::Finished { id: id(rest)? })
}

/// The turn `field` gives as `ROTATION_<degrees>` in `config`, if it's there.
fn surface_rotation(config: &str, field: &str) -> Option<Rotation> {
    let at = config.find(field)? + field.len();
    let degrees: String = config[at..].strip_prefix("ROTATION_")?.chars().take_while(char::is_ascii_digit).collect();
    Rotation::from_surface(degrees.parse::<u32>().ok().filter(|d| d % 90 == 0)? / 90)
}

/// Turns tightly packed RGBA (`width` x `height`, top row first) clockwise by `rotation` into
/// `dst`, which must hold exactly as many bytes; returns the turned size. Square tiles keep both
/// sides' reads and writes in cache. Exact: every pixel is copied, none are resampled.
pub fn rotate_rgba_into(src: &[u8], width: u32, height: u32, rotation: Rotation, dst: &mut [u8]) -> (u32, u32) {
    let (w, h) = (width as usize, height as usize);
    let turned = rotation.turned((width, height));
    let n = w * h;
    let (Some(src), Some(dst)) = (src.get(..n * 4), dst.get_mut(..n * 4)) else { return turned };
    let (src, _) = src.as_chunks::<4>();
    let (dst, _) = dst.as_chunks_mut::<4>();
    if rotation == Rotation::Deg0 {
        dst.copy_from_slice(src);
        return turned;
    }
    if rotation == Rotation::Deg180 {
        for (d, s) in dst.iter_mut().zip(src.iter().rev()) {
            *d = *s;
        }
        return turned;
    }
    const TILE: usize = 32;
    let dw = turned.0 as usize;
    for ty in (0..h).step_by(TILE) {
        for tx in (0..w).step_by(TILE) {
            for y in ty..(ty + TILE).min(h) {
                let end = (tx + TILE).min(w);
                for (x, px) in src[y * w + tx..y * w + end].iter().enumerate().map(|(i, p)| (tx + i, p)) {
                    // 90: (x, y) -> (h-1-y, x); 270: (x, y) -> (y, w-1-x).
                    let (dx, dy) = if rotation == Rotation::Deg90 { (h - 1 - y, x) } else { (y, w - 1 - x) };
                    dst[dy * dw + dx] = *px;
                }
            }
        }
    }
    turned
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_is_read_from_gravity_and_not_guessed() {
        // What the console's `rotate` leaves, in order (emu and the stock emulator, API 36).
        let held = [(0.0, 9.80665), (-9.80665, 0.0), (0.0, -9.80665), (9.80665, 0.0)].map(|(x, y)| Rotation::from_gravity(x, y));
        assert_eq!(held, Rotation::ALL.map(Some));
        assert_eq!(Rotation::from_gravity(0.0, 9.77622), Some(Rotation::Deg0));
        for (x, y) in [(0.0, 0.0), (6.9, 6.9), (f64::NAN, 9.8)] {
            assert_eq!(Rotation::from_gravity(x, y), None, "{x} {y}");
        }
    }

    const IPHONE: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
    const DUO: &str = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
    /// An iPhone 17's framebuffer: portrait in every orientation (rotating turns the picture, not
    /// the surface).
    const IPHONE_PX: (u32, u32) = (1206, 2622);

    /// The turn for each orientation, in [`Orientation::ALL`]'s order: a turned iPhone, an iPhone
    /// Duo's outer screen (stored upright) and its inner screen (stored a quarter turn from upright,
    /// then turned with the device: #903's "the Duo inner screen in LandscapeRight: 180°").
    #[test]
    fn an_ios_screen_turns_by_its_stored_turn_then_the_orientation() {
        use Rotation::{Deg0, Deg90, Deg180, Deg270};
        let phone = Some(FormFactor::Phone);
        type Case<'a> = (&'a str, Option<FormFactor>, (u32, u32), [Rotation; 4]);
        let cases: [Case; 4] = [
            (IPHONE, phone, IPHONE_PX, [Deg0, Deg90, Deg180, Deg270]),
            (DUO, Some(FormFactor::Foldable), crate::duo::OUTER_PX, [Deg0, Deg90, Deg180, Deg270]),
            (DUO, Some(FormFactor::Foldable), crate::duo::INNER_PX, [Deg90, Deg180, Deg270, Deg0]),
            // A device of unknown form factor turns, as the desktop does.
            (IPHONE, None, IPHONE_PX, [Deg0, Deg90, Deg180, Deg270]),
        ];
        for (device_type, form_factor, raw, want) in cases {
            for (o, want) in Orientation::ALL.into_iter().zip(want) {
                assert_eq!(ios_upright(device_type, form_factor, raw, None, || o), want, "{device_type} {raw:?} {o:?}");
            }
        }
    }

    /// The screen's own interface orientation wins and is the whole turn, as read on iOS 27.2:
    /// an iPhone held upside down after landscape-right keeps its landscape interface (simctl's
    /// screenshot is 2622x1206), and an iPhone Duo's inner screen reports its stored quarter
    /// already (portrait reads `uiOrientation` 3), agreeing with the composed turn.
    #[test]
    fn the_screens_interface_orientation_is_the_whole_turn() {
        let phone = Some(FormFactor::Phone);
        let upside_down = || Orientation::PortraitUpsideDown;
        let kept = Orientation::from_ui(3);
        assert_eq!(ios_upright(IPHONE, phone, IPHONE_PX, kept, upside_down), Rotation::Deg90);
        assert_eq!(ios_upright(IPHONE, phone, IPHONE_PX, kept, upside_down).turned(IPHONE_PX), (2622, 1206));
        let read = |o: Orientation| -> Orientation { panic!("backboardd isn't read when the screen says ({o:?})") };
        // The Duo's inner screen: the device's orientation and the `uiOrientation` read with it.
        let inner = crate::duo::INNER_PX;
        let ff = Some(FormFactor::Foldable);
        for (device, ui) in [
            (Orientation::Portrait, 3),
            (Orientation::LandscapeLeft, 1),
            (Orientation::LandscapeRight, 2),
            (Orientation::PortraitUpsideDown, 4),
        ] {
            let turn = ios_upright(DUO, ff, inner, Orientation::from_ui(ui), || read(device));
            assert_eq!(turn, ios_upright(DUO, ff, inner, None, || device), "{device:?}: the screen agrees with the composed turn");
        }
        // Where it doesn't say (0, ambiguous), backboardd's orientation decides.
        assert_eq!(ios_upright(IPHONE, phone, IPHONE_PX, Orientation::from_ui(0), || Orientation::LandscapeLeft), Rotation::Deg270);
    }

    /// A watch, a TV and a headset keep their panel's orientation whatever backboardd reports, and
    /// only an iPhone Duo's inner-screen-sized framebuffer has a stored turn.
    #[test]
    fn screens_that_dont_turn_stay_as_stored() {
        for ff in [FormFactor::Watch, FormFactor::Tv, FormFactor::Vision] {
            for o in Orientation::ALL {
                let some = "com.apple.CoreSimulator.SimDeviceType.Some-Device";
                assert_eq!(ios_upright(some, Some(ff), (400, 500), None, || o), Rotation::Deg0);
                assert_eq!(ios_upright(some, Some(ff), (400, 500), Some(o), || o), Rotation::Deg0);
            }
        }
        assert_eq!(crate::duo::stored_turn(IPHONE, crate::duo::INNER_PX), Rotation::Deg0, "not a Duo");
        assert_eq!(crate::duo::stored_turn(DUO, crate::duo::OUTER_PX), Rotation::Deg0, "the outer screen");
        assert_eq!(crate::duo::stored_turn(DUO, (100, 100)), Rotation::Deg0, "CarPlay's display");
        assert_eq!(crate::duo::stored_turn(DUO, crate::duo::INNER_PX), crate::duo::INNER_TURN);
    }

    /// The picture a screenshot gives (#913, #899): the stored frame turned by [`ios_upright`]
    /// has simctl's size and the interface's top-left corner at its own. A device turned
    /// landscape-right draws its interface a quarter turn counter-clockwise on the panel (its
    /// top-left at the panel's bottom-left), landscape-left a quarter clockwise (the panel's
    /// top-right), upside down a half (the bottom-right); the Duo's inner screen is stored as the
    /// former before any turn.
    #[test]
    fn a_turned_screen_comes_out_upright_at_simctls_size() {
        let (w, h) = (6, 13);
        let mark = [255, 0, 0, 255];
        let panel = |(x, y): (u32, u32), (w, h): (u32, u32)| {
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            let i = ((y * w + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&mark);
            crate::frame::Frame { width: w, height: h, rgba }
        };
        let phone = Some(FormFactor::Phone);
        let cases = [
            ("iPhone portrait", IPHONE, Orientation::Portrait, (0, 0), (w, h)),
            ("iPhone landscape-right", IPHONE, Orientation::LandscapeRight, (0, h - 1), (h, w)),
            ("iPhone landscape-left", IPHONE, Orientation::LandscapeLeft, (w - 1, 0), (h, w)),
            ("iPhone upside down", IPHONE, Orientation::PortraitUpsideDown, (w - 1, h - 1), (w, h)),
        ];
        for (what, device_type, o, top_left, size) in cases {
            let turn = ios_upright(device_type, phone, (w, h), Some(o), || o);
            let shot = crate::overlay::upright(panel(top_left, (w, h)), turn);
            assert_eq!((shot.width, shot.height), size, "{what}");
            assert_eq!(shot.rgba[..4], mark, "{what}: the interface's top-left corner is the picture's");
        }
        // The iPhone 17 in landscape: simctl's 2622x1206, not the stored 1206x2622.
        assert_eq!(ios_upright(IPHONE, phone, IPHONE_PX, None, || Orientation::LandscapeLeft).turned(IPHONE_PX), (2622, 1206));
        // The Duo's inner screen: landscape (2853x2007) in portrait and upside down, tall turned.
        let inner = crate::duo::INNER_PX;
        let ff = Some(FormFactor::Foldable);
        for (o, size, top_left) in [
            (Orientation::Portrait, (2853, 2007), (0, inner.1 - 1)),
            (Orientation::LandscapeRight, (2007, 2853), (inner.0 - 1, inner.1 - 1)),
            (Orientation::PortraitUpsideDown, (2853, 2007), (inner.0 - 1, 0)),
            (Orientation::LandscapeLeft, (2007, 2853), (0, 0)),
        ] {
            let turn = ios_upright(DUO, ff, inner, None, || o);
            assert_eq!(turn.turned(inner), size, "Duo inner {o:?}");
            // The interface's top-left corner, where the stored turn then the orientation put it.
            assert_eq!(turn.panel_to_screen(top_left, inner), (0, 0), "Duo inner {o:?}");
        }
    }

    /// Moving on the panel and then turning is turning and then moving: each way of `Rotation` (#1243).
    #[test]
    fn a_panel_point_and_distance_come_back_upright() {
        let ipad = (1668, 2420);
        for turn in [Rotation::Deg0, Rotation::Deg90, Rotation::Deg180, Rotation::Deg270] {
            let (from, to) = ((300.0, 700.0), (420.0, 650.0));
            let (a, b) = (turn.upright_to_panel(from, ipad), turn.upright_to_panel(to, ipad));
            let (at, distance) = turn.panel_to_upright(a, (b.0 - a.0, b.1 - a.1), ipad);
            assert_eq!((at, distance), (from, (120.0, -50.0)), "{turn:?}");
        }
    }

    /// An upright point lands on the panel pixel shown there, keeping its fraction, in every turn:
    /// the center of each upright pixel is the center of the panel pixel [`Rotation::panel_to_screen`]
    /// shows at it, and a point off the screen is clamped onto its edge (#943).
    #[test]
    fn an_upright_point_lands_where_the_panel_shows_it() {
        let raw = (6, 13);
        for turn in Rotation::ALL {
            let (sw, sh) = turn.turned(raw);
            for px in 0..raw.0 {
                for py in 0..raw.1 {
                    let (sx, sy) = turn.panel_to_screen((px, py), raw);
                    let at = turn.upright_to_panel((f64::from(sx) + 0.5, f64::from(sy) + 0.5), raw);
                    assert_eq!(at, (f64::from(px) + 0.5, f64::from(py) + 0.5), "{turn:?} panel ({px}, {py})");
                }
            }
            // The screen's corners are the panel's, and off-screen points stay on it.
            for (x, y) in [(-5.0, -5.0), (f64::from(sw) + 9.0, f64::from(sh) + 9.0), (f64::NAN, 1.0)] {
                let (px, py) = turn.upright_to_panel((x, y), raw);
                assert!((0.0..=6.0).contains(&px) && (0.0..=13.0).contains(&py), "{turn:?} ({x}, {y}) -> ({px}, {py})");
            }
        }
        // An iPhone 17 in landscape-right (a quarter turn to upright): the upright top-left corner
        // is the panel's bottom-left, the upright top-right its top-left.
        let iphone = (1206, 2622);
        assert_eq!(Rotation::Deg90.upright_to_panel((0.0, 0.0), iphone), (0.0, 2622.0));
        assert_eq!(Rotation::Deg90.upright_to_panel((2622.0, 0.0), iphone), (0.0, 0.0));
        assert_eq!(Rotation::Deg270.upright_to_panel((0.0, 0.0), iphone), (1206.0, 0.0));
        assert_eq!(Rotation::Deg0.upright_to_panel((12.5, 7.25), iphone), (12.5, 7.25), "unturned: as it is");
    }

    /// Without the screen's own orientation, an iPhone held upside down keeps the interface it
    /// had (landscape after landscape, portrait with nothing known), so its screenshot and its
    /// touches don't turn by 180°; an iPad and an iPhone Duo do turn upside down (review of #913).
    #[test]
    fn an_iphone_upside_down_keeps_its_last_interface() {
        use Orientation::*;
        let phone = Some(FormFactor::Phone);
        assert_eq!(ios_interface(phone, PortraitUpsideDown, Some(LandscapeRight)), LandscapeRight);
        assert_eq!(ios_interface(phone, PortraitUpsideDown, None), Portrait);
        assert_eq!(ios_interface(phone, PortraitUpsideDown, Some(PortraitUpsideDown)), Portrait);
        for o in [Portrait, LandscapeLeft, LandscapeRight] {
            assert_eq!(ios_interface(phone, o, Some(LandscapeRight)), o, "{o:?} follows the device");
        }
        for ff in [Some(FormFactor::Tablet), Some(FormFactor::Foldable), None] {
            assert_eq!(ios_interface(ff, PortraitUpsideDown, Some(LandscapeLeft)), PortraitUpsideDown, "{ff:?}");
        }
        // Composed as the API does: an iPhone 17 turned landscape-right then upside down, its
        // screen saying nothing, stays a quarter turn (2622x1206), as simctl's screenshot does.
        let iphone = (1206, 2622);
        let turn = ios_upright(IPHONE, phone, iphone, None, || ios_interface(phone, PortraitUpsideDown, Some(LandscapeRight)));
        assert_eq!((turn, turn.turned(iphone)), (Rotation::Deg90, (2622, 1206)));
    }

    /// A runtime whose screen doesn't say (no `screenProperties`): an iPhone turned landscape then
    /// laid face up (backboardd reads no orientation) keeps its landscape turn, not portrait; with
    /// nothing known it is the orientation last sent, else portrait.
    #[test]
    fn face_up_without_a_screen_orientation_keeps_the_turn() {
        use Orientation::*;
        let phone = Some(FormFactor::Phone);
        assert_eq!(ios_fallback_interface(phone, None, Some(LandscapeRight), Some(Portrait)), LandscapeRight);
        assert_eq!(ios_fallback_interface(phone, None, None, Some(LandscapeLeft)), LandscapeLeft);
        assert_eq!(ios_fallback_interface(phone, None, None, Some(PortraitUpsideDown)), Portrait, "an iPhone never shows upside down");
        assert_eq!(ios_fallback_interface(phone, None, None, None), Portrait);
        // A reading wins, through the upside-down rule.
        assert_eq!(ios_fallback_interface(phone, Some(LandscapeLeft), Some(LandscapeRight), None), LandscapeLeft);
        assert_eq!(ios_fallback_interface(phone, Some(PortraitUpsideDown), Some(LandscapeRight), None), LandscapeRight);
        let iphone = (1206, 2622);
        let turn = ios_upright(IPHONE, phone, iphone, None, || ios_fallback_interface(phone, None, Some(LandscapeRight), None));
        assert_eq!(turn, Rotation::Deg90, "face up stays a quarter turn");
    }

    /// Each screen edge maps to the panel edge whose middle shows there ([`Rotation::panel_to_screen`]).
    #[test]
    fn screen_edges_map_to_the_panel_edge_shown_there() {
        let (w, h) = (10, 20);
        let middle = |e: ScreenEdge, (w, h): (u32, u32)| match e {
            ScreenEdge::Top => (w / 2, 0),
            ScreenEdge::Bottom => (w / 2, h - 1),
            ScreenEdge::Left => (0, h / 2),
            ScreenEdge::Right => (w - 1, h / 2),
        };
        let on_edge = |e: ScreenEdge, (x, y): (u32, u32), (sw, sh): (u32, u32)| match e {
            ScreenEdge::Top => y == 0,
            ScreenEdge::Bottom => y == sh - 1,
            ScreenEdge::Left => x == 0,
            ScreenEdge::Right => x == sw - 1,
        };
        for turn in Rotation::ALL {
            for edge in [ScreenEdge::Top, ScreenEdge::Right, ScreenEdge::Bottom, ScreenEdge::Left] {
                let panel = turn.panel_edge(edge);
                let shown = turn.panel_to_screen(middle(panel, (w, h)), (w, h));
                assert!(on_edge(edge, shown, turn.turned((w, h))), "{turn:?}: panel {panel:?} shows at {shown:?}, not on {edge:?}");
            }
        }
        assert_eq!(Rotation::Deg90.panel_edge(ScreenEdge::Top), ScreenEdge::Left);
    }

    /// A frame whose every pixel is its own index, so a turned frame says where each came from.
    fn indexed(w: u32, h: u32) -> Vec<u8> {
        (0..w * h).flat_map(|i| i.to_le_bytes()).collect()
    }

    fn at(rgba: &[u8], w: u32, (x, y): (u32, u32)) -> u32 {
        let i = (y * w + x) as usize * 4;
        u32::from_le_bytes(rgba[i..i + 4].try_into().expect("pixel"))
    }

    #[test]
    fn turns_count_round_and_name_their_degrees() {
        assert_eq!(Rotation::default(), Rotation::Deg0);
        assert_eq!(Rotation::Deg270.clockwise(), Rotation::Deg0);
        assert_eq!(Rotation::from_quarters(5), Rotation::Deg90);
        assert_eq!(Rotation::from_degrees(270), Some(Rotation::Deg270));
        assert_eq!(Rotation::from_degrees(45), None);
        for r in Rotation::ALL {
            assert_eq!(Rotation::from_degrees(r.degrees()), Some(r));
            assert_eq!(Rotation::from_quarters(r.quarters() + r.inverse().quarters()), Rotation::Deg0);
            assert_eq!(r.then(r.inverse()), Rotation::Deg0);
            assert_eq!((r.then(Rotation::Deg0), Rotation::Deg0.then(r)), (r, r));
        }
        assert_eq!(Rotation::Deg90.then(Rotation::Deg270), Rotation::Deg0);
        assert_eq!(Rotation::Deg90.then(Rotation::Deg90), Rotation::Deg180);
        // A turned frame turned again is the frame turned by both.
        let (w, h) = (3, 2);
        let src = indexed(w, h);
        for a in Rotation::ALL {
            for b in Rotation::ALL {
                let mut once = vec![0; src.len()];
                let (w1, h1) = rotate_rgba_into(&src, w, h, a, &mut once);
                let mut twice = vec![0; src.len()];
                let (w2, h2) = rotate_rgba_into(&once, w1, h1, b, &mut twice);
                let mut both = vec![0; src.len()];
                assert_eq!(rotate_rgba_into(&src, w, h, a.then(b), &mut both), (w2, h2));
                assert_eq!(both, twice, "{a:?} then {b:?}");
            }
        }
        // Android's ROTATION_270 (a phone turned with its top to the right, as after stock's
        // first `rotate`) is the panel turned a quarter clockwise.
        for (surface, r) in [(0, Rotation::Deg0), (1, Rotation::Deg270), (2, Rotation::Deg180), (3, Rotation::Deg90)] {
            assert_eq!(Rotation::from_surface(surface), Some(r), "ROTATION_{}", surface * 90);
        }
        assert_eq!(Rotation::from_surface(4), None);
        assert_eq!(Rotation::Deg90.turned((1080, 2400)), (2400, 1080));
        assert_eq!(Rotation::Deg180.turned((1080, 2400)), (1080, 2400));
    }

    /// The lines the guest logs when it rotates, as API 36, 34 and 31 images log them (captured
    #[test]
    fn window_transitions_are_read_from_the_log() {
        // A Pixel Fold folding (API 36, 2026-12-10), as logcat's threadtime gives it.
        let sent = "12-10 12:53:12.588   653   674 V WindowManager: Sent Transition (#15) createdAt=12-10 12:53:12.507 via request=TransitionRequestInfo { type = CHANGE, triggerTask = null, pipChange = null, remoteTransition = null, displayChange = null }";
        assert_eq!(guest_transition(sent), Some(GuestTransition::Sent { id: 15, change: true }));
        let app = sent.replace("type = CHANGE", "type = TO_FRONT").replace("#15", "#14");
        assert_eq!(guest_transition(&app), Some(GuestTransition::Sent { id: 14, change: false }));
        let done = "12-10 12:53:12.718   653   674 V WindowManager: Finish Transition (#15): created at 12-10 12:53:12.507 collect-started=0.01ms request-sent=0.018ms started=8.471ms";
        assert_eq!(guest_transition(done), Some(GuestTransition::Finished { id: 15 }));
        assert_eq!(guest_transition(&done.replace("WindowManager:", "MyApp:")), None, "only WindowManager's");
        assert_eq!(guest_transition(&done.replace("(#15)", "(#x)")), None);
        assert_eq!(guest_layout(done), None, "says nothing of the turn");
    }

    #[test]
    fn the_guests_layout_size_comes_with_its_configuration() {
        // A Pixel Fold folded (API 36, measured 2026-12-10): `wm size 1080x2092` reported.
        let folded = "12-10 12:33:45.113   659  2180 I ActivityTaskManager: Config changes=20000d80 {1.0 310mcc260mnc [en_US] ldltr sw411dp w411dp h797dp 420dpi nrml long port finger qwerty/v/v dpad/v winConfig={ mBounds=Rect(0, 0 - 1080, 2092) mAppBounds=Rect(0, 0 - 1080, 2092) mMaxBounds=Rect(0, 0 - 1080, 2092) mDisplayRotation=ROTATION_0 mWindowingMode=fullscreen mActivityType=undefined mAlwaysOnTop=undefined mRotation=ROTATION_0} s.6 fontWeightAdjustment=0}";
        assert_eq!(guest_layout(folded), Some(GuestLayout { rotation: Rotation::Deg0, bounds: Some((1080, 2092)) }));
        let api34 = "11-26 10:07:09.487   540  1888 I ActivityTaskManager: Config changes=20000580 {1.0 310mcc260mnc [en_US] ldltr sw360dp w640dp h312dp 320dpi nrml long land finger qwerty/v/v dpad/v winConfig={ mBounds=Rect(0, 0 - 1280, 720) mAppBounds=Rect(0, 0 - 1280, 672) mMaxBounds=Rect(0, 0 - 1280, 720) mDisplayRotation=ROTATION_270 mWindowingMode=fullscreen mActivityType=undefined mAlwaysOnTop=undefined mRotation=ROTATION_270} s.6 fontWeightAdjustment=0}";
        assert_eq!(guest_layout(api34), Some(GuestLayout { rotation: Rotation::Deg90, bounds: Some((1280, 720)) }));
        // WindowManager's rotation line has no size; a line with no turn is nothing.
        let wm = "11-26 09:58:57.210   642   680 I WindowManager: Display id=0 rotation changed to 3 from 0, lastOrientation=-1";
        assert_eq!(guest_layout(wm), Some(GuestLayout { rotation: Rotation::Deg90, bounds: None }));
        assert_eq!(guest_layout("11-26 09:58:57.210   642   680 I ActivityTaskManager: Config changes=4 {1.0 ... }"), None);
    }

    /// under simee, 2026-11-26), and lines that must not count.
    #[test]
    fn the_guests_rotation_is_read_from_its_log() {
        let api36 = "11-26 09:58:57.210   642   680 I WindowManager: Display id=0 rotation changed to 3 from 0, lastOrientation=-1 userRotationMode=0 userRotation=0 lastSensorRotation=3";
        assert_eq!(guest_rotation(api36), Some(Rotation::Deg90));
        let back = "11-26 09:58:41.101   642   680 I WindowManager: Display id=0 rotation changed to 0 from 1, lastOrientation=-1";
        assert_eq!(guest_rotation(back), Some(Rotation::Deg0));
        let api34 = "11-26 10:07:09.487   540  1888 I ActivityTaskManager: Config changes=20000580 {1.0 310mcc260mnc [en_US] ldltr sw360dp w640dp h312dp 320dpi nrml long land finger qwerty/v/v dpad/v winConfig={ mBounds=Rect(0, 0 - 1280, 720) mAppBounds=Rect(0, 0 - 1280, 672) mMaxBounds=Rect(0, 0 - 1280, 720) mDisplayRotation=ROTATION_270 mWindowingMode=fullscreen mActivityType=undefined mAlwaysOnTop=undefined mRotation=ROTATION_270} s.6 fontWeightAdjustment=0}";
        assert_eq!(guest_rotation(api34), Some(Rotation::Deg90));
        assert_eq!(guest_rotation(&api34.replace("ROTATION_270", "ROTATION_90")), Some(Rotation::Deg270));
        // API 31 and 32 have no mDisplayRotation: the configuration's mRotation says the same.
        assert_eq!(guest_rotation(API31_CONFIG), Some(Rotation::Deg90));
        assert_eq!(guest_rotation(&API31_CONFIG.replace("mRotation=ROTATION_270", "mRotation=ROTATION_0")), Some(Rotation::Deg0));
        // Where both are there, mDisplayRotation wins.
        let both = api34.replace("mRotation=ROTATION_270}", "mRotation=ROTATION_0}");
        assert_eq!(guest_rotation(&both), Some(Rotation::Deg90));
        for not in [
            // Another display, the per-display override (the same change again), a config change
            // that says nothing of rotation, and noise.
            "11-26 09:58:57.210   642   680 I WindowManager: Display id=2 rotation changed to 1 from 0",
            "11-26 09:58:57.210   642   680 I WindowManager: Override config changes=20000480 {... mDisplayRotation=ROTATION_90 ...} for displayId=3",
            "11-26 09:58:57.210   642   680 I ActivityTaskManager: Config changes=4 {1.0 ... }",
            "11-26 09:58:57.210   642   680 I ActivityTaskManager: Config changes=20000480 {... mDisplayRotation=ROTATION_45 ...}",
            "11-26 09:58:57.210   642   680 I ActivityTaskManager: Config changes=20000480 {... mRotation=undefined}",
            "11-26 09:58:57.210   642   680 I WindowManager: Display id=0 rotation changed to x from 0",
            // The right words under the wrong tag (an app's own log), or each under the other's.
            "11-26 09:58:57.210  4242  4242 I MyApp   : Display id=0 rotation changed to 1 from 0",
            "11-26 09:58:57.210  4242  4242 I MyApp   : Config changes=20000480 {... mDisplayRotation=ROTATION_90 ...}",
            "11-26 09:58:57.210   642   680 I ActivityTaskManager: Display id=0 rotation changed to 1 from 0",
            "11-26 09:58:57.210   642   680 I WindowManager: Config changes=20000480 {... mDisplayRotation=ROTATION_90 ...}",
            // Not a threadtime line.
            "I WindowManager: Display id=0 rotation changed to 1 from 0",
            "",
        ] {
            assert_eq!(guest_rotation(not), None, "{not}");
        }
    }

    /// API 31's line as its `ActivityTaskManager` logs it after one `rotate`: no
    /// `mDisplayRotation` (captured under simee, 2026-11-26).
    const API31_CONFIG: &str = "11-26 11:15:32.456   524   564 I ActivityTaskManager: Config changes=20000480 {1.0 310mcc260mnc [en_US] ldltr sw360dp w592dp h336dp 320dpi nrml land -touch qwerty/v/v dpad/v winConfig={ mBounds=Rect(0, 0 - 1280, 720) mAppBounds=Rect(96, 0 - 1280, 720) mMaxBounds=Rect(0, 0 - 1280, 720) mWindowingMode=fullscreen mDisplayWindowingMode=fullscreen mActivityType=undefined mAlwaysOnTop=undefined mRotation=ROTATION_270} s.27 fontWeightAdjustment=0}";

    /// Phones, tablets and foldables turn; XR (headsets and glasses), TVs, cars and watches
    /// never do.
    #[test]
    fn only_handheld_displays_turn() {
        for ff in FormFactor::ALL {
            let want = matches!(ff, FormFactor::Phone | FormFactor::Tablet | FormFactor::Foldable);
            assert_eq!(turns(ff), want, "{ff:?}");
        }
        for never in [FormFactor::Vision, FormFactor::Tv, FormFactor::Auto, FormFactor::Watch] {
            assert!(!turns(never), "{never:?}");
        }
    }

    #[test]
    fn turning_a_frame_puts_each_pixel_where_its_point_maps() {
        // A phone, a landscape tablet and a folded Pixel Fold's outer screen, scaled down; odd
        // sizes catch an off-by-one at the far edge, and 70 crosses a tile boundary.
        for (w, h) in [(5, 7), (8, 5), (19, 37), (70, 33), (1, 1), (1, 4)] {
            let src = indexed(w, h);
            for r in Rotation::ALL {
                let (tw, th) = r.turned((w, h));
                let mut dst = vec![0; src.len()];
                assert_eq!(rotate_rgba_into(&src, w, h, r, &mut dst), (tw, th));
                for y in 0..h {
                    for x in 0..w {
                        let s = r.panel_to_screen((x, y), (w, h));
                        assert!(s.0 < tw && s.1 < th, "{r:?} {w}x{h}: ({x}, {y}) -> {s:?}");
                        assert_eq!(at(&dst, tw, s), y * w + x, "{r:?} {w}x{h} at ({x}, {y})");
                        // And a touch in that screen pixel lands back on it.
                        let center = (f64::from(s.0) + 0.5, f64::from(s.1) + 0.5);
                        assert_eq!(r.screen_to_panel(center, (w, h)), (x, y), "{r:?} {w}x{h}");
                        assert_eq!(r.screen_to_panel((f64::from(s.0), f64::from(s.1)), (w, h)), (x, y));
                    }
                }
            }
        }
    }

    #[test]
    fn turned_frames_look_the_way_a_turned_device_does() {
        // A 2x3 panel with its top-left pixel marked: turned a quarter clockwise, the mark is
        // at the top right of the 3x2 screen, as on a phone turned with its top to the right.
        let mut src = vec![0u8; 2 * 3 * 4];
        src[..4].copy_from_slice(&[255, 0, 0, 255]);
        let mut dst = vec![0; src.len()];
        for (r, mark) in [(Rotation::Deg90, (2, 0)), (Rotation::Deg180, (1, 2)), (Rotation::Deg270, (0, 1))] {
            let (tw, _) = rotate_rgba_into(&src, 2, 3, r, &mut dst);
            let i = (mark.1 * tw + mark.0) as usize * 4;
            assert_eq!(&dst[i..i + 4], &[255, 0, 0, 255], "{r:?}");
            assert_eq!(dst.iter().filter(|b| **b == 255).count(), 2, "one pixel marked");
        }
    }

    #[test]
    fn touches_off_the_screen_clamp_to_its_edge() {
        let panel = (1080, 2400);
        assert_eq!(Rotation::Deg90.screen_to_panel((-5.0, 0.0), panel), (0, 2399));
        assert_eq!(Rotation::Deg90.screen_to_panel((2400.0, 1080.0), panel), (1079, 0));
        assert_eq!(Rotation::Deg0.screen_to_panel((f64::NAN, 9.0), panel), (0, 9));
        // The screen's corners land on the panel's, each way it can be turned.
        for (r, top_left) in
            [(Rotation::Deg0, (0, 0)), (Rotation::Deg90, (0, 2399)), (Rotation::Deg180, (1079, 2399)), (Rotation::Deg270, (1079, 0))]
        {
            assert_eq!(r.screen_to_panel((0.0, 0.0), panel), top_left, "{r:?}");
        }
    }

    #[test]
    fn a_short_buffer_is_left_alone() {
        let mut dst = vec![7u8; 8];
        assert_eq!(rotate_rgba_into(&[1; 4], 2, 1, Rotation::Deg90, &mut dst), (1, 2));
        assert_eq!(dst, [7; 8]);
    }

    /// Times a turn of a phone-sized frame: `cargo test -p simee-core --release rotate_cost --
    /// --ignored --nocapture`.
    #[test]
    #[ignore]
    fn rotate_cost() {
        for (w, h) in [(1080u32, 2400u32), (2560, 1600)] {
            let src = indexed(w, h);
            let mut dst = vec![0; src.len()];
            for r in [Rotation::Deg90, Rotation::Deg180, Rotation::Deg270] {
                let mut times: Vec<f64> = (0..15)
                    .map(|_| {
                        let t = std::time::Instant::now();
                        rotate_rgba_into(&src, w, h, r, &mut dst);
                        t.elapsed().as_secs_f64() * 1000.0
                    })
                    .collect();
                times.sort_by(f64::total_cmp);
                println!("{w}x{h} {r:?}: median {:.2} ms", times[times.len() / 2]);
            }
        }
    }

    #[test]
    fn screen_edges_and_touches_map_onto_a_turned_panel() {
        use ScreenEdge::{Bottom, Left, Right, Top};
        assert_eq!([Top, Right, Bottom, Left].map(|e| Rotation::Deg0.panel_edge(e)), [Top, Right, Bottom, Left]);
        assert_eq!([Top, Right, Bottom, Left].map(|e| Rotation::Deg90.panel_edge(e)), [Left, Top, Right, Bottom]);
        assert_eq!([Top, Right, Bottom, Left].map(|e| Rotation::Deg180.panel_edge(e)), [Bottom, Left, Top, Right]);
        // An iPhone Duo's inner screen (2007x2853 stored, a quarter turn to upright): the upright
        // bottom-left corner is the stored frame's bottom-right, and the home edge its right.
        let raw = (2007, 2853);
        assert_eq!(Rotation::Deg90.touch_on_panel((0.0, 2006.0), Some(Bottom), raw), ((2006.0, 2852.0), Some(Right)));
        assert_eq!(Rotation::Deg90.touch_on_panel((2852.0, 0.0), None, raw), ((0.0, 0.0), None));
        assert_eq!(Rotation::Deg0.touch_on_panel((12.5, 7.25), Some(Top), raw), ((12.5, 7.25), Some(Top)), "unturned: as it is");
    }
}

#[cfg(test)]
mod epoch_tests {
    use super::*;

    #[test]
    fn an_epoch_changes_with_our_turns_or_the_screens_orientation() {
        let at = Epoch::new(3, Some(Orientation::Portrait));
        assert_eq!(at, Epoch::new(3, Some(Orientation::Portrait)));
        assert_ne!(at, Epoch::new(4, Some(Orientation::Portrait)), "a rotation this process sent");
        assert_ne!(at, Epoch::new(3, Some(Orientation::LandscapeLeft)), "a rotation another process made");
        assert_ne!(at, Epoch::from(3), "an orientation the screen stopped saying re-reads");
    }
}
