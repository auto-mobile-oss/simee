//! Highway drive (#1382): inside a car on a highway, for a head unit or a phone in a mount. The
//! road ([`Drive`]) turns the sun across the glass, the cabin's ambient light shows at night, and
//! the rain is on the windshield, not the device's glass.

use super::{Coating, Lamp, MotionKind, Preset, Resolved, Weather, smoothstep};

pub const PRESET: Preset = Preset {
    name: "highway",
    label: "Highway drive",
    summary: "Inside a car on a highway, for a head unit or a phone in a mount: the sun through the windshield sweeping across the glass as the road curves, the road's vibration, the dash's ambient light and oncoming headlights at night, rain and wipers on the windshield.",
    time_of_day: 16.5,
    weather: Weather::Clear,
    coating: Coating::Glossy,
    lamps: &[CABIN_AMBIENT],
    motion: MotionKind::Vehicle,
};

/// A car's ambient light strip, up and behind the driver (the headliner's and doors' lighting): what
/// the glass of a head unit mirrors at night. Scaled by [`Resolved::night`], so it is out by day.
pub const CABIN_AMBIENT: Lamp = Lamp { direction: [0.0, 0.62, 0.78], kelvin: 4_200.0, nits: 12.0, radius: 0.3 };

/// The heading a car on the highway drives at by default, degrees: an afternoon sun over the
/// driver's shoulder, where the glass mirrors it as the road curves.
pub const HIGHWAY_HEADING: f32 = 60.0;
/// The share of the sky's light a car's cabin returns (dark trim, lit through its windows).
pub const CABIN_FILL: f32 = 0.05;

/// The share of the light outside a car's windows that comes through them: the windshield passes
/// 70-80% and rear privacy glass 20-35%, so the windows the glass of a mounted device mirrors (the
/// side and rear ones) pass about half.
pub const WINDOW_TRANSMISSION: f32 = 0.5;

/// The share of the world the glass of a device mounted in a car mirrors through the windows, in
/// world direction `d`: the band between the belt line and the roof, through tinted glass (the
/// rest is the cabin). The shader's `hw_cabin_open` is the same function.
pub fn cabin_open(d: [f32; 3]) -> f32 {
    WINDOW_TRANSMISSION * smoothstep(-0.10, -0.02, d[1]) * (1.0 - smoothstep(0.42, 0.52, d[1]))
}

/// A head unit's brightness by how dark it is: day mode, and the dim night mode cars switch to
/// with the headlights (#1382: "the display at night brightness").
pub fn head_unit_brightness(night: f32) -> f32 {
    let (day, dark) = (0.55, 0.12);
    day + (dark - day) * night.clamp(0.0, 1.0)
}

/// The road a car drives (#1382): its speed, how it curves and the rain on its windshield. Its
/// curves are sinusoids of the heading, so a snapshot at a time is reproducible, and they turn the
/// sun across the glass (`Resolved::sun_dir_at`) as the road bends in the windshield.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drive {
    /// m/s.
    pub speed: f32,
    /// The heading's swings: (degrees, Hz, phase).
    pub bends: [(f32, f32, f32); 2],
    /// 0..1: rain on the windshield (the wipers run while there is some).
    pub rain: f32,
}

impl Drive {
    /// 30 m/s (108 km/h, 67 mph) along long sweeping curves: a few hundred meters of radius at the
    /// tightest, as an interstate's design speed allows.
    pub const HIGHWAY: Drive = Drive { speed: 30.0, bends: [(14.0, 0.035, 0.0), (5.0, 0.083, 1.9)], rain: 0.0 };

    /// The car's heading `seconds` in, degrees from where it started.
    pub fn heading_at(&self, seconds: f32) -> f32 {
        self.bends.iter().map(|(deg, hz, ph)| deg * (std::f32::consts::TAU * hz * seconds + ph).sin()).sum()
    }

    /// The road's curvature under the car `seconds` in, 1/m (positive bends right): the heading's
    /// rate over the speed.
    pub fn curvature_at(&self, seconds: f32) -> f32 {
        let rate: f32 = self
            .bends
            .iter()
            .map(|(deg, hz, ph)| deg.to_radians() * std::f32::consts::TAU * hz * (std::f32::consts::TAU * hz * seconds + ph).cos())
            .sum();
        rate / self.speed.max(1.0)
    }
}

impl Resolved {
    /// A car's cabin as the glass mirrors it, cd/m²: its dark trim, lit by what comes in through the
    /// windows (a twentieth of the sky's light; the shader's `highway_cabin`).
    pub fn cabin_interior(&self) -> [f32; 3] {
        [0, 1, 2].map(|i| CABIN_FILL * 0.5 * (self.zenith[i] + self.horizon[i]))
    }
}
