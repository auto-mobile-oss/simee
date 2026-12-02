//! `environment` (#1378): the environment a device's 3D render is lit by: a named place and time
//! (the glare, reflections and motion over the screen, `sim_core::environment`), with overrides.
//! It is saved per device under `<state dir>/environment/<device>.json`, which the desktop reads,
//! so an agent or a test sets "daylight at 14:00, glossy glass, screen at 40%" and reviews the UI
//! under it. It changes how the device is drawn in the desktop's 3D view, never the device or the
//! frames `screenshot`, a stream or a recording return.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::environment::{Coating, Hold, OFF, PRESETS, Quality, Settings, Weather};

use crate::methods::Session;
use crate::params::str_param;

pub const METHODS: &[&str] = &["environment"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Where the settings live.
fn store() -> Result<Store, String> {
    crate::state_dir().map(|d| Store::at(d.join("environment"))).ok_or_else(|| "no state directory: set HOME or SIMEE_STATE_DIR".to_owned())
}

pub(crate) fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "environment" => {
            let (_, device) = crate::methods::resolve(s, p)?;
            run(&store()?, &device, p)
        }
        other => Err(format!("unknown environment method `{other}`")),
    }
}

fn number(p: &Value, key: &str) -> Result<Option<f32>, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(|n| Some(n as f32)).ok_or_else(|| format!("`{key}` is a number")),
    }
}

/// The settings `p` asks for on top of `base` (none: the call only reads).
fn asked(p: &Value, current: Option<Settings>) -> Result<Option<Settings>, String> {
    let name = str_param(p, "name");
    let (time_of_day, intensity, brightness) = (number(p, "time_of_day")?, number(p, "intensity")?, number(p, "brightness")?);
    let heading = number(p, "heading")?;
    let (cloud_cover, tilt, roll) = (number(p, "cloud_cover")?, number(p, "tilt")?, number(p, "roll")?);
    let flag = |key: &str| match p.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_bool().map(Some).ok_or(format!("`{key}` is true or false")),
    };
    let (polarized, paused) = (flag("polarized")?, flag("paused")?);
    let (cadence, motion_time) = (number(p, "cadence")?, number(p, "motion_time")?);
    let hold = str_param(p, "hold").map(Hold::parse).transpose()?;
    let weather = str_param(p, "weather").map(Weather::parse).transpose()?;
    let coating = str_param(p, "coating").map(Coating::parse).transpose()?;
    let quality = match str_param(p, "render_quality") {
        None => None,
        Some("auto") => Some(None),
        Some(q) => Some(Some(Quality::parse(q)?)),
    };
    let overrides = time_of_day.is_some()
        || intensity.is_some()
        || brightness.is_some()
        || heading.is_some()
        || cloud_cover.is_some()
        || tilt.is_some()
        || roll.is_some()
        || polarized.is_some()
        || cadence.is_some()
        || hold.is_some()
        || paused.is_some()
        || motion_time.is_some()
        || weather.is_some()
        || coating.is_some()
        || quality.is_some();
    if name.is_none() && !overrides {
        return Ok(None);
    }
    let mut s = match (name, current) {
        // A new name starts over: its own time and weather.
        (Some(name), _) => Settings { name: name.to_owned(), ..Settings::default() },
        (None, Some(cur)) if !cur.is_off() => cur,
        (None, _) => {
            let names: Vec<&str> = PRESETS.iter().map(|e| e.name).chain([OFF]).collect();
            return Err(format!("no environment is set on this device: give a `name` (one of {})", names.join(", ")));
        }
    };
    s.time_of_day = time_of_day.or(s.time_of_day);
    s.intensity = intensity.or(s.intensity);
    s.brightness = brightness.or(s.brightness);
    s.heading = heading.or(s.heading);
    s.cloud_cover = cloud_cover.or(s.cloud_cover);
    s.tilt = tilt.or(s.tilt);
    s.roll = roll.or(s.roll);
    s.polarized = polarized.or(s.polarized);
    s.cadence = cadence.or(s.cadence);
    s.hold = hold.or(s.hold);
    // Resuming forgets the moment it was paused at; a moment given with it is where it pauses.
    if paused == Some(false) {
        s.motion_time = None;
    }
    s.paused = paused.or(s.paused);
    s.motion_time = motion_time.or(s.motion_time);
    s.weather = weather.or(s.weather);
    s.coating = coating.or(s.coating);
    if let Some(q) = quality {
        s.quality = q;
    }
    s.check()?;
    Ok(Some(s))
}

/// Where a device's settings are kept: `<dir>/<device>.json`, one file each, read by the desktop
/// and written by the API. Here and not in `sim-core`: that crate does no file I/O (AGENTS.md).
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// The file for a device: its id must be plain (letters, digits and `_ - .`, no leading dot),
    /// so no id leaves the directory.
    pub fn file(&self, device: &str) -> Result<PathBuf, String> {
        let ok = !device.is_empty()
            && device.len() <= 128
            && !device.starts_with('.')
            && device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !ok {
            return Err(format!("`{device}` is not a device id"));
        }
        Ok(self.dir.join(format!("{device}.json")))
    }

    pub fn read(&self, device: &str) -> Result<Option<Settings>, String> {
        let path = self.file(device)?;
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map(Some).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes by renaming a temporary file over it, so a reader never sees half a file.
    pub fn write(&self, device: &str, settings: &Settings) -> Result<(), String> {
        let path = self.file(device)?;
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let tmp = self.dir.join(format!(".{device}.{}.tmp", std::process::id()));
        let json = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
        std::fs::write(&tmp, json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    /// Removes the device's file (a deleted device keeps no environment).
    pub fn remove(&self, device: &str) -> Result<(), String> {
        let path = self.file(device)?;
        match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
            _ => Ok(()),
        }
    }

    /// When the device's file last changed, for a cheap poll.
    pub fn modified(&self, device: &str) -> Option<std::time::SystemTime> {
        std::fs::metadata(self.file(device).ok()?).and_then(|m| m.modified()).ok()
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// One call against a store; the dispatcher's body, apart from resolving the device.
pub(crate) fn run(store: &Store, device: &str, p: &Value) -> Result<Value, String> {
    let current = store.read(device)?;
    let settings = match asked(p, current.clone())? {
        Some(s) => {
            store.write(device, &s)?;
            s
        }
        None => current.unwrap_or_else(|| Settings { name: OFF.into(), ..Settings::default() }),
    };
    let resolved = settings.resolve()?;
    let mut out = json!({
        "device": device,
        "environment": if settings.is_off() { OFF } else { settings.name.as_str() },
        "on": resolved.is_some(),
        "settings": settings,
        "environments": PRESETS.iter().map(|e| json!({"name": e.name, "label": e.label, "summary": e.summary})).collect::<Vec<_>>(),
    });
    if let Some(r) = resolved {
        out["summary"] = r.describe().into();
        out["sun_elevation_deg"] = json!(r.sun_elevation);
        out["sun_lux"] = json!(r.sun_lux);
        out["screen_nits"] = json!(r.screen_nits);
        out["contrast_ratio"] = json!(r.contrast_at_time(0.0));
        // The night city (#1380): the screen's white against the street it is read in.
        if let Some(c) = &r.city {
            out["surround_ratio"] = json!(sim_core::environment::city::surround_ratio(&r, c));
        }
        // Under a canopy (#1381) the screen is read in the leaves' shade and in a sunfleck at once.
        if let Some((shade, fleck)) = r.dapple_contrast(r.motion.rest) {
            out["shade_contrast_ratio"] = json!(shade);
            out["sunfleck_contrast_ratio"] = json!(fleck);
        }
        if let Some(g) = r.motion.gait {
            out["gait"] = json!({"cadence": g.cadence, "hold": g.hold.as_str(), "step_hz": g.step_hz(), "stride_hz": g.stride_hz(),
                "speed_m_s": g.speed()});
        }
        if let Some(t) = r.motion.frozen.filter(|_| r.motion.animates()) {
            out["paused_at"] = json!(t);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("simee-env-api-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        Store::at(dir)
    }

    #[test]
    fn sunlight_takes_cloud_tilt_roll_and_polarized_and_reports_its_contrast() {
        let st = temp("sunlight");
        let r = run(&st, "A1", &json!({"name": "sunlight", "time_of_day": 12.0, "tilt": 35.0})).expect("set");
        let glint = r["contrast_ratio"].as_f64().expect("contrast");
        assert_eq!(r["settings"]["tilt"], 35.0);
        // Overrides stack on the saved settings; cloud and a lens each change the answer.
        let cloudy = run(&st, "A1", &json!({"cloud_cover": 1.0})).expect("cloud");
        assert_eq!(cloudy["settings"]["tilt"], 35.0, "kept");
        assert!(cloudy["contrast_ratio"].as_f64().expect("c") > glint);
        let lens = run(&st, "A1", &json!({"cloud_cover": 0.0, "polarized": true})).expect("lens");
        assert_eq!(lens["settings"]["polarized"], true);
        assert!(lens["contrast_ratio"].as_f64().expect("c") > glint);
        for bad in [json!({"cloud_cover": 2.0}), json!({"tilt": 200.0}), json!({"roll": 300.0}), json!({"polarized": "yes"})] {
            assert!(run(&st, "A1", &bad).is_err(), "{bad}");
        }
    }

    /// #1382: the highway is a place to name; after dusk its screen drops to night brightness.
    #[test]
    fn the_highway_dims_the_screen_at_night_and_reports_its_contrast() {
        let st = temp("highway");
        let day = run(&st, "A1", &json!({"name": "highway"})).expect("set");
        assert_eq!(day["environment"], "highway");
        assert!(day["environments"].as_array().expect("list").iter().any(|e| e["name"] == "highway"));
        let night = run(&st, "A1", &json!({"time_of_day": 22.0})).expect("night");
        assert!(night["screen_nits"].as_f64().expect("n") < 0.1 * day["screen_nits"].as_f64().expect("n"));
        assert!(night["contrast_ratio"].as_f64().expect("c") > 1.0);
        let rain = run(&st, "A1", &json!({"weather": "rain"})).expect("rain");
        assert_eq!(rain["settings"]["weather"], "rain");
    }

    #[test]
    fn night_city_dims_the_screen_and_reports_it_against_the_street() {
        let st = temp("night");
        let r = run(&st, "A1", &json!({"name": "night_city"})).expect("set");
        assert!(r["summary"].as_str().expect("summary").contains("lights on"), "{r}");
        let glaring = r["surround_ratio"].as_f64().expect("ratio");
        assert!(glaring > 10.0 && r["screen_nits"].as_f64().expect("nits") < 60.0, "{r}");
        let dim = run(&st, "A1", &json!({"brightness": 0.0})).expect("dim");
        assert!(dim["surround_ratio"].as_f64().expect("ratio") < 3.0, "{dim}");
        assert!(run(&st, "A1", &json!({"name": "daylight"})).expect("day").get("surround_ratio").is_none());
        // With nothing set, the error names every environment.
        let err = run(&temp("none"), "B2", &json!({"time_of_day": 3.0})).expect_err("no name");
        assert!(err.contains("night_city") && err.contains("sunlight"), "{err}");
    }

    #[test]
    fn jogging_takes_a_cadence_a_hold_and_pauses_at_a_moment() {
        let st = temp("jogging");
        let r = run(&st, "W1", &json!({"name": "jogging", "cadence": 180.0, "hold": "wrist"})).expect("set");
        assert_eq!((r["gait"]["cadence"].clone(), r["gait"]["hold"].clone()), (json!(180.0), json!("wrist")));
        assert!((r["gait"]["step_hz"].as_f64().expect("hz") - 3.0).abs() < 1e-6);
        assert!(r["paused_at"].is_null() && r["summary"].as_str().expect("s").contains("watch on wrist"));
        let paused = run(&st, "W1", &json!({"paused": true, "motion_time": 1.5})).expect("pause");
        assert_eq!((paused["paused_at"].clone(), paused["settings"]["cadence"].clone()), (json!(1.5), json!(180.0)));
        // Resuming forgets the moment.
        let running = run(&st, "W1", &json!({"paused": false})).expect("resume");
        assert!(running["paused_at"].is_null() && running["settings"]["motion_time"].is_null());
        for bad in [json!({"cadence": 90.0}), json!({"hold": "pocket"}), json!({"paused": "yes"}), json!({"motion_time": -2.0})] {
            assert!(run(&st, "W1", &bad).is_err(), "{bad}");
        }
        // A phone's run has no glance; daylight has no gait.
        assert_eq!(run(&st, "P1", &json!({"name": "jogging"})).expect("phone")["gait"]["hold"], "hand");
        assert!(run(&st, "P1", &json!({"name": "daylight"})).expect("day")["gait"].is_null());
    }

    #[test]
    fn the_store_round_trips_and_keeps_ids_inside_its_directory() {
        let dir = std::env::temp_dir().join(format!("simee-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = Store::at(&dir);
        assert_eq!(store.read("A1-B2"), Ok(None));
        let s = Settings { name: "daylight".into(), time_of_day: Some(9.5), coating: Some(Coating::Matte), ..Settings::default() };
        store.write("A1-B2", &s).expect("write");
        assert_eq!(store.read("A1-B2"), Ok(Some(s.clone())));
        assert!(store.modified("A1-B2").is_some());
        let json = std::fs::read_to_string(dir.join("A1-B2.json")).expect("file");
        assert!(json.contains("\"matte\"") && !json.contains("weather"), "{json}");
        for bad in ["", "../x", "a/b", ".hidden", "a b"] {
            assert!(store.file(bad).is_err(), "{bad}");
        }
        std::fs::write(dir.join("broken.json"), b"{").expect("write");
        assert!(store.read("broken").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_device_has_no_environment_until_one_is_set_and_off_clears_it() {
        let st = temp("set");
        let r = run(&st, "A1", &json!({})).expect("read");
        assert_eq!((r["on"].clone(), r["environment"].clone()), (json!(false), json!("off")));
        assert_eq!(r["environments"][0]["name"], "daylight");
        let r = run(&st, "A1", &json!({"name": "daylight", "time_of_day": 14.0, "coating": "matte", "brightness": 0.4})).expect("set");
        assert_eq!(r["on"], true);
        assert_eq!(r["settings"]["coating"], "matte");
        assert!(r["sun_lux"].as_f64().expect("lux") > 50_000.0 && r["summary"].as_str().expect("s").contains("14:00"));
        // The next call reads what was saved; another device has its own.
        assert_eq!(run(&st, "A1", &json!({})).expect("again")["settings"]["time_of_day"], 14.0);
        assert_eq!(run(&st, "B2", &json!({})).expect("other")["on"], false);
        assert_eq!(run(&st, "A1", &json!({"name": "off"})).expect("off")["on"], false);
        assert_eq!(st.read("A1").expect("read").map(|s| s.is_off()), Some(true));
    }

    #[test]
    fn overrides_change_the_saved_environment_and_a_new_name_starts_over() {
        let st = temp("over");
        run(&st, "A1", &json!({"name": "daylight", "weather": "rain", "intensity": 2.0})).expect("set");
        let r = run(&st, "A1", &json!({"time_of_day": 9.0})).expect("override");
        assert_eq!((r["settings"]["weather"].clone(), r["settings"]["time_of_day"].clone()), (json!("rain"), json!(9.0)));
        let r = run(&st, "A1", &json!({"render_quality": "low"})).expect("pin");
        assert_eq!(r["settings"]["quality"], "low");
        let r = run(&st, "A1", &json!({"render_quality": "auto"})).expect("unpin");
        assert!(r["settings"].get("quality").is_none());
        let r = run(&st, "A1", &json!({"name": "daylight"})).expect("again");
        assert!(r["settings"].get("weather").is_none(), "{r}");
    }

    #[test]
    fn nonsense_is_refused_and_leaves_the_saved_environment_alone() {
        let st = temp("bad");
        assert!(run(&st, "A1", &json!({"time_of_day": 9.0})).expect_err("none set").contains("give a `name`"));
        run(&st, "A1", &json!({"name": "daylight"})).expect("set");
        for bad in [
            json!({"name": "mars"}),
            json!({"time_of_day": 30.0}),
            json!({"intensity": -1.0}),
            json!({"brightness": 2.0}),
            json!({"heading": 270.0}),
            json!({"weather": "snow"}),
            json!({"coating": "shiny"}),
            json!({"render_quality": "ultra"}),
            json!({"time_of_day": "noon"}),
        ] {
            assert!(run(&st, "A1", &bad).is_err(), "{bad}");
        }
        assert_eq!(st.read("A1").expect("read").map(|s| s.time_of_day), Some(None));
        assert!(run(&st, "../x", &json!({})).is_err(), "an id can't leave the directory");
    }

    #[test]
    fn the_docs_and_the_schema_agree_with_the_method_table() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let Ok(api) = std::fs::read_to_string(root.join("docs/api.md")) else {
            eprintln!("skipped: not in the simee workspace, so docs/api.md isn't here");
            return;
        };
        let (method, params, doc) = crate::METHODS.iter().find(|(m, ..)| *m == "environment").expect("in METHODS");
        let platforms: Vec<&str> = crate::platforms(method).iter().map(|p| p.label()).collect();
        let row = format!("| `{method}` | {} | {} | {} |", platforms.join(", "), params.replace('|', "\\|"), doc.replace('|', "\\|"));
        assert!(api.contains(&row), "docs/api.md's row for `{method}` differs from METHODS; it should be\n{row}");
        assert!(crate::output_schema(method).is_some(), "no output schema");
        // The spec's choices are the catalog's names.
        let schema = crate::input_schema(method).expect("schema");
        let choices = |k: &str| schema["properties"][k]["enum"].as_array().cloned().unwrap_or_default();
        let mut names: Vec<_> = PRESETS.iter().map(|p| json!(p.name)).collect();
        names.push(json!(OFF));
        assert_eq!(choices("name"), names, "name's choices");
        assert_eq!(choices("weather"), Weather::ALL.map(|w| json!(w.as_str())));
        assert_eq!(choices("coating"), Coating::ALL.map(|c| json!(c.as_str())));
        let mut q: Vec<_> = Quality::ALL.map(|q| json!(q.as_str())).to_vec();
        q.push(json!("auto"));
        assert_eq!(choices("render_quality"), q);
    }

    #[test]
    fn forest_reports_the_contrast_in_shade_and_in_a_sunfleck() {
        let st = temp("forest");
        let r = run(&st, "A1", &json!({"name": "forest"})).expect("set");
        assert_eq!(r["environment"], "forest");
        let (shade, fleck) = (r["shade_contrast_ratio"].as_f64().expect("shade"), r["sunfleck_contrast_ratio"].as_f64().expect("fleck"));
        assert!(shade > 2.0 * fleck, "{shade} vs {fleck}");
        assert!(r["summary"].as_str().is_some_and(|s| s.contains("leaf cover")), "{r}");
        assert!(r["environments"].as_array().is_some_and(|a| a.iter().any(|e| e["name"] == "forest")));
        // Cloud cover still applies: under full cloud there are no flecks to wash the screen out.
        let gray = run(&st, "A1", &json!({"cloud_cover": 1.0})).expect("override");
        assert!(gray["sunfleck_contrast_ratio"].as_f64().expect("fleck") > 2.0 * fleck);
        // Another place has neither.
        let day = run(&st, "A1", &json!({"name": "daylight"})).expect("set");
        assert!(day.get("shade_contrast_ratio").is_none() && day.get("sunfleck_contrast_ratio").is_none());
        let none = run(&temp("forest-none"), "B1", &json!({"time_of_day": 12.0})).expect_err("no name");
        assert!(none.contains("forest"), "{none}");
        let _ = std::fs::remove_dir_all(st.dir());
    }
}
