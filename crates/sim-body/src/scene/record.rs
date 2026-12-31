//! The scene on a fixed clock, for a recorder (`scene_record`): a script's edits applied at the
//! times its plan gives, each over its own duration and ease ([`super::motion`]), read at any
//! frame time. Pure and stepless: [`Track::pose`] at `t` is a function of the edits applied, never
//! of how often or how late it is asked, so a take renders the same on any host and any run.
//!
//! The track follows one device: its camera, its flip and spin, and its hinge. Edits for other
//! devices still go through the scene (so a `reset` or a camera move lands) but aren't drawn.
//! A change restarts only the motions whose target changed, so a flip already turning isn't
//! restarted by a camera step. The desktop window moves its view by the same [`steer`], so a take
//! of a script lands overlapping steps where the window does (#2309).

use super::camera::{Camera, Turn};
use super::describe::camera_of;
use super::motion::{DURATION, Ease, Lerp, Motion};
use super::raster;
use super::{Edit, Scene, Studio};

/// Most frames one take renders.
pub const MAX_FRAMES: u64 = 36_000;
/// The highest frame rate.
pub const MAX_FPS: u32 = 120;
/// The default.
pub const DEFAULT_FPS: u32 = 30;

/// How many frames a take of `total_ms` has at `fps`: one at 0 and one every `1/fps` s up to and
/// including `total_ms` (the last change's end is drawn).
pub fn frame_count(total_ms: u64, fps: u32) -> u64 {
    total_ms * u64::from(fps) / 1000 + 1
}

/// Where frame `index` is on the take's clock, milliseconds (rounded down).
pub fn frame_ms(index: u64, fps: u32) -> u64 {
    index * 1000 / u64::from(fps.max(1))
}

/// What a take holds at its peak on top of the pictures (the scene, the mesh, the buffers around
/// the encoder), bytes.
const BASE_MEMORY: u64 = 64 << 20;
/// The share of the host's available memory a take may plan to use: the rest is for the system
/// and the processes already running.
const MEMORY_SHARE: (u64, u64) = (4, 5);

/// The bytes a take holds at its peak: `threads` frames drawn at once (each the draw's
/// [`raster::working_bytes`] and its picture, 4 bytes a pixel, or 8 for a 16-bit one), and an
/// encoder holding `encoder_pixel_bytes` per pixel (its input, its YUV copy and its references:
/// none for a PNG sequence). A pure estimate from the settings, so it is the same on every host.
pub fn peak_memory_bytes(size: (u32, u32), ss: Option<u32>, threads: usize, deep: bool, encoder_pixel_bytes: u64) -> u64 {
    let (w, h) = raster::clamp_size(size);
    let pixels = u64::from(w) * u64::from(h);
    let picture = pixels * if deep { 8 } else { 4 };
    let frame = raster::working_bytes(size, ss) + picture;
    BASE_MEMORY + frame * threads.max(1) as u64 + pixels * encoder_pixel_bytes
}

/// Whether a take needing `peak` bytes fits in `available` (the host's, none if it can't be
/// read: admitted, since nothing says otherwise); the error is the most it may need.
pub fn fits_in_memory(peak: u64, available: Option<u64>) -> Result<(), u64> {
    match available {
        Some(a) if peak > a / MEMORY_SHARE.1 * MEMORY_SHARE.0 => Err(a / MEMORY_SHARE.1 * MEMORY_SHARE.0),
        _ => Ok(()),
    }
}

/// What a frame draws: the renderer's camera, the device's flip and spin, and its hinge.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub camera: Camera,
    pub turn: Turn,
    /// The hinge angle in degrees, once a step or the scene set one; none draws where the
    /// placement rests, or where a recording has it ([`super::glasses::Held::hinge`]).
    pub hinge: Option<f32>,
    /// The studio light partway between its settings (#2157).
    pub studio: Studio,
}

/// The scene's motion for one device (see the module docs).
#[derive(Clone, Debug)]
pub struct Track {
    scene: Scene,
    device: String,
    /// The angle the placement rests at: where a hinge's first motion sets off from.
    rest_hinge: Option<f32>,
    camera: Motion<Camera>,
    flip: Motion<f32>,
    spin: Motion<f32>,
    studio: Motion<Studio>,
    hinge: Option<Motion<f32>>,
    /// A `reset` gave the hinge back to the recording: the angle it had then, and how much of the
    /// recording's own it has since.
    returning: Option<(f32, Motion<f32>)>,
}

/// `m` to `to` over `secs` from `now`, or at once for none; nothing when it is going there already.
/// A step's own `ease`, else the window's pick (out of rest, or leaving at speed when interrupting).
pub fn go<T: Lerp + PartialEq>(m: &mut Motion<T>, to: T, now: f64, secs: f64, ease: Option<Ease>) {
    if m.target() != to {
        match ease {
            _ if secs <= 0.0 => m.set(to),
            Some(e) => m.go_with(to, now, secs, e),
            None => m.go(to, now, secs),
        }
    }
}

/// How long a change takes: its own `duration_ms`, else [`DURATION`].
pub fn secs_of(scene: &Scene) -> f64 {
    scene.duration_ms.map_or(DURATION, |ms| f64::from(ms) / 1000.0)
}

/// Moves a view's camera, flip, spin and studio light to `scene` at clock `now`, with `device`'s turn (none: no
/// turn): the one rule the desktop window and a take both follow, so overlapping steps land the
/// same in both. Each motion restarts only when its target changed, over the change's own
/// duration and ease ([`go`]).
pub fn steer(
    camera: &mut Motion<Camera>,
    flip: &mut Motion<f32>,
    spin: &mut Motion<f32>,
    studio: &mut Motion<Studio>,
    scene: &Scene,
    device: Option<&str>,
    now: f64,
) {
    let secs = secs_of(scene);
    go(camera, camera_of(scene.camera), now, secs, scene.ease);
    let turn = device.map_or_else(super::Turn::default, |d| scene.turn(d));
    go(flip, turn.flip_angle_near(flip.target()), now, secs, scene.ease);
    go(spin, turn.spin_angle_near(spin.target()), now, secs, scene.ease);
    go(studio, scene.studio, now, secs, scene.ease);
}

impl Track {
    /// A track of `device` starting at `scene`, still. `rest_hinge` is the hinge angle the
    /// device's placement rests at (none for a body that doesn't fold: its hinge steps aren't drawn).
    pub fn new(scene: Scene, device: &str, rest_hinge: Option<f32>) -> Track {
        let turn = scene.turn(device);
        let hinge = scene.hinge(device).map(Motion::still);
        Track {
            camera: Motion::still(camera_of(scene.camera)),
            flip: Motion::still(turn.flip_angle_near(0.0)),
            spin: Motion::still(turn.spin_angle_near(0.0)),
            studio: Motion::still(scene.studio),
            hinge,
            scene,
            device: device.to_owned(),
            rest_hinge,
            returning: None,
        }
    }

    /// The hinge's angle at `at_s`, none while the placement or the recording has it.
    fn hinge_at(&self, at_s: f64, recorded: Option<f32>) -> Option<f32> {
        match (&self.returning, recorded.or(self.rest_hinge)) {
            (Some((from, share)), Some(rest)) => share.moving(at_s).then(|| f32::lerp(*from, rest, share.at(at_s))),
            _ => self.hinge.as_ref().map(|m| m.at(at_s)),
        }
    }

    /// The scene as the edits so far leave it.
    pub fn scene(&self) -> &Scene {
        &self.scene
    }

    /// Applies `e` at `at_s` seconds on the take's clock: the scene takes it (or refuses it, and
    /// nothing changes), and each track whose target moved sets off from where it is, over the
    /// edit's `duration_ms` (the window's default without one), eased as the window eases it.
    ///
    /// `recorded` is the angle a recording has the hinge at, at `at_s`; none without a recording,
    /// or before it says one. A `hinge` step sets off from there, and a `reset` eases back onto the
    /// recorded hinge, moving or not, and lets go of it.
    pub fn apply(&mut self, e: &Edit, at_s: f64, recorded: Option<f32>) -> Result<(), String> {
        let before = self.scene.revision;
        self.scene.apply(e)?;
        if self.scene.revision == before {
            return Ok(());
        }
        let secs = secs_of(&self.scene);
        let ease = self.scene.ease;
        steer(&mut self.camera, &mut self.flip, &mut self.spin, &mut self.studio, &self.scene, Some(&self.device), at_s);
        if let Some(recorded) = recorded {
            self.move_recorded_hinge(at_s, recorded, secs, ease);
            return Ok(());
        }
        let want = self.scene.hinge(&self.device).or(if self.hinge.is_some() { self.rest_hinge } else { None });
        if let Some(to) = want {
            match &mut self.hinge {
                Some(m) => go(m, to, at_s, secs, ease),
                None => {
                    // Its first motion sets off from where the placement rests.
                    let mut m = Motion::still(self.rest_hinge.unwrap_or(to));
                    go(&mut m, to, at_s, secs, ease);
                    self.hinge = Some(m);
                }
            }
        }
        Ok(())
    }

    /// The scene's hinge after an edit at `at_s`, over one `recorded` there.
    fn move_recorded_hinge(&mut self, at_s: f64, recorded: f32, secs: f64, ease: Option<Ease>) {
        let drawn = self.hinge_at(at_s, Some(recorded)).unwrap_or(recorded);
        match (self.scene.hinge(&self.device), &mut self.hinge) {
            (Some(to), Some(m)) if self.returning.is_none() => go(m, to, at_s, secs, ease),
            (Some(to), _) => {
                let mut m = Motion::still(drawn);
                go(&mut m, to, at_s, secs, ease);
                (self.hinge, self.returning) = (Some(m), None);
            }
            (None, Some(_)) if self.returning.is_none() => {
                let mut share = Motion::still(0.0);
                go(&mut share, 1.0, at_s, secs, ease);
                self.returning = Some((drawn, share));
            }
            (None, _) => {}
        }
    }

    /// What the frame at `at_s` draws, with `recorded` the angle a recording has the hinge at then
    /// ([`Track::apply`]). While no script holds the hinge [`Pose::hinge`] is none, and the recording
    /// moves it.
    pub fn pose(&self, at_s: f64, recorded: Option<f32>) -> Pose {
        Pose {
            camera: self.camera.at(at_s),
            turn: Turn { flip: self.flip.at(at_s), spin: self.spin.at(at_s) },
            hinge: self.hinge_at(at_s, recorded),
            studio: self.studio.at(at_s),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::StudioEdit;

    #[test]
    fn peak_memory_grows_with_the_picture_and_the_threads_but_not_with_supersampling_past_the_band() {
        let big = (4096, 4096);
        let one = peak_memory_bytes(big, Some(4), 1, true, 0);
        // 16 MP: a 268 MB accumulator, a 71 MB band, a 134 MB 16-bit picture, and the base.
        assert!((500 << 20..600 << 20).contains(&one), "{one}");
        assert_eq!(peak_memory_bytes(big, Some(2), 1, true, 0), one, "a 4 MP band at 2 or 4 samples a side");
        assert!(peak_memory_bytes(big, Some(4), 8, true, 0) > 7 * (one - BASE_MEMORY));
        assert!(peak_memory_bytes(big, Some(4), 1, true, 16) > one + (16 << 20) * 16 - 1);
        assert!(peak_memory_bytes(big, Some(4), 1, false, 0) < one, "8-bit pictures are smaller");
        let small = peak_memory_bytes((160, 100), Some(4), 4, false, 8);
        assert!((BASE_MEMORY..BASE_MEMORY + (32 << 20)).contains(&small), "{small}");
        // Past the limits the size is clamped, as the renderer does.
        assert_eq!(peak_memory_bytes((9000, 9000), None, 1, false, 0), peak_memory_bytes(big, None, 1, false, 0));
    }

    #[test]
    fn a_take_fits_when_four_fifths_of_available_memory_holds_it() {
        assert_eq!(fits_in_memory(800, Some(1000)), Ok(()));
        assert_eq!(fits_in_memory(801, Some(1000)), Err(800));
        assert_eq!(fits_in_memory(u64::MAX, None), Ok(()), "an unreadable host admits");
    }

    fn dev() -> Option<String> {
        Some("D".into())
    }

    fn track() -> Track {
        Track::new(Scene::default(), "D", Some(180.0))
    }

    #[test]
    fn the_frames_of_a_take_include_the_last_changes_end() {
        assert_eq!(frame_count(1000, 30), 31);
        assert_eq!(frame_count(0, 30), 1);
        assert_eq!(frame_ms(30, 30), 1000);
        assert_eq!(frame_ms(1, 24), 41);
        assert_eq!(frame_ms(frame_count(2500, 24) - 1, 24), 2500);
    }

    #[test]
    fn a_camera_move_is_eased_over_its_own_duration_from_its_own_start() {
        let mut t = track();
        let from = t.pose(0.0, None).camera;
        t.apply(&Edit { yaw: Some(90.0), duration_ms: Some(1000), ..Edit::default() }, 2.0, None).expect("apply");
        assert_eq!(t.pose(1.0, None).camera, from, "before it sets off");
        assert_eq!(t.pose(2.0, None).camera, from);
        let mid = t.pose(2.5, None).camera.yaw.to_degrees();
        assert!((mid - (28.0 + 90.0) / 2.0).abs() < 0.5, "in-out cubic is half way at half: {mid}");
        assert!((t.pose(3.0, None).camera.yaw.to_degrees() - 90.0).abs() < 1e-3);
        assert!((t.pose(9.0, None).camera.yaw.to_degrees() - 90.0).abs() < 1e-3, "it rests");
    }

    #[test]
    fn a_flip_keeps_its_arc_when_a_camera_step_lands_mid_turn() {
        let mut a = track();
        a.apply(&Edit { device: dev(), flip: Some(true), duration_ms: Some(1000), ..Edit::default() }, 0.0, None).expect("flip");
        let mut b = a.clone();
        b.apply(&Edit { pitch: Some(30.0), duration_ms: Some(500), ..Edit::default() }, 0.4, None).expect("pitch");
        for t in [0.2, 0.5, 0.9, 1.0] {
            assert_eq!(a.pose(t, None).turn, b.pose(t, None).turn, "the flip is on its own track at {t}");
        }
        assert!((b.pose(1.0, None).turn.flip.abs() - std::f32::consts::PI).abs() < 1e-4, "half a turn either way");
        assert_eq!(b.pose(0.0, None).camera, a.pose(0.0, None).camera);
        assert!(b.pose(0.9, None).camera.pitch > a.pose(0.9, None).camera.pitch);
    }

    #[test]
    fn a_hinge_sets_off_from_where_the_placement_rests() {
        let mut t = track();
        assert_eq!(t.pose(0.0, None).hinge, None);
        t.apply(&Edit { device: dev(), hinge: Some(90.0), duration_ms: Some(2000), ..Edit::default() }, 1.0, None).expect("hinge");
        assert_eq!(t.pose(1.0, None).hinge, Some(180.0));
        let mid = t.pose(2.0, None).hinge.expect("hinge");
        assert!((mid - 135.0).abs() < 0.1, "{mid}");
        assert_eq!(t.pose(3.0, None).hinge, Some(90.0));
        let mut flat = Track::new(Scene::default(), "D", None);
        flat.apply(&Edit { device: dev(), hinge: Some(90.0), ..Edit::default() }, 0.0, None).expect("kept by the scene");
        assert_eq!(flat.pose(5.0, None).hinge, Some(90.0), "a body with no rest angle sets off from the target: no sweep to draw");
    }

    #[test]
    fn a_scripted_hinge_sets_off_from_the_recorded_angle() {
        let mut t = track();
        assert_eq!(t.pose(1.0, Some(60.0)).hinge, None, "the recording moves it");
        let step = Edit { device: dev(), hinge: Some(120.0), duration_ms: Some(1000), ..Edit::default() };
        t.apply(&step, 1.0, Some(60.0)).expect("hinge");
        assert_eq!((t.pose(1.0, Some(60.0)).hinge, t.pose(2.0, Some(80.0)).hinge), (Some(60.0), Some(120.0)));
        assert_eq!(t.pose(2.0, Some(10.0)).hinge, Some(120.0), "moved by the script, it stays the script's");
    }

    #[test]
    fn a_reset_gives_the_hinge_back_to_the_recording() {
        // The recorded hinge opens 20 degrees a second.
        let recorded = |t: f64| 20.0 * t as f32;
        let mut t = track();
        let edit = |t: &mut Track, at: f64, e: Edit| t.apply(&e, at, Some(recorded(at))).expect("applied");
        let pose = |t: &Track, at: f64| t.pose(at, Some(recorded(at))).hinge;
        edit(&mut t, 1.0, Edit { device: dev(), hinge: Some(120.0), duration_ms: Some(0), ..Edit::default() });
        assert_eq!(pose(&t, 1.5), Some(120.0));
        edit(&mut t, 2.0, Edit { reset: true, duration_ms: Some(1000), ease: Some(Ease::Linear), ..Edit::default() });
        assert_eq!(pose(&t, 2.0), Some(120.0), "no jump");
        assert_eq!(pose(&t, 2.5), Some((120.0 + recorded(2.5)) / 2.0), "half way to where the recording is by then");
        assert_eq!((pose(&t, 3.0), pose(&t, 5.0)), (None, None), "the recording moves it again");
        edit(&mut t, 5.0, Edit { yaw: Some(10.0), ..Edit::default() });
        assert_eq!(pose(&t, 5.0), None, "a camera step leaves it there");
        edit(&mut t, 6.0, Edit { device: dev(), hinge: Some(0.0), duration_ms: Some(1000), ..Edit::default() });
        assert_eq!((pose(&t, 6.0), pose(&t, 7.0)), (Some(recorded(6.0)), Some(0.0)), "and a step takes it from there");
    }

    #[test]
    fn another_devices_turn_is_not_drawn_and_a_refused_edit_changes_nothing() {
        let mut t = track();
        t.apply(&Edit { device: Some("other".into()), flip: Some(true), ..Edit::default() }, 0.0, None).expect("other");
        assert_eq!(t.pose(1.0, None).turn, Turn::default());
        let before = t.pose(1.0, None);
        assert!(t.apply(&Edit { flip: Some(true), ..Edit::default() }, 0.0, None).is_err(), "a turn needs a device");
        assert_eq!(t.pose(1.0, None), before);
    }

    #[test]
    fn a_duration_of_zero_is_there_at_once_and_a_reset_returns_the_default() {
        let mut t = track();
        t.apply(&Edit { zoom: Some(1.0), duration_ms: Some(0), ..Edit::default() }, 1.0, None).expect("zoom");
        assert_eq!(t.pose(1.0, None).camera.zoom, 1.0);
        t.apply(&Edit { reset: true, duration_ms: Some(0), ..Edit::default() }, 2.0, None).expect("reset");
        assert_eq!(t.pose(2.0, None).camera, camera_of(Scene::default().camera));
    }

    #[test]
    fn the_same_edits_give_the_same_frames_however_they_are_sampled() {
        let edits = [
            (0.0, Edit { yaw: Some(60.0), duration_ms: Some(800), ..Edit::default() }),
            (0.5, Edit { zoom: Some(1.0), ..Edit::default() }),
        ];
        let run = |step: f64| {
            let mut t = track();
            for (at, e) in &edits {
                t.apply(e, *at, None).expect("apply");
            }
            (0..=20).map(|i| t.pose(f64::from(i) * step, None)).collect::<Vec<_>>()
        };
        assert_eq!(run(0.1), run(0.1));
        assert_eq!(run(0.1)[10], run(0.05)[20], "a time is a time, whatever the frame rate");
    }

    #[test]
    fn a_take_pulls_focus_over_its_step_while_the_camera_holds_still() {
        use crate::scene::Focus;
        let mut t = track();
        t.apply(&Edit { f_number: Some(1.4), lens_mm: Some(100.0), duration_ms: Some(0), ..Edit::default() }, 0.0, None).expect("open");
        t.apply(
            &Edit { focus: Some(Focus::at_mm(2000.0)), duration_ms: Some(1000), ease: Some(Ease::Linear), ..Edit::default() },
            1.0,
            None,
        )
        .expect("pull");
        let (start, end) = (t.pose(1.0, None).camera, t.pose(2.0, None).camera);
        assert_eq!((start.focus, end.focus), (Focus::SCREEN, Focus::at_mm(2000.0)));
        assert_eq!(t.pose(1.5, None).camera.focus, Focus::lerp(Focus::SCREEN, Focus::at_mm(2000.0), 0.5));
        assert_eq!(Camera { focus: end.focus, ..start }, end, "only the focus moves");
        assert!((start.aperture - 1.0 / 1.4).abs() < 1e-6 && start.lens_mm == 100.0);
    }

    #[test]
    fn steer_and_a_track_move_overlapping_steps_the_same() {
        // The window's rule (`steer` on its own motions) and a take's `Track` give the same values.
        let steps = [
            (0.0, Edit { device: dev(), flip: Some(true), duration_ms: Some(1000), ..Edit::default() }),
            (0.4, Edit { pitch: Some(30.0), duration_ms: Some(500), ..Edit::default() }),
            (0.6, Edit { yaw: Some(80.0), duration_ms: Some(400), ease: Some(Ease::Linear), ..Edit::default() }),
            (0.7, Edit { studio: StudioEdit { key: Some(3.0), ..StudioEdit::default() }, duration_ms: Some(600), ..Edit::default() }),
        ];
        let mut track = track();
        let mut scene = Scene::default();
        let (mut camera, mut flip, mut spin, mut studio) =
            (Motion::still(camera_of(scene.camera)), Motion::still(0.0f32), Motion::still(0.0f32), Motion::still(scene.studio));
        for (at, e) in &steps {
            track.apply(e, *at, None).expect("track");
            scene.apply(e).expect("scene");
            steer(&mut camera, &mut flip, &mut spin, &mut studio, &scene, Some("D"), *at);
        }
        for i in 0..=30 {
            let t = f64::from(i) * 0.05;
            let p = track.pose(t, None);
            assert_eq!(p.camera, camera.at(t), "camera at {t}");
            assert_eq!(p.turn, Turn { flip: flip.at(t), spin: spin.at(t) }, "turn at {t}");
            assert_eq!(p.studio, studio.at(t), "studio at {t}");
        }
        assert!(
            track.pose(1.0, None).studio.key > 1.0 && track.pose(1.0, None).studio.key < 3.0,
            "the light is mid-ease while the flip finishes"
        );
        assert!((flip.at(1.0).abs() - std::f32::consts::PI).abs() < 1e-4, "the flip keeps its own 1 s");
        assert!(flip.at(0.9).abs() < std::f32::consts::PI - 1e-3, "and isn't restarted to land at 0.9 s");
    }
}
