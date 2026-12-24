//! The watch faces and complications a watch shows now, from `dumpsys wear_service` (measured on the
//! API 37 image): what a `wear` change is checked against, since the debug broadcast answers success
//! for a request the watch then ignores. Pure; `sim-api` runs the dump over adb.

use std::sync::LazyLock;

use regex::Regex;
use serde::Serialize;

use super::{Face, Surface, component_name};

pub const DUMP: &str = "dumpsys wear_service";

/// One complication slot of a face.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Slot {
    pub slot: u32,
    /// The AndroidX complication type (3 is `short_text`).
    #[serde(rename = "type")]
    pub kind: i64,
    /// The provider, `pkg/cls`; none for an empty slot.
    pub provider: Option<String>,
}

/// A face the wearer can choose, with its slots.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Favorite {
    pub favorite_id: u64,
    pub package: String,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Active {
    pub package: String,
    pub favorite_id: Option<u64>,
    /// The system's fallback face, which has no slots.
    pub fallback: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Faces {
    pub active: Active,
    pub favorites: Vec<Favorite>,
}

fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a fixed pattern")
}

/// The lines under `Wear Service API: <name>`.
fn section<'a>(dump: &'a str, name: &str) -> Vec<&'a str> {
    let mut on = false;
    let mut out = Vec::new();
    for line in dump.lines() {
        if let Some(api) = line.strip_prefix("Wear Service API: ") {
            on = api.trim() == name;
        } else if on {
            out.push(line);
        }
    }
    out
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The faces in a dump, or `None` when it names no active one. The active favorite's slots are the
/// live ones where the dump has them; the others' are as stored.
pub fn parse(dump: &str) -> Option<Faces> {
    static ACTIVE: LazyLock<Regex> = LazyLock::new(|| re(r"^activeWatchFaceComponent=WatchFaceId\[([^,\]]+),"));
    static ROW: LazyLock<Regex> = LazyLock::new(|| re(r"^\s+id=(\d+) packageName=(\S+)"));
    static INFO: LazyLock<Regex> = LazyLock::new(|| {
        re(r"ComplicationInfo\{mWatchFaceSlotId=(\d+), mProviderComponent=(?:null|ComponentInfo\{([^}]*)\}), mDataType=(-?\d+)")
    });
    static LIVE_ID: LazyLock<Regex> = LazyLock::new(|| re(r"activeWatchFaceFavoriteId=WatchFaceFavoriteId\{.*?mFavoriteId=(\d+)"));
    static LIVE: LazyLock<Regex> =
        LazyLock::new(|| re(r"^\s*id=\d+ slot=(\d+) type=(-?\d+) .*?provider=(?:null|ComponentInfo\{([^}]*)\})"));

    let faces = section(dump, "watch_faces");
    let package = faces.iter().find_map(|l| ACTIVE.captures(l))?[1].to_owned();
    let value = |key: &str| faces.iter().find_map(|l| l.strip_prefix(key)).map(str::trim);
    let active = Active {
        package,
        favorite_id: value("favoriteId=").and_then(|v| v.parse().ok()),
        fallback: value("isFallbackWatchFace=") == Some("true"),
    };

    let mut favorites: Vec<Favorite> = Vec::new();
    if let Some(at) = faces.iter().position(|l| l.trim() == "All Favorites in Database:") {
        for line in faces[at + 1..].iter().take_while(|l| l.trim().is_empty() || indent(l) > indent(faces[at])) {
            if let Some(m) = ROW.captures(line) {
                let Ok(favorite_id) = m[1].parse() else { continue };
                favorites.push(Favorite { favorite_id, package: m[2].to_owned(), slots: Vec::new() });
            } else if let Some(m) = INFO.captures(line)
                && let (Some(f), Ok(slot), Ok(kind)) = (favorites.last_mut(), m[1].parse(), m[3].parse())
            {
                f.slots.push(Slot { slot, kind, provider: m.get(2).map(|p| p.as_str().to_owned()) });
            }
        }
    }

    let live = section(dump, "complications");
    if let Some(at) = live.iter().position(|l| l.trim() == "ComplicationsConfigController")
        && !active.fallback
        && let Some(id) = live[at..].iter().find_map(|l| LIVE_ID.captures(l)).and_then(|m| m[1].parse::<u64>().ok())
        && let Some(f) = favorites.iter_mut().find(|f| f.favorite_id == id)
    {
        f.slots = live[at..]
            .iter()
            .filter_map(|l| LIVE.captures(l))
            .filter_map(|m| {
                Some(Slot { slot: m[1].parse().ok()?, kind: m[2].parse().ok()?, provider: m.get(3).map(|p| p.as_str().to_owned()) })
            })
            .collect();
    }
    Some(Faces { active, favorites })
}

/// The favorite a face or complication broadcast changed: `Favorite Id=[2]`.
pub fn favorite_id(data: &str) -> Option<u64> {
    data.split_once("Favorite Id=[")?.1.split(']').next()?.trim().parse().ok()
}

impl Faces {
    fn slot(&self, favorite: Option<u64>, slot: u32) -> Option<&Slot> {
        let id = favorite.or(self.active.favorite_id)?;
        self.favorites.iter().find(|f| f.favorite_id == id)?.slots.iter().find(|s| s.slot == slot)
    }

    /// Whether the watch shows what `surface` asked for, `favorite` being the one its broadcast named;
    /// `None` for a tile, which the dump doesn't show.
    pub fn shows(&self, surface: &Surface, favorite: Option<u64>) -> Option<bool> {
        let current = favorite.is_none() || self.active.favorite_id.is_none() || self.active.favorite_id == favorite;
        match surface {
            Surface::Tile { .. } | Surface::RemoveTile { .. } => None,
            Surface::WatchFace { face } => {
                let package = match face {
                    Face::Component(c) => c.split_once('/').map_or(c.as_str(), |(p, _)| p),
                    Face::Package(p) => p,
                };
                Some(current && self.active.package == package)
            }
            Surface::RemoveWatchFace => Some(favorite.is_some() && self.active.favorite_id == favorite),
            Surface::Complication { component, slot, kind, .. } => Some(
                self.slot(favorite, *slot)
                    .is_some_and(|s| s.kind == i64::from(*kind) && s.provider.as_deref() == Some(&component_name(component))),
            ),
            Surface::RemoveComplication { slot, .. } => Some(self.slot(favorite, *slot).is_some_and(|s| s.provider.is_none())),
        }
    }

    /// The provider in `slot` of the active face.
    pub fn provider_in(&self, slot: u32) -> Option<&str> {
        self.slot(None, slot)?.provider.as_deref()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// The lines that matter of a Wear OS 7 (API 37) dump, as captured.
    pub(crate) const DUMP: &str = "\
Wear Service API: complications
  Complications
      watchFaceState=WatchFaceState{watchFaceVisible=true, inAmbient=false}
    ComplicationsConfigController
      activeWatchFaceFavoriteId=WatchFaceFavoriteId{mWatchFaceId=WatchFaceId[com.google.wear.offhand,null], mFavoriteId=1, mType=AndroidxWatchFace}
      id=1 slot=11 type=5 configActionPending=false provider=ComponentInfo{com.w/com.w.Battery} isEnabled=true
      id=2 slot=12 type=1 configActionPending=false provider=null isEnabled=true
Wear Service API: watch_faces
isFallbackWatchFace=false
activeWatchFaceComponent=WatchFaceId[com.google.wear.offhand,null]
favoriteId=1
  All Favorites in Database:
    id=1 packageName=com.google.wear.offhand className=_placeholder_ editedPreviewUri=null
      ComplicationInfo{mWatchFaceSlotId=11, mProviderComponent=null, mDataType=1, mSlotEnabled=true}
    id=2 packageName=com.google.wear.superficial className=_placeholder_ editedPreviewUri=null
      ComplicationInfo{mWatchFaceSlotId=11, mProviderComponent=ComponentInfo{com.w/com.w.Day}, mDataType=3, mSlotEnabled=true}
All Favorites in GMS:
    id=9 packageName=com.not.it className=x
";

    #[test]
    fn the_faces_and_the_active_ones_live_slots() {
        let f = parse(DUMP).unwrap();
        assert_eq!(f.active, Active { package: "com.google.wear.offhand".into(), favorite_id: Some(1), fallback: false });
        assert_eq!(f.favorites.iter().map(|f| f.favorite_id).collect::<Vec<_>>(), [1, 2]);
        assert_eq!(f.provider_in(11), Some("com.w/com.w.Battery"), "live, not as stored");
        assert_eq!(f.favorites[1].slots[0].provider.as_deref(), Some("com.w/com.w.Day"));
        assert!(parse("Can't find service: wear_service").is_none());
    }

    #[test]
    fn a_change_counts_once_the_watch_shows_it() {
        let f = parse(DUMP).unwrap();
        let complication = |id: &str, slot, kind| Surface::Complication { component: id.into(), face: None, slot, kind };
        assert_eq!(f.shows(&complication("com.w/.Battery", 11, 5), Some(1)), Some(true), "the short class name");
        assert_eq!(f.shows(&complication("com.w/.Battery", 11, 3), Some(1)), Some(false), "a type it doesn't support is ignored");
        let gone = |slot| Surface::RemoveComplication { component: "com.w/.Battery".into(), face: Face::Package("com.f".into()), slot };
        assert_eq!((f.shows(&gone(12), Some(1)), f.shows(&gone(11), Some(1))), (Some(true), Some(false)));
        let face = |p: &str| Surface::WatchFace { face: Face::Package(p.into()) };
        assert_eq!(f.shows(&face("com.google.wear.offhand"), Some(1)), Some(true));
        assert_eq!(f.shows(&face("com.google.wear.superficial"), Some(2)), Some(false));
        assert_eq!(f.shows(&Surface::Tile { component: "a/.B".into() }, None), None);
        assert_eq!(favorite_id("Current watch face id=[x] Favorite Id=[2] Runtime=[2]"), Some(2));
    }
}
