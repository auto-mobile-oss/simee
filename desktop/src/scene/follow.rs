//! The window and the API's scene (#156): the API owns the scene state (`sim_api::scene`), so
//! the window draws what it says and writes its own gestures back. [`apply`] moves a [`View`]
//! to a [`Scene`]; [`diff`] is what the view did that the scene doesn't say yet. Both are pure
//! (the scene is a value); [`Follow::poll`] is the one place that reads and writes the
//! process's scene, and only in a window that serves the API.

use sim_core::scene::{CameraPose, Edit, Scene, Turn as Posed};

use super::View;
use super::camera::{Camera, Turn};
use super::motion::{DURATION, Motion};

/// A camera pose as the view's camera.
pub fn camera_of(p: CameraPose) -> Camera {
    Camera { yaw: p.yaw.to_radians(), pitch: p.pitch.to_radians(), zoom: p.zoom, pan: p.pan, one_to_one: p.one_to_one }
}

/// The view's camera as a pose.
pub fn pose_of(c: Camera) -> CameraPose {
    CameraPose { yaw: c.yaw.to_degrees(), pitch: c.pitch.to_degrees(), zoom: c.zoom, pan: c.pan, one_to_one: c.one_to_one }
}

/// Where the view is going, as the scene would say it for `device`'s turn.
fn target(view: &View) -> (CameraPose, Posed) {
    let t = Turn { flip: view.flip.target(), spin: view.spin.target() };
    (pose_of(view.camera.target()), Posed::from_angles(t.flip, t.spin))
}

/// `m` to `to`: over `secs`, or at once for none.
fn go<T: super::motion::Lerp>(m: &mut Motion<T>, to: T, now: f64, secs: f64) {
    if secs > 0.0 { m.go(to, now, secs) } else { m.set(to) }
}

/// Moves `view` to `scene`, with `device`'s turn, from wherever it is at clock `now`: over the
/// change's own `duration_ms`, else [`DURATION`]; none at all for 0.
pub fn apply(view: &mut View, scene: &Scene, device: Option<&str>, now: f64) {
    let secs = scene.duration_ms.map_or(DURATION, |ms| f64::from(ms) / 1000.0);
    go(&mut view.camera, camera_of(scene.camera), now, secs);
    let turn = device.map_or_else(Posed::default, |d| scene.turn(d));
    let (flip, spin) = (turn.flip_angle_near(view.flip.target()), turn.spin_angle_near(view.spin.target()));
    go(&mut view.flip, flip, now, secs);
    go(&mut view.spin, spin, now, secs);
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
}

impl Follow {
    /// One poll at clock `now`: a newer scene moves `view` to it; otherwise what the view did
    /// itself goes to the scene. True when the view was moved (a frame to draw).
    pub fn poll(&mut self, view: &mut View, device: Option<&str>, now: f64) -> bool {
        let revision = sim_api::scene::revision();
        let switched = self.device.as_deref() != device;
        if revision != self.seen || switched {
            let scene = sim_api::scene::snapshot();
            if switched {
                // Another device: its turn is there at once, no spin from the last one's.
                self.device = device.map(str::to_owned);
                let still = Scene { duration_ms: Some(0), ..scene.clone() };
                apply(view, &still, device, now);
            } else {
                apply(view, &scene, device, now);
            }
            self.seen = scene.revision;
            return true;
        }
        if let Some(e) = diff(view, &sim_api::scene::snapshot(), device)
            && let Ok(scene) = sim_api::scene::publish(&e)
        {
            self.seen = scene.revision;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::{Command, Preset};
    use sim_core::scene::View as Named;

    fn edit(e: Edit) -> Scene {
        let mut s = Scene::default();
        s.apply(&e).expect("apply");
        s
    }

    #[test]
    fn the_limits_are_the_cameras() {
        let c = Camera::default().orbit(0.0, 1e6).zoom_by(10.0);
        let p = pose_of(c);
        assert!((p.pitch - sim_core::scene::PITCH_LIMIT_DEG).abs() < 1e-3, "{}", p.pitch);
        assert_eq!(p.zoom, sim_core::scene::ZOOM_LIMIT);
        let wide = Camera::default().pan_by(1e6, 1e6, [4000.0, 100.0]);
        assert!(wide.pan[1] <= sim_core::scene::PAN_LIMIT[1] && wide.pan[0] <= sim_core::scene::PAN_LIMIT[0] * 40.0);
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
            let (a, b) = (camera_of(CameraPose::preset(v)), Camera::preset(p));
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
}
