//! Highway drive (#1382) in the 3D view: the drive's block of the uniform for
//! `environment_highway.wgsl`, and the settings and the moment its scenes pin.

use sim_body::environment::{Quality, Resolved, Settings, Weather};

/// The shared block's tag on the road (environment_highway.wgsl's `HIGHWAY_KIND`).
pub(crate) const KIND: u32 = 3;
/// How many of the shared block's vec4s it takes: on, night, the windshield's rain and the road's
/// curvature, then the car's heading, speed and distance (environment_highway.wgsl reads
/// `fr.env_extra[0]` and `[1]`).
pub(crate) const VEC4: usize = 2;

/// Tags the shared block and writes the drive into it, `t` seconds in (nothing off the road).
pub(crate) fn pack(r: &Resolved, t: f32, u: &mut [f32]) {
    let Some(d) = &r.drive else { return };
    let mut put = super::block(u, KIND, VEC4);
    put(0, [1.0, r.night(), d.rain, d.curvature_at(t)]);
    put(1, [d.heading_at(t).to_radians(), d.speed, d.speed * t, 0.0]);
}

/// The highway (#1382) at `hours` under `weather`, from a CarPlay head unit in its cabin, straight
/// on so the windshield is in view.
pub fn highway(hours: f32, weather: Weather) -> Settings {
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
pub const DRIVE_AT: f32 = 5.6;

#[cfg(test)]
mod tests {
    use super::super::pack_on_dark as pack_all;
    use super::*;

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    /// #1382: the drive's slots carry the night, the windshield's rain, the curve and how far the car
    /// has gone, and the sun turns with the road; every other environment leaves the block untagged.
    #[test]
    fn the_highway_reaches_the_uniform_and_turns_the_sun_with_the_road() {
        let day = resolved(highway(16.5, Weather::Clear));
        let d = pack_all(&day, Quality::High, 3.0);
        assert_eq!(d.kind(), KIND, "the shared block is the drive's");
        assert_eq!((d.uniform[60], d.uniform[61], d.uniform[62]), (1.0, 0.0, 0.0), "on, day, a dry windshield");
        let drive = day.drive.expect("drive");
        assert_eq!(d.uniform[63], drive.curvature_at(3.0));
        assert_eq!((d.uniform[65], d.uniform[66]), (30.0, 90.0), "30 m/s for 3 s");
        assert_ne!(pack_all(&day, Quality::High, 9.0).uniform[4..7], d.uniform[4..7], "the sun moves as the road turns");
        let wet_night = resolved(Settings { time_of_day: Some(22.0), weather: Some(Weather::Rain), ..highway(0.0, Weather::Clear) });
        let n = pack_all(&wet_night, Quality::Low, 0.0);
        assert_eq!((n.uniform[61], n.uniform[62]), (1.0, 1.0), "night, rain on the windshield");
        assert_eq!(n.uniform[11], 0.0, "and none on the device's glass");
        assert!(n.uniform[40] > 1.0 && n.uniform[43] == 1.0, "the cabin's ambient strip is on: {:?}", &n.uniform[36..44]);
        assert_eq!(d.uniform[40], 0.0, "and out by day");
        let elsewhere = pack_all(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), Quality::High, 3.0);
        assert_eq!(elsewhere.kind(), 0);
        assert!(elsewhere.uniform[56..68].iter().all(|v| *v == 0.0));
    }
}
