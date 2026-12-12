//! `dumpsys wear_service` (#3791, part of #2523): the active watch face, whether it is visible and
//! in ambient, the favorites with their complication slots, and whether the fallback face shows.
//! Pure: it reads text the caller fetched. Pinned to AutoMobile's Wear OS 7.0 (API 37) captures
//! in `testdata/wear-service/`.
//!
//! The dump is a run of `Wear Service API: <name>` sections. `watch_faces` names the active face
//! and lists every favorite with its stored `ComplicationInfo` slots; `complications` holds the
//! face's own `WatchFaceState` and the `ComplicationsConfigController`, whose configs are the
//! live slots of the active favorite and override its stored ones.

use std::collections::HashMap;

/// The watch face's own view of itself, from `watchFaceState=WatchFaceState{...}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FaceState {
    pub visible: bool,
    pub ambient: bool,
}

/// One complication slot of a favorite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub slot: u32,
    /// The complication data type id.
    pub kind: i32,
    /// The data source as `<package>/<class>`, `None` for an empty slot.
    pub provider: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Favorite {
    pub id: u32,
    pub package: String,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActiveFace {
    pub package: String,
    pub favorite_id: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchFaces {
    pub active: ActiveFace,
    pub favorites: Vec<Favorite>,
    /// The active favorite's slots: the live ones when the dump has them, else the stored ones.
    pub slots: Vec<Slot>,
    /// `isFallbackWatchFace=true`: the classic fallback face, which has no complication slots.
    pub fallback: bool,
    /// `inAmbient` from the face's state; `None` when that line is absent.
    pub ambient: Option<bool>,
}

const SECTION_PREFIX: &str = "Wear Service API: ";
const STATE_KEY: &str = "watchFaceState=WatchFaceState{";

fn parse_bool(s: Option<&str>) -> Option<bool> {
    match s? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

/// The face's visibility and ambient, `None` when the line is absent or a field is missing or not
/// a boolean.
pub fn face_state(dump: &str) -> Option<FaceState> {
    let rest = &dump[dump.find(STATE_KEY)? + STATE_KEY.len()..];
    let body = &rest[..rest.find('}')?];
    let field = |name: &str| {
        body.split(',').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k.trim() == name).then(|| v.trim())
        })
    };
    Some(FaceState { visible: parse_bool(field("watchFaceVisible"))?, ambient: parse_bool(field("inAmbient"))? })
}

/// Section bodies keyed by the name in each `Wear Service API: <name>` header.
fn sections(dump: &str) -> HashMap<&str, Vec<&str>> {
    let mut out: HashMap<&str, Vec<&str>> = HashMap::new();
    let mut current: Option<&str> = None;
    for line in dump.lines() {
        if let Some(name) = line.strip_prefix(SECTION_PREFIX) {
            let name = name.trim_end();
            if !name.is_empty() && !name.contains(char::is_whitespace) {
                current = Some(name);
                out.insert(name, Vec::new());
                continue;
            }
        }
        if let Some(body) = current.and_then(|c| out.get_mut(c)) {
            body.push(line);
        }
    }
    out
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// `key=value` on a line of its own, at the top level of the section.
fn line_value<'a>(lines: &[&'a str], key: &str) -> Option<&'a str> {
    lines.iter().find_map(|l| l.trim_end().strip_prefix(key)?.strip_prefix('='))
}

/// `null` or `ComponentInfo{<pkg>/<cls>}` at the start of `s`, and what follows it.
fn provider(s: &str) -> Option<(Option<String>, &str)> {
    if let Some(rest) = s.strip_prefix("null") {
        return Some((None, rest));
    }
    let rest = s.strip_prefix("ComponentInfo{")?;
    let end = rest.find('}')?;
    Some((Some(rest[..end].to_string()), &rest[end + 1..]))
}

fn number<T: std::str::FromStr>(s: &str) -> Option<(T, &str)> {
    let end = s.char_indices().find(|&(i, c)| !(c.is_ascii_digit() || (i == 0 && c == '-'))).map_or(s.len(), |(i, _)| i);
    Some((s[..end].parse().ok()?, &s[end..]))
}

/// `ComplicationInfo{mWatchFaceSlotId=11, mProviderComponent=<p>, mDataType=1, ...}`.
fn stored_slot(line: &str) -> Option<Slot> {
    let rest = line.trim().strip_prefix("ComplicationInfo{mWatchFaceSlotId=")?;
    let (slot, rest) = number(rest)?;
    let (provider, rest) = provider(rest.strip_prefix(", mProviderComponent=")?)?;
    let (kind, _) = number(rest.strip_prefix(", mDataType=")?)?;
    Some(Slot { slot, kind, provider })
}

/// `id=1 slot=11 type=1 configActionPending=false provider=<p> isEnabled=true`.
fn live_slot(line: &str) -> Option<Slot> {
    let rest = line.trim_start().strip_prefix("id=")?;
    let (_, rest) = number::<u32>(rest)?;
    let (slot, rest) = number(rest.strip_prefix(" slot=")?)?;
    let (kind, rest) = number(rest.strip_prefix(" type=")?)?;
    let (provider, _) = provider(&rest[rest.find(" provider=")? + " provider=".len()..])?;
    Some(Slot { slot, kind, provider })
}

/// `    id=1 packageName=<pkg> className=...`.
fn favorite_row(line: &str) -> Option<(u32, &str)> {
    let rest = line.trim_start().strip_prefix("id=")?;
    let (id, rest) = number(rest)?;
    let rest = rest.strip_prefix(" packageName=")?;
    let package = rest.split_whitespace().next()?;
    Some((id, package))
}

/// The favorites under `All Favorites in Database:`, each with its stored slots.
fn favorites(lines: &[&str]) -> Vec<Favorite> {
    const HEADER: &str = "All Favorites in Database:";
    let Some(start) = lines.iter().position(|l| l.trim() == HEADER) else {
        return Vec::new();
    };
    let base = indent(lines[start]);
    let mut out: Vec<Favorite> = Vec::new();
    for line in &lines[start + 1..] {
        if !line.trim().is_empty() && indent(line) <= base {
            break;
        }
        if let Some((id, package)) = favorite_row(line) {
            out.push(Favorite { id, package: package.to_string(), slots: Vec::new() });
        } else if let Some(slot) = stored_slot(line)
            && let Some(last) = out.last_mut()
        {
            last.slots.push(slot);
        }
    }
    out
}

/// The `ComplicationsConfigController`'s active favorite id and its live slots.
fn live_slots(lines: &[&str]) -> Option<(u32, Vec<Slot>)> {
    let start = lines.iter().position(|l| l.trim() == "ComplicationsConfigController")?;
    let body = &lines[start + 1..];
    const KEY: &str = "activeWatchFaceFavoriteId=WatchFaceFavoriteId{";
    let id = body.iter().find_map(|l| {
        let rest = &l[l.find(KEY)? + KEY.len()..];
        let rest = &rest[rest.find("mFavoriteId=")? + "mFavoriteId=".len()..];
        number::<u32>(rest).map(|(id, _)| id)
    })?;
    Some((id, body.iter().filter_map(|l| live_slot(l)).collect()))
}

/// `activeWatchFaceComponent=WatchFaceId[<pkg>,null]`.
fn active_package(lines: &[&str]) -> Option<String> {
    let v = line_value(lines, "activeWatchFaceComponent")?;
    let inner = v.strip_prefix("WatchFaceId[")?;
    let end = inner.find([',', ']'])?;
    Some(inner[..end].to_string())
}

/// The watch faces and complications, `None` when the `watch_faces` section or its
/// `activeWatchFaceComponent` line is missing. The active favorite's slots come from the
/// `ComplicationsConfigController` (the live state) when it names that favorite, and never for the
/// fallback face; the other favorites keep their stored slots.
pub fn watch_faces(dump: &str) -> Option<WatchFaces> {
    let sections = sections(dump);
    let faces = sections.get("watch_faces")?;
    let package = active_package(faces)?;
    let favorite_id = line_value(faces, "favoriteId").and_then(|v| v.trim().parse().ok());
    let fallback = parse_bool(line_value(faces, "isFallbackWatchFace").map(str::trim)) == Some(true);
    let complications = sections.get("complications");
    let live = if fallback { None } else { complications.and_then(|c| live_slots(c)) };
    let mut favorites = favorites(faces);
    if let Some((id, slots)) = live {
        for f in favorites.iter_mut().filter(|f| f.id == id) {
            f.slots.clone_from(&slots);
        }
    }
    let slots = favorites.iter().find(|f| Some(f.id) == favorite_id).map(|f| f.slots.clone()).unwrap_or_default();
    let ambient = complications.and_then(|c| face_state(&c.join("\n"))).map(|s| s.ambient);
    Some(WatchFaces { active: ActiveFace { package, favorite_id }, favorites, slots, fallback, ambient })
}

#[cfg(test)]
mod tests {
    use super::*;

    // AutoMobile's Wear OS 7.0 (API 37) captures (testdata/wear-service/provenance.jsonc).
    const AMBIENT: &str = include_str!("../testdata/wear-service/ambient-after-sleep.txt");
    const INTERACTIVE: &str = include_str!("../testdata/wear-service/interactive-watch-face.txt");
    const SETTINGS: &str = include_str!("../testdata/wear-service/interactive-settings-front.txt");
    // An excerpt, not a whole capture (see the README beside it).
    const EXCERPT: &str = include_str!("../testdata/wear-service/issue-17518-watch-faces-excerpt.txt");

    const DAY_AND_DATE: &str = "com.google.android.clockwork.sysui/com.google.android.clockwork.sysui.experiences.complications.providers.DayAndDateProviderService";

    fn captured_slots() -> Vec<Slot> {
        vec![Slot { slot: 11, kind: 1, provider: None }, Slot { slot: 12, kind: 3, provider: Some(DAY_AND_DATE.into()) }]
    }

    fn captured_favorites() -> Vec<Favorite> {
        let fav = |id, package: &str, slots| Favorite { id, package: package.into(), slots };
        vec![
            fav(1, "com.google.wear.offhand", captured_slots()),
            fav(2, "com.google.wear.superficial", vec![]),
            fav(3, "com.google.wear.perfunctory", captured_slots()),
        ]
    }

    fn expected(ambient: Option<bool>) -> WatchFaces {
        WatchFaces {
            active: ActiveFace { package: "com.google.wear.offhand".into(), favorite_id: Some(1) },
            favorites: captured_favorites(),
            slots: captured_slots(),
            fallback: false,
            ambient,
        }
    }

    #[test]
    fn each_capture_has_one_state_line() {
        for dump in [AMBIENT, INTERACTIVE, SETTINGS] {
            assert_eq!(dump.matches("watchFaceState=").count(), 1);
        }
    }

    #[test]
    fn face_state_after_sleep_is_visible_and_ambient() {
        assert_eq!(face_state(AMBIENT), Some(FaceState { visible: true, ambient: true }));
    }

    #[test]
    fn face_state_interactive() {
        assert_eq!(face_state(INTERACTIVE), Some(FaceState { visible: true, ambient: false }));
    }

    #[test]
    fn face_state_with_settings_in_front_is_hidden() {
        assert_eq!(face_state(SETTINGS), Some(FaceState { visible: false, ambient: false }));
    }

    #[test]
    fn malformed_or_absent_state_is_none() {
        for text in [
            "Can't find service: wear_service",
            "watchFaceState=WatchFaceState{watchFaceVisible=true}",
            "watchFaceState=WatchFaceState{watchFaceVisible=true, inAmbient=maybe}",
            "watchFaceState=WatchFaceState{watchFaceVisible=true, inAmbient=true",
        ] {
            assert_eq!(face_state(text), None, "{text}");
        }
    }

    #[test]
    fn excerpt_reads_face_favorites_slots_and_ambient() {
        assert_eq!(watch_faces(EXCERPT), Some(expected(Some(false))));
    }

    #[test]
    fn whole_captures_read_with_complications_before_watch_faces() {
        assert_eq!(watch_faces(INTERACTIVE), Some(expected(Some(false))));
        assert_eq!(watch_faces(AMBIENT), Some(expected(Some(true))));
    }

    #[test]
    fn the_favorite_list_after_the_database_block_is_not_read_as_favorites() {
        let faces = sections(INTERACTIVE).remove("watch_faces").expect("parses");
        assert!(faces.iter().any(|l| l.contains("id=1 componentName=")));
        assert_eq!(watch_faces(INTERACTIVE).expect("parses").favorites.len(), 3);
    }

    #[test]
    fn without_complications_slots_are_stored_and_ambient_is_absent() {
        let only = &EXCERPT[..EXCERPT.find("Wear Service API: complications").expect("parses")];
        assert_eq!(watch_faces(only), Some(expected(None)));
    }

    #[test]
    fn live_slots_win_for_the_active_favorite_only() {
        let battery = "com.google.android.clockwork.sysui/com.google.android.clockwork.sysui.experiences.complications.providers.BatteryProviderService";
        let edited = EXCERPT.replace(
            "id=1 slot=11 type=1 configActionPending=false provider=null isEnabled=true",
            &format!("id=1 slot=11 type=5 configActionPending=false provider=ComponentInfo{{{battery}}} isEnabled=true"),
        );
        let faces = watch_faces(&edited).expect("parses");
        let live = Slot { slot: 11, kind: 5, provider: Some(battery.into()) };
        assert_eq!(faces.favorites[0].slots[0], live);
        assert_eq!(faces.slots[0], live);
        assert_eq!(faces.favorites[2].slots, captured_slots());
    }

    #[test]
    fn a_fallback_face_keeps_stored_slots_and_is_flagged() {
        let edited = EXCERPT
            .replace("isFallbackWatchFace=false", "isFallbackWatchFace=true")
            .replace("type=1 configActionPending", "type=9 configActionPending");
        let faces = watch_faces(&edited).expect("parses");
        assert!(faces.fallback);
        assert_eq!(faces.slots, captured_slots());
    }

    #[test]
    fn missing_section_or_unparseable_output_is_none() {
        let no_active: String = EXCERPT.lines().filter(|l| !l.starts_with("activeWatchFaceComponent=")).collect::<Vec<_>>().join("\n");
        for text in [
            "",
            "Can't find service: wear_service",
            &EXCERPT.replace("Wear Service API: watch_faces", "Wear Service API: other"),
            &no_active,
        ] {
            assert_eq!(watch_faces(text), None);
        }
    }

    #[test]
    fn crlf_output_reads_the_same() {
        assert_eq!(watch_faces(&EXCERPT.replace('\n', "\r\n")), Some(expected(Some(false))));
    }
}
