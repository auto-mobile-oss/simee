//! The environments' headless scenes over the 3D view's glass (#1378), and the frame-time bench's
//! (#1384). The settings a scene and an environment's own tests share are that environment's module's.

use std::time::Instant;

use sim_body::environment::{Hold, Quality, Settings, Weather};

use super::super::environment::city::night;
use super::super::environment::contrast_text;
use super::super::environment::forest::forest;
use super::super::environment::highway::{DRIVE_AT, highway};
use super::super::environment::jog::jogging;
use super::super::{Preset, Toggle, View, pane_env};
use crate::State;

/// `--scene environment-bench` (#1384, `scripts/bench/environment.sh`): the environment
/// `SIMEE_ENVIRONMENT` holds (the API's saved settings as JSON, `{"name": "daylight",
/// "quality": "low"}`, or `off`; unset, daylight at the governor's quality) on
/// `SIMEE_BENCH_DEVICES` phones (1 to 9; default 1), each lit by it, in the 3D view at 3/4, the
/// focused phone's pose motion running. A setting it can't take ends the run with exit status 2,
/// so a bench never measures something it didn't ask for.
pub fn bench_scene(s: &mut State) {
    let settings = std::env::var("SIMEE_ENVIRONMENT")
        .ok()
        .map_or(Ok(Settings { name: "daylight".into(), ..Settings::default() }), |v| bench_settings(&v));
    let devices = std::env::var("SIMEE_BENCH_DEVICES").ok().map_or(Ok(1), |v| bench_devices(&v));
    let (settings, devices) = match (settings, devices) {
        (Ok(v), Ok(n)) => (v, n),
        (Err(e), _) | (_, Err(e)) => {
            dlog!("simee-desktop: environment-bench: {e}");
            std::process::exit(2);
        }
    };
    crate::demo(s);
    s.scene.view3d = Toggle { on: true, supported: true, ..Toggle::default() };
    s.scene.view3d.view = View::new(Preset::ThreeQuarter);
    crate::split_view::bench_panes(s, devices);
    s.scene.envfx.fix(&settings);
    // Each split pane is lit by its own device's environment (#1460): the same one on every phone.
    let others: Vec<String> = s.devices.iter().filter(|d| d.udid.starts_with("bench-")).map(|d| d.udid.clone()).collect();
    for udid in others {
        pane_env::fix(s, &udid, &settings);
    }
    s.scene.envfx.readout = s.scene.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
    s.scene.envfx.started = s.scene.envfx.resolved.is_some().then(Instant::now);
}

/// `SIMEE_ENVIRONMENT`'s settings: `off`, or the saved settings' JSON, checked as the API checks
/// them. A key the settings don't have is an error (a misspelt `quality` would otherwise measure
/// the governor's choice under a pinned label).
fn bench_settings(text: &str) -> Result<Settings, String> {
    let text = text.trim();
    if text.is_empty() || text == sim_body::environment::OFF {
        return Ok(Settings { name: sim_body::environment::OFF.into(), ..Settings::default() });
    }
    let given: serde_json::Value = serde_json::from_str(text).map_err(|e| format!("SIMEE_ENVIRONMENT is not JSON: {e}"))?;
    let settings: Settings = serde_json::from_value(given.clone()).map_err(|e| format!("SIMEE_ENVIRONMENT: {e}"))?;
    let known = serde_json::to_value(&settings).map_err(|e| e.to_string())?;
    if let (Some(given), Some(known)) = (given.as_object(), known.as_object())
        && let Some(key) = given.keys().find(|k| !known.contains_key(*k) && !given[*k].is_null())
    {
        return Err(format!("SIMEE_ENVIRONMENT: unknown key `{key}`"));
    }
    settings.check()?;
    Ok(settings)
}

/// `SIMEE_BENCH_DEVICES`: how many phones the bench draws, 1 to 9.
fn bench_devices(text: &str) -> Result<usize, String> {
    match text.trim().parse::<usize>() {
        Ok(n @ 1..=9) => Ok(n),
        _ => Err(format!("SIMEE_BENCH_DEVICES is 1 to 9, not `{text}`")),
    }
}

fn scene_with(s: &mut State, settings: Settings) {
    scene_on(s, crate::demo, settings);
}

fn scene_on(s: &mut State, select: fn(&mut State), settings: Settings) {
    select(s);
    s.scene.view3d = Toggle { on: true, supported: true, ..Toggle::default() };
    s.scene.view3d.view = View::new(Preset::ThreeQuarter);
    s.scene.envfx.fix(&settings);
    s.scene.envfx.set_hud("still · snapshot");
    s.scene.envfx.readout = s.scene.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
    s.scene.envfx.started = None;
}

/// The environments' scenes, sorted by name.
pub static SCENES: &[crate::Scene] = &[
    ("environment", scene),
    ("environment-bench", bench_scene),
    ("environment-coated", coated_scene),
    ("environment-glare", glare_scene),
    ("environment-low", low_scene),
    ("environment-medium", medium_scene),
    ("environment-moving", moving_scene),
    ("environment-rain", rain_scene),
    ("forest", forest_scene),
    ("forest-low", forest_low_scene),
    ("forest-overcast", forest_overcast_scene),
    ("forest-walking", forest_walking_scene),
    ("highway-day", highway_day_scene),
    ("highway-mount", highway_mount_scene),
    ("highway-night", highway_night_scene),
    ("highway-rain", highway_rain_scene),
    ("jogging", jogging_scene),
    ("jogging-low", jogging_low_scene),
    ("jogging-moving", jogging_moving_scene),
    ("jogging-shade", jogging_shade_scene),
    ("jogging-watch", jogging_watch_scene),
    ("jogging-watch-swing", jogging_watch_swing_scene),
    ("night-city", night_city_scene),
    ("night-city-dim", night_city_dim_scene),
    ("night-city-low", night_city_low_scene),
    ("night-city-street", night_city_street_scene),
    ("sunlight-golden", sunlight_golden_scene),
    ("sunlight-noon", sunlight_noon_scene),
    ("sunlight-overcast", sunlight_overcast_scene),
];

// Daylight (#1378), the starter environment.

/// `--scene environment`: the starter environment on a phone in the 3D view at 3/4, at the time
/// and pose the snapshot pins.
pub fn scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), quality: Some(Quality::High), ..Settings::default() });
}

/// A glossy phone in the afternoon sun, turned so the glass mirrors it: the glint.
pub fn glare_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// The same sun on anti-reflective glass.
pub fn coated_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            coating: Some(sim_body::environment::Coating::AntiReflective),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// Rain on the glass.
pub fn rain_scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), weather: Some(Weather::Rain), quality: Some(Quality::High), ..Settings::default() });
}

/// Quality low, for the cost's comparison.
pub fn low_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Low),
            ..Settings::default()
        },
    );
}

/// Quality medium, for the cost's comparison.
pub fn medium_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Medium),
            ..Settings::default()
        },
    );
}

/// The hand's sway running, at the quality the governor holds: what the frame-time numbers are
/// measured on (`--frames`).
pub fn moving_scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), time_of_day: Some(16.2), heading: Some(31.0), ..Settings::default() });
    s.scene.envfx.started = Some(Instant::now());
}

// Direct sunlight (#1379).

/// Sunlight on a glossy phone at noon, tipped so the glass mirrors the sun: the worst case, the
/// screen washed out and the HUD saying so.
pub fn sunlight_noon_scene(s: &mut State) {
    scene_with(s, sunlight(12.0, |v| v.tilt = Some(35.0)));
}

/// Sunlight in the low golden-hour sun: warm light skimming the glass.
pub fn sunlight_golden_scene(s: &mut State) {
    scene_with(s, sunlight(17.4, |v| v.tilt = Some(5.0)));
}

/// The same noon under full cloud: no glint, a flat sky, contrast back.
pub fn sunlight_overcast_scene(s: &mut State) {
    scene_with(s, sunlight(12.0, |v| (v.tilt, v.cloud_cover) = (Some(35.0), Some(1.0))));
}

fn sunlight(hours: f32, f: impl FnOnce(&mut Settings)) -> Settings {
    let mut v = Settings { name: "sunlight".into(), time_of_day: Some(hours), quality: Some(Quality::High), ..Settings::default() };
    f(&mut v);
    v
}

// Night city lights (#1380).

/// `--scene night-city`: a phone held at the reading angle on a street at night, the streetlights
/// and the facades' lights mirrored in its glass as discs.
pub fn night_city_scene(s: &mut State) {
    scene_with(s, night(|_| {}));
}

/// Held upright, as when taking a photo or following a map: the glass mirrors the street and the
/// cars passing on it.
/// Seen face on, so the glass mirrors what is behind the viewer.
pub fn night_city_street_scene(s: &mut State) {
    // Turned a little, so a car in each lane is passing behind the viewer.
    scene_with(s, night(|v| (v.tilt, v.heading) = (Some(-2.0), Some(17.0))));
    s.scene.view3d.view = View::new(Preset::Front);
}

/// The same night at quality low, for the cost's comparison.
pub fn night_city_low_scene(s: &mut State) {
    scene_with(s, night(|v| v.quality = Some(Quality::Low)));
}

/// The same night with the screen at its floor (where Extra Dim takes it): the HUD's ratio settles.
pub fn night_city_dim_scene(s: &mut State) {
    scene_with(s, night(|v| v.brightness = Some(0.0)));
}

// A forest hike (#1381).

/// `--scene forest`: a hike at midday under the leaves, a sunfleck across the screen's lower half
/// (the pattern's time 0) and its top in shade.
pub fn forest_scene(s: &mut State) {
    scene_with(s, forest(|_| {}));
}

/// The same at quality low (one layer of leaves, hard edges), for the cost's comparison.
pub fn forest_low_scene(s: &mut State) {
    scene_with(s, forest(|v| v.quality = Some(Quality::Low)));
}

/// The same under full cloud: no sun through the gaps, so no flecks, and dimmer leaves.
pub fn forest_overcast_scene(s: &mut State) {
    scene_with(s, forest(|v| v.cloud_cover = Some(1.0)));
}

/// The walk running at the quality the governor holds: the flecks sweep down the screen
/// (`--frames`).
pub fn forest_walking_scene(s: &mut State) {
    scene_with(s, forest(|v| v.quality = None));
    s.scene.envfx.started = Some(Instant::now());
}

// A highway drive (#1382).

fn drive_scene(s: &mut State, settings: Settings) {
    crate::bodies::carplay_scene(s);
    s.scene.view3d = Toggle { on: true, supported: true, ..Toggle::default() };
    s.scene.view3d.view = View::new(Preset::Front);
    pin_drive(s, &settings);
}

fn pin_drive(s: &mut State, settings: &Settings) {
    s.scene.envfx.fix(settings);
    s.scene.envfx.set_hud("still · snapshot");
    s.scene.envfx.readout = s.scene.envfx.resolved.as_ref().and_then(|r| contrast_text(r, DRIVE_AT));
    s.scene.envfx.started = None;
    s.scene.envfx.pinned_at = Some(DRIVE_AT);
}

/// `--scene highway-day`: the afternoon sun over the driver's shoulder, the road curving.
pub fn highway_day_scene(s: &mut State) {
    drive_scene(s, highway(16.5, Weather::Clear));
}

/// `--scene highway-night`: the head unit at night brightness, the cabin's ambient light, oncoming
/// headlights over the median.
pub fn highway_night_scene(s: &mut State) {
    drive_scene(s, highway(22.0, Weather::Clear));
}

/// `--scene highway-rain`: a gray afternoon, the wipers and the water between their passes.
pub fn highway_rain_scene(s: &mut State) {
    drive_scene(s, highway(16.5, Weather::Rain));
}

/// `--scene highway-mount`: a phone in a dash mount on the same drive, the glass mirroring the
/// cabin and the sun through its windows.
pub fn highway_mount_scene(s: &mut State) {
    crate::demo(s);
    s.scene.view3d = Toggle { on: true, supported: true, ..Toggle::default() };
    s.scene.view3d.view = View::new(Preset::ThreeQuarter);
    pin_drive(s, &highway(16.5, Weather::Clear));
}

// Jogging on a trail (#1383).

/// Jogging on the trail with a phone in the hand, paused mid-run in the sun (the trail's streak
/// at that phase behind a sharp screen).
pub fn jogging_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 5.0, Quality::High));
}

/// The same run a few seconds earlier, under the trees: the glass in shade.
pub fn jogging_shade_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 1.5, Quality::High));
}

/// The same run at quality low, for the cost's comparison: one sharp sample of the trail.
pub fn jogging_low_scene(s: &mut State) {
    scene_with(s, jogging(Hold::Hand, 5.0, Quality::Low));
}

/// An Apple Watch raised for a glance, in the sun.
pub fn jogging_watch_scene(s: &mut State) {
    scene_on(s, crate::bodies::apple_watch_scene, jogging(Hold::Wrist, 9.0, Quality::High));
}

/// The watch between glances: the arm swinging, the wrist turned away and the trail smeared.
pub fn jogging_watch_swing_scene(s: &mut State) {
    scene_on(s, crate::bodies::apple_watch_scene, jogging(Hold::Wrist, 6.0, Quality::High));
}

/// The run going, at the quality the governor holds: what the frame-time numbers are measured on
/// (`--frames`).
pub fn jogging_moving_scene(s: &mut State) {
    scene_with(s, Settings { name: "jogging".into(), hold: Some(Hold::Hand), ..Settings::default() });
    s.scene.envfx.started = Some(Instant::now());
}

#[cfg(test)]
mod tests {
    use super::super::{Live, draw_of, hud, sample};
    use super::*;
    use std::time::Duration;

    /// #1384: the bench takes the saved settings' JSON or `off`, and refuses what it can't measure
    /// as asked rather than measuring something else.
    #[test]
    fn the_bench_scene_takes_settings_and_refuses_a_misspelt_key() {
        let low = bench_settings(r#"{"name": "daylight", "quality": "low"}"#).expect("ok");
        assert_eq!((low.name.as_str(), low.quality), ("daylight", Some(Quality::Low)));
        assert!(bench_settings("off").expect("off").is_off());
        assert!(bench_settings("").expect("off").is_off());
        let rain = bench_settings(r#"{"name": "daylight", "weather": "rain", "quality": null}"#).expect("ok");
        assert_eq!((rain.weather, rain.quality), (Some(Weather::Rain), None));
        let typo = bench_settings(r#"{"name": "daylight", "render_quality": "low"}"#).expect_err("unknown key");
        assert!(typo.contains("render_quality"), "{typo}");
        assert!(bench_settings(r#"{"name": "moonlight"}"#).expect_err("unknown").contains("daylight"));
        assert!(bench_settings(r#"{"name": "daylight", "time_of_day": 30}"#).is_err());
        assert!(bench_settings("{nope").expect_err("not json").contains("not JSON"));
        assert_eq!(bench_devices("4"), Ok(4));
        assert!(bench_devices("0").is_err() && bench_devices("10").is_err() && bench_devices("x").is_err());
    }

    #[test]
    fn the_contrast_line_comes_back_when_the_3d_view_is_toggled_or_sunlight_is_set_with_it_off() {
        let has = |s: &State| s.scene.envfx.hud.is_some() && s.scene.envfx.readout.is_some();
        let mut s = crate::init();
        sunlight_noon_scene(&mut s);
        s.scene.envfx.hud = None;
        assert!(sample(&mut s, 10.0) && has(&s), "shown at once");
        s.scene.view3d.on = false;
        assert!(sample(&mut s, 11.0), "hiding the view clears the HUD");
        assert!(s.scene.envfx.hud.is_none() && s.scene.envfx.readout.is_some(), "the held readout is kept");
        s.scene.view3d.on = true;
        assert!(sample(&mut s, 12.0) && has(&s), "toggled back on: the contrast line returns");
        assert!(hud(&s, None).is_some());
        // Settings set while the view is off: the readout waits for the view.
        s.scene.view3d.on = false;
        let _ = sample(&mut s, 13.0);
        s.scene.envfx.fix(&sunlight(12.0, |v| v.tilt = Some(35.0)));
        s.scene.envfx.readout = s.scene.envfx.resolved.as_ref().and_then(|r| contrast_text(r, 0.0));
        s.scene.view3d.on = true;
        let _ = sample(&mut s, 14.0);
        assert!(has(&s));
    }

    #[test]
    fn the_hud_rates_the_screen_against_the_street() {
        let mut s = crate::init();
        night_city_scene(&mut s);
        let line = s.scene.envfx.readout.clone().expect("a readout");
        assert!(line.contains("to the street") && line.ends_with("glaring"), "{line}");
        night_city_dim_scene(&mut s);
        assert!(s.scene.envfx.readout.as_deref().is_some_and(|l| l.ends_with("balanced")), "{:?}", s.scene.envfx.readout);
        assert!(hud(&s, None).is_some());
    }

    #[test]
    fn the_forest_scenes_pin_the_quality_and_the_walk_runs() {
        let mut s = crate::init();
        forest_scene(&mut s);
        let r = s.scene.envfx.resolved().expect("on");
        assert_eq!((r.name, r.quality), ("forest", Some(Quality::High)));
        assert!(s.scene.envfx.readout.as_deref().is_some_and(|l| l.contains("sunfleck")));
        forest_low_scene(&mut s);
        assert_eq!(s.scene.envfx.resolved().and_then(|r| r.quality), Some(Quality::Low));
        forest_overcast_scene(&mut s);
        assert_eq!(s.scene.envfx.resolved().map(|r| r.sun_lux), Some(0.0));
        assert!(s.scene.envfx.readout.as_deref().is_some_and(|l| l.ends_with("no sun through the leaves")), "{:?}", s.scene.envfx.readout);
        forest_walking_scene(&mut s);
        assert!(s.scene.envfx.started.is_some() && s.scene.envfx.resolved().is_some_and(|r| r.quality.is_none()));
    }

    /// The `--snap` scenes: a head unit by day, at night and in the rain, a phone in a mount, each
    /// drawn at the pinned moment with the contrast line.
    #[test]
    fn the_highway_scenes_pin_a_moment_of_the_drive() {
        for (scene, night, rain) in [
            (highway_day_scene as fn(&mut State), false, false),
            (highway_night_scene, true, false),
            (highway_rain_scene, false, true),
            (highway_mount_scene, false, false),
        ] {
            let mut s = crate::init();
            scene(&mut s);
            let r = s.scene.envfx.resolved().expect("on").clone();
            assert_eq!(r.name, "highway");
            assert_eq!(r.night() > 0.5, night);
            assert_eq!(r.drive.expect("drive").rain > 0.0, rain);
            assert!(s.scene.envfx.readout.is_some(), "the contrast line");
            let a = draw_of(&s).expect("drawn");
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(draw_of(&s), Some(a.clone()), "a pinned moment, not the clock's");
            assert_eq!(a.uniform[66], 30.0 * DRIVE_AT);
        }
        assert!(Live::default().pinned_at.is_none());
    }
}
