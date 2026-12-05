//! Highway drive (#1382) in the 3D view: the drive's block of the uniform for
//! `environment_highway.wgsl`, and the scenes pinned at a moment of the drive.

use sim_core::environment::{Quality, Resolved, Settings, Weather};

use super::contrast_text;
use crate::State;

/// Where the drive's vec4s start in the frame uniform's `env`: after jogging's.
pub const BASE: usize = super::jog::BASE + super::jog::VEC4;
/// How many it takes: on, night, the windshield's rain and the road's curvature, then the car's
/// heading, speed and distance (environment_highway.wgsl reads `fr.env[24]` and `fr.env[25]`).
pub const VEC4: usize = 2;

/// Writes the drive into the uniform `u`, `t` seconds in (all zero off the road).
pub fn pack(r: &Resolved, t: f32, u: &mut [f32]) {
    let Some(d) = &r.drive else { return };
    let mut put = |i: usize, v: [f32; 4]| u[(BASE + i) * 4..(BASE + i) * 4 + 4].copy_from_slice(&v);
    put(0, [1.0, r.night(), d.rain, d.curvature_at(t)]);
    put(1, [d.heading_at(t).to_radians(), d.speed, d.speed * t, 0.0]);
}

/// The highway (#1382) at `hours` under `weather`, from a CarPlay head unit in its cabin, straight
/// on so the windshield is in view.
pub(super) fn highway(hours: f32, weather: Weather) -> Settings {
    Settings {
        name: "highway".into(),
        time_of_day: Some(hours),
        weather: Some(weather),
        quality: Some(Quality::High),
        ..Settings::default()
    }
}

/// The seconds of motion a highway scene is pinned at: an oncoming car near, the wipers mid-sweep,
/// the road starting a bend.
pub(super) const DRIVE_AT: f32 = 5.6;

fn drive_scene(s: &mut State, settings: Settings) {
    crate::carplay_scene(s);
    s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
    s.view3d.view = super::super::View::new(super::super::Preset::Front);
    pin_drive(s, &settings);
}

fn pin_drive(s: &mut State, settings: &Settings) {
    s.envfx.fix(settings);
    s.envfx.set_hud("still · snapshot");
    s.envfx.readout = s.envfx.resolved.as_ref().and_then(|r| contrast_text(r, DRIVE_AT));
    s.envfx.started = None;
    s.envfx.pinned_at = Some(DRIVE_AT);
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
    s.view3d = super::super::Toggle { on: true, supported: true, ..super::super::Toggle::default() };
    s.view3d.view = super::super::View::new(super::super::Preset::ThreeQuarter);
    pin_drive(s, &highway(16.5, Weather::Clear));
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::super::{Live, draw_of, pack as pack_all};
    use super::*;

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    /// #1382: the drive's slots carry the night, the windshield's rain, the curve and how far the car
    /// has gone, and the sun turns with the road; every other environment leaves them zero.
    #[test]
    fn the_highway_reaches_the_uniform_and_turns_the_sun_with_the_road() {
        let day = resolved(highway(16.5, Weather::Clear));
        let d = pack_all(&day, Quality::High, 3.0);
        assert_eq!((d.uniform[96], d.uniform[97], d.uniform[98]), (1.0, 0.0, 0.0), "on, day, a dry windshield");
        let drive = day.drive.expect("drive");
        assert_eq!(d.uniform[99], drive.curvature_at(3.0));
        assert_eq!((d.uniform[101], d.uniform[102]), (30.0, 90.0), "30 m/s for 3 s");
        assert_ne!(pack_all(&day, Quality::High, 9.0).uniform[4..7], d.uniform[4..7], "the sun moves as the road turns");
        let wet_night = resolved(Settings { time_of_day: Some(22.0), weather: Some(Weather::Rain), ..highway(0.0, Weather::Clear) });
        let n = pack_all(&wet_night, Quality::Low, 0.0);
        assert_eq!((n.uniform[97], n.uniform[98]), (1.0, 1.0), "night, rain on the windshield");
        assert_eq!(n.uniform[11], 0.0, "and none on the device's glass");
        assert!(n.uniform[40] > 1.0 && n.uniform[43] == 1.0, "the cabin's ambient strip is on: {:?}", &n.uniform[36..44]);
        assert_eq!(d.uniform[40], 0.0, "and out by day");
        let elsewhere = pack_all(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), Quality::High, 3.0);
        assert!(elsewhere.uniform[96..104].iter().all(|v| *v == 0.0));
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
            let r = s.envfx.resolved().expect("on").clone();
            assert_eq!(r.name, "highway");
            assert_eq!(r.night() > 0.5, night);
            assert_eq!(r.drive.expect("drive").rain > 0.0, rain);
            assert!(s.envfx.readout.is_some(), "the contrast line");
            let a = draw_of(&s).expect("drawn");
            std::thread::sleep(Duration::from_millis(5));
            assert_eq!(draw_of(&s), Some(a.clone()), "a pinned moment, not the clock's");
            assert_eq!(a.uniform[102], 30.0 * DRIVE_AT);
        }
        assert!(Live::default().pinned_at.is_none());
    }
}
