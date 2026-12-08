//! Daylight (#1378): the starter environment, outdoors under an open sky. Everything it needs is
//! the shared light model (`Resolved::at`): the sun, the sky's gradient and the ground.

use super::{Coating, MotionKind, Preset, Weather};

pub const PRESET: Preset = Preset {
    name: "daylight",
    label: "Daylight",
    summary: "Outdoors under an open sky: the sun, the sky's gradient and the ground, with the hand's slow sway.",
    time_of_day: 15.0,
    weather: Weather::Clear,
    coating: Coating::Glossy,
    lamps: &[],
    motion: MotionKind::Hand,
};
