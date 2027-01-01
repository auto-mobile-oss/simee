//! Night city lights in the 3D view (#1380): packs `sim_body::environment::city`'s lights for
//! `environment_city.wgsl`, tints the stage for eyes adapted to the dark, and has the scenes' settings.
//! The parent module calls in at three places: `pack`, `stage` and the HUD's readout.

use sim_body::environment::city::{City, NAME};
use sim_body::environment::{Quality, Resolved, Settings};

/// The shared block's tag in the city (environment_city.wgsl's `CITY_KIND`).
pub(crate) const KIND: u32 = 1;
/// How many of the shared block's vec4s it takes.
pub(crate) const VEC4: usize = 7;

/// The fields of lights the backdrop draws at low, medium and high (environment_city.wgsl's
/// `CITY_BACKDROP_FIELDS_*`): the street's, and at high the farther blocks' behind them (#1480).
#[cfg(test)]
pub(super) const BACKDROP_FIELDS: [u32; 3] = [1, 1, 2];

/// The luminance the stage is exposed for: an eye adapted to a lit street sees its sky glow,
/// where the daylight stage's exposure (4000 cd/m²) would show black.
pub(crate) const ADAPTED_NITS: f32 = 2.0;

/// Tags the shared block and writes the city's lights into it (nothing with no city, which the
/// shader reads as none).
pub(crate) fn pack(r: &Resolved, u: &mut [f32]) {
    let Some(c) = r.city.as_ref() else { return };
    let mut put = super::block(u, KIND, VEC4);
    let on = if c.lit > 0.0 { 1.0 } else { 0.0 };
    put(0, [on, c.blur, c.field_nits, c.density]);
    let mut cumulative = 0.0;
    for (i, hue) in c.palette.iter().enumerate() {
        cumulative += hue.share;
        put(1 + i, [hue.rgb[0], hue.rgb[1], hue.rgb[2], cumulative]);
    }
    let t = &c.traffic;
    put(5, [t.speed, t.headlight_nits, t.taillight_nits, t.density]);
    put(6, [t.lane, t.lane_gap, t.pair, c.heading]);
}

/// The stage under the city's sky: its glow seen by a dark-adapted eye, a quarter of the way from
/// the window's dark, `bg` (the daylight stage's rule, at the night's exposure).
pub(crate) fn stage(r: &Resolved, _: &City, bg: [f32; 3]) -> [f32; 3] {
    let expose = |nits: f32| 1.0 - (-nits / ADAPTED_NITS).exp();
    let sky = [0, 1, 2].map(|i| expose(0.5 * (r.horizon[i] + r.zenith[i])));
    [0, 1, 2].map(|i| bg[i] + 0.45 * (sky[i] - bg[i]))
}

/// The HUD's line: the screen against the street it is read in.
pub(crate) fn readout(r: &Resolved, c: &City) -> String {
    sim_body::environment::city::readout(r, c)
}

/// A street at night at quality high, but for what `f` changes.
pub fn night(f: impl FnOnce(&mut Settings)) -> Settings {
    let mut v = Settings { name: NAME.into(), quality: Some(Quality::High), ..Settings::default() };
    f(&mut v);
    v
}

#[cfg(test)]
mod tests {
    /// The shader's exposure window is this module's.
    #[test]
    fn the_shader_adapts_to_the_same_window_as_the_stage() {
        let c = format!("const CITY_ADAPTED: f32 = {:?};", super::ADAPTED_NITS);
        assert!(super::super::super::gpu::SCENE_WGSL.contains(&c), "environment_city.wgsl should say {c}");
    }

    use super::super::{Draw, EXTRA_AT as BASE, EXTRA_VEC4, pack_on_dark as pack_all};
    use super::*;

    fn resolved(f: impl FnOnce(&mut Settings)) -> Resolved {
        night(f).resolve().expect("ok").expect("on")
    }

    fn draw(f: impl FnOnce(&mut Settings)) -> Draw {
        let r = resolved(f);
        pack_all(&r, Quality::High, 0.0)
    }

    #[test]
    fn the_city_block_is_where_the_shader_reads_it() {
        let wgsl = super::super::super::gpu::SCENE_WGSL;
        assert!(wgsl.contains(&format!("const CITY_KIND: u32 = {KIND}u;")), "environment_city.wgsl's CITY_KIND is KIND");
        assert!(wgsl.contains(&format!("env_extra: array<vec4f, {EXTRA_VEC4}>,")), "scene.wgsl's shared block is EXTRA_VEC4 long");
    }

    #[test]
    fn the_citys_lights_reach_the_uniform() {
        let d = draw(|_| {});
        assert_eq!(d.kind(), KIND, "the shared block is the city's");
        let at = |i: usize| &d.uniform[(BASE + i) * 4..(BASE + i) * 4 + 4];
        assert_eq!(at(0)[0], 1.0, "on");
        assert!(at(0)[1] > 0.007 && at(0)[1] < 0.01, "the eye's blur: {}", at(0)[1]);
        assert!(at(0)[2] > 100.0 && at(0)[3] > 0.0);
        // The palette's cumulative shares end at one, rising.
        let shares: Vec<f32> = (1..=4).map(|i| at(i)[3]).collect();
        assert!(shares.windows(2).all(|w| w[1] > w[0]) && (shares[3] - 1.0).abs() < 1e-5, "{shares:?}");
        assert!(at(5)[0] > 0.0 && at(5)[1] > at(5)[2], "cars move; headlights outshine taillights");
        assert!(at(6)[0] < 0.0, "the street is below the eye");
        // The streetlights fill the two lamp slots, on.
        assert_eq!((d.uniform[43], d.uniform[51]), (1.0, 1.0));
        // The screen is dimmed for the night.
        assert!(d.uniform[23] < 60.0, "{}", d.uniform[23]);
    }

    #[test]
    fn other_environments_and_the_citys_daytime_leave_the_block_empty() {
        let day = Settings { name: "daylight".into(), ..Settings::default() }.resolve().expect("ok").expect("on");
        let d = pack_all(&day, Quality::High, 0.0);
        assert_eq!(d.kind(), 0);
        assert!(d.uniform[BASE * 4..].iter().all(|v| *v == 0.0));
        let noon = draw(|v| v.time_of_day = Some(13.0));
        assert_eq!(noon.uniform[BASE * 4], 0.0, "the lights are off by day");
    }

    #[test]
    fn the_night_stage_is_darker_than_the_days_and_warm() {
        let night = draw(|_| {}).stage;
        let day =
            pack_all(&Settings { name: "daylight".into(), ..Settings::default() }.resolve().expect("ok").expect("on"), Quality::High, 0.0)
                .stage;
        assert!(night.iter().sum::<f32>() < day.iter().sum::<f32>(), "{night:?} {day:?}");
        assert!(night[0] > night[2], "the sky glow is warm: {night:?}");
        assert!(night.iter().all(|c| (0.0..=1.0).contains(c)));
    }
}
