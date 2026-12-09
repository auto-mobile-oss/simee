//! Daylight (#1378) in the 3D view: the starter environment's `--scene`s. It packs nothing of its
//! own: the glass's slots are the parent module's.

use sim_body::environment::{Quality, Settings};
use std::time::Instant;

use super::scene_with;
use crate::State;

/// `--scene environment`: the starter environment on a phone in the 3D view at 3/4, at the time
/// and pose the snapshot pins.
pub fn scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), quality: Some(Quality::High), ..Settings::default() });
}

/// A glossy phone in the afternoon sun, turned so the glass mirrors it: the glint.
pub fn glare_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// The same sun on anti-reflective glass.
pub fn coated_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            coating: Some(sim_body::environment::Coating::AntiReflective),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// Rain on the glass.
pub fn rain_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            weather: Some(sim_body::environment::Weather::Rain),
            quality: Some(Quality::High),
            ..Settings::default()
        },
    );
}

/// Quality low, for the cost's comparison.
pub fn low_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Low),
            ..Settings::default()
        },
    );
}

/// Quality medium, for the cost's comparison.
pub fn medium_scene(s: &mut State) {
    scene_with(
        s,
        Settings {
            name: "daylight".into(),
            time_of_day: Some(16.2),
            heading: Some(31.0),
            quality: Some(Quality::Medium),
            ..Settings::default()
        },
    );
}

/// The hand's sway running, at the quality the governor holds: what the frame-time numbers are
/// measured on (`--frames`).
pub fn moving_scene(s: &mut State) {
    scene_with(s, Settings { name: "daylight".into(), time_of_day: Some(16.2), heading: Some(31.0), ..Settings::default() });
    s.scene.envfx.started = Some(Instant::now());
}
