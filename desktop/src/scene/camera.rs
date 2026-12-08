//! The scene's camera and the device's transform in it (#155): `sim_core::scene::camera`, which
//! the API solves too (`scene_describe`, `scene_render`, #156), so a client's projection is the
//! window's. What stays here is how two of them blend ([`Lerp`]): every change of view is a
//! [`super::motion::Motion`] of a [`Camera`], and the device's [`Turn`] moves the same way.

use super::motion::{Lerp, mix};

pub use sim_core::scene::Studio;
pub use sim_core::scene::View as Preset;
pub use sim_core::scene::camera::*;

impl Lerp for Camera {
    fn lerp(a: Camera, b: Camera, t: f32) -> Camera {
        Camera {
            yaw: mix(a.yaw, b.yaw, t),
            pitch: mix(a.pitch, b.pitch, t),
            zoom: mix(a.zoom, b.zoom, t),
            pan: [mix(a.pan[0], b.pan[0], t), mix(a.pan[1], b.pan[1], t)],
            one_to_one: mix(a.one_to_one, b.one_to_one, t),
        }
    }

    fn near(self, from: Camera) -> Camera {
        Camera { yaw: nearest_turn(self.yaw, from.yaw), ..self }
    }
}

impl Lerp for Studio {
    fn lerp(a: Studio, b: Studio, t: f32) -> Studio {
        Studio::lerp(a, b, t)
    }
}

impl Lerp for Turn {
    fn lerp(a: Turn, b: Turn, t: f32) -> Turn {
        Turn { flip: mix(a.flip, b.flip, t), spin: mix(a.spin, b.spin, t) }
    }
}

/// `SIMEE_SCENE_CAMERA`: a saved view's name (`front`, `side`, `back`, `face`); anything else the
/// 3/4 view.
pub fn preset_from_env(s: Option<&str>) -> Preset {
    s.and_then(Preset::parse).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{PI, TAU};

    #[test]
    fn a_camera_motion_takes_the_short_way_round() {
        let from = Camera { yaw: 6.0, ..Camera::default() };
        let to = Camera::preset(Preset::Front).near(from);
        assert!((to.yaw - TAU).abs() < 1e-5, "{to:?}");
        let mid = Camera::lerp(from, to, 0.5);
        assert!((mid.yaw - (6.0 + TAU) / 2.0).abs() < 1e-5);
        // Endpoints are exact.
        assert_eq!(Camera::lerp(from, to, 0.0), from);
        assert_eq!(Camera::lerp(from, to, 1.0), to);
    }

    #[test]
    fn a_turn_blends_and_a_flip_from_halfway_lands_on_a_half_turn() {
        let over = Turn::default().flip();
        let mid = Turn::lerp(Turn::default(), over, 0.4);
        assert!((mid.flip - 0.4 * PI).abs() < 1e-6);
        assert!((mid.flip().flip - TAU).abs() < 1e-5 || (mid.flip().flip - PI).abs() < 1e-5);
    }

    #[test]
    fn the_environment_names_a_saved_view_and_anything_else_is_three_quarter() {
        assert_eq!(preset_from_env(Some(" Side ")), Preset::Side);
        assert_eq!(preset_from_env(Some("face")), Preset::Face);
        assert_eq!(preset_from_env(Some("top")), Preset::ThreeQuarter);
        assert_eq!(preset_from_env(None), Preset::ThreeQuarter);
    }
}
