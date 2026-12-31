//! The window and the API's scene (#156): the API owns the scene state (`sim_api::scene`), so
//! the window draws what it says and writes its own gestures back. [`apply`] moves a [`View`]
//! to a [`Scene`]; [`diff`] is what the view did that the scene doesn't say yet. Both are pure
//! (the scene is a value); [`Follow::poll`] is the one place that reads and writes the
//! process's scene, and only in a window that serves the API.

use sim_api::scene::Refused;
use sim_body::scene::record::steer;
use sim_body::scene::{CameraPose, Edit, Scene, Turn as Posed};

use super::View;
use super::camera::{Camera, Turn};

/// The view's camera as a pose.
pub fn pose_of(c: Camera) -> CameraPose {
    CameraPose {
        yaw: c.yaw.to_degrees(),
        pitch: c.pitch.to_degrees(),
        zoom: c.zoom,
        pan: c.pan,
        one_to_one: c.one_to_one,
        lens_mm: c.lens_mm,
        focus: c.focus,
        f_number: (c.aperture > 0.0).then(|| 1.0 / c.aperture),
    }
}

/// Where the view is going, as the scene would say it for `device`'s turn.
fn target(view: &View) -> (CameraPose, Posed) {
    let t = Turn { flip: view.flip.target(), spin: view.spin.target() };
    (pose_of(view.camera.target()), Posed::from_angles(t.flip, t.spin))
}

/// Moves `view` to `scene`, with `device`'s turn, from wherever it is at clock `now`:
/// [`sim_body::scene::record::steer`], the rule a take follows too (#2309): each motion restarts
/// only when its target changed, over the change's own `duration_ms` (else the scene's default; none at
/// all for 0) along its own `ease`.
pub fn apply(view: &mut View, scene: &Scene, device: Option<&str>, now: f64) {
    steer(&mut view.camera, &mut view.flip, &mut view.spin, &mut view.studio, scene, device, now);
}

/// What the view has done that `scene` doesn't say: the camera it is going to (a yaw a whole turn
/// away is the same view) and `device`'s turn. `None` when they agree.
pub fn diff(view: &View, scene: &Scene, device: Option<&str>) -> Option<Edit> {
    const EPS: f32 = 1e-3;
    let (pose, turn) = target(view);
    let said = scene.camera;
    let apart = |a: f32, b: f32| (a - b).abs() > EPS;
    let mut e = Edit::default();
    if apart((pose.yaw - said.yaw).rem_euclid(360.0).min((said.yaw - pose.yaw).rem_euclid(360.0)), 0.0) {
        e.yaw = Some(pose.yaw);
    }
    e.pitch = apart(pose.pitch, said.pitch).then_some(pose.pitch);
    e.zoom = apart(pose.zoom, said.zoom).then_some(pose.zoom);
    e.pan_x = apart(pose.pan[0], said.pan[0]).then_some(pose.pan[0]);
    e.pan_y = apart(pose.pan[1], said.pan[1]).then_some(pose.pan[1]);
    e.one_to_one = apart(pose.one_to_one, said.one_to_one).then_some(pose.one_to_one);
    if let Some(d) = device {
        let known = scene.turn(d);
        if known.flipped != turn.flipped || known.spin != turn.spin {
            e.device = Some(d.to_owned());
            e.flip = Some(turn.flipped);
            e.spin = Some(i64::from(turn.spin));
        }
    }
    (e != Edit::default()).then_some(e)
}

/// What the window has seen of the process's scene.
#[derive(Debug, Default)]
pub struct Follow {
    /// The revision drawn.
    seen: u64,
    /// The device whose turn the view shows.
    device: Option<String>,
    /// The last write-back the scene refused as invalid.
    error: Option<String>,
}

impl Follow {
    /// One poll at clock `now` against the process's scene. True when the view was moved.
    pub fn poll(&mut self, view: &mut View, device: Option<&str>, now: f64) -> bool {
        let scene = sim_api::scene::snapshot();
        self.sync(view, device, now, &scene, &mut |at, e| sim_api::scene::publish_if(at, e))
    }

    /// The poll's step on one `scene` read: a newer scene moves `view` to it; otherwise what the
    /// view did itself goes back through `publish`, which takes the revision `scene` was read at
    /// and refuses when a client's change landed since (the next poll follows that change instead
    /// of overwriting it). True when the view was moved (a frame to draw).
    pub fn sync(
        &mut self,
        view: &mut View,
        device: Option<&str>,
        now: f64,
        scene: &Scene,
        publish: &mut dyn FnMut(u64, &Edit) -> Result<Scene, Refused>,
    ) -> bool {
        let switched = self.device.as_deref() != device;
        if scene.revision != self.seen || switched {
            if switched {
                // Another device: its turn is there at once, no spin from the last one's.
                self.device = device.map(str::to_owned);
                let mut still = scene.clone();
                still.duration_ms = Some(0);
                apply(view, &still, device, now);
            } else {
                apply(view, scene, device, now);
            }
            self.seen = scene.revision;
            return true;
        }
        if let Some(e) = diff(view, scene, device) {
            match publish(scene.revision, &e) {
                Ok(next) => {
                    self.seen = next.revision;
                    self.error = None;
                }
                Err(Refused::Stale) => {}
                Err(Refused::Invalid(m)) => self.error = Some(m),
            }
        }
        false
    }

    /// Why the last write-back was refused, once.
    pub fn take_error(&mut self) -> Option<String> {
        self.error.take()
    }
}

#[cfg(test)]
mod tests {
    use super::super::motion::DURATION;
    use super::*;
    use crate::scene::{Command, Preset};
    use sim_body::scene::Ease;
    use sim_body::scene::View as Named;
    use sim_body::scene::record::Track;

    fn edit(e: Edit) -> Scene {
        let mut s = Scene::default();
        s.apply(&e).expect("apply");
        s
    }

    #[test]
    fn the_limits_are_the_cameras() {
        let c = Camera::default().orbit(0.0, 1e6).zoom_by(10.0);
        let p = pose_of(c);
        assert!((p.pitch - sim_body::scene::PITCH_LIMIT_DEG).abs() < 1e-3, "{}", p.pitch);
        assert_eq!(p.zoom, sim_body::scene::ZOOM_LIMIT);
        let wide = Camera::default().pan_by(1e6, 1e6, [4000.0, 100.0]);
        assert!(wide.pan[1] <= sim_body::scene::PAN_LIMIT[1]);
        assert_eq!(wide.pan[0], sim_body::scene::pan_x_limit(40.0));
    }

    #[test]
    fn a_preset_is_the_same_camera_either_way() {
        for (v, p) in [
            (Named::ThreeQuarter, Preset::ThreeQuarter),
            (Named::Front, Preset::Front),
            (Named::Side, Preset::Side),
            (Named::Back, Preset::Back),
            (Named::Face, Preset::Face),
        ] {
            let (a, b) = (sim_body::scene::describe::camera_of(CameraPose::preset(v)), Camera::preset(p));
            assert!((a.yaw - b.yaw).abs() < 1e-5 && (a.pitch - b.pitch).abs() < 1e-5, "{v:?}");
            assert_eq!((a.zoom, a.pan, a.one_to_one), (b.zoom, b.pan, b.one_to_one), "{v:?}");
        }
    }

    #[test]
    fn a_scene_moves_the_view_over_its_duration() {
        let mut v = View::new(Preset::ThreeQuarter);
        let s = edit(Edit { view: Some(Named::Side), device: Some("A".into()), flip: Some(true), spin: Some(1), ..Edit::default() });
        apply(&mut v, &s, Some("A"), 1.0);
        assert!(v.camera.moving(1.1));
        v.step(1.0 + DURATION + 0.01);
        assert!((v.camera_now().yaw - Camera::preset(Preset::Side).yaw).abs() < 1e-4);
        assert!(v.turn_now().flipped());
        assert_eq!(Posed::from_angles(v.flip.target(), v.spin.target()), Posed { flipped: true, spin: 1 });
        assert_eq!(diff(&v, &s, Some("A")), None, "what it was told is nothing to tell back");
    }

    #[test]
    fn a_duration_of_zero_is_there_at_once_and_a_long_one_is_long() {
        let mut v = View::new(Preset::Front);
        apply(&mut v, &edit(Edit { yaw: Some(40.0), duration_ms: Some(0), ..Edit::default() }), None, 0.0);
        assert!(!v.camera.moving(0.0) && (v.camera.at(0.0).yaw - 40f32.to_radians()).abs() < 1e-5);
        apply(&mut v, &edit(Edit { yaw: Some(90.0), duration_ms: Some(2000), ..Edit::default() }), None, 1.0);
        assert!(v.camera.moving(2.9) && !v.camera.moving(3.1));
    }

    /// #2154: a change that names its `ease` moves the window along that curve, and the window
    /// and `scene_render {at_ms}` ([`Scene::at`]) agree on every moment of it.
    #[test]
    fn a_named_ease_moves_the_view_as_scene_render_draws_it() {
        for ease in Ease::ALL {
            let mut v = View::new(Preset::Front);
            let mut s = Scene::default();
            s.apply(&Edit { view: Some(Named::Front), duration_ms: Some(0), ..Edit::default() }).expect("front");
            apply(&mut v, &s, Some("A"), 0.0);
            let e = Edit {
                yaw: Some(100.0),
                pitch: Some(30.0),
                device: Some("A".into()),
                flip: Some(true),
                duration_ms: Some(1000),
                ease: Some(ease),
                ..Edit::default()
            };
            s.apply(&e).expect("eased change");
            apply(&mut v, &s, Some("A"), 2.0);
            for ms in [0u32, 100, 250, 500, 800, 1000] {
                let (now, m) = (2.0 + f64::from(ms) / 1000.0, s.at(Some("A"), ms));
                let c = pose_of(v.camera.at(now));
                assert!((c.yaw - m.pose.yaw).abs() < 1e-3 && (c.pitch - m.pose.pitch).abs() < 1e-3, "{ease:?} at {ms}: {c:?} {m:?}");
                assert!((v.flip.at(now) - m.turn.flip).abs() < 1e-4, "{ease:?} flip at {ms}");
            }
        }
    }

    #[test]
    fn a_named_ease_holds_when_it_interrupts() {
        let mut v = View::new(Preset::Front);
        apply(&mut v, &edit(Edit { yaw: Some(90.0), duration_ms: Some(1000), ..Edit::default() }), None, 0.0);
        let mid = v.camera.at(0.5).yaw;
        apply(&mut v, &edit(Edit { yaw: Some(0.0), duration_ms: Some(1000), ease: Some(Ease::InCubic), ..Edit::default() }), None, 0.5);
        // In-cubic hardly leaves; the out-cubic `go` picks when it interrupts would be a fifth gone already.
        let gone = (mid - v.camera.at(0.6).yaw) / mid;
        assert!((gone - Ease::InCubic.apply(0.1)).abs() < 1e-4, "{gone}");
    }

    #[test]
    fn the_view_goes_the_short_way_to_a_turn() {
        let mut v = View::new(Preset::Front);
        v.flip.set(3.0 * std::f32::consts::PI);
        apply(&mut v, &edit(Edit { device: Some("A".into()), flip: Some(true), ..Edit::default() }), Some("A"), 0.0);
        assert!((v.flip.target() - 3.0 * std::f32::consts::PI).abs() < 1e-4, "already flipped: no spin back");
    }

    #[test]
    fn what_the_user_did_goes_back() {
        let mut v = View::new(Preset::Front);
        let s = Scene::default();
        v.command(Command::View(Preset::Side), 0.0);
        v.command(Command::Flip, 0.0);
        v.command(Command::Spin(1), 0.0);
        let e = diff(&v, &s, Some("A")).expect("changed");
        assert_eq!((e.yaw.map(f32::round), e.pitch.map(f32::round)), (Some(105.0), Some(8.0)));
        assert_eq!((e.device.as_deref(), e.flip, e.spin), (Some("A"), Some(true), Some(1)));
        let mut s = s;
        s.apply(&e).expect("apply");
        assert_eq!(diff(&v, &s, Some("A")), None);
    }

    #[test]
    fn a_yaw_a_turn_away_is_the_same_view() {
        let mut v = View::new(Preset::Front);
        v.camera.set(Camera { yaw: 28f32.to_radians() + std::f32::consts::TAU, ..Camera::preset(Preset::ThreeQuarter) });
        assert_eq!(diff(&v, &Scene::default(), None), None);
    }

    #[test]
    fn no_device_leaves_the_turn_alone() {
        let mut v = View::new(Preset::ThreeQuarter);
        v.command(Command::Flip, 0.0);
        let e = diff(&v, &Scene::default(), None);
        assert_eq!(e, None, "a turn is a device's: with none selected there's nothing to say it of");
    }

    /// The one test that uses the process's scene: nothing else in this binary follows it.
    #[test]
    fn the_process_scene_and_the_view_follow_each_other() {
        let mut follow = Follow::default();
        let mut v = View::new(Preset::ThreeQuarter);
        assert!(follow.poll(&mut v, Some("W"), 0.0), "the first poll takes the scene's state");
        sim_api::scene::publish(&Edit {
            view: Some(Named::Back),
            device: Some("W".into()),
            spin: Some(2),
            duration_ms: Some(0),
            ..Edit::default()
        })
        .expect("set through the API");
        assert!(follow.poll(&mut v, Some("W"), 1.0), "a newer scene moves the view");
        assert!((v.camera_now().yaw - std::f32::consts::PI).abs() < 1e-4);
        assert_eq!(Posed::from_angles(v.flip.target(), v.spin.target()), Posed { flipped: false, spin: 2 });
        assert!(!follow.poll(&mut v, Some("W"), 1.1), "nothing new: nothing to do");
        v.command(Command::Flip, 1.2);
        assert!(!follow.poll(&mut v, Some("W"), 1.2));
        assert!(sim_api::scene::snapshot().turn("W").flipped, "the window's own flip is the API's state");
        assert!(!follow.poll(&mut v, Some("W"), 1.3), "its own write isn't followed back");
        // Another device is upright in the scene: the view turns to it at once.
        assert!(follow.poll(&mut v, Some("other"), 2.0));
        assert!(!v.flip.moving(2.0) && !v.spin.moving(2.0));
        assert_eq!(Posed::from_angles(v.flip.target(), v.spin.target()), Posed::default());
    }

    #[test]
    fn a_client_change_between_the_read_and_the_write_back_is_followed_not_reverted() {
        let mut follow = Follow::default();
        let mut v = View::new(Preset::ThreeQuarter);
        let read = Scene::default();
        follow.sync(&mut v, Some("A"), 0.0, &read, &mut |_, _| unreachable!("nothing to say yet"));
        v.command(Command::View(Preset::Front), 1.0);
        // A client's scene_set lands after the poll read `read`: the publish sees a newer revision.
        let newer = edit(Edit { yaw: Some(90.0), duration_ms: Some(0), ..Edit::default() });
        let mut asked = None;
        follow.sync(&mut v, Some("A"), 1.0, &read, &mut |at, _| {
            asked = Some(at);
            Err(Refused::Stale)
        });
        assert_eq!(asked, Some(read.revision), "the write-back names the revision it was made against");
        assert!(follow.sync(&mut v, Some("A"), 1.1, &newer, &mut |_, _| unreachable!("it follows")), "the client's change is drawn");
        assert!((v.camera.target().yaw - 90f32.to_radians()).abs() < 1e-5);
    }

    #[test]
    fn a_refused_write_back_is_reported_once() {
        let mut follow = Follow::default();
        let mut v = View::new(Preset::ThreeQuarter);
        let s = Scene::default();
        follow.sync(&mut v, Some("A"), 0.0, &s, &mut |_, _| unreachable!());
        v.command(Command::Flip, 0.0);
        follow.sync(&mut v, Some("A"), 0.1, &s, &mut |_, _| Err(Refused::Invalid("no".into())));
        assert_eq!(follow.take_error().as_deref(), Some("no"));
        assert_eq!(follow.take_error(), None);
    }

    #[test]
    fn a_wide_slots_pan_is_a_pose_the_scene_keeps() {
        let mut v = View::new(Preset::Front);
        v.camera.set(Camera::default().pan_by(1e6, 0.0, [8000.0, 100.0]));
        let mut s = Scene::default();
        s.apply(&diff(&v, &s, None).expect("moved")).expect("apply");
        assert_eq!(diff(&v, &s, None), None, "the scene holds what the camera allows: no write-back forever");
    }

    #[test]
    fn the_window_and_a_take_land_overlapping_steps_the_same() {
        let steps = [
            (0.0, Edit { device: Some("D".into()), flip: Some(true), duration_ms: Some(1000), ..Edit::default() }),
            (0.4, Edit { pitch: Some(30.0), duration_ms: Some(500), ..Edit::default() }),
            (
                0.5,
                Edit {
                    studio: sim_body::scene::StudioEdit { key: Some(3.0), ..Default::default() },
                    duration_ms: Some(600),
                    ..Edit::default()
                },
            ),
        ];
        let mut v = View::new(Preset::ThreeQuarter);
        let mut take = Track::new(Scene::default(), "D", None);
        let mut scene = Scene::default();
        for (at, e) in &steps {
            scene.apply(e).expect("apply");
            apply(&mut v, &scene, Some("D"), *at);
            take.apply(e, *at, None).expect("take");
        }
        for i in 0..=24 {
            let t = f64::from(i) * 0.05;
            let p = take.pose(t, None);
            assert_eq!(p.camera, v.camera.at(t), "camera at {t}");
            assert_eq!(p.turn, Turn { flip: v.flip.at(t), spin: v.spin.at(t) }, "turn at {t}");
            assert_eq!(p.studio, v.studio.at(t), "studio at {t}");
        }
        assert!(v.flip.moving(0.9), "the flip keeps its own 1 s, not restarted to land at 0.9 s");
    }
}
