//! Jogging (#1383) in the 3D view: the run's block of the uniform for `environment_jog.wgsl`
//! (the trail drawn behind the device), the runner's readout, and the scenes.

use std::time::Instant;

use sim_body::environment::{Gait, Hold, Quality, Resolved, Settings};

use super::{scene_on, scene_with, verdict};
use crate::State;

/// The shared block's tag on a run (environment_jog.wgsl's `JOG_KIND`).
pub const KIND: u32 = 4;
/// How many of the shared block's vec4s it takes: the trail's switch, shade, roll and distance, then the world's shift and
/// streak.
pub const VEC4: usize = 2;
/// The samples the trail's streak takes at low, medium and high (environment_jog.wgsl's
/// `JOG_TAPS_*`).
#[cfg(test)]
pub(super) const TAPS: [u32; 3] = [1, 4, 8];
/// Meters run wrap at this in the uniform, so the trail's texture keeps its precision (a multiple
/// of the shade's 7 m spacing).
pub(super) const RUN_WRAP: f32 = 3500.0;

/// Tags the shared block and writes the run into it, `seconds` into the motion (nothing without a
/// gait).
pub fn pack(r: &Resolved, seconds: f32, u: &mut [f32]) {
    let Some(g) = r.motion.gait else { return };
    let t = r.motion.time(seconds);
    let mut put = super::block(u, KIND, VEC4);
    // A paused moment keeps its streak: the snapshot shows how the trail smears at that phase,
    // and the screen, never blurred, is what there is to inspect.
    let (shift, blur) = (g.world_shift(t), g.blur(t));
    put(0, [1.0, r.sun_share(seconds), -g.wobble(t).to_radians(), g.distance(t).rem_euclid(RUN_WRAP)]);
    put(1, [shift[0], shift[1], blur[0], blur[1]]);
}

/// A runner's line says what the moment is: in sun or shade, and for a watch whether it is raised
/// for a glance, as well as the contrast the screen keeps then.
pub fn readout(r: &Resolved, g: Gait, seconds: f32) -> String {
    let t = r.motion.time(seconds);
    let c = r.contrast_at_time(seconds);
    let light = if r.sun_share(seconds) >= 0.5 { "sun" } else { "shade" };
    let glance = match g.hold {
        Hold::Wrist if g.glance(t) >= 0.5 => " · glancing",
        Hold::Wrist => " · arm swinging",
        Hold::Hand => "",
    };
    format!("{light}{glance} · contrast {c:.1}:1 · {}", verdict(c))
}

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

/// `jogging` paused `at` seconds into the run.
pub(super) fn jogging(hold: Hold, at: f32, quality: Quality) -> Settings {
    Settings {
        name: "jogging".into(),
        hold: Some(hold),
        paused: Some(true),
        motion_time: Some(at),
        quality: Some(quality),
        ..Settings::default()
    }
}

#[cfg(test)]
mod tests {
    use super::super::{EXTRA_AT as BASE, contrast_text, pack as pack_all};
    use super::*;

    fn resolved(s: Settings) -> Resolved {
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn a_runner_draws_the_trail_moved_against_the_device_and_shades_the_glass() {
        let r = resolved(jogging(Hold::Hand, 5.0, Quality::High));
        let d = pack_all(&r, Quality::High, 0.0);
        assert!(d.carried(), "a runner is carried along the trail, on no floor");
        let g = r.motion.gait.expect("a gait");
        let u = &d.uniform[BASE * 4..BASE * 4 + 8];
        assert_eq!(u[0], 1.0);
        assert_eq!(u[1], r.sun_share(0.0), "the sun the glass gets: the device's");
        assert!((u[3] - g.distance(5.0)).abs() < 1e-3, "the paused moment's distance, {}", u[3]);
        assert_eq!([u[4], u[5]], g.world_shift(5.0), "the world against the device");
        assert_eq!([u[6], u[7]], g.blur(5.0), "and its streak at that phase");
        // Paused, every frame is the same picture; running, the world moves.
        assert_eq!(pack_all(&r, Quality::High, 3.0), d);
        let running = resolved(Settings { name: "jogging".into(), ..Settings::default() });
        assert_ne!(
            pack_all(&running, Quality::High, 0.1).uniform[BASE * 4..BASE * 4 + 8],
            pack_all(&running, Quality::High, 0.2).uniform[BASE * 4..BASE * 4 + 8]
        );
        // The distance wraps, so the trail's texture keeps its precision over a long run.
        assert!(pack_all(&running, Quality::High, 2.0 * 3600.0).uniform[BASE * 4 + 3] < RUN_WRAP);
        // Nothing else draws a backdrop.
        let day = resolved(Settings { name: "daylight".into(), ..Settings::default() });
        assert!(!pack_all(&day, Quality::High, 1.0).carried());
        assert_eq!(pack_all(&day, Quality::High, 1.0).uniform[BASE * 4..BASE * 4 + 8], [0.0; 8]);
    }

    #[test]
    fn the_jogging_scenes_hold_the_moments_they_name() {
        let line = |settings: Settings| contrast_text(&resolved(settings), 0.0).expect("a runner's line");
        assert!(line(jogging(Hold::Hand, 5.0, Quality::High)).starts_with("sun · contrast"));
        assert!(line(jogging(Hold::Hand, 1.5, Quality::High)).starts_with("shade · contrast"));
        assert!(line(jogging(Hold::Wrist, 9.0, Quality::High)).starts_with("sun · glancing"));
        assert!(line(jogging(Hold::Wrist, 6.0, Quality::High)).starts_with("sun · arm swinging"));
        // A swinging arm streaks the trail more than a raised watch does.
        let streak = |at: f32| {
            let d = pack_all(&resolved(jogging(Hold::Wrist, at, Quality::High)), Quality::High, 0.0);
            d.uniform[BASE * 4 + 6].hypot(d.uniform[BASE * 4 + 7])
        };
        assert!(streak(6.0) > streak(9.0), "{} vs {}", streak(6.0), streak(9.0));
    }
}
