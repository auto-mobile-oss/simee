//! Direct sunlight (#1379) in the 3D view: its `--scene`s. Its readout is the parent's contrast
//! line (shared with the highway), and it packs nothing of its own.

use sim_body::environment::{Quality, Settings};

use super::scene_with;
use crate::State;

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

#[cfg(test)]
mod tests {
    use super::super::{contrast_text, hud, pack, sample};
    use super::*;
    use sim_body::environment::Resolved;

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn sunlight_reaches_the_uniform_and_the_readout_follows_the_glare() {
        let on = |f: &dyn Fn(&mut Settings)| resolved(sunlight(12.0, f));
        let glint = on(&|v| v.tilt = Some(35.0));
        let d = pack(&glint, Quality::High, 0.0);
        assert_eq!(d.uniform[52..56], [0.0, 1.0, 1.0, 1.0], "wet, intensity, no lenses");
        // A held device is steady: the pose at any time is the same, so the view needn't redraw.
        assert!(!glint.motion.moves());
        assert_eq!(pack(&glint, Quality::High, 9.0).uniform[24..36], d.uniform[24..36]);
        // Polarized lenses: less reflected light, and Malus's share of the screen's own.
        let lens = on(&|v| (v.polarized, v.roll) = (Some(true), Some(45.0)));
        let l = pack(&lens, Quality::High, 0.0);
        assert!(
            (l.uniform[54] - sim_body::environment::POLARIZED_GLARE).abs() < 1e-6 && (l.uniform[55] - 0.5).abs() < 1e-3,
            "{:?}",
            &l.uniform[52..56]
        );
        let washed = contrast_text(&glint, 0.0).expect("sunlight has a readout");
        assert!(washed.contains("washed out"), "{washed}");
        // Under full cloud the same tilt reflects a flat sky: a dim screen is only fit for large text, a bright one reads.
        let gray = |b: f32| {
            contrast_text(&on(&|v| (v.tilt, v.cloud_cover, v.brightness) = (Some(35.0), Some(1.0), Some(b))), 0.0).expect("readout")
        };
        assert!(gray(0.5).contains("large text only"), "{}", gray(0.5));
        assert!(gray(1.0).contains("readable"), "{}", gray(1.0));
        assert_eq!(contrast_text(&resolved(Settings { name: "daylight".into(), ..Settings::default() }), 0.0), None);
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
}
