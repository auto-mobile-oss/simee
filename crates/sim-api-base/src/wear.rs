//! `wear` on Android (#2523): a Wear OS watch's ambient mode and its tile, complication and watch
//! face. Two backends (#2428): stock is adb (the power keys, `dumpsys power` and the `DEBUG_SURFACE`
//! broadcast); native, the guest agent, isn't built, so `backend::DECLARED` says missing and `auto`
//! runs stock. The requests and the answers are `sim_guest::wear_surface`'s.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::form_factor::FormFactor;
use sim_guest::wear_surface::faces::{self, Faces};
use sim_guest::wear_surface::providers::{self, Provider};
use sim_guest::wear_surface::{Act, Ambient, Answer, Face, Kind, Request, Surface, show_tile_command, wakefulness};

const LIMIT: Duration = Duration::from_secs(15);
/// How long the power state gets to follow a key, and how often it is read.
const SETTLE: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_millis(200);

pub const NATIVE_MISSING: &str = "this has no native path yet (the guest agent); use backend stock or auto";

/// Refuses a device that isn't a Wear OS watch, before any adb call (a phone told to go ambient
/// would just sleep).
pub fn require_watch(d: &sim_android::Device) -> Result<(), String> {
    match d.info.form_factor {
        Some(FormFactor::Watch) => Ok(()),
        Some(other) => Err(format!("`wear` drives a Wear OS watch; {} is a {}", d.info.name, other.as_str())),
        None => Err(format!("`wear` drives a Wear OS watch; {}'s form factor isn't known", d.info.name)),
    }
}

/// The parameters, checked before anything reaches the device.
pub fn request(p: &Value) -> Result<Request, String> {
    Request::parse(p)
}

pub fn wear_stock(adb: &sim_android::apps::Adb, req: &Request) -> Result<Value, String> {
    let wake = match req.ambient {
        Some(state) => {
            adb.shell_output(state.command(), LIMIT)?;
            settled(adb, state)?
        }
        None => wakefulness(&adb.shell_output("dumpsys power", LIMIT)?.1).map(str::to_owned),
    };
    // A failed surface still says where ambient got to: it already ran.
    let surface = req
        .surface
        .as_ref()
        .map(|s| {
            act(adb, s).map_err(|e| match req.ambient {
                Some(a) => format!("{e} (ambient was set first: {})", ambient_note(a, wake.as_deref())),
                None => e,
            })
        })
        .transpose()?;
    Ok(sim_guest::wear_surface::result(req.ambient, wake.as_deref(), surface))
}

fn ambient_note(state: Ambient, wake: Option<&str>) -> String {
    let want = if state == Ambient::On { "on" } else { "off" };
    format!("requested {want}, wakefulness {}, reached {}", wake.unwrap_or("unknown"), state.reached(wake))
}

/// The wakefulness once it is the one `state` means, else the last one read.
fn settled(adb: &sim_android::apps::Adb, state: Ambient) -> Result<Option<String>, String> {
    let start = Instant::now();
    loop {
        let (_, dump) = adb.shell_output("dumpsys power", LIMIT)?;
        let wake = wakefulness(&dump).map(str::to_owned);
        if state.reached(wake.as_deref()) || start.elapsed() >= settle() {
            return Ok(wake);
        }
        std::thread::sleep(EVERY);
    }
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    static TEST_SETTLE: std::cell::Cell<Option<Duration>> = const { std::cell::Cell::new(None) };
}

fn settle() -> Duration {
    #[cfg(any(test, feature = "testing"))]
    if let Some(d) = TEST_SETTLE.get() {
        return d;
    }
    SETTLE
}

#[cfg(all(unix, any(test, feature = "testing")))]
pub fn settle_for_test(d: Duration) {
    TEST_SETTLE.set(Some(d));
}

fn act(adb: &sim_android::apps::Adb, act: &Act) -> Result<Value, String> {
    match act {
        // The watch refuses a complication for no face at all.
        Act::Change(Surface::Complication { component, kind, slot, face: None }) => {
            let face = faces_now(adb)?.map(|now| Face::Package(now.active.package));
            change(adb, &Surface::Complication { component: component.clone(), kind: *kind, slot: *slot, face })
        }
        Act::Change(surface) => change(adb, surface),
        Act::ShowTile(index) => {
            let show = show_tile_command(*index);
            let answer = Answer::check(&adb.shell_output(&show, LIMIT)?.1, &show)?;
            // It answers success for a place past the last tile too, so the screen has to say.
            Ok(json!({"command": show, "result": answer.result, "index": index, "shown": true}))
        }
        Act::Empty { component, face, slot } => {
            let now = faces_now(adb)?;
            let read = || now.as_ref().ok_or("the watch's faces couldn't be read: give `id` (the provider) and `watch_face`".to_owned());
            let component = match component {
                Some(c) => c.clone(),
                None => match read()?.provider_in(*slot) {
                    Some(p) => p.to_owned(),
                    None => return Err(format!("slot {slot} of the current watch face has no complication (list them with action list)")),
                },
            };
            let face = match face {
                Some(f) => f.clone(),
                None => Face::Package(read()?.active.package.clone()),
            };
            change(adb, &Surface::RemoveComplication { component, face, slot: *slot })
        }
        Act::List(Kind::Tile) => Ok(json!({"providers": components(&tiles(adb)?)})),
        Act::List(kind) => {
            let now = faces_now(adb)?.ok_or("this watch's `dumpsys wear_service` names no active watch face")?;
            let mut out = json!({"active": now.active, "favorites": now.favorites});
            if *kind == Kind::Complication {
                out["providers"] = json!(components(&complications(adb)?));
            }
            Ok(out)
        }
    }
}

fn components(providers: &[Provider]) -> Vec<&str> {
    providers.iter().map(|p| p.component.as_str()).collect()
}

fn tiles(adb: &sim_android::apps::Adb) -> Result<Vec<Provider>, String> {
    Ok(providers::parse_tiles(&adb.shell_output(providers::TILE_QUERY, LIMIT)?.1))
}

fn complications(adb: &sim_android::apps::Adb) -> Result<Vec<Provider>, String> {
    Ok(providers::parse_complications(&adb.shell_output(providers::COMPLICATION_QUERY, LIMIT)?.1))
}

/// The faces the watch has now, `None` where its dump doesn't say.
fn faces_now(adb: &sim_android::apps::Adb) -> Result<Option<Faces>, String> {
    Ok(faces::parse(&adb.shell_output(faces::DUMP, LIMIT)?.1))
}

/// Refuses a provider the watch doesn't have. An empty list is no proof: the watch answers then.
fn check_provider(adb: &sim_android::apps::Adb, surface: &Surface) -> Result<(), String> {
    let known = match surface {
        Surface::Tile { .. } => tiles(adb)?,
        Surface::Complication { .. } => complications(adb)?,
        _ => return Ok(()),
    };
    if known.is_empty() { Ok(()) } else { surface.check_provider(&known, &known) }
}

fn change(adb: &sim_android::apps::Adb, surface: &Surface) -> Result<Value, String> {
    check_provider(adb, surface)?;
    let command = surface.command();
    let (_, out) = adb.shell_output(&command, LIMIT)?;
    let answer = Answer::check(&out, &command)?;
    let mut res = json!({"command": command, "result": answer.result});
    match surface {
        Surface::Tile { .. } => {
            let index = answer.index().ok_or_else(|| format!("add-tile answered no carousel index: {}", out.trim()))?;
            let show = show_tile_command(index);
            let (_, shown) = adb.shell_output(&show, LIMIT)?;
            Answer::check(&shown, &show)?;
            res["index"] = json!(index);
            res["shown"] = json!(true);
        }
        Surface::RemoveTile { .. } => {}
        _ => {
            let favorite = answer.data.as_deref().and_then(faces::favorite_id);
            match applied(adb, surface, favorite)? {
                (Some(false), now) => return Err(not_applied(surface, now.as_ref())),
                (applied, _) => res["applied"] = json!(applied),
            }
        }
    }
    Ok(res)
}

/// Whether the watch came to show `surface` (`None`: its dump doesn't say), and the last reading.
fn applied(adb: &sim_android::apps::Adb, surface: &Surface, favorite: Option<u64>) -> Result<(Option<bool>, Option<Faces>), String> {
    let start = Instant::now();
    loop {
        let now = faces_now(adb)?;
        let shows = now.as_ref().and_then(|f| f.shows(surface, favorite));
        if shows != Some(false) || start.elapsed() >= settle() * 2 {
            return Ok((shows, now));
        }
        std::thread::sleep(EVERY);
    }
}

fn not_applied(surface: &Surface, now: Option<&Faces>) -> String {
    let face = now.map_or("unknown", |f| f.active.package.as_str());
    match surface {
        Surface::Complication { component, slot, .. } => format!(
            "the watch took the request and slot {slot} of {face} doesn't show {component}: it has no such slot, or the provider doesn't \
             support that `type`"
        ),
        Surface::RemoveComplication { slot, .. } => format!("the watch took the request and slot {slot} of {face} isn't empty"),
        _ => format!("the watch took the request and still shows {face}"),
    }
}
