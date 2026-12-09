//! Forest hike (#1381): a canopy over a trail. Under leaves the sky the glass mirrors is mostly
//! them, lit green from above, and the sun reaches the device only through gaps: each gap is a
//! pinhole that projects an image of the sun's disk, about the gap's height / 108 across (the disk
//! is 0.53°; Smith et al. 1989, "Penumbral effects on sunlight penetration in plant communities"),
//! so a canopy 12 m up throws sunflecks about 11 cm across, the size of a phone. Where one lands
//! the sun both glints in the glass and lights the screen's surface, whose diffuse reflection (ρE/π,
//! ρ about 1% for a phone's front stack) lifts the blacks as a bright patch; the shader draws the
//! gaps as an animated projected pattern that the walk and the wind move across the screen.

use super::{Coating, MotionKind, NATIVE_CONTRAST, Pose, Preset, Resolved, Weather, contrast_ratio, dot, luma};

pub const PRESET: Preset = Preset {
    name: "forest",
    label: "Forest hike",
    summary: "A trail under a leaf canopy: green light, the sun through gaps in the leaves as bright patches drifting over the screen, and a walking hand's sway.",
    time_of_day: 13.0,
    weather: Weather::Clear,
    coating: Coating::Glossy,
    lamps: &[],
    motion: MotionKind::Walk,
};

/// A phone's front stack's diffuse reflectance (specular excluded): what of the light landing on
/// the screen comes back as a veil, ρE/π cd/m² under E lux.
pub const SCREEN_DIFFUSE: f32 = 0.01;
/// Steps a second at a hiker's walking cadence (about 110 a minute).
pub const STEP_HZ: f32 = 1.8;
/// The sun's disk's angular diameter, radians: a pinhole's sunfleck is its height times this.
pub const SUN_DIAMETER: f32 = 0.0093;

/// Leaves over the device.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Canopy {
    /// The share of the sky the leaves hide, 0..1: the rest are gaps, and the share of the screen in a sunfleck.
    pub cover: f32,
    /// How high the leaves are over the device, meters: sets a sunfleck's size.
    pub height_m: f32,
    /// The color of light through and off sunlit leaves (linear, brightest channel 1).
    pub leaf: [f32; 3],
    /// What the leaves under a clear sun shine with, as a share of the sun's illuminance on the
    /// ground over π: the leaves' transmittance and reflectance, averaged with their shaded ones.
    pub glow: f32,
    /// How fast the flecks drift with the wind, m/s.
    pub wind: f32,
    /// The walk's pace, m/s: the canopy's pattern sweeps down the screen at it.
    pub walk: f32,
}

/// A temperate broadleaf canopy over a trail at a hiking pace: 12% of the sky open (a closed
/// canopy's sky view, as hemispherical photographs measure it, is 5-20%) and about 4 km/h.
pub const FOREST_CANOPY: Canopy = Canopy { cover: 0.88, height_m: 12.0, leaf: [0.42, 1.0, 0.30], glow: 0.015, wind: 0.08, walk: 1.1 };

/// The canopy an environment walks under, if any.
pub fn canopy(name: &str) -> Option<Canopy> {
    name.eq_ignore_ascii_case("forest").then_some(FOREST_CANOPY)
}

impl Canopy {
    /// A sunfleck's diameter on the screen, meters.
    pub fn fleck_m(&self) -> f32 {
        self.height_m * SUN_DIAMETER
    }
}

impl Resolved {
    /// Puts `c` overhead: the sky becomes mostly leaves, lit by the sun from above, the horizon
    /// the trunks and understory in their shade, the ground a dim forest floor (its sunflecks
    /// averaged in). The sun's own light is kept: it is what lands in a gap.
    pub fn under(&mut self, c: Canopy) {
        let gap = 1.0 - c.cover;
        let on_ground = self.sun_lux * self.sun_elevation.max(0.0).to_radians().sin();
        let leaves = c.glow * on_ground / std::f32::consts::PI + 0.08 * luma(self.zenith);
        let shade = 0.3 * leaves + gap * luma(self.horizon) * 0.3;
        let floor = 0.12 * (gap * on_ground + std::f32::consts::PI * leaves) / std::f32::consts::PI;
        let trunk = [0.55, 0.8, 0.4];
        for i in 0..3 {
            self.zenith[i] = c.cover * leaves * c.leaf[i] + gap * self.zenith[i];
            self.horizon[i] = shade * trunk[i];
            self.ground[i] = floor * [0.6, 0.75, 0.45][i];
        }
        self.canopy = Some(c);
    }

    /// The light a sunfleck adds to the screen's surface at `pose`, cd/m²: the sun's illuminance
    /// on the glass, ρE/π. Zero without a canopy (elsewhere the sun is everywhere or nowhere).
    pub fn fleck_nits(&self, pose: Pose) -> f32 {
        if self.canopy.is_none() {
            return 0.0;
        }
        let m = pose.matrix();
        let n = [m[0][2], m[1][2], m[2][2]];
        let lit = self.sun_lux * dot(n, self.sun_dir).max(0.0);
        SCREEN_DIFFUSE * lit / std::f32::consts::PI * self.glare_scale()
    }

    /// The screen's contrast ratio in shade and in a sunfleck at `pose`: in shade the glass
    /// mirrors the leaves and the screen's surface takes their light; in a fleck the sun's glint
    /// and its diffuse veil join them. `None` without a canopy.
    pub fn dapple_contrast(&self, pose: Pose) -> Option<(f32, f32)> {
        self.canopy?;
        let (sky, sun) = self.reflected_split(pose, 1.0);
        // The shade's own veil: the leaves and the sky through the gaps, ρ·πL/π.
        let ambient = SCREEN_DIFFUSE * luma(self.zenith) * self.glare_scale();
        let white = self.screen_nits * self.screen_scale(pose.roll);
        let black = white / NATIVE_CONTRAST;
        let shade = contrast_ratio(white, black, sky + ambient);
        let fleck = contrast_ratio(white, black, sky + ambient + sun + self.fleck_nits(pose));
        Some((shade, fleck))
    }
}
