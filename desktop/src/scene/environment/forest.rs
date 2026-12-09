//! Forest hike (#1381) in the 3D view: the canopy's slot of the uniform for
//! `environment_forest.wgsl`, the shade-and-sunfleck readout, and the scenes.

use std::time::Instant;

use sim_body::environment::{Quality, Resolved, Settings};

use super::scene_with;
use crate::State;

/// The shared block's tag under a canopy (environment_forest.wgsl's `FOREST_KIND`).
pub const KIND: u32 = 2;
/// How many of the shared block's vec4s it takes.
pub const VEC4: usize = 1;

/// Tags the shared block and writes the canopy into it (`fr.env_extra[0]`); nothing without one.
pub fn pack(r: &Resolved, u: &mut [f32]) {
    let Some(c) = r.canopy else { return };
    super::block(u, KIND, VEC4)(0, [c.cover, 1.0 / c.fleck_m(), c.wind, c.walk]);
}

/// Under a canopy the screen reads two ways at once: in the leaves' shade and in a sunfleck.
pub fn readout(r: &Resolved, seconds: f32) -> Option<String> {
    let (shade, fleck) = r.dapple_contrast(r.motion.pose(seconds))?;
    if r.sun_lux <= 0.0 {
        return Some(format!("contrast {shade:.1}:1 · no sun through the leaves"));
    }
    Some(format!("contrast {shade:.1}:1 in shade · {fleck:.1}:1 in a sunfleck"))
}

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

pub(super) fn forest(f: impl FnOnce(&mut Settings)) -> Settings {
    let mut v = Settings { name: "forest".into(), quality: Some(Quality::High), ..Settings::default() };
    f(&mut v);
    v
}

#[cfg(test)]
mod tests {
    use super::super::{contrast_text, pack as pack_all, stage};
    use super::*;

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn the_forest_canopy_reaches_the_uniform_and_the_hud_reads_shade_and_fleck() {
        let r = resolved(forest(|_| {}));
        let d = pack_all(&r, Quality::High, 0.0);
        let c = sim_body::environment::FOREST_CANOPY;
        assert_eq!(d.kind(), KIND, "the shared block is the canopy's");
        assert_eq!(d.uniform[60..64], [c.cover, 1.0 / c.fleck_m(), c.wind, c.walk], "the canopy's slot");
        assert!(d.uniform[61] > 5.0 && d.uniform[61] < 12.0, "flecks about a phone across: {}", d.uniform[61]);
        // Other environments leave the block untagged, which the shader reads as no canopy.
        let open = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert_eq!(pack_all(&open, Quality::High, 0.0).kind(), 0);
        assert_eq!(pack_all(&open, Quality::High, 0.0).uniform[56..64], [0.0; 8]);
        // The walk moves the pose, so the view keeps drawing.
        assert!(r.motion.moves());
        assert_ne!(pack_all(&r, Quality::High, 0.4).uniform[24..36], d.uniform[24..36]);
        let line = contrast_text(&r, 0.0).expect("a forest has a readout");
        assert!(line.contains("in shade") && line.contains("in a sunfleck"), "{line}");
        // The stage under the leaves is green, not the open sky's blue.
        let st = stage(&r);
        assert!(st[1] > st[0] && st[1] > st[2], "{st:?}");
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
}
