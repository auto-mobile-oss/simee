//! `wear` (#2523): a Wear OS watch's ambient mode and its surfaces (tile, complication, watch
//! face). Pure: the requests, the guest commands they become and what the guest's answers mean;
//! `sim-api` runs the commands over adb.
//!
//! Ambient is the power key pair Android's always-on guide uses (`KEYCODE_SLEEP` enters it with
//! the always-on display on, `KEYCODE_WAKEUP` leaves it), read back from `dumpsys power`'s
//! wakefulness (Wear shows no ambient state of its own, so `Dozing` is the reading). Surfaces are
//! the Wear OS system's `DEBUG_SURFACE` broadcast (`operation=add-tile|remove-tile|show-tile|
//! set-watchface|unset-watchface|set-complication|unset-complication`); its `result=` code is 1 for success, 0 when no receiver answered (an image
//! too old, or without the debug receiver) and above 1 for an error it names in `data=`.

use serde_json::{Value, json};

use crate::wear::package_name;

const SURFACE: &str = "am broadcast -a com.google.android.wearable.app.DEBUG_SURFACE";
const SYSUI: &str = "am broadcast -a com.google.android.wearable.app.DEBUG_SYSUI";

/// The ambient state asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ambient {
    On,
    Off,
}

impl Ambient {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "on" => Ok(Self::On),
            "off" => Ok(Self::Off),
            other => Err(format!("`ambient` is `on` or `off`, not `{other}`")),
        }
    }

    /// The key event that gets there.
    pub fn command(self) -> &'static str {
        match self {
            Self::On => "input keyevent KEYCODE_SLEEP",
            Self::Off => "input keyevent KEYCODE_WAKEUP",
        }
    }

    /// Whether `dumpsys power`'s wakefulness is the one this state means: `Dozing` is ambient,
    /// `Awake` is interactive.
    pub fn reached(self, wakefulness: Option<&str>) -> bool {
        match (self, wakefulness) {
            (Self::On, Some(w)) => w == "Dozing",
            (Self::Off, Some(w)) => w == "Awake",
            _ => false,
        }
    }
}

/// `mWakefulness=` in `dumpsys power`.
pub fn wakefulness(dump: &str) -> Option<&str> {
    dump.lines().find_map(|l| l.trim().strip_prefix("mWakefulness=")).map(str::trim).filter(|w| !w.is_empty())
}

/// What `wear` does to a surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Surface {
    /// Adds the tile (`component`) to the carousel and shows it.
    Tile { component: String },
    /// Makes `face` the watch face: a `pkg/cls` component (classic) or a bare package (Watch Face Format).
    WatchFace { face: Face },
    /// Puts the provider `component` in `slot` of the face (the current one when `face` is `None`).
    Complication { component: String, face: Option<Face>, slot: u32, kind: u32 },
    /// Takes the tile out of the carousel.
    RemoveTile { component: String },
    /// Goes back to the face there was before a `WatchFace`.
    RemoveWatchFace,
    /// Empties `slot` of `face`. The watch wants the provider that is in it.
    RemoveComplication { component: String, face: Face, slot: u32 },
}

/// Which kind of surface a call names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tile,
    Complication,
    WatchFace,
}

/// What a call does with surfaces, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    Change(Surface),
    /// Shows the tile at this place in the carousel.
    ShowTile(u32),
    /// A complication to take off whose provider or face the watch must be asked for.
    Empty {
        component: Option<String>,
        face: Option<Face>,
        slot: u32,
    },
    /// Lists the providers, or the faces.
    List(Kind),
}

/// `pkg/.Name` with the class written out, as the watch's own state has it.
pub fn component_name(s: &str) -> String {
    match s.split_once("/.") {
        Some((pkg, cls)) => format!("{pkg}/{pkg}.{cls}"),
        None => s.to_owned(),
    }
}

/// A watch face as the broadcast names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Face {
    Component(String),
    Package(String),
}

/// `pkg/cls` if it is a component name: a package, a slash and a class (`.Name` shorthand or a
/// dotted class name, with `$` for a nested one). Nothing else reaches the guest's shell.
pub fn component(s: &str) -> Result<&str, String> {
    let bad = || format!("`{s}` isn't a component (like com.example.wear/.TileService)");
    let (pkg, cls) = s.split_once('/').ok_or_else(bad)?;
    package_name(pkg).map_err(|_| bad())?;
    let ok = !cls.is_empty()
        && cls.starts_with(|c: char| c == '.' || c.is_ascii_alphabetic())
        && cls.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '$'));
    if ok { Ok(s) } else { Err(bad()) }
}

/// A watch face id: a component, or a bare package for a Watch Face Format face.
fn face(s: &str) -> Result<Face, String> {
    if s.contains('/') { component(s).map(|c| Face::Component(c.to_owned())) } else { package_name(s).map(|p| Face::Package(p.to_owned())) }
}

/// The complication types by name and the AndroidX type each is (`TYPE_SHORT_TEXT` is 3).
const TYPES: &[(&str, u32)] =
    &[("short_text", 3), ("long_text", 4), ("ranged_value", 5), ("icon", 6), ("small_image", 7), ("large_image", 8)];

/// One `wear` call, checked. With neither field set it only reads the power state.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub ambient: Option<Ambient>,
    pub surface: Option<Act>,
}

impl Request {
    /// Reads `ambient`, `surface`, `action`, `id`, `index`, `watch_face`, `slot` and `type` (a name from `TYPES` or its number, as text or a number).
    pub fn parse(p: &Value) -> Result<Self, String> {
        let text = |k: &str| p.get(k).filter(|v| !v.is_null());
        let ambient =
            text("ambient").map(|v| v.as_str().ok_or("`ambient` is `on` or `off`".to_owned()).and_then(Ambient::parse)).transpose()?;
        let id = text("id").map(|v| v.as_str().ok_or("`id` is a string".to_owned())).transpose()?;
        let number = |k: &str| {
            let read = |v: &Value| v.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or_else(|| format!("`{k}` is a number, not {v}"));
            text(k).map(read).transpose()
        };
        let (index, slot) = (number("index")?, number("slot")?);
        let face_given = text("watch_face").map(|v| face(v.as_str().unwrap_or_default())).transpose()?;
        let action = match text("action").map(|v| v.as_str().unwrap_or_default()) {
            None => "set",
            Some(a @ ("set" | "remove" | "list")) => a,
            Some(other) => return Err(format!("`action` is set, remove or list, not `{other}`")),
        };
        let Some(kind) = text("surface") else {
            if id.is_some() || index.is_some() || text("action").is_some() {
                return Err("say which `surface` (tile|complication|watch_face) `id`, `index` or `action` is about".to_owned());
            }
            return Ok(Self { ambient, surface: None });
        };
        let kind = match kind.as_str().unwrap_or_default() {
            "tile" => Kind::Tile,
            "complication" => Kind::Complication,
            "watch_face" => Kind::WatchFace,
            other => return Err(format!("`surface` is tile, complication or watch_face, not `{other}`")),
        };
        if index.is_some() && (kind, action) != (Kind::Tile, "set") {
            return Err("`index` shows the tile at that place: it goes with `surface` tile alone".to_owned());
        }
        let provider = || id.map(|i| component(i).map(str::to_owned)).transpose();
        let act = match (action, kind) {
            ("list", _) if id.is_some() => return Err("`action` list takes no `id`: it lists them all".to_owned()),
            ("list", kind) => Act::List(kind),
            ("remove", Kind::Tile) => {
                Act::Change(Surface::RemoveTile { component: provider()?.ok_or("a tile needs `id`, its component (pkg/cls)")? })
            }
            ("remove", Kind::WatchFace) if id.is_some() => {
                return Err("`action` remove on watch_face takes no `id`: it goes back to the face before the one that was set".to_owned());
            }
            ("remove", Kind::WatchFace) => Act::Change(Surface::RemoveWatchFace),
            ("remove", Kind::Complication) => {
                Act::Empty { component: provider()?, face: face_given, slot: slot.ok_or("a complication needs `slot` (a number)")? }
            }
            (_, Kind::Tile) => match (provider()?, index) {
                (Some(component), None) => Act::Change(Surface::Tile { component }),
                (None, Some(index)) => Act::ShowTile(index),
                (Some(_), Some(_)) => return Err("give a tile's `id` or its `index`, not both".to_owned()),
                (None, None) => return Err("a tile needs `id`, its component (pkg/cls), or its `index`".to_owned()),
            },
            (_, Kind::WatchFace) => {
                Act::Change(Surface::WatchFace { face: face(id.ok_or("a watch face needs `id`, its component (pkg/cls) or package")?)? })
            }
            (_, Kind::Complication) => {
                let component = provider()?.ok_or("a complication needs `id`, its provider component (pkg/cls)")?;
                let slot = slot.ok_or("a complication needs `slot` (a number)")?;
                let names = || TYPES.iter().map(|(n, _)| *n).collect::<Vec<_>>().join(", ");
                let kind = match text("type") {
                    Some(Value::Number(n)) => n.as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("`type` is a name or a number")?,
                    Some(Value::String(s)) => TYPES
                        .iter()
                        .find(|(n, _)| *n == s)
                        .map(|(_, k)| *k)
                        .or_else(|| s.parse().ok())
                        .ok_or_else(|| format!("`type` is one of {} or a number, not `{s}`", names()))?,
                    _ => return Err(format!("a complication needs `type` ({})", names())),
                };
                Act::Change(Surface::Complication { component, face: face_given, slot, kind })
            }
        };
        let surface = Some(act);
        Ok(Self { ambient, surface })
    }
}

fn face_args(f: &Face, component_flag: &str) -> String {
    match f {
        Face::Component(c) => format!(" --ecn {component_flag} '{c}'"),
        Face::Package(p) => format!(" --es watchFaceId '{p}'"),
    }
}

impl Surface {
    /// The broadcast that changes the surface. Components and faces are single-quoted: the guest's
    /// shell would take a nested class's `$Inner` for a variable. They can't hold a `'`.
    pub fn command(&self) -> String {
        match self {
            Self::Tile { component } => format!("{SURFACE} --es operation add-tile --ecn component '{component}'"),
            Self::WatchFace { face } => format!("{SURFACE} --es operation set-watchface{}", face_args(face, "component")),
            Self::Complication { component, face, slot, kind } => format!(
                "{SURFACE} --es operation set-complication --ecn component '{component}'{} --ei slot {slot} --ei type {kind}",
                face.as_ref().map(|f| face_args(f, "watchface")).unwrap_or_default()
            ),
            Self::RemoveTile { component } => format!("{SURFACE} --es operation remove-tile --ecn component '{component}'"),
            Self::RemoveWatchFace => format!("{SURFACE} --es operation unset-watchface"),
            Self::RemoveComplication { component, face, slot } => format!(
                "{SURFACE} --es operation unset-complication --ecn component '{component}'{} --ei slot {slot}",
                face_args(face, "watchface")
            ),
        }
    }
}

/// `show-tile`'s broadcast for the carousel index `add-tile` answered.
pub fn show_tile_command(index: u32) -> String {
    format!("{SYSUI} --es operation show-tile --ei index {index}")
}

/// What a `DEBUG_SURFACE` broadcast answered: `Broadcast completed: result=1, data="Index=[0]"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub result: u32,
    pub data: Option<String>,
}

impl Answer {
    pub fn parse(out: &str) -> Option<Self> {
        let rest = &out[out.find("result=")? + "result=".len()..];
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        let result = digits.parse().ok()?;
        let data = rest.split_once("data=\"").and_then(|(_, d)| d.split_once('"')).map(|(d, _)| d.to_owned());
        Some(Self { result, data })
    }

    /// The answer when it is a success, else why not.
    pub fn check(out: &str, what: &str) -> Result<Self, String> {
        match Self::parse(out) {
            Some(a) if a.result == 1 => Ok(a),
            Some(a) if a.result == 0 => Err(format!(
                "{what}: no receiver answered the DEBUG_SURFACE broadcast (result=0): this Wear OS image is too old or isn't a Wear OS device"
            )),
            Some(a) => {
                Err(format!("{what}: the watch refused it (result={}{})", a.result, a.data.map(|d| format!(", {d}")).unwrap_or_default()))
            }
            None => Err(format!("{what}: the broadcast printed no result: {}", out.trim())),
        }
    }

    /// The carousel index in `Index=[n]`.
    pub fn index(&self) -> Option<u32> {
        let d = self.data.as_deref()?;
        d.split_once("Index=[")?.1.split(']').next()?.trim().parse().ok()
    }
}

/// The `wear` result's shape for what ran.
pub fn result(ambient: Option<Ambient>, wakefulness: Option<&str>, surface: Option<Value>) -> Value {
    let requested = ambient.map(|a| if a == Ambient::On { "on" } else { "off" });
    let mut out =
        json!({"ambient": {"requested": requested, "wakefulness": wakefulness, "reached": ambient.map(|a| a.reached(wakefulness))}});
    if let Some(s) = surface {
        out["surface"] = s;
    }
    out
}

pub mod faces;
pub mod providers;

#[cfg(test)]
mod tests;
