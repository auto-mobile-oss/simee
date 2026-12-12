//! Direct sunlight (#1379): bright sun on the glass, held at the reading angle. The shared light
//! model with cloud cover, the device's tilt and the contrast readout (`Resolved::contrast_at`).

use super::{Coating, MotionKind, Preset, Weather};

pub const PRESET: Preset = Preset {
    name: "sunlight",
    label: "Direct sunlight",
    summary: "Bright outdoor sun on the glass: a sun to sweep through the day, cloud cover, the device's tilt to it, and the contrast the screen keeps under the glare.",
    time_of_day: 14.5,
    weather: Weather::Clear,
    coating: Coating::Glossy,
    lamps: &[],
    motion: MotionKind::Held,
};
