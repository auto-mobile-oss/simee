//! Foldable hinges as the stock emulator models them (`FoldableModel`, the `hw.sensor.hinge*`,
//! `hw.sensor.posture_list` and `hw.displayRegion.0.1.*` keys of `hardware-properties.ini`): the
//! hinge's angle range and on-screen area, the postures by angle, the posture at which the device
//! counts as folded and the display region it then shows. Also the foldable device definitions
//! new AVDs follow, with the `config.ini` keys avdmanager writes for them.

use serde::{Deserialize, Serialize};

use crate::rotation::Rotation;

/// The device state that puts the app on the outer screen of an open foldable, facing back (#4785),
/// from `cmd device_state print-states` (`DeviceState{identifier=3, name='REAR_DISPLAY_STATE', ...}`).
/// The error names the states the device does offer.
pub fn rear_display_state(states: &str) -> Result<(u32, String), String> {
    let all: Vec<(u32, &str)> = states
        .split("identifier=")
        .skip(1)
        .filter_map(|s| {
            let id = s.split(|c: char| !c.is_ascii_digit()).next()?.parse().ok()?;
            let name = s.split_once("name='")?.1.split('\'').next()?;
            Some((id, name))
        })
        .collect();
    // `REAR_DISPLAY_OUTER_DEFAULT` and the like show both screens.
    let rear = |n: &str| n.starts_with("REAR_DISPLAY") && !n.contains("OUTER") && !n.contains("DUAL");
    all.iter().find(|(_, n)| rear(n)).map(|(id, n)| (*id, (*n).to_owned())).ok_or_else(|| {
        let offers = all.iter().map(|(_, n)| *n).collect::<Vec<_>>().join(", ");
        format!("this device offers no rear display state (it has {})", if offers.is_empty() { "none" } else { &offers })
    })
}

/// Stock's posture ids (`hw.sensor.posture_list`: 0 unknown, 1 closed, 2 half-open, 3 open,
/// 4 flipped, 5 tent), as the console's `posture <id>` and the guest's `device_posture` setting
/// number them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StockPosture {
    Unknown,
    Closed,
    HalfOpen,
    Open,
    /// Folded all the way back (a dual-screen or fold-out device showing one side).
    Flipped,
    /// Folded back partway and stood on its edges.
    Tent,
}

impl StockPosture {
    pub const ALL: [StockPosture; 6] = [Self::Unknown, Self::Closed, Self::HalfOpen, Self::Open, Self::Flipped, Self::Tent];

    pub fn id(self) -> u8 {
        self as u8
    }

    pub fn from_id(id: u8) -> Option<StockPosture> {
        Self::ALL.get(usize::from(id)).copied()
    }

    /// Stock's names (`CLOSED`, `HALF_OPENED`, `OPENED`, `TENT`; the UI's "flipped").
    pub fn name(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::Closed => "closed",
            Self::HalfOpen => "half-opened",
            Self::Open => "opened",
            Self::Flipped => "flipped",
            Self::Tent => "tent",
        }
    }

    pub fn parse(s: &str) -> Option<StockPosture> {
        if let Ok(id) = s.parse::<u8>() {
            return Self::from_id(id).filter(|p| *p != Self::Unknown);
        }
        match s.to_ascii_lowercase().as_str() {
            "closed" => Some(Self::Closed),
            "half-opened" | "half-open" | "half" | "tabletop" | "book" => Some(Self::HalfOpen),
            "opened" | "open" | "flat" => Some(Self::Open),
            "flipped" => Some(Self::Flipped),
            "tent" => Some(Self::Tent),
            _ => None,
        }
    }
}

/// A rectangle on the screen, in pixels of the unfolded display.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// One hinge's configuration: what avdmanager writes from a device definition's `<d:hinge>` and
/// `<d:foldable-region>`, and what the stock emulator reads back.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hinge {
    /// `hw.sensor.hinge.type`: 1 vertical (the fold runs top to bottom, a book), 0 horizontal (a
    /// flip phone).
    pub vertical: bool,
    /// `hw.sensor.hinge.sub_type`: 1 a physical hinge, 0 a fold in one continuous screen.
    pub physical: bool,
    /// `hw.sensor.hinge.ranges`: the angles the hinge turns through.
    pub range: (f32, f32),
    /// `hw.sensor.hinge.defaults`: the angle a fresh boot starts at.
    pub default: f32,
    /// `hw.sensor.hinge.areas` (`x-y-width-height`): the hinge or fold on the unfolded screen.
    pub area: Option<Rect>,
    /// `hw.sensor.posture_list` with `hw.sensor.hinge_angles_posture_definitions`: each posture
    /// and the angles it spans, in order.
    pub postures: Vec<(StockPosture, f32, f32)>,
    /// `hw.sensor.hinge.fold_to_displayRegion.0.1_at_posture`: the posture at which the device
    /// shows only its folded region.
    pub fold_at: StockPosture,
    /// `hw.displayRegion.0.1.*`: what the screen shows while folded (the outer screen of a
    /// fold-in, one side of a dual-screen or fold-out). None when the AVD has none.
    pub folded: Option<Rect>,
}

impl Hinge {
    /// The hinge `config.ini` describes, if it has one (`hw.sensor.hinge=yes`). Malformed values
    /// fall back to stock's defaults, as stock does ("Incorrect hinge ... default to ...").
    pub fn from_config(get: impl Fn(&str) -> Option<String>) -> Option<Hinge> {
        let get = |k: &str| get(k).map(|v| v.trim().to_owned());
        if !get("hw.sensor.hinge").is_some_and(|v| v == "yes" || v == "true") {
            return None;
        }
        let num = |k: &str| get(k).and_then(|v| v.parse::<i64>().ok());
        let range =
            get("hw.sensor.hinge.ranges").and_then(|v| parse_range(v.split(',').next()?)).filter(|(a, b)| a < b).unwrap_or((0.0, 180.0));
        let default = get("hw.sensor.hinge.defaults")
            .and_then(|v| v.split(',').next()?.trim().parse::<f32>().ok())
            .unwrap_or(range.1)
            .clamp(range.0, range.1);
        let area = get("hw.sensor.hinge.areas").and_then(|v| parse_area(v.split(',').next()?));
        let postures = parse_postures(
            &get("hw.sensor.posture_list").unwrap_or_default(),
            &get("hw.sensor.hinge_angles_posture_definitions").unwrap_or_default(),
        )
        .unwrap_or_else(|| default_postures(range));
        let fold_at = num("hw.sensor.hinge.fold_to_displayRegion.0.1_at_posture")
            .and_then(|n| u8::try_from(n).ok())
            .and_then(StockPosture::from_id)
            .filter(|p| *p != StockPosture::Unknown)
            .unwrap_or(StockPosture::Closed);
        let folded = match (
            num("hw.displayRegion.0.1.xOffset"),
            num("hw.displayRegion.0.1.yOffset"),
            num("hw.displayRegion.0.1.width"),
            num("hw.displayRegion.0.1.height"),
        ) {
            (Some(x), Some(y), Some(w), Some(h)) if x >= 0 && y >= 0 && w > 0 && h > 0 => {
                Some(Rect { x: x as u32, y: y as u32, width: w as u32, height: h as u32 })
            }
            _ => None,
        };
        Some(Hinge {
            vertical: num("hw.sensor.hinge.type") == Some(1),
            physical: num("hw.sensor.hinge.sub_type") == Some(1),
            range,
            default,
            area,
            postures,
            fold_at,
            folded,
        })
    }

    /// The posture at `angle`: the first range holding it (each range includes its start; the
    /// last also its end), else unknown.
    pub fn posture_at(&self, angle: f32) -> StockPosture {
        let last = self.postures.len().saturating_sub(1);
        self.postures
            .iter()
            .enumerate()
            .find(|(i, (_, lo, hi))| angle >= *lo && (angle < *hi || (*i == last && angle <= *hi)))
            .map_or(StockPosture::Unknown, |(_, (p, ..))| *p)
    }

    /// The angle `posture` jumps the hinge to: a closed device shuts all the way, a flipped one
    /// folds all the way back, an open one lies flat (180°) when its range holds it; anything else
    /// takes the middle of its range. None when the device doesn't have the posture.
    pub fn angle_for(&self, posture: StockPosture) -> Option<f32> {
        let (_, lo, hi) = *self.postures.iter().find(|(p, ..)| *p == posture)?;
        Some(match posture {
            StockPosture::Closed => lo,
            StockPosture::Flipped => hi,
            StockPosture::Open if (lo..=hi).contains(&180.0) => 180.0,
            _ => (lo + hi) / 2.0,
        })
    }

    /// The postures this device has, in order.
    pub fn posture_list(&self) -> Vec<StockPosture> {
        self.postures.iter().map(|(p, ..)| *p).collect()
    }

    /// Whether the device shows only its folded region at `angle`.
    pub fn folded_at(&self, angle: f32) -> bool {
        self.folded.is_some() && self.posture_at(angle) == self.fold_at
    }

    /// The region of the unfolded screen shown at `angle`: while folded, where the guest draws a
    /// display forced to the folded region's size ([`letterbox`]), else the whole `screen`.
    pub fn visible(&self, angle: f32, screen: (u32, u32)) -> Rect {
        match self.folded {
            Some(r) if self.folded_at(angle) => letterbox((r.width, r.height), screen),
            _ => Rect { x: 0, y: 0, width: screen.0, height: screen.1 },
        }
    }

    /// The display size the guest lays out for at `angle`: the folded region's while folded.
    pub fn logical_size(&self, angle: f32, screen: (u32, u32)) -> (u32, u32) {
        match self.folded {
            Some(r) if self.folded_at(angle) => (r.width, r.height),
            _ => screen,
        }
    }
}

/// Where Android draws a display whose size is forced to `size` on a `screen` (`wm size`):
/// scaled to fit, keeping its aspect, and centered (`LogicalDisplay.configureDisplayLocked`).
pub fn letterbox((w, h): (u32, u32), (sw, sh): (u32, u32)) -> Rect {
    if w == 0 || h == 0 {
        return Rect { x: 0, y: 0, width: sw, height: sh };
    }
    let (w, h, sw64, sh64) = (u64::from(w), u64::from(h), u64::from(sw), u64::from(sh));
    let (rw, rh) = if sw64 * h < sh64 * w { (sw64, h * sw64 / w) } else { (w * sh64 / h, sh64) };
    Rect { x: ((sw64 - rw) / 2) as u32, y: ((sh64 - rh) / 2) as u32, width: rw as u32, height: rh as u32 }
}

impl Hinge {
    /// Stock's `display_features` global setting for Jetpack WindowManager's emulator support
    /// (`SettingsDisplayFeatureProducer`): `fold-[left,top,right,bottom]` for a fold in one
    /// screen, `hinge-[...]` for a physical hinge. None without a hinge area.
    pub fn display_feature(&self) -> Option<String> {
        let a = self.area?;
        let kind = if self.physical && (a.width > 0 && a.height > 0 && a.width.min(a.height) > 1) { "hinge" } else { "fold" };
        Some(format!("{kind}-[{},{},{},{}]", a.x, a.y, a.x + a.width, a.y + a.height))
    }

    /// The `config.ini` keys avdmanager writes for this hinge (`hw.sensor.hinge.*`,
    /// `hw.sensor.posture_list`, the posture definitions and `hw.displayRegion.0.1.*`), in its
    /// spelling.
    pub fn config(&self) -> Vec<(String, String)> {
        let n = |v: f32| if v.fract() == 0.0 { format!("{v:.0}") } else { v.to_string() };
        let mut out = vec![
            ("hw.sensor.hinge", "yes".to_owned()),
            ("hw.sensor.hinge.count", "1".to_owned()),
            ("hw.sensor.hinge.type", if self.vertical { "1" } else { "0" }.to_owned()),
            ("hw.sensor.hinge.sub_type", if self.physical { "1" } else { "0" }.to_owned()),
            ("hw.sensor.hinge.ranges", format!("{}-{}", n(self.range.0), n(self.range.1))),
            ("hw.sensor.hinge.defaults", n(self.default)),
            ("hw.sensor.posture_list", self.postures.iter().map(|(p, ..)| p.id().to_string()).collect::<Vec<_>>().join(", ")),
            (
                "hw.sensor.hinge_angles_posture_definitions",
                self.postures.iter().map(|(_, lo, hi)| format!("{}-{}", n(*lo), n(*hi))).collect::<Vec<_>>().join(", "),
            ),
            ("hw.sensor.hinge.fold_to_displayRegion.0.1_at_posture", self.fold_at.id().to_string()),
        ];
        if let Some(a) = self.area {
            out.push(("hw.sensor.hinge.areas", format!("{}-{}-{}-{}", a.x, a.y, a.width, a.height)));
        }
        let region = self.folded.map_or((-1, -1, 0, 0), |r| (i64::from(r.x), i64::from(r.y), i64::from(r.width), i64::from(r.height)));
        out.extend([
            ("hw.displayRegion.0.1.xOffset", region.0.to_string()),
            ("hw.displayRegion.0.1.yOffset", region.1.to_string()),
            ("hw.displayRegion.0.1.width", region.2.to_string()),
            ("hw.displayRegion.0.1.height", region.3.to_string()),
        ]);
        out.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }
}

fn parse_range(s: &str) -> Option<(f32, f32)> {
    let (a, b) = s.trim().split_once('-')?;
    Some((a.trim().parse().ok()?, b.trim().parse().ok()?))
}

fn parse_area(s: &str) -> Option<Rect> {
    let v: Vec<u32> = s.trim().split('-').map(|p| p.trim().parse().ok()).collect::<Option<_>>()?;
    match v.as_slice() {
        [x, y, w, h] => Some(Rect { x: *x, y: *y, width: *w, height: *h }),
        _ => None,
    }
}

fn parse_postures(list: &str, defs: &str) -> Option<Vec<(StockPosture, f32, f32)>> {
    let ids: Vec<StockPosture> = list
        .split(',')
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().parse::<u8>().ok().and_then(StockPosture::from_id))
        .collect::<Option<_>>()?;
    let ranges: Vec<(f32, f32)> = defs.split(',').filter(|s| !s.trim().is_empty()).map(parse_range).collect::<Option<_>>()?;
    (!ids.is_empty() && ids.len() == ranges.len()).then(|| ids.into_iter().zip(ranges).map(|(p, (lo, hi))| (p, lo, hi)).collect())
}

/// A hinge with no posture definitions: stock's fold-in postures over its range.
fn default_postures((lo, hi): (f32, f32)) -> Vec<(StockPosture, f32, f32)> {
    if (lo, hi) == (0.0, 180.0) {
        vec![(StockPosture::Closed, 0.0, 30.0), (StockPosture::HalfOpen, 30.0, 150.0), (StockPosture::Open, 150.0, 180.0)]
    } else {
        vec![(StockPosture::Open, lo, hi)]
    }
}

/// A running foldable's hinge as simee's emulator reports it (`fold status`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoldState {
    pub angle: f32,
    pub posture: StockPosture,
    /// Showing only the folded screen.
    pub folded: bool,
    /// Where on the scanout the device shows.
    pub visible: Rect,
    /// The display size the guest lays out for.
    pub width: u32,
    pub height: u32,
    /// The postures the device has.
    pub postures: Vec<StockPosture>,
    /// What readers of the screen are shown (`view: shown|waiting`, #3056): the guest's layout
    /// for this state, or still the one before it while the guest catches up (a fold's view
    /// waits for the guest to lay out at the new size and finish its display change). None from
    /// an emulator that doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view: Option<ViewState>,
}

/// Whether readers see a fold's new layout yet ([`FoldState::view`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ViewState {
    /// The guest's layout for the hinge as it is now.
    Shown,
    /// The layout before the last fold or turn, until the guest has applied it.
    Waiting,
}

impl ViewState {
    /// The console's word for it.
    pub fn name(self) -> &'static str {
        match self {
            ViewState::Shown => "shown",
            ViewState::Waiting => "waiting",
        }
    }

    pub fn parse(s: &str) -> Option<ViewState> {
        match s {
            "shown" => Some(ViewState::Shown),
            "waiting" => Some(ViewState::Waiting),
            _ => None,
        }
    }
}

impl FoldState {
    /// The console's reply lines (`angle: 0`, `posture: closed (1)`, `folded: true`,
    /// `visible: 949x1840+629+0`, `size: 1080x2092`, `postures: 1,2,3`, and from newer emus
    /// `view: shown`); None if any but `view` is missing.
    pub fn parse(lines: &[String]) -> Option<FoldState> {
        let field = |name: &str| lines.iter().find_map(|l| l.strip_prefix(name)?.strip_prefix(": ").map(str::trim));
        let size = |s: &str| {
            let (w, h) = s.split_once('x')?;
            Some((w.parse().ok()?, h.parse().ok()?))
        };
        let visible = field("visible")?;
        let (dims, origin) = visible.split_once('+')?;
        let (x, y) = origin.split_once('+')?;
        let (width, height) = size(dims)?;
        let (w, h) = size(field("size")?)?;
        let posture = field("posture")?.split_once('(')?.1.trim_end_matches(')').parse::<u8>().ok().and_then(StockPosture::from_id)?;
        Some(FoldState {
            angle: field("angle")?.parse().ok()?,
            posture,
            folded: field("folded")? == "true",
            visible: Rect { x: x.parse().ok()?, y: y.parse().ok()?, width, height },
            width: w,
            height: h,
            postures: field("postures")?.split(',').filter_map(|p| p.trim().parse::<u8>().ok().and_then(StockPosture::from_id)).collect(),
            view: field("view").and_then(ViewState::parse),
        })
    }

    /// Whether readers still see the layout before a fold or turn (`view: waiting`): a fold
    /// returns once this is false, so a screenshot or tap right after it is in the new layout.
    /// False from an emulator that doesn't say.
    pub fn waiting(&self) -> bool {
        self.view == Some(ViewState::Waiting)
    }

    /// A point in the guest's layout (what the API's `screen` reports and `tap` takes: a folded
    /// Pixel Fold's 1080x2092, as uiautomator's bounds are) on the frames readers get (the visible
    /// region, 949x1840, origin at its corner). The same point when the two agree (unfolded).
    pub fn guest_to_view(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (rescale(x, self.visible.width, self.width), rescale(y, self.visible.height, self.height))
    }

    /// [`FoldState::guest_to_view`] on a device turned by `rotation`: the guest lays out for its
    /// screen turned (a folded Pixel Fold turned a quarter: 2092x1080) and readers' frames are
    /// the visible region turned (1840x949). The region's place on the scanout doesn't move.
    pub fn guest_to_turned_view(&self, (x, y): (f64, f64), rotation: Rotation) -> (f64, f64) {
        let (vw, vh) = rotation.turned((self.visible.width, self.visible.height));
        let (gw, gh) = rotation.turned((self.width, self.height));
        (rescale(x, vw, gw), rescale(y, vh, gh))
    }

    /// [`FoldState::guest_to_view`] the other way: a point on the frames in the guest's layout.
    pub fn view_to_guest(&self, (x, y): (f64, f64)) -> (f64, f64) {
        (rescale(x, self.width, self.visible.width), rescale(y, self.height, self.visible.height))
    }
}

/// `v` on an axis `from` long, on one `to` long.
fn rescale(v: f64, to: u32, from: u32) -> f64 {
    if from == 0 || to == from { v } else { v * f64::from(to) / f64::from(from) }
}

/// A foldable device definition a new AVD can follow.
#[derive(Clone, Debug, PartialEq)]
pub struct FoldableDevice {
    /// `hw.device.name`.
    pub id: &'static str,
    /// What people call it.
    pub name: &'static str,
    /// The unfolded screen: width, height, dpi.
    pub lcd: (u32, u32, u32),
    pub ram_mb: u64,
    pub hinge: Hinge,
}

impl FoldableDevice {
    /// The `config.ini` keys for this device beyond the screen: its name and its hinge.
    pub fn config(&self) -> Vec<(String, String)> {
        let mut out = vec![("hw.device.name".to_owned(), self.id.to_owned())];
        out.extend(self.hinge.config());
        out
    }
}

fn fold_in_postures() -> Vec<(StockPosture, f32, f32)> {
    default_postures((0.0, 180.0))
}

/// The SDK's Pixel Fold (`pixel_fold` in `sdklib/.../devices/nexus.xml`): a 2208x1840 inner
/// screen at 420 dpi that folds in along a vertical hinge to a 1080x2092 outer screen. The keys
/// are what avdmanager writes for it (`avdmanager create avd -d pixel_fold`).
pub fn pixel_fold() -> FoldableDevice {
    FoldableDevice {
        id: "pixel_fold",
        name: "Pixel Fold",
        lcd: (2208, 1840, 420),
        // The definition's 11444 MiB is a real phone's; simee's AVD default keeps cold boots fast.
        ram_mb: 2048,
        hinge: Hinge {
            vertical: true,
            physical: true,
            range: (0.0, 180.0),
            default: 180.0,
            area: Some(Rect { x: 1080, y: 0, width: 0, height: 1840 }),
            postures: fold_in_postures(),
            fold_at: StockPosture::Closed,
            folded: Some(Rect { x: 0, y: 0, width: 1080, height: 2092 }),
        },
    }
}

/// A Surface Duo-style dual-screen device: two 1350x1800 screens at 401 dpi either side of an
/// 84-pixel physical hinge (2784x1800 in all), turning through 360°. Folded all the way back
/// (flipped) it shows the left screen alone. The SDK has no dual-screen definition; the sizes are
/// Microsoft's published Surface Duo screen and hinge sizes, and the postures are stock's five
/// (closed, half-open, open, flipped, tent) over the full turn.
pub fn dual_screen() -> FoldableDevice {
    FoldableDevice {
        id: "surface_duo",
        name: "Dual-screen (Surface Duo-style)",
        lcd: (2784, 1800, 401),
        ram_mb: 2048,
        hinge: Hinge {
            vertical: true,
            physical: true,
            range: (0.0, 360.0),
            default: 180.0,
            area: Some(Rect { x: 1350, y: 0, width: 84, height: 1800 }),
            postures: vec![
                (StockPosture::Closed, 0.0, 30.0),
                (StockPosture::HalfOpen, 30.0, 150.0),
                (StockPosture::Open, 150.0, 210.0),
                (StockPosture::Tent, 210.0, 330.0),
                (StockPosture::Flipped, 330.0, 360.0),
            ],
            fold_at: StockPosture::Flipped,
            folded: Some(Rect { x: 0, y: 0, width: 1350, height: 1800 }),
        },
    }
}

/// The foldable devices new AVDs can follow, by `hw.device.name` or a short name (`fold`,
/// `pixel-fold`, `duo`, `dual-screen`).
pub fn device(name: &str) -> Option<FoldableDevice> {
    match name.to_ascii_lowercase().replace('-', "_").as_str() {
        "pixel_fold" | "fold" => Some(pixel_fold()),
        "surface_duo" | "duo" | "dual_screen" | "dual" => Some(dual_screen()),
        _ => None,
    }
}

/// Every foldable device definition.
pub fn devices() -> Vec<FoldableDevice> {
    vec![pixel_fold(), dual_screen()]
}

/// A region of the scanout readers are shown (x, y, width, height); None is all of it.
pub type View = Option<(u32, u32, u32, u32)>;

/// What readers of a foldable's scanout are shown: the region and how it turns upright.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shown {
    pub view: View,
    pub rotation: Rotation,
}

/// How long after the guest reports laying out at a view's size its frames are held for its
/// display-change transition to finish ([`ViewFollow::transition_finished`]); a guest that logs
/// no transitions (before API 34) shows the view after this. Measured on API 36 under load: the
/// transition finished 210-220 ms after the guest's new configuration.
pub const SETTLE_NS: u64 = 1_000_000_000;

/// How long the end of a fold's or unfold's waited-for transition, made while the display is
/// turned, is held before the view goes out ([`ViewFollow::transition_finished`]): a turn the
/// guest makes as that transition ends is logged in the same millisecond, and may reach emu just
/// after it. A turn alone, or a fold made unturned, has no second change to wait for: no grace.
pub const FINISH_GRACE_NS: u64 = 50_000_000;

/// What a frame the guest presents does while a view waits ([`ViewFollow::presented`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameStep {
    /// Counted as usual: readers get it.
    Count,
    /// Kept, not counted: readers keep the frame before it (the guest is mid-transition).
    Hold,
    /// Shown as given, from this frame on, which is counted.
    Show(Shown),
}

/// Keeps what readers see of a folding display in step with the guest (#3056). The guest lays
/// out for a fold only once `wm size` reaches it over adb, and then plays its own display-change
/// transition, whose frames still show the old layout (a screenshot of it, unscaled, at the new
/// size) for about 200 ms. Cropping at the request showed the middle of the still-unfolded
/// layout (measured on a Pixel Fold and a dual-screen, API 36), and unfolding showed the folded
/// layout as a strip on the whole panel. So a requested view ([`ViewFollow::request`]) waits:
/// the guest's frames keep the old view until it reports laying out at the view's size
/// ([`ViewFollow::guest`]); then its frames are held ([`FrameStep::Hold`]) until the `CHANGE`
/// transition it then sends ([`ViewFollow::transition_sent`]) finishes
/// ([`ViewFollow::transition_finished`], at most [`SETTLE_NS`]; an app's transition finishing
/// meanwhile, such as the one a Pixel Fold's hinge starts, doesn't count), and the view is shown
/// with the turn it reported last, with the next frame or a tick: [`FINISH_GRACE_NS`] after it for
/// a fold or unfold made while turned, at once otherwise.
/// On a guest that logs its transitions its frames are held from the request on: its log
/// reaches emu after its frames, and a frame drawn before emu read the new size can already be
/// its transition's (unfolding while turned: its rotation animation, in the folded view). A turn
/// the guest makes once laid out at the new size (folded while turned, it lays out the folded
/// screen sideways, then turns it upright in a second display change) makes the view wait for
/// that turn's transition too, whichever order its rotation line and the first change's end
/// arrive in. No frame shows the new region with the old layout or the old turn. A guest that
/// never reports its size (no log to follow) gets the view at the request's deadline
/// ([`ViewFollow::tick`]). A turn alone waits the same
/// way once the guest has logged a transition: it logs the turn about 200 ms before it
/// re-projects its display, then animates, so its frames are held until the rotation's `CHANGE`
/// transition finishes and the turn goes out with the new layout's first frame, with no frame of
/// the old projection turned the new way and no spin.
#[derive(Clone, Debug, Default)]
pub struct ViewFollow {
    shown: Shown,
    /// The size the guest last reported laying out at, unturned (its natural orientation).
    guest: Option<(u32, u32)>,
    pending: Option<Pending>,
    /// Whether the guest has logged a window transition: then a turn waits for its own.
    logs_transitions: bool,
}

#[derive(Clone, Copy, Debug)]
struct Pending {
    view: View,
    /// The guest's size, unturned, that the view is for.
    size: (u32, u32),
    /// The guest's latest turn while the view waits: it goes out with the view.
    rotation: Rotation,
    /// When the guest reported laying out at `size` plus [`SETTLE_NS`]: its frames are held
    /// until its transition finishes or this passes.
    settling_until: Option<u64>,
    /// The `CHANGE` transition the guest sent once settling: the one whose end shows the view.
    change: Option<u32>,
    /// That transition finished: the view goes out at `settling_until` (a fold or unfold made
    /// while turned: [`FINISH_GRACE_NS`] later; otherwise at once) unless the guest turns first.
    finished: bool,
    /// A `CHANGE` transition the guest had sent when it turned before it finished: the turn
    /// plays in a later one, which is the one to wait for.
    after: Option<u32>,
    deadline_ns: u64,
    /// A turn alone waits, no view requested: the guest turning back drops it.
    turn: bool,
}

impl ViewFollow {
    pub fn shown(&self) -> Shown {
        self.shown
    }

    /// Whether a view is waiting for the guest.
    pub fn waiting(&self) -> bool {
        self.pending.is_some()
    }

    /// Readers are to see `view` once the guest lays out at `size` (unturned) and its transition
    /// is over, or from `deadline_ns` whatever it reports. The new [`Shown`] when that is now: the
    /// guest is already at `size` (folded again before the view moved; no transition comes), or
    /// the deadline is gone (`now_ns`).
    pub fn request(&mut self, view: View, size: (u32, u32), now_ns: u64, deadline_ns: u64) -> Option<Shown> {
        let rotation = self.pending.map_or(self.shown.rotation, |p| p.rotation);
        self.pending = Some(Pending {
            view,
            size,
            rotation,
            settling_until: None,
            change: None,
            finished: false,
            after: None,
            deadline_ns,
            turn: false,
        });
        if self.guest == Some(size) { self.settle() } else { self.tick(now_ns) }
    }

    /// Shows `view` now, whatever the guest lays out at (a device the guest isn't followed on).
    pub fn force(&mut self, view: View) -> Option<Shown> {
        self.pending = None;
        self.show(Shown { view, ..self.shown })
    }

    /// The guest reported (at `now_ns`) its display's turn and, when it said, the size it lays
    /// out at as turned (`mMaxBounds`). With no view waiting, the new [`Shown`] when the turn
    /// changed, unless the guest logs transitions: then the turn waits for its rotation's
    /// transition like a view (its frames held meanwhile). With a view waiting, nothing: the turn
    /// is kept for the view, and the guest's size at the view's starts its transition. A waiting
    /// turn the guest undoes before its transition ends stops waiting at once.
    pub fn guest(&mut self, rotation: Rotation, bounds: Option<(u32, u32)>, now_ns: u64) -> Option<Shown> {
        if let Some(b) = bounds {
            self.guest = Some(rotation.turned(b));
        }
        match &mut self.pending {
            Some(p) if p.turn && rotation == self.shown.rotation => {
                self.pending = None;
                None
            }
            // Turned once laid out at the view's size: the turn plays in a display change of
            // its own, after the one in flight (if that hasn't finished), so its frames are held
            // until that one finishes.
            // (Only a guest that logs transitions has one to wait for; any other keeps its
            // settling time and shows the view with this turn.)
            Some(p) if self.logs_transitions && p.settling_until.is_some() && rotation != p.rotation => {
                p.rotation = rotation;
                p.settling_until = Some(now_ns.saturating_add(SETTLE_NS));
                if !p.finished {
                    p.after = p.change.or(p.after);
                    p.change = None;
                }
                p.finished = false;
                None
            }
            Some(p) => {
                p.rotation = rotation;
                if self.guest == Some(p.size) && p.settling_until.is_none() {
                    p.settling_until = Some(now_ns.saturating_add(SETTLE_NS));
                }
                None
            }
            None if self.logs_transitions && rotation != self.shown.rotation => {
                let until = now_ns.saturating_add(SETTLE_NS);
                let size = self.guest.unwrap_or_default();
                self.pending = Some(Pending {
                    view: self.shown.view,
                    size,
                    rotation,
                    settling_until: Some(until),
                    change: None,
                    finished: false,
                    after: None,
                    deadline_ns: until,
                    turn: true,
                });
                None
            }
            None => self.show(Shown { rotation, ..self.shown }),
        }
    }

    /// The guest sent window transition `id` (`change`: a display change, not an app's): the
    /// first display change after it laid out at a waiting view's size (after the one in flight
    /// when it turned, [`ViewFollow::guest`]) is the one to wait for.
    pub fn transition_sent(&mut self, id: u32, change: bool) {
        self.logs_transitions = true;
        if let Some(p) = &mut self.pending
            && change
            && p.settling_until.is_some()
            && p.change.is_none()
            && p.after.is_none_or(|a| id > a)
        {
            p.change = Some(id);
        }
    }

    /// The guest finished window transition `id` (its line read at `now_ns`): when it is the
    /// display change a view waits for, the view goes out with the next frame or a tick
    /// ([`ViewFollow::due_ns`]): [`FINISH_GRACE_NS`] later for a fold made while turned, unless
    /// the guest turns meanwhile (then it waits for that turn's own transition); at once for a
    /// turn alone or a fold made unturned.
    pub fn transition_finished(&mut self, id: u32, now_ns: u64) {
        self.logs_transitions = true;
        let turned = self.shown.rotation != Rotation::Deg0;
        if let Some(p) = &mut self.pending
            && p.change == Some(id)
        {
            // Only a fold or unfold made while turned can be followed by a second display
            // change (the guest turning its new layout upright); a plain turn can't.
            let grace = if !p.turn && (turned || p.rotation != Rotation::Deg0) { FINISH_GRACE_NS } else { 0 };
            let until = now_ns.saturating_add(grace);
            p.settling_until = Some(p.settling_until.map_or(until, |t| t.min(until)));
            p.change = None;
            p.finished = true;
        }
    }

    /// What the guest's new frame (at `now_ns`) does while a view waits: held while the guest is
    /// mid-transition, and, on a guest that logs its transitions, from the request on (its log
    /// reaches emu after its frames, so a frame drawn before the guest's new size is read can
    /// already be its transition's).
    pub fn presented(&mut self, now_ns: u64) -> FrameStep {
        let Some(p) = self.pending else { return FrameStep::Count };
        if now_ns >= p.deadline_ns || p.settling_until.is_some_and(|t| now_ns >= t) {
            return self.settle().map_or(FrameStep::Count, FrameStep::Show);
        }
        if p.settling_until.is_some() || self.logs_transitions { FrameStep::Hold } else { FrameStep::Count }
    }

    /// When a waiting view or turn is to be shown whatever the guest does (its deadline, or its
    /// settling time when sooner): a screen that draws nothing more gets it from a
    /// [`ViewFollow::tick`] then. None: nothing waits.
    pub fn due_ns(&self) -> Option<u64> {
        self.pending.map(|p| p.settling_until.map_or(p.deadline_ns, |t| t.min(p.deadline_ns)))
    }

    /// A waiting view past its deadline, or its settling time (`now_ns`), is shown with the
    /// guest's latest turn, frame or no frame.
    pub fn tick(&mut self, now_ns: u64) -> Option<Shown> {
        match self.pending {
            Some(p) if now_ns >= p.deadline_ns || p.settling_until.is_some_and(|t| now_ns >= t) => self.settle(),
            _ => None,
        }
    }

    fn settle(&mut self) -> Option<Shown> {
        let p = self.pending.take()?;
        self.show(Shown { view: p.view, rotation: p.rotation })
    }

    fn show(&mut self, next: Shown) -> Option<Shown> {
        (next != self.shown).then(|| {
            self.shown = next;
            next
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn hinge(pairs: &[(String, String)]) -> Option<Hinge> {
        let map: HashMap<&str, &str> = pairs.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        Hinge::from_config(|k| map.get(k).map(|v| (*v).to_owned()))
    }

    fn kv(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs.iter().map(|(k, v)| ((*k).to_owned(), (*v).to_owned())).collect()
    }

    /// What `avdmanager create avd -d pixel_fold` wrote (SDK cmdline-tools, emulator 37.2.13).
    fn stock_pixel_fold() -> Vec<(String, String)> {
        kv(&[
            ("hw.device.name", "pixel_fold"),
            ("hw.displayRegion.0.1.height", "2092"),
            ("hw.displayRegion.0.1.width", "1080"),
            ("hw.displayRegion.0.1.xOffset", "0"),
            ("hw.displayRegion.0.1.yOffset", "0"),
            ("hw.sensor.hinge", "yes"),
            ("hw.sensor.hinge.areas", "1080-0-0-1840"),
            ("hw.sensor.hinge.count", "1"),
            ("hw.sensor.hinge.defaults", "180"),
            ("hw.sensor.hinge.fold_to_displayRegion.0.1_at_posture", "1"),
            ("hw.sensor.hinge.ranges", "0-180"),
            ("hw.sensor.hinge.sub_type", "1"),
            ("hw.sensor.hinge.type", "1"),
            ("hw.sensor.hinge_angles_posture_definitions", "0-30, 30-150, 150-180"),
            ("hw.sensor.posture_list", "1, 2, 3"),
        ])
    }

    #[test]
    fn the_rear_display_state_is_read_from_the_devices_list() {
        let fold = "Supported states: [\n  DeviceState{identifier=0, name='CLOSED', app_accessible=true},\n  \
                    DeviceState{identifier=4, name='REAR_DISPLAY_OUTER_DEFAULT'},\n  DeviceState{identifier=3, name='REAR_DISPLAY_STATE'},\n]\n";
        assert_eq!(rear_display_state(fold), Ok((3, "REAR_DISPLAY_STATE".into())));
        let phone = "Supported states: [\n  DeviceState{identifier=0, name='DEFAULT'},\n]\n";
        assert!(rear_display_state(phone).expect_err("phone").contains("it has DEFAULT"));
        assert!(rear_display_state("").expect_err("nothing").contains("it has none"));
    }

    #[test]
    fn the_pixel_fold_writes_what_avdmanager_writes() {
        let mut ours = pixel_fold().config();
        let mut stock = stock_pixel_fold();
        ours.sort();
        stock.sort();
        assert_eq!(ours, stock);
        assert_eq!(hinge(&stock_pixel_fold()), Some(pixel_fold().hinge), "and reads it back");
    }

    #[test]
    fn postures_follow_the_definitions() {
        let fold = pixel_fold().hinge;
        let at = |a| fold.posture_at(a);
        assert_eq!(
            (at(0.0), at(29.9), at(30.0), at(149.0), at(150.0), at(180.0)),
            (
                StockPosture::Closed,
                StockPosture::Closed,
                StockPosture::HalfOpen,
                StockPosture::HalfOpen,
                StockPosture::Open,
                StockPosture::Open
            )
        );
        assert_eq!(at(200.0), StockPosture::Unknown);
        assert_eq!(fold.angle_for(StockPosture::Closed), Some(0.0));
        assert_eq!(fold.angle_for(StockPosture::HalfOpen), Some(90.0));
        assert_eq!(fold.angle_for(StockPosture::Open), Some(180.0));
        assert_eq!(fold.angle_for(StockPosture::Flipped), None, "a fold-in can't flip");
        for p in fold.posture_list() {
            assert_eq!(fold.posture_at(fold.angle_for(p).expect("angle")), p);
        }
        let duo = dual_screen().hinge;
        assert_eq!(duo.posture_list().len(), 5);
        for p in duo.posture_list() {
            assert_eq!(duo.posture_at(duo.angle_for(p).expect("angle")), p, "{p:?}");
        }
        assert_eq!(duo.angle_for(StockPosture::Flipped), Some(360.0));
    }

    #[test]
    fn folding_shows_the_folded_region() {
        let fold = pixel_fold().hinge;
        assert!(fold.folded_at(0.0) && !fold.folded_at(90.0) && !fold.folded_at(180.0));
        // The outer screen is taller than the inner one: the guest lays out for all of it, drawn
        // scaled to the inner screen's height and centered.
        assert_eq!(fold.logical_size(0.0, (2208, 1840)), (1080, 2092));
        assert_eq!(fold.visible(0.0, (2208, 1840)), Rect { x: 629, y: 0, width: 949, height: 1840 });
        assert_eq!(fold.visible(180.0, (2208, 1840)), Rect { x: 0, y: 0, width: 2208, height: 1840 });
        assert_eq!(fold.logical_size(180.0, (2208, 1840)), (2208, 1840));
        let duo = dual_screen().hinge;
        assert!(duo.folded_at(360.0) && !duo.folded_at(0.0), "a dual-screen shows one side when flipped");
        assert_eq!(duo.visible(359.0, (2784, 1800)), Rect { x: 717, y: 0, width: 1350, height: 1800 });
        // Wider than the screen: letterboxed.
        assert_eq!(letterbox((200, 50), (100, 100)), Rect { x: 0, y: 37, width: 100, height: 25 });
        assert_eq!(letterbox((0, 0), (100, 100)), Rect { x: 0, y: 0, width: 100, height: 100 });
        let mut none = fold.clone();
        none.folded = None;
        assert!(!none.folded_at(0.0));
    }

    #[test]
    fn display_features_name_a_fold_or_a_hinge() {
        assert_eq!(pixel_fold().hinge.display_feature().as_deref(), Some("fold-[1080,0,1080,1840]"));
        assert_eq!(dual_screen().hinge.display_feature().as_deref(), Some("hinge-[1350,0,1434,1800]"));
    }

    #[test]
    fn missing_or_bad_keys_take_stocks_defaults() {
        assert_eq!(hinge(&kv(&[("hw.sensor.hinge", "no")])), None);
        let bare = hinge(&kv(&[("hw.sensor.hinge", "yes")])).expect("hinge");
        assert_eq!(
            (bare.range, bare.default, bare.fold_at, bare.folded, bare.area),
            ((0.0, 180.0), 180.0, StockPosture::Closed, None, None)
        );
        assert_eq!(bare.posture_list(), [StockPosture::Closed, StockPosture::HalfOpen, StockPosture::Open]);
        // What simee's earlier foldables wrote: no region, so nothing to fold the screen to.
        let old = hinge(&kv(&[
            ("hw.sensor.hinge", "yes"),
            ("hw.sensor.hinge.type", "0"),
            ("hw.sensor.hinge.defaults", "90"),
            ("hw.sensor.posture_list", "1,2,3"),
            ("hw.sensor.hinge_angles_posture_definitions", "0-30, 30-150, 150-180"),
            ("hw.displayRegion.0.1.xOffset", "-1"),
            ("hw.displayRegion.0.1.width", "0"),
        ]))
        .expect("hinge");
        assert_eq!((old.default, old.vertical, old.folded), (90.0, false, None));
        let bad = hinge(&kv(&[
            ("hw.sensor.hinge", "yes"),
            ("hw.sensor.posture_list", "1, 2"),
            ("hw.sensor.hinge_angles_posture_definitions", "0-30"),
        ]));
        assert_eq!(bad.expect("hinge").postures.len(), 3, "mismatched lists fall back");
    }

    #[test]
    fn fold_status_parses() {
        let lines: Vec<String> =
            ["angle: 0", "posture: closed (1)", "folded: true", "visible: 949x1840+629+0", "size: 1080x2092", "postures: 1,2,3"]
                .map(String::from)
                .to_vec();
        let s = FoldState::parse(&lines).expect("state");
        assert_eq!((s.angle, s.posture, s.folded, s.width, s.height), (0.0, StockPosture::Closed, true, 1080, 2092));
        assert_eq!(s.visible, Rect { x: 629, y: 0, width: 949, height: 1840 });
        assert_eq!(s.postures.len(), 3);
        assert_eq!(FoldState::parse(&[]), None, "an emulator that doesn't report it");
        assert_eq!(FoldState::parse(&lines[..4]), None);
        assert_eq!(s.view, None, "an emu from before `view` says nothing about it");
        assert!(!s.waiting(), "so nothing is waited for");
        for (word, view, waiting) in
            [("waiting", Some(ViewState::Waiting), true), ("shown", Some(ViewState::Shown), false), ("odd", None, false)]
        {
            let mut with = lines.clone();
            with.push(format!("view: {word}"));
            let s = FoldState::parse(&with).expect("state");
            assert_eq!((s.view, s.waiting()), (view, waiting), "{word}");
        }
        assert_eq!(ViewState::parse(ViewState::Waiting.name()), Some(ViewState::Waiting));
        assert_eq!(ViewState::parse(ViewState::Shown.name()), Some(ViewState::Shown));
    }

    #[test]
    fn folded_points_map_between_the_guests_layout_and_the_frames() {
        let lines: Vec<String> =
            ["angle: 0", "posture: closed (1)", "folded: true", "visible: 949x1840+629+0", "size: 1080x2092", "postures: 1,2,3"]
                .map(String::from)
                .to_vec();
        let folded = FoldState::parse(&lines).expect("state");
        // The outer screen's bottom-right corner in uiautomator's bounds is the frame's.
        assert_eq!(folded.guest_to_view((1080.0, 2092.0)), (949.0, 1840.0));
        let (x, y) = folded.guest_to_view((1000.0, 2000.0));
        assert!((x - 878.7).abs() < 0.1 && (y - 1759.1).abs() < 0.1, "({x}, {y})");
        let (gx, gy) = folded.view_to_guest((x, y));
        assert!((gx - 1000.0).abs() < 1e-9 && (gy - 2000.0).abs() < 1e-9, "round trip: ({gx}, {gy})");
        // Unfolded, the guest lays out for the whole screen it shows: points don't move.
        let open = FoldState {
            folded: false,
            visible: Rect { x: 0, y: 0, width: 2208, height: 1840 },
            width: 2208,
            height: 1840,
            ..folded.clone()
        };
        assert_eq!((open.guest_to_view((1000.0, 2000.0)), open.view_to_guest((7.5, 9.0))), ((1000.0, 2000.0), (7.5, 9.0)));
        // Turned, the guest's turned layout maps onto the turned frames: corner to corner.
        for r in Rotation::ALL {
            let (gw, gh) = r.turned((1080, 2092));
            let (vw, vh) = r.turned((949, 1840));
            assert_eq!(folded.guest_to_turned_view((f64::from(gw), f64::from(gh)), r), (f64::from(vw), f64::from(vh)), "{r:?}");
        }
        assert_eq!(folded.guest_to_turned_view((1000.0, 2000.0), Rotation::Deg0), folded.guest_to_view((1000.0, 2000.0)));
        let (x, y) = folded.guest_to_turned_view((2000.0, 1000.0), Rotation::Deg90);
        assert!((x - 1759.1).abs() < 0.1 && (y - 878.7).abs() < 0.1, "({x}, {y})");
    }

    #[test]
    fn postures_parse_by_name_and_stock_id() {
        assert_eq!(StockPosture::parse("1"), Some(StockPosture::Closed));
        assert_eq!(StockPosture::parse("5"), Some(StockPosture::Tent));
        assert_eq!(StockPosture::parse("0"), None);
        assert_eq!(StockPosture::parse("half-opened"), Some(StockPosture::HalfOpen));
        assert_eq!(StockPosture::parse("Flipped"), Some(StockPosture::Flipped));
        assert_eq!(StockPosture::parse("ajar"), None);
        assert_eq!(serde_json::to_value(StockPosture::HalfOpen).expect("json"), "half-open");
        assert_eq!(device("duo").map(|d| d.id), Some("surface_duo"));
        assert_eq!(device("pixel-fold").map(|d| d.lcd), Some((2208, 1840, 420)));
        assert_eq!(device("pixel_9"), None);
    }

    const FOLDED: View = Some((629, 0, 949, 1840));

    #[test]
    fn a_fold_waits_for_the_guests_layout_and_its_transition() {
        let mut f = ViewFollow::default();
        // The guest's first report: unfolded, natural orientation.
        assert_eq!(f.guest(Rotation::Deg0, Some((2208, 1840)), 0), None, "nothing changed");
        assert_eq!(f.request(FOLDED, (1080, 2092), 0, 3_000_000_000), None, "the guest is still unfolded");
        assert_eq!(f.presented(10), FrameStep::Count, "its frames are still the unfolded layout, in the old view");
        assert_eq!(f.shown(), Shown::default(), "readers keep the whole panel");
        // The hinge alone re-lays out the guest at full size first (a Pixel Fold image).
        assert_eq!(f.guest(Rotation::Deg0, Some((2208, 1840)), 20), None);
        assert_eq!(f.presented(30), FrameStep::Count);
        // Laid out folded: its transition's frames (the old layout, cut) are held...
        assert_eq!(f.guest(Rotation::Deg0, Some((1080, 2092)), 40), None);
        assert_eq!(f.presented(50), FrameStep::Hold);
        assert_eq!(f.presented(60), FrameStep::Hold);
        assert_eq!(f.shown(), Shown::default());
        // ...an app's transition ending meanwhile (the hinge's, sent before) is not its own...
        f.transition_sent(14, false);
        assert_eq!(finished(&mut f, 13, 52), None);
        assert_eq!(finished(&mut f, 14, 53), None);
        assert_eq!(f.presented(55), FrameStep::Hold);
        // ...until its display change finishes: the view then (an unturned fold has no grace),
        // and the frames after it counted.
        f.transition_sent(15, true);
        assert_eq!(finished(&mut f, 15, 60), Some(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
        assert!(!f.waiting());
        let t = 70 + FINISH_GRACE_NS;
        assert_eq!(f.presented(t), FrameStep::Count);
        f.transition_sent(16, true);
        assert_eq!(finished(&mut f, 16, t), None, "no view waits");
        // Unfolding: the folded view stays until the guest is back at the panel's size, and
        // this guest's frames (it logs transitions) are held meanwhile.
        let t = t + FINISH_GRACE_NS;
        assert_eq!(f.request(None, (2208, 1840), t, t + 3_000_000_000), None);
        assert_eq!(f.presented(t + 10), FrameStep::Hold);
        f.transition_sent(17, true);
        assert_eq!(finished(&mut f, 17, t + 20), None, "a display change before the guest's new size is not its own");
        assert_eq!(f.shown().view, FOLDED, "not the folded layout as a strip on the whole panel");
        f.guest(Rotation::Deg0, Some((2208, 1840)), t + 30);
        assert_eq!(f.presented(t + 40), FrameStep::Hold);
        f.transition_sent(18, true);
        assert_eq!(finished(&mut f, 18, t + 50), Some(Shown::default()));
    }

    #[test]
    fn a_turn_the_fold_brings_goes_out_with_its_view() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg0, Some((2784, 1800)), 0);
        f.request(FOLDED, (1350, 1800), 0, 3_000_000_000);
        // The guest's rotation line comes before its new configuration: kept, not shown with
        // the whole panel.
        assert_eq!(f.guest(Rotation::Deg90, None, 10), None);
        assert_eq!(f.presented(20), FrameStep::Count);
        assert_eq!(f.shown(), Shown::default());
        // Its configuration reports the folded size turned: both with the transition's end.
        assert_eq!(f.guest(Rotation::Deg90, Some((1800, 1350)), 30), None);
        f.transition_sent(3, true);
        assert_eq!(finished(&mut f, 3, 35), Some(Shown { view: FOLDED, rotation: Rotation::Deg90 }));
        // Turned again while folded: the turn waits for its own transition, in the same view.
        let t = 40 + FINISH_GRACE_NS;
        assert_eq!(f.guest(Rotation::Deg0, Some((1350, 1800)), t), None);
        f.transition_sent(4, true);
        assert_eq!(finished(&mut f, 4, t + 10), Some(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
    }

    /// A guest that logs its transitions (API 34 and later) re-projects its display only when its
    /// rotation's `CHANGE` transition starts, about 200 ms after it logs the turn, and then plays
    /// its rotation animation. Measured on a Pixel Fold (API 36, emu): the two frames after the
    /// turn went out were the old projection, drawn upside down by the new turn, then the
    /// animation spun. So its frames are held from the turn until that transition finishes, and
    /// the turn goes out with the first frame of the new layout (#3056).
    #[test]
    fn a_turn_waits_for_its_rotation_transition() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg0, Some((2208, 1840)), 0);
        // An app's transition: this guest logs them.
        f.transition_sent(1, false);
        assert_eq!(finished(&mut f, 1, 5), None);
        assert_eq!(f.guest(Rotation::Deg270, None, 10), None, "not before the guest draws it");
        assert_eq!(f.presented(20), FrameStep::Hold, "the old projection, held");
        assert_eq!(f.guest(Rotation::Deg270, Some((1840, 2208)), 25), None, "its configuration line");
        assert_eq!(f.shown(), Shown::default());
        f.transition_sent(2, true);
        assert_eq!(f.presented(30), FrameStep::Hold, "the rotation animation, held");
        f.transition_finished(2, 35);
        assert_eq!(f.presented(35), FrameStep::Show(Shown { view: None, rotation: Rotation::Deg270 }), "no grace: no turn can follow it");
        assert_eq!(f.presented(40 + FINISH_GRACE_NS), FrameStep::Count);
        // No transition comes (keyguard in front, a dropped line): at most SETTLE_NS.
        assert_eq!(f.guest(Rotation::Deg0, None, 100), None);
        assert_eq!(f.presented(100 + SETTLE_NS - 1), FrameStep::Hold);
        assert_eq!(f.presented(100 + SETTLE_NS), FrameStep::Show(Shown { view: None, rotation: Rotation::Deg0 }));
        // A turn and its undo before the transition: nothing new to show, and nothing held.
        f.guest(Rotation::Deg90, None, 200 + SETTLE_NS);
        assert_eq!(f.due_ns(), Some(200 + 2 * SETTLE_NS), "the cap, for a tick");
        assert_eq!(f.guest(Rotation::Deg0, None, 210 + SETTLE_NS), None);
        assert!(!f.waiting(), "released at once");
        assert_eq!((f.presented(220 + SETTLE_NS), f.due_ns()), (FrameStep::Count, None));
        f.transition_sent(3, true);
        assert_eq!(finished(&mut f, 3, 230 + SETTLE_NS), None);
        assert!(!f.waiting());
        // A fold's view still waits when the guest turns back: only a turn alone is dropped.
        f.request(FOLDED, (1080, 2092), 300 + SETTLE_NS, 300 + 4 * SETTLE_NS);
        f.guest(Rotation::Deg90, None, 310 + SETTLE_NS);
        f.guest(Rotation::Deg0, None, 320 + SETTLE_NS);
        assert!(f.waiting());
    }

    #[test]
    fn a_guest_that_never_says_gets_the_view_at_a_deadline() {
        let mut f = ViewFollow::default();
        // No size reported: the request's deadline, with the next frame or a tick.
        assert_eq!(f.request(FOLDED, (1080, 2092), 0, 3_000), None);
        assert_eq!((f.tick(2_999), f.presented(2_999)), (None, FrameStep::Count));
        assert_eq!(f.tick(3_000), Some(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
        assert_eq!(f.tick(9_000), None, "once");
        f.request(None, (2208, 1840), 10_000, 13_000);
        assert_eq!(f.presented(13_001), FrameStep::Show(Shown::default()));
        // A size reported but no transition (before API 34): held for SETTLE_NS at most.
        f.request(FOLDED, (1080, 2092), 20_000, 20_000 + 3 * SETTLE_NS);
        f.guest(Rotation::Deg0, Some((1080, 2092)), 20_000);
        assert_eq!(f.presented(20_000 + SETTLE_NS - 1), FrameStep::Hold);
        assert_eq!(f.presented(20_000 + SETTLE_NS), FrameStep::Show(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
        // A deadline already gone (no guest to follow) shows it at once.
        assert_eq!(f.request(None, (2208, 1840), 30_000, 30_000), Some(Shown::default()));
        // A guest already at the size (folded again before it moved): at once, no transition.
        assert_eq!(f.request(FOLDED, (1080, 2092), 40_000, 43_000), Some(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
        f.request(None, (2208, 1840), 50_000, 53_000);
        assert_eq!(f.force(FOLDED), None, "still the folded view");
        assert!(!f.waiting());
    }

    /// The guest's transition `id` finished, as its log line reached emu at `now_ns`.
    fn finish(f: &mut ViewFollow, id: u32, now_ns: u64) {
        f.transition_finished(id, now_ns);
    }

    /// [`finish`], then what a tick shows once [`FINISH_GRACE_NS`] has passed with no turn (a
    /// grace only a fold or unfold made while turned has).
    fn finished(f: &mut ViewFollow, id: u32, now_ns: u64) -> Option<Shown> {
        finish(f, id, now_ns);
        f.tick(now_ns + FINISH_GRACE_NS)
    }

    /// The guest's log reaches emu after its frames do: unfolding while turned (a Pixel Fold,
    /// API 36, emu, 2026-12-11), the frame before emu read the guest's new size was its rotation
    /// animation, sent in the folded view. On a guest that logs its transitions every frame from
    /// the request on is held, and readers keep the last frame drawn for the old view (#3056).
    #[test]
    fn a_folds_frames_are_held_from_the_request_on_a_guest_that_logs_transitions() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg0, Some((2208, 1840)), 0);
        f.transition_sent(1, false);
        finish(&mut f, 1, 0);
        assert_eq!(f.request(FOLDED, (1080, 2092), 10, 10 + 3 * SETTLE_NS), None);
        assert_eq!(f.presented(20), FrameStep::Hold, "drawn before emu read the guest's new size");
        f.guest(Rotation::Deg0, Some((1080, 2092)), 30);
        f.transition_sent(2, true);
        assert_eq!(f.presented(40), FrameStep::Hold);
        finish(&mut f, 2, 50);
        assert_eq!(f.shown(), Shown::default(), "not until a frame or a tick");
        assert_eq!(f.presented(50), FrameStep::Show(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
        // A size that never comes: held to the request's deadline, then shown.
        f.request(None, (2208, 1840), 100, 200);
        assert_eq!(f.presented(199), FrameStep::Hold);
        assert_eq!(f.presented(200), FrameStep::Show(Shown::default()));
    }

    /// Folding while turned, the guest first lays out the folded screen at the old turn, and
    /// only when that display change finishes turns it upright (a keyguard that won't turn),
    /// with a second `CHANGE` transition. Its rotation line and the first change's end share a
    /// millisecond, so they reach emu in either order. Measured on a Pixel Fold (API 36, emu,
    /// 2026-12-11): one fold sent the folded screen sideways for 350 ms, the next sent it upright
    /// at once but with the guest's frames still drawn sideways, then its rotation animation.
    /// Either way the view goes out once, with the final turn, after the second change (#3056).
    #[test]
    fn a_turn_the_guest_makes_once_folded_goes_out_with_the_view() {
        let folded_sideways = Shown { view: FOLDED, rotation: Rotation::Deg90 };
        for line_first in [true, false] {
            let mut f = ViewFollow::default();
            assert!(f.guest(Rotation::Deg90, Some((1840, 2208)), 0).is_some(), "unfolded, turned");
            f.transition_sent(1, false);
            finish(&mut f, 1, 0);
            f.request(FOLDED, (1080, 2092), 10, 10 + 3 * SETTLE_NS);
            f.guest(Rotation::Deg90, Some((2092, 1080)), 20);
            f.transition_sent(48, true);
            if line_first {
                f.guest(Rotation::Deg0, None, 30);
                finish(&mut f, 48, 30);
            } else {
                finish(&mut f, 48, 30);
                f.guest(Rotation::Deg0, None, 31);
            }
            assert_ne!(f.shown(), folded_sideways, "line first: {line_first}");
            assert_eq!(f.presented(30 + FINISH_GRACE_NS), FrameStep::Hold, "the guest turning, held; line first: {line_first}");
            assert_eq!(f.shown(), Shown { view: None, rotation: Rotation::Deg90 }, "line first: {line_first}");
            f.guest(Rotation::Deg0, Some((1080, 2092)), 40);
            f.transition_sent(49, true);
            assert_eq!(f.presented(50), FrameStep::Hold, "its rotation animation; line first: {line_first}");
            finish(&mut f, 49, 60);
            assert_eq!(
                f.presented(60 + FINISH_GRACE_NS),
                FrameStep::Show(Shown { view: FOLDED, rotation: Rotation::Deg0 }),
                "line first: {line_first}"
            );
        }
    }

    /// A plain rotate has no second display change after its own: its view goes out at the
    /// transition's end, with no grace (#3184).
    #[test]
    fn a_plain_rotate_has_no_grace() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg0, Some((2208, 1840)), 0);
        f.transition_sent(1, false);
        f.transition_finished(1, 5);
        f.guest(Rotation::Deg90, None, 10);
        f.transition_sent(2, true);
        f.transition_finished(2, 100);
        assert_eq!(f.due_ns(), Some(100), "due at the transition's end");
        assert_eq!(f.tick(100), Some(Shown { view: None, rotation: Rotation::Deg90 }));
    }

    /// A fold made while turned keeps the grace; one made unturned has none.
    #[test]
    fn only_a_fold_made_while_turned_keeps_the_grace() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg90, Some((1840, 2208)), 0);
        f.transition_sent(1, false);
        f.request(FOLDED, (1080, 2092), 10, 10 + 3 * SETTLE_NS);
        f.guest(Rotation::Deg90, Some((2092, 1080)), 20);
        f.transition_sent(2, true);
        f.transition_finished(2, 30);
        assert_eq!(f.tick(30 + FINISH_GRACE_NS - 1), None, "a turn may follow it");
        assert_eq!(f.tick(30 + FINISH_GRACE_NS), Some(Shown { view: FOLDED, rotation: Rotation::Deg90 }));
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg0, Some((2208, 1840)), 0);
        f.request(FOLDED, (1080, 2092), 10, 10 + 3 * SETTLE_NS);
        f.guest(Rotation::Deg0, Some((1080, 2092)), 20);
        f.transition_sent(2, true);
        f.transition_finished(2, 30);
        assert_eq!(f.tick(30), Some(Shown { view: FOLDED, rotation: Rotation::Deg0 }), "unturned: at once");
    }

    /// A guest that logs no transitions (before API 34) has no turn's transition to wait for:
    /// a turn made once laid out keeps the old settling time, not a new SETTLE_NS (#3184).
    #[test]
    fn a_guest_that_logs_nothing_is_not_held_longer_for_a_turn() {
        let mut f = ViewFollow::default();
        f.guest(Rotation::Deg90, Some((1840, 2208)), 0);
        f.request(FOLDED, (1080, 2092), 10, 10 + 3 * SETTLE_NS);
        f.guest(Rotation::Deg90, Some((2092, 1080)), 20);
        f.guest(Rotation::Deg0, None, 500_000_000);
        assert_eq!(f.due_ns(), Some(20 + SETTLE_NS), "settling time kept");
        assert_eq!(f.presented(20 + SETTLE_NS), FrameStep::Show(Shown { view: FOLDED, rotation: Rotation::Deg0 }));
    }

    #[test]
    fn without_a_waiting_view_turns_go_out_as_reported() {
        let mut f = ViewFollow::default();
        assert_eq!(f.guest(Rotation::Deg270, None, 0), Some(Shown { view: None, rotation: Rotation::Deg270 }));
        assert_eq!(f.guest(Rotation::Deg270, Some((1840, 2208)), 0), None, "the same turn");
        f.transition_sent(1, true);
        assert_eq!((f.presented(5), finished(&mut f, 1, 5)), (FrameStep::Count, None));
    }
}
