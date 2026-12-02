//! Environment effects (#1378): how a device's screen looks to its user in a real setting. An
//! environment is data: a sun at a time of day, a sky, light sources, weather, a glass coating and
//! the device's pose over time. This module is the logic (no GPU, no I/O: the device's saved file is `sim-api`'s `Store`); the
//! desktop's 3D view (`desktop/src/scene/environment.rs`) packs a [`Resolved`] into uniforms and
//! its shader draws the glass over the live screen.
//!
//! Units are physical so a setting can be reproduced and argued about: light in lux (the sun) and
//! cd/m² ("nits": the sky, lamps, the screen). The screen's emission at the device's brightness
//! ([`screen_nits`]) is what the reflected light is compared with, so "the screen at 40% in full
//! sun" is a number, [`contrast_ratio`], not a look.
//!
//! The model, from published practice (docs/desktop.md "Environment effects"):
//! - Cover glass reflects with Fresnel: Schlick's approximation with F0 = ((n-1)/(n+1))² = 0.04
//!   for glass (n = 1.5); an anti-reflective stack brings it to about 1% ([`Coating`]).
//! - The sun is a disk of 0.53°; a surface's roughness blurs its reflection into a Gaussian lobe
//!   ([`sun_glare_nits`]), so a glossy screen shows a hard glint and an etched one a broad haze.
//! - Reflected light lifts the screen's blacks and so cuts contrast: (white + R) / (black + R).
//! - The sun's illuminance and the sky's luminance follow elevation (tables in [`Resolved::at`]).
//!
//! Orientation: +y up, +z toward the viewer from a face-on device, +x to the viewer's right.
//! Azimuth 0 is behind the viewer's shoulder (the sun at its highest, facing the light), positive
//! toward +x, so noon is 0° and 6:00 is +90°.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

use crate::form_factor::FormFactor;

pub mod jog;
pub use jog::{Gait, Hold};
pub mod city;

/// The environment a device has when none is named, and what `environment` with no name resets to.
pub const OFF: &str = "off";
/// A screen's own white to black before any light lands on it (typical LCD-class panel; an OLED's
/// is far higher, so this is the pessimistic end that glare then dominates anyway).
pub const NATIVE_CONTRAST: f32 = 1000.0;
/// The share of reflected light polarized lenses pass.
pub const POLARIZED_GLARE: f32 = 0.45;
/// The least of the screen's own light polarized lenses pass at any roll.
pub const POLARIZED_FLOOR: f32 = 0.03;
/// The share of the world the viewer's own body hides from a face-on glass (the shader's value).
const VIEWER_BLOCK: f32 = 0.92;
/// The 60 fps budget, milliseconds a frame may take.
pub const BUDGET_MS: f32 = 1000.0 / 60.0;

/// The glass over the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Coating {
    /// Bare cover glass: a hard mirror (F0 0.04).
    #[default]
    Glossy,
    /// An anti-reflective stack: about a quarter of the reflection, still glossy.
    AntiReflective,
    /// An anti-glare etch: the same reflection spread into a wide haze.
    Matte,
}

impl Coating {
    pub const ALL: [Coating; 3] = [Coating::Glossy, Coating::AntiReflective, Coating::Matte];

    pub fn as_str(self) -> &'static str {
        match self {
            Coating::Glossy => "glossy",
            Coating::AntiReflective => "anti_reflective",
            Coating::Matte => "matte",
        }
    }

    pub fn parse(s: &str) -> Result<Coating, String> {
        Coating::ALL
            .into_iter()
            .find(|c| c.as_str() == s.trim().to_ascii_lowercase().replace('-', "_"))
            .ok_or_else(|| format!("unknown coating `{s}`: {}", names(Coating::ALL.iter().map(|c| c.as_str()))))
    }

    /// (reflectance at normal incidence, roughness 0..1).
    pub fn surface(self) -> (f32, f32) {
        match self {
            Coating::Glossy => (0.04, 0.02),
            Coating::AntiReflective => (0.01, 0.02),
            Coating::Matte => (0.04, 0.35),
        }
    }
}

/// How much the glass costs per frame, in steps.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Quality {
    /// The sun's glint and a sky gradient on the glass.
    Low,
    /// Adds the lamps and rain on the glass.
    #[default]
    Medium,
    /// Adds the sun's scatter halo (a wide tail of its light that lifts the blacks around the
    /// glint, in daylight too) and drops that slide in the rain.
    High,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Low, Quality::Medium, Quality::High];

    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Low => "low",
            Quality::Medium => "medium",
            Quality::High => "high",
        }
    }

    pub fn parse(s: &str) -> Result<Quality, String> {
        Quality::ALL
            .into_iter()
            .find(|q| q.as_str() == s.trim().to_ascii_lowercase())
            .ok_or_else(|| format!("unknown quality `{s}`: {}", names(Quality::ALL.iter().map(|q| q.as_str()))))
    }

    /// The shader's code for it.
    pub fn code(self) -> f32 {
        self as u8 as f32
    }

    pub fn lower(self) -> Option<Quality> {
        match self {
            Quality::Low => None,
            Quality::Medium => Some(Quality::Low),
            Quality::High => Some(Quality::Medium),
        }
    }

    pub fn higher(self) -> Option<Quality> {
        match self {
            Quality::Low => Some(Quality::Medium),
            Quality::Medium => Some(Quality::High),
            Quality::High => None,
        }
    }
}

/// The weather over the device.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Weather {
    #[default]
    Clear,
    /// A flat gray sky and a sun that casts no glint.
    Overcast,
    /// Overcast, with drops on the glass and a wet surface.
    Rain,
}

impl Weather {
    pub const ALL: [Weather; 3] = [Weather::Clear, Weather::Overcast, Weather::Rain];

    pub fn as_str(self) -> &'static str {
        match self {
            Weather::Clear => "clear",
            Weather::Overcast => "overcast",
            Weather::Rain => "rain",
        }
    }

    pub fn parse(s: &str) -> Result<Weather, String> {
        Weather::ALL
            .into_iter()
            .find(|w| w.as_str() == s.trim().to_ascii_lowercase())
            .ok_or_else(|| format!("unknown weather `{s}`: {}", names(Weather::ALL.iter().map(|w| w.as_str()))))
    }
}

fn names<'a>(it: impl Iterator<Item = &'a str>) -> String {
    format!("one of {}", it.collect::<Vec<_>>().join(", "))
}

/// A named starting point: what the catalog lists.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Preset {
    pub name: &'static str,
    pub label: &'static str,
    pub summary: &'static str,
    /// Hours, 0..24.
    pub time_of_day: f32,
    pub weather: Weather,
    pub coating: Coating,
    pub lamps: &'static [Lamp],
    pub motion: MotionKind,
}

/// A light source other than the sun: a streetlamp, a neon sign, a window.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lamp {
    /// Where it is, in the orientation above (need not be unit).
    pub direction: [f32; 3],
    pub kelvin: f32,
    /// Its surface's luminance, cd/m².
    pub nits: f32,
    /// Its angular radius, radians: a point source is small, an area light large.
    pub radius: f32,
}

/// How the device's pose moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionKind {
    /// Held still: nothing animates, and the view draws only when something else changes.
    Still,
    /// A hand's slow sway.
    Hand,
    /// Held leaned back at the reading angle and steady: the pose is the setting's, nothing animates.
    Held,
    /// Read while walking (#1381): the hand's sway with each step's bob and the stride's roll.
    Walk,
    /// Mounted in a moving car (#1382): a head unit in the dash or a phone in a mount, steady but for
    /// the road's vibration, a fine jitter of the pose. The car's own turns are [`Drive`]'s.
    Vehicle,
    /// Carried by a runner (#1383): a phone in the hand or a watch on the wrist, bobbing and
    /// swaying at the cadence ([`Gait`]).
    Jog,
}

/// Every environment the system knows. The starter is `daylight`; #1379-#1383 add the others
/// (`night_city`, #1380, is [`city`]'s).
pub const PRESETS: &[Preset] = &[
    Preset {
        name: "daylight",
        label: "Daylight",
        summary: "Outdoors under an open sky: the sun, the sky's gradient and the ground, with the hand's slow sway.",
        time_of_day: 15.0,
        weather: Weather::Clear,
        coating: Coating::Glossy,
        lamps: &[],
        motion: MotionKind::Hand,
    },
    Preset {
        name: "sunlight",
        label: "Direct sunlight",
        summary: "Bright outdoor sun on the glass: a sun to sweep through the day, cloud cover, the device's tilt to it, and the contrast the screen keeps under the glare.",
        time_of_day: 14.5,
        weather: Weather::Clear,
        coating: Coating::Glossy,
        lamps: &[],
        motion: MotionKind::Held,
    },
    Preset {
        name: "forest",
        label: "Forest hike",
        summary: "A trail under a leaf canopy: green light, the sun through gaps in the leaves as bright patches drifting over the screen, and a walking hand's sway.",
        time_of_day: 13.0,
        weather: Weather::Clear,
        coating: Coating::Glossy,
        lamps: &[],
        motion: MotionKind::Walk,
    },
    Preset {
        name: "highway",
        label: "Highway drive",
        summary: "Inside a car on a highway, for a head unit or a phone in a mount: the sun through the windshield sweeping across the glass as the road curves, the road's vibration, the dash's ambient light and oncoming headlights at night, rain and wipers on the windshield.",
        time_of_day: 16.5,
        weather: Weather::Clear,
        coating: Coating::Glossy,
        lamps: &[CABIN_AMBIENT],
        motion: MotionKind::Vehicle,
    },
    city::PRESET,
    Preset {
        name: "jogging",
        label: "Jogging",
        summary: "Running on a wooded trail while glancing at a phone in the hand or a watch on the wrist: a bob and sway at the running cadence, the wrist's turn for a glance, sun and shade from the trees, and the trail blurred by the motion behind a sharp screen.",
        time_of_day: 9.5,
        weather: Weather::Clear,
        coating: Coating::Glossy,
        lamps: &[],
        motion: MotionKind::Jog,
    },
];

/// A car's ambient light strip, up and behind the driver (the headliner's and doors' lighting): what
/// the glass of a head unit mirrors at night. Scaled by [`Resolved::night`], so it is out by day.
pub const CABIN_AMBIENT: Lamp = Lamp { direction: [0.0, 0.62, 0.78], kelvin: 4_200.0, nits: 12.0, radius: 0.3 };

pub fn preset(name: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim()))
}

/// What a device was asked to have: a preset and the overrides on it. Saved per device
/// (`sim-api`'s `Store`), so the API and the desktop agree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// A preset's name; [`OFF`] or empty is no environment.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_of_day: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weather: Option<Weather>,
    /// Scales every light: 1 is as measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub intensity: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coating: Option<Coating>,
    /// The screen's brightness, 0..1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brightness: Option<f32>,
    /// Which way the user faces, degrees from away from the sun at its highest (positive turns the
    /// sun toward their right): moves the sun round the sky and leaves its height.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heading: Option<f32>,
    /// Pinned; unset follows the frame-time governor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<Quality>,
    /// Cloud over the sun, 0 (clear) to 1 (overcast): thins the sun's disk and the sky's light.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_cover: Option<f32>,
    /// How far the device leans back, degrees (0 upright, positive turns the glass up toward the
    /// sky): the tilt relative to the sun. Unset: the preset's hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tilt: Option<f32>,
    /// The device's turn about its own axis, degrees (0 portrait, 90 landscape).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roll: Option<f32>,
    /// The viewer wears polarized sunglasses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polarized: Option<bool>,
    /// A runner's steps a minute (`jogging`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cadence: Option<f32>,
    /// How a runner carries the device (`jogging`); unset follows the device: a watch on the
    /// wrist, anything else in the hand ([`Settings::resolve_as`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<Hold>,
    /// The motion stands still at [`Settings::motion_time`] (0 s unset), to inspect a moment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub paused: Option<bool>,
    /// Seconds into the motion it is frozen at; set alone, it pauses there too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub motion_time: Option<f32>,
}

/// The latest moment the motion can be frozen at, seconds.
pub const MAX_MOTION_TIME: f32 = 3600.0;
/// The screen brightness a device has when the environment doesn't say.
pub const DEFAULT_BRIGHTNESS: f32 = 0.5;
/// The most intensity asks for.
pub const MAX_INTENSITY: f32 = 4.0;

impl Settings {
    pub fn is_off(&self) -> bool {
        self.name.is_empty() || self.name.eq_ignore_ascii_case(OFF)
    }

    /// Checks every field: a name that is known and numbers in range.
    pub fn check(&self) -> Result<(), String> {
        if !self.is_off() && preset(&self.name).is_none() {
            let known: Vec<&str> = PRESETS.iter().map(|p| p.name).chain([OFF]).collect();
            return Err(format!("unknown environment `{}`: one of {}", self.name, known.join(", ")));
        }
        if let Some(t) = self.time_of_day
            && !(0.0..24.0).contains(&t)
        {
            return Err(format!("`time_of_day` is hours from 0 up to 24, not {t}"));
        }
        if let Some(i) = self.intensity
            && !(0.0..=MAX_INTENSITY).contains(&i)
        {
            return Err(format!("`intensity` is 0 to {MAX_INTENSITY}, not {i}"));
        }
        if let Some(h) = self.heading
            && !(-180.0..=180.0).contains(&h)
        {
            return Err(format!("`heading` is -180 to 180 degrees, not {h}"));
        }
        if let Some(b) = self.brightness
            && !(0.0..=1.0).contains(&b)
        {
            return Err(format!("`brightness` is 0 to 1, not {b}"));
        }
        if let Some(c) = self.cloud_cover
            && !(0.0..=1.0).contains(&c)
        {
            return Err(format!("`cloud_cover` is 0 (clear) to 1 (overcast), not {c}"));
        }
        if let Some(t) = self.tilt
            && !(-90.0..=90.0).contains(&t)
        {
            return Err(format!("`tilt` is -90 to 90 degrees, not {t}"));
        }
        if let Some(r) = self.roll
            && !(-180.0..=180.0).contains(&r)
        {
            return Err(format!("`roll` is -180 to 180 degrees, not {r}"));
        }
        let (lo, hi) = jog::CADENCE_RANGE;
        if let Some(c) = self.cadence
            && !(lo..=hi).contains(&c)
        {
            return Err(format!("`cadence` is {lo} to {hi} steps a minute, not {c}"));
        }
        if let Some(t) = self.motion_time
            && !(0.0..=MAX_MOTION_TIME).contains(&t)
        {
            return Err(format!("`motion_time` is 0 to {MAX_MOTION_TIME} seconds, not {t}"));
        }
        Ok(())
    }

    /// [`Settings::resolve`] for a device of `form`: an unset [`Settings::hold`] is the form's
    /// ([`Hold::for_form`]: a watch on the wrist).
    pub fn resolve_as(&self, form: FormFactor) -> Result<Option<Resolved>, String> {
        if self.hold.is_some() {
            return self.resolve();
        }
        Settings { hold: Some(Hold::for_form(form)), ..self.clone() }.resolve()
    }

    /// The moment the motion is frozen at, if it is paused.
    pub fn frozen_at(&self) -> Option<f32> {
        (self.paused == Some(true) || (self.paused.is_none() && self.motion_time.is_some())).then(|| self.motion_time.unwrap_or(0.0))
    }

    /// The preset with the overrides applied; `None` for no environment.
    pub fn resolve(&self) -> Result<Option<Resolved>, String> {
        self.check()?;
        let Some(p) = (!self.is_off()).then(|| preset(&self.name)).flatten() else { return Ok(None) };
        let weather = self.weather.unwrap_or(p.weather);
        let mut r = Resolved::at(self.time_of_day.unwrap_or(p.time_of_day), weather, self.intensity.unwrap_or(1.0));
        let vehicle = p.motion == MotionKind::Vehicle;
        r.face(self.heading.unwrap_or(if vehicle { HIGHWAY_HEADING } else { 0.0 }));
        r.clouds(self.cloud_cover.unwrap_or(0.0));
        r.polarized = self.polarized.unwrap_or(false);
        r.name = p.name;
        let (f0, rough) = self.coating.unwrap_or(p.coating).surface();
        // Water on the glass fills its micro-roughness; inside a car the rain is on the windshield,
        // and the device's glass stays dry.
        if vehicle {
            r.drive = Some(Drive { rain: r.rain, ..Drive::HIGHWAY });
            r.rain = 0.0;
        }
        (r.f0, r.roughness) = (f0, if r.rain > 0.0 { rough * 0.5 } else { rough });
        r.coating = self.coating.unwrap_or(p.coating);
        // A car's ambient lighting shows only once it is dark.
        let lamp_k = r.intensity * if vehicle { r.night() } else { 1.0 };
        r.lamps = p.lamps.iter().map(|l| l.scaled(lamp_k)).collect();
        let brightness = if vehicle { head_unit_brightness(r.night()) } else { DEFAULT_BRIGHTNESS };
        r.screen_nits = screen_nits(self.brightness.unwrap_or(brightness));
        r.motion = match p.motion {
            MotionKind::Jog => {
                PoseMotion::jog(Gait { cadence: self.cadence.unwrap_or(jog::DEFAULT_CADENCE), hold: self.hold.unwrap_or_default() })
            }
            kind => PoseMotion::of(kind),
        };
        r.motion.frozen = self.frozen_at();
        if let Some(t) = self.tilt {
            r.motion.rest.pitch = t;
        }
        if let Some(roll) = self.roll {
            r.motion.rest.roll = roll;
        }
        r.quality = self.quality;
        if let Some(c) = canopy(p.name) {
            r.under(c);
        }
        if r.name == city::NAME {
            city::apply(&mut r, self);
        }
        Ok(Some(r))
    }
}

impl Lamp {
    fn scaled(&self, k: f32) -> Lamp {
        Lamp { nits: self.nits * k, ..*self }
    }
}

/// An environment with every number worked out.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    pub name: &'static str,
    pub time_of_day: f32,
    pub weather: Weather,
    pub intensity: f32,
    pub coating: Coating,
    pub f0: f32,
    pub roughness: f32,
    /// The sun's elevation above the horizon, degrees (negative: down).
    pub sun_elevation: f32,
    pub sun_azimuth: f32,
    /// The sun's direction, unit, toward it.
    pub sun_dir: [f32; 3],
    /// Illuminance of a surface facing it, lux, after weather and intensity.
    pub sun_lux: f32,
    /// Linear color of the sun's light, brightest channel 1.
    pub sun_color: [f32; 3],
    /// Sky luminance overhead, at the horizon and the ground's, cd/m², as colors.
    pub zenith: [f32; 3],
    pub horizon: [f32; 3],
    pub ground: [f32; 3],
    pub lamps: Vec<Lamp>,
    /// 0..1: drops on the glass.
    pub rain: f32,
    /// 0..1: how wet the surroundings are.
    pub wetness: f32,
    pub screen_nits: f32,
    pub motion: PoseMotion,
    /// The quality the settings pin, if any.
    pub quality: Option<Quality>,
    /// 0..1: cloud over a clear sky's sun.
    pub cloud_cover: f32,
    /// Polarized sunglasses between the viewer and the glass.
    pub polarized: bool,
    /// Leaves overhead (#1381): the sky is mostly them, and the sun lands only in their gaps.
    pub canopy: Option<Canopy>,
    /// The road, when the device rides in a car (#1382).
    pub drive: Option<Drive>,
    /// The night city's lights (#1380), for that environment.
    pub city: Option<city::City>,
}

/// Linear interpolation in log space through (x, y) points sorted by x; clamps at the ends.
fn log_table(x: f32, t: &[(f32, f32)]) -> f32 {
    let (first, last) = (t[0], t[t.len() - 1]);
    if x <= first.0 {
        return first.1;
    }
    if x >= last.0 {
        return last.1;
    }
    let i = t.windows(2).position(|w| x <= w[1].0).unwrap_or(0);
    let ((x0, y0), (x1, y1)) = (t[i], t[i + 1]);
    let k = (x - x0) / (x1 - x0);
    (y0.ln() + k * (y1.ln() - y0.ln())).exp()
}

/// The sun's elevation, degrees, at an hour of the day: up at 6:00, highest at noon, down at
/// 18:00 (a temperate summer's 70° peak).
pub fn sun_elevation(hours: f32) -> f32 {
    70.0 * (std::f32::consts::PI * (hours - 6.0) / 12.0).sin()
}

/// Which way the sun lies at an hour, degrees (0 behind the viewer, +90 at 6:00 to the right).
pub fn sun_azimuth(hours: f32) -> f32 {
    (12.0 - hours) * 15.0
}

/// The direction for an elevation and azimuth.
pub fn direction(elevation_deg: f32, azimuth_deg: f32) -> [f32; 3] {
    let (e, a) = (elevation_deg.to_radians(), azimuth_deg.to_radians());
    [a.sin() * e.cos(), e.sin(), a.cos() * e.cos()]
}

/// A blackbody's color as linear RGB with its brightest channel 1 (Tanner Helland's fit,
/// good from 1000 K to 12000 K).
pub fn kelvin_rgb(kelvin: f32) -> [f32; 3] {
    let t = kelvin.clamp(1000.0, 12000.0) / 100.0;
    let r = if t <= 66.0 { 255.0 } else { 329.698_73 * (t - 60.0).powf(-0.133_204_76) };
    let g = if t <= 66.0 { 99.470_8 * t.ln() - 161.119_57 } else { 288.122_17 * (t - 60.0).powf(-0.075_514_85) };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_73 * (t - 10.0).ln() - 305.044_8
    };
    let lin = |c: f32| {
        let c = (c / 255.0).clamp(0.0, 1.0);
        if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    };
    let c = [lin(r), lin(g), lin(b)];
    let m = c[0].max(c[1]).max(c[2]).max(1e-6);
    c.map(|v| v / m)
}

impl Resolved {
    /// The sun, sky and ground at an hour under a weather, every light scaled by `intensity`.
    /// (Illuminance and luminance by elevation: Wikipedia's lux table, clear-sky practice:
    /// 100 klx and about 8000 cd/m² overhead near noon, 400 lx at sunrise, 3 lx at the end of
    /// civil twilight.)
    pub fn at(time_of_day: f32, weather: Weather, intensity: f32) -> Resolved {
        let elevation = sun_elevation(time_of_day);
        let azimuth = sun_azimuth(time_of_day);
        let up = elevation.max(0.0);
        // Air mass thins the sun's light toward the horizon.
        let clear_lux = if elevation <= 0.0 {
            0.0
        } else {
            log_table(up, &[(0.0, 400.0), (5.0, 10_000.0), (15.0, 40_000.0), (35.0, 80_000.0), (90.0, 110_000.0)])
        };
        let zenith_nits =
            log_table(elevation, &[(-18.0, 0.002), (-6.0, 1.0), (0.0, 40.0), (10.0, 2_500.0), (30.0, 6_000.0), (90.0, 8_000.0)]);
        let (sun_k, sky_k, sun_share, sky_share, rain, wet) = match weather {
            Weather::Clear => (kelvin_for(elevation), 12_000.0, 1.0, 1.0, 0.0, 0.0),
            Weather::Overcast => (6_500.0, 7_500.0, 0.0, 0.55, 0.0, 0.0),
            Weather::Rain => (6_500.0, 8_000.0, 0.0, 0.3, 1.0, 1.0),
        };
        let sun_lux = clear_lux * sun_share * intensity;
        let sky = kelvin_rgb(sky_k);
        let overhead = zenith_nits * sky_share * intensity;
        let flat = weather != Weather::Clear;
        // A clear sky is brighter and paler at the horizon; a cloud deck is even.
        let horizon_k = if flat { 1.0 } else { 1.7 };
        let zenith = sky.map(|c| c * overhead);
        let horizon = sky.map(|c| c * overhead * horizon_k);
        // The ground returns a fifth of what lands on it (wet ground returns less, and mirrors).
        let albedo = if wet > 0.0 { 0.12 } else { 0.2 };
        let lit = sun_lux * up.to_radians().sin() + std::f32::consts::PI * 0.6 * overhead;
        let ground = [albedo * lit / std::f32::consts::PI; 3];
        Resolved {
            name: OFF,
            time_of_day,
            weather,
            intensity,
            coating: Coating::Glossy,
            f0: 0.04,
            roughness: 0.02,
            sun_elevation: elevation,
            sun_azimuth: azimuth,
            sun_dir: direction(elevation, azimuth),
            sun_lux,
            sun_color: kelvin_rgb(sun_k),
            zenith,
            horizon,
            ground,
            lamps: Vec::new(),
            rain,
            wetness: wet,
            screen_nits: screen_nits(DEFAULT_BRIGHTNESS),
            motion: PoseMotion::default(),
            quality: None,
            cloud_cover: 0.0,
            polarized: false,
            canopy: None,
            drive: None,
            city: None,
        }
    }

    /// Puts `cover` (0..1) of cloud over a clear sky: the sun's disk dims faster than the sky does
    /// (a thin veil still casts a shadow, a deck does not), and the sky, its light and the
    /// ground's go toward the overcast ones. Another weather already has its own cloud.
    pub fn clouds(&mut self, cover: f32) {
        let c = cover.clamp(0.0, 1.0);
        self.cloud_cover = c;
        if c == 0.0 || self.weather != Weather::Clear {
            return;
        }
        let deck = Resolved::at(self.time_of_day, Weather::Overcast, self.intensity);
        let mix = |a: [f32; 3], b: [f32; 3]| [0, 1, 2].map(|i| a[i] + c * (b[i] - a[i]));
        self.sun_lux *= (1.0 - c) * (1.0 - c);
        self.sun_color = mix(self.sun_color, deck.sun_color);
        self.zenith = mix(self.zenith, deck.zenith);
        self.horizon = mix(self.horizon, deck.horizon);
        self.ground = mix(self.ground, deck.ground);
    }

    /// The share of the glass's reflection that gets through the viewer's lenses: polarized ones
    /// block most of the (largely s-polarized) light a glass reflects at these angles.
    pub fn glare_scale(&self) -> f32 {
        if self.polarized { POLARIZED_GLARE } else { 1.0 }
    }

    /// The share of the screen's own light the viewer's lenses pass when the device is rolled
    /// `roll` degrees. An LCD or OLED emits linearly polarized light, so a polarizer passes
    /// cos²(roll) of it: all in portrait, none in landscape (Malus's law). A floor keeps it from
    /// going fully black, as stacks of films and lens tolerances do.
    pub fn screen_scale(&self, roll: f32) -> f32 {
        if self.polarized { roll.to_radians().cos().powi(2).max(POLARIZED_FLOOR) } else { 1.0 }
    }

    /// The light the glass sends to a viewer facing it straight on from the screen's center, at
    /// `pose`, cd/m² (luminance): the sky and ground and the sun's lobe, times the Fresnel
    /// reflectance, with the viewer's body hiding what is behind them (as the shader does).
    pub fn reflected_nits(&self, pose: Pose) -> f32 {
        let (sky, sun) = self.reflected_split(pose, 1.0);
        sky + sun
    }

    /// [`Resolved::reflected_nits`] with `sun` (0..1) of the sun reaching the glass (a runner's
    /// shade).
    fn reflected_in(&self, pose: Pose, sun: f32) -> f32 {
        let (sky, sun) = self.reflected_split(pose, sun);
        sky + sun
    }

    /// [`Resolved::reflected_nits`] as (what the sky, ground and leaves give, what the sun's lobe
    /// gives, `sun` (0..1) of it reaching the glass): under a canopy the sun's part is there only
    /// in a sunfleck.
    fn reflected_split(&self, pose: Pose, sun: f32) -> (f32, f32) {
        let m = pose.matrix();
        // The glass's normal in the world: the pose applied to +z, a row-major matrix's third column.
        let n = [m[0][2], m[1][2], m[2][2]];
        let e = [0.0, 0.0, 1.0];
        let nv = n[2].max(0.0);
        let d = reflect(e, n);
        let fres = fresnel(self.f0, nv);
        let mut sky = luma(self.sky(d));
        let angle = dot(d, self.sun_dir).clamp(-1.0, 1.0).acos();
        let mut sun = sun * sun_glare_nits(self.sun_lux, 1.0, angle, self.roughness) * luma(self.sun_color);
        if self.drive.is_some() {
            // Inside a car the glass mirrors the cabin, and the world only through its windows.
            let open = cabin_open(d);
            sky = open * sky + (1.0 - open) * luma(self.cabin_interior());
            sun *= open;
        }
        // The lamps' lobes, blurred by the glass as the shader's `lobe` does.
        let lamps: f32 = self
            .lamps
            .iter()
            .map(|l| {
                let a = dot(d, normalize(l.direction)).clamp(-1.0, 1.0).acos();
                let (sigma, blur) = ((l.radius * 0.5).max(0.001), lobe_sigma(self.roughness));
                let s2 = sigma * sigma + blur * blur;
                l.nits * luma(kelvin_rgb(l.kelvin)) * (sigma * sigma / s2) * (-a * a / (2.0 * s2)).exp()
            })
            .sum();
        let seen = 1.0 - VIEWER_BLOCK * smoothstep(0.86, 0.95, dot(d, normalize([0.0, -0.25, 1.0])));
        let k = fres * seen * self.glare_scale();
        (k * (sky + lamps), k * sun)
    }

    /// The sky overhead blending to the horizon's, the ground below, and a rough glass's blur of
    /// them (the shader's `env_sky`).
    fn sky(&self, d: [f32; 3]) -> [f32; 3] {
        let up = smoothstep(0.0, 0.85, d[1]);
        let lit = smoothstep(-0.04, 0.04, d[1]);
        let blur = (self.roughness * 1.6).clamp(0.0, 0.7);
        [0, 1, 2].map(|i| {
            let sky = self.horizon[i] + up * (self.zenith[i] - self.horizon[i]);
            let l = self.ground[i] + lit * (sky - self.ground[i]);
            let mean = (self.ground[i] + self.horizon[i] + self.zenith[i]) / 3.0;
            l + blur * (mean - l)
        })
    }

    /// The contrast ratio of the screen's white to its black as the viewer reads it at `pose`:
    /// [`contrast_ratio`] with the glass's reflection over both and the display's own
    /// [`NATIVE_CONTRAST`] (what a readability check is after: 3:1 is the floor WCAG sets for
    /// large text, 4.5:1 for body text).
    pub fn contrast_at(&self, pose: Pose) -> f32 {
        self.contrast_in(pose, 1.0)
    }

    fn contrast_in(&self, pose: Pose, sun: f32) -> f32 {
        let white = self.screen_nits * self.screen_scale(pose.roll);
        contrast_ratio(white, white / NATIVE_CONTRAST, self.reflected_in(pose, sun))
    }

    /// The share of the sun that reaches the glass `seconds` into the motion: a runner's trail
    /// passes through shade ([`Gait::sun`]); anything else stands in the open.
    pub fn sun_share(&self, seconds: f32) -> f32 {
        self.motion.gait.map_or(1.0, |g| g.sun(self.motion.time(seconds)))
    }

    /// How dark it is, 0 (day) to 1 (night): from the sun's elevation, through civil twilight.
    pub fn night(&self) -> f32 {
        1.0 - smoothstep(-6.0, 4.0, self.sun_elevation)
    }

    /// The sun's direction `seconds` into the motion: a car's turns carry it round the sky.
    pub fn sun_dir_at(&self, seconds: f32) -> [f32; 3] {
        match &self.drive {
            Some(d) => direction(self.sun_elevation, self.sun_azimuth + d.heading_at(seconds)),
            None => self.sun_dir,
        }
    }

    /// This environment as it stands `seconds` into its motion: the pose's and the road's.
    pub fn contrast_at_time(&self, seconds: f32) -> f32 {
        let mut now = self.clone();
        now.sun_dir = self.sun_dir_at(seconds);
        // In the light that reaches the glass then: a runner's trail passes through shade (#1383).
        now.contrast_in(self.motion.pose(seconds), self.sun_share(seconds))
    }

    /// A car's cabin as the glass mirrors it, cd/m²: its dark trim, lit by what comes in through the
    /// windows (a twentieth of the sky's light; the shader's `highway_cabin`).
    pub fn cabin_interior(&self) -> [f32; 3] {
        [0, 1, 2].map(|i| CABIN_FILL * 0.5 * (self.zenith[i] + self.horizon[i]))
    }

    /// Turns the user to face `heading` degrees: the sun's azimuth moves by it.
    pub fn face(&mut self, heading: f32) {
        self.sun_azimuth = sun_azimuth(self.time_of_day) + heading;
        self.sun_dir = direction(self.sun_elevation, self.sun_azimuth);
    }

    /// The sky in a word: the weather's, and for a clear one the cloud cover's (clear under 0.2,
    /// overcast over 0.8, partly cloudy between).
    pub fn sky_word(&self) -> &'static str {
        match self.weather {
            Weather::Clear if self.cloud_cover > 0.8 => "overcast",
            Weather::Clear if self.cloud_cover >= 0.2 => "partly cloudy",
            other => other.as_str(),
        }
    }

    /// A one-line statement of what this is, for the API's answer and the HUD.
    pub fn describe(&self) -> String {
        if let Some(c) = &self.city {
            return city::describe(self, c);
        }
        let mut line = format!(
            "{} at {:02}:{:02}, {}, sun {:.0}° up, {:.0} lx, {} glass",
            self.name,
            self.time_of_day as u32,
            ((self.time_of_day.fract()) * 60.0) as u32,
            self.sky_word(),
            self.sun_elevation,
            self.sun_lux,
            self.coating.as_str()
        );
        if let Some(c) = self.canopy {
            line.push_str(&format!(", {:.0}% leaf cover", c.cover * 100.0));
        }
        if let Some(g) = self.motion.gait {
            let carried = if g.hold == Hold::Wrist { "watch on wrist" } else { "phone in hand" };
            line.push_str(&format!(", {:.0} spm, {carried}", g.cadence));
        }
        if let Some(t) = self.motion.frozen.filter(|_| self.motion.animates()) {
            line.push_str(&format!(", paused {t:.2} s"));
        }
        line
    }
}

/// The sun's color temperature by elevation: low light is warm.
fn kelvin_for(elevation: f32) -> f32 {
    let k = (elevation.max(0.0) / 40.0).clamp(0.0, 1.0);
    2_600.0 + 3_200.0 * k.sqrt()
}

/// A screen's emitted luminance at a brightness setting (0..1): a 2 nit floor and a 1000 nit peak
/// (a phone's typical peak for ordinary content), on a curve that spends more of the slider on
/// the dim end, where the eye is more sensitive.
pub fn screen_nits(brightness: f32) -> f32 {
    2.0 + 998.0 * brightness.clamp(0.0, 1.0).powf(1.8)
}

/// Schlick's Fresnel reflectance with F90 = 1.
pub fn fresnel(f0: f32, cos_theta: f32) -> f32 {
    f0 + (1.0 - f0) * (1.0 - cos_theta.clamp(0.0, 1.0)).powi(5)
}

/// The angular blur, radians (one sigma), a surface's roughness gives a reflection.
pub fn lobe_sigma(roughness: f32) -> f32 {
    0.45 * roughness
}

/// The sun's own disk (0.265° radius), as a Gaussian's sigma, radians.
pub const SUN_SIGMA: f32 = 0.0023;

/// What the sun's reflection adds at `angle` radians from the mirror direction, cd/m²: its
/// illuminance spread over a Gaussian lobe, times the Fresnel reflectance `fresnel`.
pub fn sun_glare_nits(sun_lux: f32, fresnel: f32, angle: f32, roughness: f32) -> f32 {
    let s2 = SUN_SIGMA * SUN_SIGMA + lobe_sigma(roughness).powi(2);
    fresnel * sun_lux * (-angle * angle / (2.0 * s2)).exp() / (2.0 * std::f32::consts::PI * s2)
}

/// The ratio of the white to the black the eye sees once `reflected` cd/m² lie over both.
pub fn contrast_ratio(white: f32, black: f32, reflected: f32) -> f32 {
    (white + reflected) / (black + reflected)
}

// Forest (#1381): a canopy over a trail. Under leaves the sky the glass mirrors is mostly them, lit
// green from above, and the sun reaches the device only through gaps: each gap is a pinhole that
// projects an image of the sun's disk, about the gap's height / 108 across (the disk is 0.53°;
// Smith et al. 1989, "Penumbral effects on sunlight penetration in plant communities"), so a canopy
// 12 m up throws sunflecks about 11 cm across, the size of a phone. Where one lands the sun both
// glints in the glass and lights the screen's surface, whose diffuse reflection (ρE/π, ρ about 1%
// for a phone's front stack) lifts the blacks as a bright patch; the shader draws the gaps as an
// animated projected pattern that the walk and the wind move across the screen.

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

/// A device's pose: small rotations about its axes, degrees.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Pose {
    /// The rotation as a row-major 3x3 (yaw about y, then pitch about x, then roll about z). A
    /// positive pitch tips the top of the screen away from the viewer, so it faces up.
    pub fn matrix(self) -> [[f32; 3]; 3] {
        let (p, y, r) = (self.pitch.to_radians(), self.yaw.to_radians(), self.roll.to_radians());
        let (sp, cp, sy, cy, sr, cr) = (p.sin(), p.cos(), y.sin(), y.cos(), r.sin(), r.cos());
        let ry = [[cy, 0.0, sy], [0.0, 1.0, 0.0], [-sy, 0.0, cy]];
        let rx = [[1.0, 0.0, 0.0], [0.0, cp, sp], [0.0, -sp, cp]];
        let rz = [[cr, -sr, 0.0], [sr, cr, 0.0], [0.0, 0.0, 1.0]];
        mul3(&rz, &mul3(&rx, &ry))
    }
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let l = dot(v, v).sqrt().max(1e-9);
    v.map(|c| c / l)
}

/// The direction `e` (toward the viewer) is mirrored to by a surface with normal `n`.
fn reflect(e: [f32; 3], n: [f32; 3]) -> [f32; 3] {
    let k = 2.0 * dot(e, n);
    [0, 1, 2].map(|i| k * n[i] - e[i])
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn luma(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

fn mul3(a: &[[f32; 3]; 3], b: &[[f32; 3]; 3]) -> [[f32; 3]; 3] {
    let mut o = [[0.0; 3]; 3];
    for (i, row) in o.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..3).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    o
}

/// How far back a phone read in the hand leans, degrees.
pub const HELD_PITCH: f32 = 25.0;
/// How far back a head unit set in a dash, or a phone in a mount, leans, degrees.
pub const MOUNT_PITCH: f32 = 12.0;
/// How far back a phone read while running leans: held lower, at the chest, and looked down at.
pub const JOG_PITCH: f32 = 35.0;

/// A sinusoid of the pose: motion a hand makes, a walking bob or a vehicle's vibration is a few
/// of these at unrelated frequencies.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sway {
    pub axis: Axis,
    pub degrees: f32,
    pub hz: f32,
    pub phase: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    Pitch,
    Yaw,
    Roll,
}

/// The device's pose over time: a sum of [`Sway`]s and a runner's [`Gait`], deterministic in time
/// so a snapshot at a time is reproducible.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PoseMotion {
    /// How the device is held when it isn't moving.
    pub rest: Pose,
    pub sways: Vec<Sway>,
    /// A runner carrying the device (#1383).
    pub gait: Option<Gait>,
    /// Paused at this many seconds: every time is this one.
    pub frozen: Option<f32>,
}

impl PoseMotion {
    pub fn of(kind: MotionKind) -> PoseMotion {
        let s = |axis, degrees, hz, phase| Sway { axis, degrees, hz, phase };
        match kind {
            MotionKind::Still => PoseMotion::default(),
            MotionKind::Held => PoseMotion { rest: Pose { pitch: HELD_PITCH, ..Pose::default() }, ..PoseMotion::default() },
            MotionKind::Jog => PoseMotion::jog(Gait::default()),
            // A hand holding a phone drifts a few degrees, mostly slower than 1 Hz, with a faint tremor.
            MotionKind::Hand => PoseMotion {
                // A phone read in the hand leans back about 25° from upright.
                rest: Pose { pitch: HELD_PITCH, ..Pose::default() },
                sways: vec![
                    s(Axis::Pitch, 3.0, 0.31, 0.0),
                    s(Axis::Yaw, 2.5, 0.23, 1.3),
                    s(Axis::Roll, 1.2, 0.41, 2.1),
                    s(Axis::Pitch, 0.4, 1.7, 0.7),
                    s(Axis::Yaw, 0.3, 2.3, 4.0),
                ],
                ..PoseMotion::default()
            },
            // Walking at a hiker's cadence: each step (STEP_HZ) bobs the screen's top, each stride
            // (two steps) rolls and turns it, over the hand's own slower drift.
            MotionKind::Walk => PoseMotion {
                rest: Pose { pitch: HELD_PITCH, ..Pose::default() },
                sways: vec![
                    s(Axis::Pitch, 2.0, 0.27, 0.0),
                    s(Axis::Yaw, 1.8, 0.19, 1.3),
                    s(Axis::Pitch, 1.1, STEP_HZ, 0.4),
                    s(Axis::Roll, 1.6, STEP_HZ / 2.0, 2.1),
                    s(Axis::Yaw, 0.9, STEP_HZ / 2.0, 0.9),
                ],
                ..PoseMotion::default()
            },
            // A car's seat and dash measure two peaks: the body's bounce on its springs near 1.2 Hz
            // and the wheels' hop near 12 Hz. Mounted, they are a fraction of a degree.
            MotionKind::Vehicle => PoseMotion {
                rest: Pose { pitch: MOUNT_PITCH, ..Pose::default() },
                sways: vec![
                    s(Axis::Pitch, 0.35, 1.2, 0.0),
                    s(Axis::Roll, 0.25, 1.45, 0.9),
                    s(Axis::Pitch, 0.12, 11.7, 2.3),
                    s(Axis::Roll, 0.08, 12.9, 4.1),
                    s(Axis::Yaw, 0.06, 13.3, 1.2),
                ],
                ..PoseMotion::default()
            },
        }
    }

    /// A runner's motion: a phone read while running is held lower than at rest, so it leans back
    /// further; a watch's raise and wrist turn are the gait's own.
    pub fn jog(gait: Gait) -> PoseMotion {
        let rest = match gait.hold {
            Hold::Hand => Pose { pitch: JOG_PITCH, ..Pose::default() },
            Hold::Wrist => Pose::default(),
        };
        PoseMotion { rest, gait: Some(gait), ..PoseMotion::default() }
    }

    /// Whether the motion would animate if it weren't paused.
    pub fn animates(&self) -> bool {
        !self.sways.is_empty() || self.gait.is_some()
    }

    /// Whether the pose changes with time (the view must keep drawing): not while paused.
    pub fn moves(&self) -> bool {
        self.frozen.is_none() && self.animates()
    }

    /// The moment `seconds` stands for: itself, or the paused one.
    pub fn time(&self, seconds: f32) -> f32 {
        self.frozen.unwrap_or(seconds)
    }

    pub fn pose(&self, seconds: f32) -> Pose {
        let seconds = self.time(seconds);
        let mut p = self.rest;
        if let Some(g) = &self.gait {
            let d = g.pose(seconds);
            (p.pitch, p.yaw, p.roll) = (p.pitch + d.pitch, p.yaw + d.yaw, p.roll + d.roll);
        }
        for w in &self.sways {
            let v = w.degrees * (std::f32::consts::TAU * w.hz * seconds + w.phase).sin();
            match w.axis {
                Axis::Pitch => p.pitch += v,
                Axis::Yaw => p.yaw += v,
                Axis::Roll => p.roll += v,
            }
        }
        p
    }
}

/// Picks a quality to hold a frame budget: it steps down at once when the slow tail of recent
/// frames is over budget, and up only after a long run well under it (and not right after a step
/// down), so it doesn't flap. A climb that has to be undone soon after (the level above doesn't
/// fit, though the one below looked idle: #1479) doubles the calm the next climb needs, up to
/// [`MAX_CLIMB`], so a scene that doesn't fit one level retries it ever more rarely rather than
/// every ~300 frames; a climb that holds for [`HOLD_FRAMES`] forgets the penalty.
#[derive(Clone, Debug)]
pub struct Governor {
    quality: Quality,
    budget_ms: f32,
    frames: VecDeque<f32>,
    since_check: usize,
    calm: usize,
    cooldown: usize,
    /// Calm frames the next climb needs.
    climb_need: usize,
    /// Frames since the last climb, while it is still on probation.
    since_climb: Option<usize>,
}

/// Frames the p95 is taken over, and between decisions.
pub const WINDOW: usize = 60;
/// Frames well under budget before it steps up.
pub const CALM_FRAMES: usize = 300;
/// The most calm frames a climb that kept failing waits for.
pub const MAX_CLIMB: usize = 8 * CALM_FRAMES;
/// Frames a climb must hold before it counts as having fit.
pub const HOLD_FRAMES: usize = 4 * CALM_FRAMES;

impl Governor {
    pub fn new(quality: Quality, budget_ms: f32) -> Governor {
        Governor {
            quality,
            budget_ms,
            frames: VecDeque::new(),
            since_check: 0,
            calm: 0,
            cooldown: 0,
            climb_need: CALM_FRAMES,
            since_climb: None,
        }
    }

    pub fn quality(&self) -> Quality {
        self.quality
    }

    /// Takes a frame's time; says the new quality when it changed.
    pub fn push(&mut self, frame_ms: f32) -> Option<Quality> {
        if self.frames.len() == WINDOW {
            self.frames.pop_front();
        }
        self.frames.push_back(frame_ms);
        self.since_check += 1;
        self.cooldown = self.cooldown.saturating_sub(1);
        if let Some(n) = self.since_climb.as_mut() {
            *n += 1;
            if *n >= HOLD_FRAMES {
                self.since_climb = None;
                self.climb_need = CALM_FRAMES;
            }
        }
        if self.since_check < WINDOW / 2 || self.frames.len() < WINDOW / 2 {
            return None;
        }
        self.since_check = 0;
        let p95 = percentile(self.frames.iter().copied(), 0.95);
        if p95 > self.budget_ms {
            self.calm = 0;
            if let Some(q) = self.quality.lower() {
                // Undoing a climb that hasn't held: the next one waits twice as long.
                if self.since_climb.take().is_some() {
                    self.climb_need = (self.climb_need * 2).min(MAX_CLIMB);
                }
                self.quality = q;
                self.frames.clear();
                self.cooldown = 2 * CALM_FRAMES;
                return Some(q);
            }
        } else if p95 < 0.6 * self.budget_ms {
            self.calm += WINDOW / 2;
            if self.calm >= self.climb_need
                && self.cooldown == 0
                && let Some(q) = self.quality.higher()
            {
                self.quality = q;
                self.calm = 0;
                self.since_climb = Some(0);
                self.frames.clear();
                return Some(q);
            }
        } else {
            self.calm = 0;
        }
        None
    }
}

/// Frames further apart than this, when no frame was asked for in between, are a still scene
/// waking (an input, a timer), not a frame time.
pub const IDLE_GAP: Duration = Duration::from_millis(250);

/// Which gaps between a scene's frames are frame times (#1520). A still scene draws only when
/// something wakes it, and the gap before that frame is idle time; but a scene asked to draw
/// continuously (a swaying pose) on a renderer slower than 4 frames a second has gaps as long, and
/// those are the slowest frames there are, the strongest reason to step down. So the gap alone
/// doesn't decide: a gap counts when the frame was asked for at once after the last one
/// ([`Cadence::ask`]), or when it is shorter than [`IDLE_GAP`] (frames running for another
/// reason). A stray long gap in a continuous run (the window hidden a while) is one sample, which
/// the governor's p95 over [`WINDOW`] frames rides out.
#[derive(Clone, Debug, Default)]
pub struct Cadence {
    last: Option<Instant>,
    asked: bool,
}

impl Cadence {
    /// The next frame was asked for at once: the scene draws continuously, so the gap to that
    /// frame is its frame time however long it is.
    pub fn ask(&mut self) {
        self.asked = true;
    }

    /// Frames stopped being metered (nothing lit): forget the last one and any request, so the
    /// next metered frame starts a run instead of counting the time between.
    pub fn rest(&mut self) {
        *self = Cadence::default();
    }

    /// A frame begins at `now`: the gap since the last one in milliseconds when it is a frame time.
    pub fn begin(&mut self, now: Instant) -> Option<f32> {
        let asked = std::mem::take(&mut self.asked);
        let gap = now.saturating_duration_since(self.last.replace(now)?);
        (asked || gap < IDLE_GAP).then_some(gap.as_secs_f32() * 1000.0)
    }
}

/// The `q` quantile (0..1) of the values, nearest rank.
pub fn percentile(values: impl Iterator<Item = f32>, q: f32) -> f32 {
    // A window is at most WINDOW values: sorted on the stack, so metering allocates nothing.
    let mut buf = [0.0f32; WINDOW];
    let mut n = 0;
    let mut spill = Vec::new();
    for v in values {
        if n < WINDOW {
            buf[n] = v;
        } else {
            if spill.is_empty() {
                spill.extend_from_slice(&buf);
            }
            spill.push(v);
        }
        n += 1;
    }
    let v: &mut [f32] = if n > WINDOW { &mut spill } else { &mut buf[..n] };
    if v.is_empty() {
        return 0.0;
    }
    v.sort_unstable_by(f32::total_cmp);
    v[(((v.len() as f32) * q).ceil() as usize).clamp(1, v.len()) - 1]
}

/// The frame times the HUD shows: a ring of the last [`WINDOW`] frames.
#[derive(Clone, Debug, Default)]
pub struct FrameTimes {
    ms: VecDeque<f32>,
}

/// What the frame-time HUD says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Report {
    pub avg_ms: f32,
    pub p95_ms: f32,
    pub max_ms: f32,
    /// What the average frame time allows.
    pub fps: f32,
    /// Whether the p95 is inside the 60 fps budget.
    pub within_budget: bool,
}

impl FrameTimes {
    pub fn push(&mut self, ms: f32) {
        if self.ms.len() == WINDOW {
            self.ms.pop_front();
        }
        self.ms.push_back(ms);
    }

    pub fn report(&self) -> Option<Report> {
        if self.ms.is_empty() {
            return None;
        }
        let avg = self.ms.iter().sum::<f32>() / self.ms.len() as f32;
        let p95 = percentile(self.ms.iter().copied(), 0.95);
        let max = self.ms.iter().copied().fold(0.0, f32::max);
        Some(Report { avg_ms: avg, p95_ms: p95, max_ms: max, fps: 1000.0 / avg.max(0.001), within_budget: p95 <= BUDGET_MS })
    }
}

impl Report {
    /// "16.1 ms avg · p95 17.0 · 62 fps · medium".
    pub fn line(&self, quality: Quality) -> String {
        format!("{:.1} ms avg · p95 {:.1} · {:.0} fps · {}", self.avg_ms, self.p95_ms, self.fps, quality.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: f32, b: f32, tol: f32) {
        assert!((a - b).abs() <= tol, "{a} vs {b}");
    }

    #[test]
    fn the_sun_rises_in_the_east_peaks_at_noon_and_sets_in_the_west() {
        near(sun_elevation(6.0), 0.0, 1e-3);
        near(sun_elevation(12.0), 70.0, 1e-3);
        near(sun_elevation(18.0), 0.0, 1e-3);
        assert!(sun_elevation(0.0) < -60.0);
        let (rise, set) = (direction(10.0, sun_azimuth(7.0)), direction(10.0, sun_azimuth(17.0)));
        assert!(rise[0] > 0.5 && set[0] < -0.5, "east is the viewer's right");
        for h in [0.0, 5.5, 9.0, 12.0, 16.2, 23.9] {
            let d = direction(sun_elevation(h), sun_azimuth(h));
            near(d.iter().map(|v| v * v).sum::<f32>(), 1.0, 1e-4);
        }
    }

    #[test]
    fn light_follows_the_hour_and_the_weather() {
        let noon = Resolved::at(12.0, Weather::Clear, 1.0);
        let evening = Resolved::at(17.5, Weather::Clear, 1.0);
        let night = Resolved::at(1.0, Weather::Clear, 1.0);
        assert!(noon.sun_lux > 90_000.0 && noon.sun_lux < 120_000.0, "{}", noon.sun_lux);
        assert!(evening.sun_lux < noon.sun_lux / 3.0);
        assert_eq!(night.sun_lux, 0.0);
        assert!(night.zenith[0] < 0.01, "a night sky is dark: {}", night.zenith[0]);
        assert!(noon.sun_color[2] > evening.sun_color[2], "a low sun is warmer: less blue");
        let gray = Resolved::at(12.0, Weather::Overcast, 1.0);
        assert_eq!(gray.sun_lux, 0.0, "no glint under cloud");
        assert!(gray.zenith[1] < noon.zenith[1]);
        let rain = Resolved::at(12.0, Weather::Rain, 1.0);
        assert!(rain.rain == 1.0 && rain.wetness == 1.0 && rain.zenith[1] < gray.zenith[1]);
        let bright = Resolved::at(12.0, Weather::Clear, 2.0);
        near(bright.sun_lux, 2.0 * noon.sun_lux, 1.0);
        assert_eq!(Resolved::at(12.0, Weather::Clear, 0.0).sun_lux, 0.0);
    }

    #[test]
    fn fresnel_is_the_glass_value_face_on_and_a_mirror_at_grazing() {
        near(fresnel(0.04, 1.0), 0.04, 1e-6);
        near(fresnel(0.04, 0.0), 1.0, 1e-6);
        assert!(fresnel(0.04, 0.5) > 0.04 && fresnel(0.04, 0.5) < 0.1);
        // Coatings: the stack reflects a quarter, the etch reflects the same into a wider lobe.
        let (g, a, m) = (Coating::Glossy.surface(), Coating::AntiReflective.surface(), Coating::Matte.surface());
        assert!(a.0 * 3.0 < g.0 && m.0 == g.0 && m.1 > 10.0 * g.1);
    }

    #[test]
    fn a_rougher_glass_spreads_the_suns_glint_and_lowers_its_peak() {
        let (lux, f) = (100_000.0, 0.04);
        let glossy = sun_glare_nits(lux, f, 0.0, 0.02);
        let matte = sun_glare_nits(lux, f, 0.0, 0.35);
        assert!(glossy > 100.0 * matte, "{glossy} vs {matte}");
        // Away from the mirror direction the matte's wide haze is the brighter.
        assert!(sun_glare_nits(lux, f, 0.15, 0.35) > sun_glare_nits(lux, f, 0.15, 0.02));
        // The disk is much brighter than any screen: it always clips on glossy glass.
        assert!(glossy > 1e6);
        assert_eq!(sun_glare_nits(0.0, f, 0.0, 0.02), 0.0);
    }

    #[test]
    fn glare_cuts_contrast_and_a_coating_wins_some_back() {
        let screen = screen_nits(0.5);
        let sky = Resolved::at(14.0, Weather::Clear, 1.0).zenith[1];
        let bare = contrast_ratio(screen, 0.5, 0.04 * sky);
        let coated = contrast_ratio(screen, 0.5, 0.01 * sky);
        assert!(bare < coated && coated < screen / 0.5);
        assert!(contrast_ratio(screen, 0.5, 0.0) == screen / 0.5);
        assert!(contrast_ratio(1.0, 0.0, 1e6) < 1.001, "washed out");
        // A brighter screen holds more contrast against the same light.
        assert!(contrast_ratio(screen_nits(1.0), 0.5, 0.04 * sky) > bare);
    }

    #[test]
    fn brightness_maps_to_nits_monotonically() {
        near(screen_nits(0.0), 2.0, 1e-4);
        near(screen_nits(1.0), 1000.0, 1e-3);
        assert!(screen_nits(0.4) < screen_nits(0.6));
        assert_eq!(screen_nits(2.0), screen_nits(1.0));
    }

    #[test]
    fn settings_resolve_a_preset_with_overrides_and_refuse_nonsense() {
        let s = Settings { name: "daylight".into(), ..Settings::default() };
        let r = s.resolve().expect("ok").expect("on");
        assert_eq!((r.name, r.time_of_day, r.coating), ("daylight", 15.0, Coating::Glossy));
        assert!(r.motion.moves() && r.quality.is_none());
        let s = Settings {
            name: "Daylight".into(),
            time_of_day: Some(12.0),
            weather: Some(Weather::Rain),
            coating: Some(Coating::AntiReflective),
            brightness: Some(1.0),
            quality: Some(Quality::Low),
            ..Settings::default()
        };
        let r = s.resolve().expect("ok").expect("on");
        assert_eq!((r.f0, r.rain, r.quality), (0.01, 1.0, Some(Quality::Low)));
        near(r.screen_nits, 1000.0, 1e-3);
        near(r.roughness, 0.01, 1e-6);
        assert_eq!(Settings { name: "off".into(), ..Settings::default() }.resolve(), Ok(None));
        assert_eq!(Settings::default().resolve(), Ok(None));
        for bad in [
            Settings { name: "mars".into(), ..Settings::default() },
            Settings { name: "daylight".into(), time_of_day: Some(24.0), ..Settings::default() },
            Settings { name: "daylight".into(), intensity: Some(-1.0), ..Settings::default() },
            Settings { name: "daylight".into(), brightness: Some(1.5), ..Settings::default() },
            Settings { name: "daylight".into(), heading: Some(200.0), ..Settings::default() },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
    }

    #[test]
    fn names_parse_and_say_what_they_could_be() {
        assert_eq!(Coating::parse("Anti-Reflective"), Ok(Coating::AntiReflective));
        assert_eq!(Quality::parse(" HIGH "), Ok(Quality::High));
        assert_eq!(Weather::parse("rain"), Ok(Weather::Rain));
        assert!(Coating::parse("shiny").expect_err("bad").contains("glossy, anti_reflective, matte"));
        assert!(Quality::parse("ultra").is_err() && Weather::parse("snow").is_err());
        for q in Quality::ALL {
            assert_eq!(Quality::parse(q.as_str()), Ok(q));
        }
        assert!(Quality::Low < Quality::High && Quality::High.higher().is_none() && Quality::Low.lower().is_none());
    }

    #[test]
    fn a_pose_is_a_rotation_that_starts_at_rest_for_a_still_device() {
        assert_eq!(Pose::default().matrix(), [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
        let m = Pose { pitch: 10.0, yaw: -20.0, roll: 5.0 }.matrix();
        for (i, row) in m.iter().enumerate() {
            near(row.iter().map(|v| v * v).sum(), 1.0, 1e-5);
            for other in &m[i + 1..] {
                near(row.iter().zip(other).map(|(a, b)| a * b).sum(), 0.0, 1e-5);
            }
        }
        assert!(!PoseMotion::of(MotionKind::Still).moves());
        // Tipping the top away turns the screen's normal up.
        let n = Pose { pitch: 30.0, ..Pose::default() }.matrix();
        assert!(n[1][2] > 0.49 && n[2][2] > 0.86, "{n:?}");
        let hand = PoseMotion::of(MotionKind::Hand);
        assert_eq!(hand.pose(3.0), hand.pose(3.0), "a time is one pose");
        assert_ne!(hand.pose(0.0), hand.pose(1.0));
        assert_eq!(hand.rest.pitch, HELD_PITCH);
        for t in 0..600 {
            let p = hand.pose(t as f32 * 0.1);
            assert!((p.pitch - HELD_PITCH).abs() < 4.0 && p.yaw.abs() < 3.0 && p.roll.abs() < 1.3, "{p:?}");
        }
    }

    #[test]
    fn the_governor_steps_down_fast_up_slowly_and_never_flaps() {
        let mut g = Governor::new(Quality::High, BUDGET_MS);
        let mut changes = Vec::new();
        // Over budget: down a step per window of slow frames, to the floor.
        for _ in 0..200 {
            changes.extend(g.push(25.0));
        }
        assert_eq!(changes, [Quality::Medium, Quality::Low]);
        assert_eq!(g.quality(), Quality::Low);
        // Fast frames: not up until it has been calm for a long time (and the cooldown is over).
        let mut ups = 0;
        for i in 0..2000 {
            if g.push(5.0).is_some() {
                ups += 1;
                assert!(i > CALM_FRAMES, "up at frame {i}");
            }
        }
        assert_eq!((ups, g.quality()), (2, Quality::High));
        // A frame budget it meets changes nothing.
        let mut g = Governor::new(Quality::Medium, BUDGET_MS);
        assert!((0..1000).all(|_| g.push(12.0).is_none()));
        // One slow frame in a hundred is inside the p95.
        let mut g = Governor::new(Quality::Medium, BUDGET_MS);
        assert!((0..1000).all(|i| g.push(if i % 100 == 0 { 40.0 } else { 14.0 }).is_none()));
    }

    /// #1520: a continuous run's gaps count however long they are; a still scene's long gap doesn't.
    #[test]
    fn the_cadence_counts_slow_continuous_frames_and_not_a_still_scene_waking() {
        let t0 = Instant::now();
        let at = |ms: u64| t0 + Duration::from_millis(ms);
        let mut c = Cadence::default();
        assert_eq!(c.begin(at(0)), None, "the first frame has no gap");
        assert_eq!(c.begin(at(16)), Some(16.0), "a short gap is a frame time asked or not");
        // A software renderer, a second a frame, each frame asked for at once.
        c.ask();
        assert_eq!(c.begin(at(1016)), Some(1000.0));
        c.ask();
        assert_eq!(c.begin(at(2016)), Some(1000.0));
        // The scene goes still: nothing asks, and an input wakes it 5 s later.
        assert_eq!(c.begin(at(7016)), None, "a still scene waking is not a frame time");
        // A request is spent by the frame it asked for.
        c.ask();
        assert_eq!(c.begin(at(7032)), Some(16.0));
        assert_eq!(c.begin(at(9032)), None, "the next frame wasn't asked for");
        // An ask before any frame doesn't invent a gap.
        let mut fresh = Cadence::default();
        fresh.ask();
        assert_eq!(fresh.begin(at(500)), None);
        assert_eq!(fresh.begin(at(900)), None, "the first frame spent the ask");
        // Asked for while nothing was metered: resting forgets the request and the last frame.
        fresh.ask();
        fresh.rest();
        assert_eq!(fresh.begin(at(60_000)), None, "a minute unmetered is not a frame time");
        assert_eq!(fresh.begin(at(61_000)), None, "and the request went with it");
    }

    /// #1520: fed a continuous run's 1 s frames, the governor steps down to low; fed the same
    /// frames as a still scene waking, it is never fed and stays at high.
    #[test]
    fn slow_continuous_frames_step_the_governor_down() {
        let t0 = Instant::now();
        let run = |asked: bool| {
            let (mut c, mut g) = (Cadence::default(), Governor::new(Quality::High, BUDGET_MS));
            for i in 0..200u64 {
                if asked {
                    c.ask();
                }
                if let Some(ms) = c.begin(t0 + Duration::from_secs(i)) {
                    g.push(ms);
                }
            }
            g.quality()
        };
        assert_eq!(run(true), Quality::Low);
        assert_eq!(run(false), Quality::High);
    }

    /// #1479: a scene that costs 25 ms at medium and 8 ms at low looks idle at low every time. The
    /// old governor climbed every ~900 frames forever (a stutter each time); now each failed climb
    /// doubles the wait, up to a cap, and the wait is forgotten once a climb holds.
    #[test]
    fn a_level_that_does_not_fit_is_retried_ever_more_rarely() {
        let cost = |q: Quality| match q {
            Quality::Low => 8.0,
            _ => 25.0,
        };
        let mut g = Governor::new(Quality::Low, BUDGET_MS);
        let mut ups = Vec::new();
        for i in 0..40_000 {
            let before = g.quality();
            g.push(cost(g.quality()));
            if g.quality() > before {
                ups.push(i);
            }
        }
        assert!(ups.len() >= 4, "it does retry: {ups:?}");
        let gaps: Vec<usize> = ups.windows(2).map(|w| w[1] - w[0]).collect();
        assert!(gaps.windows(2).all(|w| w[1] >= w[0]), "the gaps never shrink: {gaps:?}");
        assert!(gaps.last().copied().unwrap_or(0) >= MAX_CLIMB, "and reach the cap: {gaps:?}");
        assert!(ups.len() <= 20, "the old governor retried every ~900 frames, 44 times here: {ups:?}");
        // A level that does fit climbs once and keeps the penalty away.
        let mut g = Governor::new(Quality::Low, BUDGET_MS);
        for _ in 0..4000 {
            g.push(5.0);
        }
        assert_eq!(g.quality(), Quality::High);
        // Failing once, then holding long enough, resets the wait to the base.
        let mut g = Governor::new(Quality::Low, BUDGET_MS);
        let mut high_cost = 25.0;
        let mut climbs = 0;
        for i in 0..20_000 {
            if i == 6000 {
                high_cost = 5.0;
            }
            let before = g.quality();
            g.push(if g.quality() == Quality::Low { 5.0 } else { high_cost });
            climbs += usize::from(g.quality() > before);
        }
        assert_eq!(g.quality(), Quality::High, "it gets there once the scene gets cheaper ({climbs} climbs)");
    }

    #[test]
    fn the_percentile_is_the_nearest_rank_at_any_length() {
        assert_eq!(percentile(std::iter::empty(), 0.95), 0.0);
        assert_eq!(percentile([5.0].into_iter(), 0.95), 5.0);
        let ramp = |n: usize| (1..=n).map(|v| v as f32);
        assert_eq!(percentile(ramp(20), 0.95), 19.0);
        assert_eq!(percentile(ramp(WINDOW), 0.95), 57.0, "a full window sorts on the stack");
        assert_eq!(percentile(ramp(WINDOW + 40), 0.95), 95.0, "a longer run still answers");
        assert_eq!(percentile([3.0, 1.0, 2.0].into_iter(), 0.5), 2.0, "unsorted input");
    }

    /// #1440: metering runs every frame of a lit scene, so once its rings are full it allocates
    /// nothing: not taking a window's p95, not stepping down or up, not reporting the frame times.
    /// Counted on this thread by the test binaries' allocator (`allocation-counter`).
    #[test]
    fn metering_a_frame_allocates_nothing_once_warm() {
        let mut g = Governor::new(Quality::High, BUDGET_MS);
        let mut times = FrameTimes::default();
        let mut cadence = Cadence::default();
        let t0 = Instant::now();
        // Warm: the rings reach their window once (a step clears the governor's, keeping its room).
        for _ in 0..WINDOW {
            g.push(5.0);
            times.push(5.0);
        }
        let mut steps = Vec::with_capacity(16);
        let counted = allocation_counter::measure(|| {
            for i in 0..4000u32 {
                // Slow, then fast for long enough to climb back, then one hitch in a hundred.
                let ms = match i {
                    0..200 => 25.0,
                    _ if i % 100 == 0 => 40.0,
                    _ => 5.0,
                };
                cadence.ask();
                std::hint::black_box(cadence.begin(t0 + Duration::from_micros(u64::from(i) * 16_700)));
                if let Some(q) = g.push(ms) {
                    steps.push(q);
                }
                times.push(ms);
                std::hint::black_box(times.report());
                std::hint::black_box(percentile(times.ms.iter().copied(), 0.95));
            }
        });
        assert_eq!(steps.first(), Some(&Quality::Medium), "it stepped down: {steps:?}");
        assert_eq!(g.quality(), Quality::High, "and back up: {steps:?}");
        assert_eq!(counted.count_total, 0, "{counted:?}");
    }

    #[test]
    fn frame_times_report_the_tail_and_the_budget() {
        let mut t = FrameTimes::default();
        assert!(t.report().is_none());
        for _ in 0..58 {
            t.push(10.0);
        }
        t.push(30.0);
        t.push(30.0);
        let r = t.report().expect("report");
        near(r.avg_ms, 10.0 + 40.0 / 60.0, 1e-4);
        assert_eq!((r.max_ms, r.within_budget), (30.0, true));
        assert!(r.line(Quality::Medium).ends_with("medium"));
        for _ in 0..10 {
            t.push(40.0);
        }
        assert!(!t.report().expect("report").within_budget);
        // The ring keeps the last window only.
        for _ in 0..WINDOW {
            t.push(8.0);
        }
        assert_eq!(t.report().expect("report").max_ms, 8.0);
    }

    #[test]
    fn kelvin_runs_from_warm_to_cool() {
        let (lamp, noon, sky) = (kelvin_rgb(2700.0), kelvin_rgb(5800.0), kelvin_rgb(12000.0));
        assert!(lamp[0] == 1.0 && lamp[2] < 0.3);
        assert!(noon.iter().all(|c| *c > 0.8));
        assert!(sky[2] == 1.0 && sky[0] < 0.8);
    }

    fn sunlight(f: impl FnOnce(&mut Settings)) -> Resolved {
        let mut s = Settings { name: "sunlight".into(), ..Settings::default() };
        f(&mut s);
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn sunlight_is_a_still_clear_noon_ish_sun_held_at_the_reading_angle() {
        let r = sunlight(|_| {});
        assert!(!r.motion.moves(), "nothing animates");
        assert_eq!(r.motion.pose(3.0).pitch, HELD_PITCH);
        assert!(r.sun_lux > 50_000.0 && r.weather == Weather::Clear);
        assert_eq!(sunlight(|s| s.tilt = Some(40.0)).motion.pose(0.0).pitch, 40.0);
        assert_eq!(sunlight(|s| s.roll = Some(90.0)).motion.pose(0.0).roll, 90.0);
    }

    #[test]
    fn the_sky_word_follows_cloud_cover_on_a_clear_day() {
        let word = |c: f32| sunlight(|s| s.cloud_cover = Some(c)).sky_word();
        assert_eq!([word(0.0), word(0.19)], ["clear"; 2]);
        assert_eq!([word(0.2), word(0.5), word(0.8)], ["partly cloudy"; 3]);
        assert_eq!([word(0.81), word(1.0)], ["overcast"; 2]);
        assert!(sunlight(|s| s.cloud_cover = Some(0.5)).describe().contains("partly cloudy"));
        // Rain keeps its own word whatever the cover.
        assert_eq!(sunlight(|s| (s.weather, s.cloud_cover) = (Some(Weather::Rain), Some(0.5))).sky_word(), "rain");
    }

    #[test]
    fn cloud_cover_dims_the_sun_faster_than_the_sky_and_ends_at_overcast() {
        let clear = sunlight(|_| {});
        let half = sunlight(|s| s.cloud_cover = Some(0.5));
        let full = sunlight(|s| s.cloud_cover = Some(1.0));
        near(half.sun_lux, clear.sun_lux * 0.25, 1.0);
        assert_eq!(full.sun_lux, 0.0);
        let overcast = sunlight(|s| s.weather = Some(Weather::Overcast));
        for i in 0..3 {
            near(full.zenith[i], overcast.zenith[i], 1e-3);
            assert!(half.zenith[i] < clear.zenith[i] && half.zenith[i] > full.zenith[i]);
        }
        // Rain already is cloud: the cover changes nothing.
        let rain = sunlight(|s| s.weather = Some(Weather::Rain));
        assert_eq!(sunlight(|s| (s.weather, s.cloud_cover) = (Some(Weather::Rain), Some(0.3))).zenith, rain.zenith);
        assert!(Settings { name: "sunlight".into(), cloud_cover: Some(1.5), ..Settings::default() }.check().is_err());
        assert!(Settings { name: "sunlight".into(), tilt: Some(120.0), ..Settings::default() }.check().is_err());
        assert!(Settings { name: "sunlight".into(), roll: Some(200.0), ..Settings::default() }.check().is_err());
    }

    #[test]
    fn a_glass_tilted_to_mirror_the_sun_loses_most_of_its_contrast() {
        // From a face-on viewer, a glass leaning back p degrees mirrors the sky at elevation 2p.
        let sun_el = sun_elevation(12.0);
        let at = |tilt: f32| {
            let r = sunlight(|s| {
                s.time_of_day = Some(12.0);
                s.tilt = Some(tilt);
            });
            (r.reflected_nits(r.motion.pose(0.0)), r.contrast_at(r.motion.pose(0.0)))
        };
        let (mirror_nits, mirror_contrast) = at(sun_el / 2.0);
        let (off_nits, off_contrast) = at(sun_el / 2.0 - 20.0);
        assert!(mirror_nits > 20.0 * off_nits, "{mirror_nits} vs {off_nits}");
        assert!(mirror_contrast < 1.5, "the glint buries the screen: {mirror_contrast}");
        assert!(off_contrast > 2.0 * mirror_contrast, "{off_contrast}");
        // No light, no loss: at night the native contrast is what is left.
        let night = sunlight(|s| s.time_of_day = Some(0.5));
        assert!(night.contrast_at(Pose::default()) > 500.0);
    }

    #[test]
    fn contrast_follows_brightness_the_hour_the_cloud_and_the_coating() {
        let pose = Pose { pitch: HELD_PITCH, ..Pose::default() };
        let c = |f: fn(&mut Settings)| sunlight(f).contrast_at(pose);
        let dim = c(|s| s.brightness = Some(0.2));
        let bright = c(|s| s.brightness = Some(1.0));
        assert!(bright > dim, "{bright} vs {dim}");
        assert!(c(|s| s.cloud_cover = Some(1.0)) > c(|_| {}), "cloud softens the glare");
        assert!(c(|s| s.coating = Some(Coating::AntiReflective)) > c(|_| {}), "an AR stack reflects less");
        assert!(c(|s| s.time_of_day = Some(19.5)) > c(|_| {}), "dusk is dimmer than the afternoon");
        assert!(sunlight(|_| {}).contrast_at(pose).is_finite());
    }

    #[test]
    fn polarized_lenses_cut_glare_and_dim_the_screen_by_malus_law() {
        let plain = sunlight(|s| s.time_of_day = Some(12.0));
        let lens = sunlight(|s| {
            s.time_of_day = Some(12.0);
            s.polarized = Some(true);
        });
        let pose = plain.motion.pose(0.0);
        near(lens.reflected_nits(pose), plain.reflected_nits(pose) * POLARIZED_GLARE, 1e-3 * plain.reflected_nits(pose));
        assert_eq!((plain.screen_scale(90.0), plain.glare_scale()), (1.0, 1.0));
        near(lens.screen_scale(0.0), 1.0, 1e-6);
        near(lens.screen_scale(45.0), 0.5, 1e-4);
        near(lens.screen_scale(90.0), POLARIZED_FLOOR, 1e-6);
        // Landscape goes dark through the lens, so its contrast is worse than portrait's.
        let (portrait, landscape) = (Pose::default(), Pose { roll: 90.0, ..Pose::default() });
        assert!(lens.contrast_at(portrait) > lens.contrast_at(landscape));
        assert_eq!(
            plain.contrast_at(landscape),
            plain.contrast_at(Pose { roll: 0.0, ..landscape }),
            "no lens, no roll effect on the screen's light"
        );
    }

    fn jogging(f: impl FnOnce(&mut Settings)) -> Resolved {
        let mut s = Settings { name: "jogging".into(), ..Settings::default() };
        f(&mut s);
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn jogging_bobs_a_phone_at_the_cadence_and_a_paused_run_holds_one_moment() {
        let r = jogging(|_| {});
        let g = r.motion.gait.expect("a gait");
        assert_eq!((g.cadence, g.hold), (jog::DEFAULT_CADENCE, Hold::Hand));
        assert!(r.motion.moves() && r.sun_lux > 10_000.0, "a morning sun on a moving phone");
        assert_ne!(r.motion.pose(0.0), r.motion.pose(0.1));
        // Leaned back further than a phone read standing, and the gait's few degrees round it.
        for i in 0..300 {
            let p = r.motion.pose(i as f32 * 0.01);
            assert!((p.pitch - JOG_PITCH).abs() <= 3.0 + 1e-3, "{p:?}");
        }
        assert!(r.describe().contains("170 spm, phone in hand"), "{}", r.describe());
        // Paused: every time is the moment it holds, and the view needn't redraw.
        let paused = jogging(|s| (s.paused, s.motion_time) = (Some(true), Some(1.25)));
        assert!(!paused.motion.moves() && paused.motion.animates());
        assert_eq!(paused.motion.pose(0.0), r.motion.pose(1.25));
        assert_eq!(paused.motion.pose(7.0), paused.motion.pose(0.0));
        assert_eq!(paused.sun_share(99.0), r.sun_share(1.25));
        assert!(paused.describe().ends_with("paused 1.25 s"), "{}", paused.describe());
        // A moment alone pauses there; paused alone holds the start; paused false runs.
        assert_eq!(jogging(|s| s.motion_time = Some(2.0)).motion.frozen, Some(2.0));
        assert_eq!(jogging(|s| s.paused = Some(true)).motion.frozen, Some(0.0));
        assert!(jogging(|s| (s.paused, s.motion_time) = (Some(false), Some(2.0))).motion.moves());
        // The daylight hand's sway pauses the same way.
        let still = Settings { name: "daylight".into(), paused: Some(true), ..Settings::default() };
        assert!(!still.resolve().expect("ok").expect("on").motion.moves());
    }

    #[test]
    fn jogging_on_a_watch_follows_the_device_and_takes_a_cadence() {
        let s = Settings { name: "jogging".into(), cadence: Some(180.0), ..Settings::default() };
        let watch = s.resolve_as(FormFactor::Watch).expect("ok").expect("on");
        let g = watch.motion.gait.expect("a gait");
        assert_eq!((g.cadence, g.hold), (180.0, Hold::Wrist));
        assert!(watch.describe().contains("watch on wrist"));
        assert_eq!(s.resolve_as(FormFactor::Phone).expect("ok").expect("on").motion.gait.map(|g| g.hold), Some(Hold::Hand));
        // A hold the settings name wins over the device's.
        let held = Settings { hold: Some(Hold::Hand), ..s.clone() };
        assert_eq!(held.resolve_as(FormFactor::Watch).expect("ok").expect("on").motion.gait.map(|g| g.hold), Some(Hold::Hand));
        for bad in [
            Settings { cadence: Some(100.0), ..s.clone() },
            Settings { cadence: Some(260.0), ..s.clone() },
            Settings { motion_time: Some(-1.0), ..s.clone() },
        ] {
            assert!(bad.check().is_err(), "{bad:?}");
        }
        // Only the runner has a gait.
        assert!(Settings { name: "daylight".into(), ..Settings::default() }.resolve().expect("ok").expect("on").motion.gait.is_none());
    }

    #[test]
    fn shade_on_the_trail_gives_the_screen_its_contrast_back() {
        // The runner faces away from the morning sun, so a glossy phone tipped back half its height
        // mirrors it: the contrast swings with the shade.
        let r = jogging(|s| s.heading = Some(-sun_azimuth(9.5)));
        let g = r.motion.gait.expect("a gait");
        let (sunny, shady) = (0..4000).map(|i| i as f32 * 0.01).fold((None, None), |(sun, shade), t| {
            let k = g.sun(t);
            (sun.or((k > 0.99).then_some(t)), shade.or((k < 0.15).then_some(t)))
        });
        let (sunny, shady) = (sunny.expect("a clearing"), shady.expect("shade"));
        assert!(r.sun_share(shady) < r.sun_share(sunny));
        // Same pose, less sun: the reflection drops and the contrast comes back.
        let pose = Pose { pitch: sun_elevation(9.5) / 2.0, ..Pose::default() };
        assert!(r.contrast_in(pose, r.sun_share(shady)) > 2.0 * r.contrast_in(pose, r.sun_share(sunny)));
        // Off the trail nothing shades the sun.
        assert_eq!(sunlight(|_| {}).sun_share(3.0), 1.0);
        assert!(r.contrast_at_time(sunny).is_finite());
    }

    #[test]
    fn the_shader_and_the_estimate_see_the_same_mirror() {
        // The glass's normal from the pose leans up when pitched back; the mirror direction's
        // elevation is twice the pitch.
        let m = Pose { pitch: 20.0, ..Pose::default() }.matrix();
        let n = [m[0][2], m[1][2], m[2][2]];
        assert!(n[1] > 0.3, "{n:?}");
        let d = reflect([0.0, 0.0, 1.0], n);
        near(d[1].asin().to_degrees(), 40.0, 1e-3);
    }

    fn forest(f: impl FnOnce(&mut Settings)) -> Resolved {
        let mut s = Settings { name: "forest".into(), ..Settings::default() };
        f(&mut s);
        s.resolve().expect("ok").expect("on")
    }

    fn highway(f: impl FnOnce(&mut Settings)) -> Resolved {
        let mut s = Settings { name: "highway".into(), ..Settings::default() };
        f(&mut s);
        s.resolve().expect("ok").expect("on")
    }

    #[test]
    fn a_forest_is_green_dim_light_under_leaves_with_the_sun_kept_for_the_gaps() {
        let r = forest(|_| {});
        let open = Settings { name: "daylight".into(), time_of_day: Some(13.0), ..Settings::default() }.resolve().expect("ok").expect("on");
        assert_eq!((r.name, r.canopy), ("forest", Some(FOREST_CANOPY)));
        assert_eq!(r.sun_lux, open.sun_lux, "a gap lets the whole sun through");
        assert!(r.zenith[1] > r.zenith[0] && r.zenith[1] > r.zenith[2], "the leaves are green: {:?}", r.zenith);
        assert!(luma(r.zenith) < 0.5 * luma(open.zenith), "and darker than the open sky: {:?} vs {:?}", r.zenith, open.zenith);
        assert!(luma(r.horizon) < luma(r.zenith) && luma(r.ground) < luma(open.ground));
        assert!(r.describe().contains("88% leaf cover"), "{}", r.describe());
        assert_eq!(open.canopy, None);
        assert_eq!(canopy("Forest"), Some(FOREST_CANOPY));
        // A sunfleck is a pinhole image of the sun: about a phone across, 12 m under the leaves.
        let d = FOREST_CANOPY.fleck_m();
        assert!((0.08..0.15).contains(&d), "{d}");
    }

    #[test]
    fn walking_bobs_with_each_step_and_never_strays_far() {
        let walk = PoseMotion::of(MotionKind::Walk);
        assert!(walk.moves() && walk.rest.pitch == HELD_PITCH);
        assert!(walk.sways.iter().any(|w| w.axis == Axis::Pitch && w.hz == STEP_HZ), "a bob per step");
        assert!(walk.sways.iter().any(|w| w.axis == Axis::Roll && w.hz == STEP_HZ / 2.0), "a roll per stride");
        for t in 0..600 {
            let p = walk.pose(t as f32 * 0.05);
            assert!((p.pitch - HELD_PITCH).abs() < 3.2 && p.yaw.abs() < 2.8 && p.roll.abs() < 1.7, "{p:?}");
        }
        assert!(forest(|_| {}).motion.moves());
    }

    #[test]
    fn a_sunfleck_washes_the_screen_out_where_the_shade_keeps_it() {
        let r = forest(|_| {});
        let pose = r.motion.rest;
        let (shade, fleck) = r.dapple_contrast(pose).expect("a canopy");
        assert!(shade > 3.0 * fleck, "shade {shade}, fleck {fleck}");
        assert!(shade >= 4.5, "the shade reads: {shade}");
        assert!(fleck < 4.5, "a fleck at the default brightness doesn't: {fleck}");
        // ρE/π: the sun at 1% on a glass turned toward it is a few hundred nits.
        let veil = r.fleck_nits(pose);
        assert!((100.0..1000.0).contains(&veil), "{veil}");
        // A brighter screen, cloud or polarized lenses win some of it back; no canopy, no flecks.
        assert!(forest(|s| s.brightness = Some(1.0)).dapple_contrast(pose).expect("canopy").1 > fleck);
        assert!(forest(|s| s.cloud_cover = Some(1.0)).dapple_contrast(pose).expect("canopy").1 > 2.0 * fleck);
        assert!(forest(|s| s.polarized = Some(true)).fleck_nits(pose) < veil);
        let open = sunlight(|_| {});
        assert_eq!((open.dapple_contrast(pose), open.fleck_nits(pose)), (None, 0.0));
        // At night there is no sun to let through.
        assert_eq!(forest(|s| s.time_of_day = Some(0.5)).fleck_nits(pose), 0.0);
    }

    #[test]
    fn the_highway_rides_in_a_mount_with_the_roads_vibration() {
        let r = highway(|_| {});
        assert_eq!((r.name, r.weather), ("highway", Weather::Clear));
        assert!(r.motion.moves(), "the road's vibration keeps the view drawing");
        // A fraction of a degree round the mount's lean, never a hand's sway.
        let poses = (0..600).map(|i| r.motion.pose(i as f32 / 60.0));
        let (lo, hi) = poses.fold((f32::MAX, f32::MIN), |(lo, hi), p| (lo.min(p.pitch), hi.max(p.pitch)));
        assert!(lo > MOUNT_PITCH - 1.0 && hi < MOUNT_PITCH + 1.0 && hi - lo > 0.2, "{lo}..{hi}");
        // Its fastest part is the wheels' hop, near 12 Hz: under the 30 Hz a 60 fps view can show.
        let fastest = r.motion.sways.iter().map(|w| w.hz).fold(0.0, f32::max);
        assert!((10.0..30.0).contains(&fastest), "{fastest}");
        assert!(r.drive.is_some() && highway(|_| {}).drive == r.drive);
        assert!(Resolved::at(12.0, Weather::Clear, 1.0).drive.is_none(), "only a car drives");
    }

    #[test]
    fn the_roads_curves_carry_the_sun_across_the_glass_and_bend_the_road() {
        let r = highway(|_| {});
        let d = r.drive.expect("drive");
        assert_eq!(r.sun_dir_at(0.0), direction(r.sun_elevation, r.sun_azimuth + d.heading_at(0.0)));
        // The heading swings by tens of degrees over half a minute; the sun stays at its height.
        let headings: Vec<f32> = (0..60).map(|i| d.heading_at(i as f32)).collect();
        let swing = headings.iter().copied().fold(f32::MIN, f32::max) - headings.iter().copied().fold(f32::MAX, f32::min);
        assert!(swing > 20.0, "{swing}");
        near(r.sun_dir_at(13.0)[1], r.sun_dir[1], 1e-5);
        // The curvature is the heading's rate over the speed: a numeric derivative agrees.
        let t = 7.0;
        let rate = (d.heading_at(t + 0.01) - d.heading_at(t - 0.01)).to_radians() / 0.02;
        near(d.curvature_at(t), rate / d.speed, 1e-5);
        // Highway curves: no tighter than a few hundred meters of radius.
        let tightest = (0..600).map(|i| d.curvature_at(i as f32 * 0.1).abs()).fold(0.0, f32::max);
        assert!(tightest > 0.0 && 1.0 / tightest > 250.0, "radius {}", 1.0 / tightest);
        // With the glint in reach, the curves sweep it on and off the glass: contrast swings.
        let c: Vec<f32> = (0..300).map(|i| r.contrast_at_time(i as f32 * 0.1)).collect();
        let (lo, hi) = (c.iter().copied().fold(f32::MAX, f32::min), c.iter().copied().fold(0.0, f32::max));
        assert!(hi > 2.0 * lo, "the sun sweeps across: {lo}..{hi}");
    }

    #[test]
    fn at_night_the_head_unit_dims_and_the_cabins_ambient_light_comes_on() {
        let day = highway(|_| {});
        let night = highway(|s| s.time_of_day = Some(22.0));
        assert_eq!((day.night(), night.night()), (0.0, 1.0));
        assert!(night.screen_nits < 0.1 * day.screen_nits, "{} vs {}", night.screen_nits, day.screen_nits);
        assert!(night.screen_nits > 10.0, "dim, not dark: {}", night.screen_nits);
        assert!(day.lamps[0].nits < 1e-3 && night.lamps[0].nits > 5.0, "{:?}", night.lamps);
        // A brightness the settings name wins.
        let pinned = highway(|s| (s.time_of_day, s.brightness) = (Some(22.0), Some(1.0)));
        assert_eq!(pinned.screen_nits, screen_nits(1.0));
        // At dusk it is part way.
        let dusk = highway(|s| s.time_of_day = Some(18.2));
        assert!(dusk.night() > 0.0 && dusk.night() < 1.0, "{}", dusk.night());
    }

    #[test]
    fn rain_falls_on_the_windshield_not_the_device_inside_and_the_light_is_darker_and_cooler() {
        let dry = highway(|_| {});
        let wet = highway(|s| s.weather = Some(Weather::Rain));
        assert_eq!((wet.rain, wet.drive.expect("drive").rain), (0.0, 1.0), "drops on the windshield only");
        assert_eq!(wet.roughness, dry.roughness, "the device's glass stays dry");
        assert!(luma(wet.zenith) < 0.5 * luma(dry.zenith));
        let cool = |c: [f32; 3]| c[2] / c[0];
        assert!(cool(wet.sun_color) >= cool(dry.sun_color), "a rainy day's light is no warmer than the afternoon sun");
        // Elsewhere, rain is still on the glass.
        assert_eq!(
            Settings { name: "daylight".into(), weather: Some(Weather::Rain), ..Settings::default() }
                .resolve()
                .expect("ok")
                .expect("on")
                .rain,
            1.0
        );
    }

    #[test]
    fn inside_the_cabin_the_glass_mirrors_the_world_only_through_the_windows() {
        assert_eq!(cabin_open([0.0, 0.9, 0.4]), 0.0, "the roof");
        assert_eq!(cabin_open([0.0, -0.5, 0.8]), 0.0, "the seats and doors");
        assert_eq!(cabin_open([0.0, 0.2, 0.98]), WINDOW_TRANSMISSION, "the rear window, through its tint");
        // The noon sun is over the roof: the glass held to mirror it shows the headliner instead.
        let tipped = |name: &str| {
            let s = Settings { name: name.into(), time_of_day: Some(12.0), heading: Some(0.0), tilt: Some(35.0), ..Settings::default() };
            s.resolve().expect("ok").expect("on").reflected_nits(Pose { pitch: 35.0, ..Pose::default() })
        };
        assert!(tipped("highway") < 0.01 * tipped("sunlight"), "{} vs {}", tipped("highway"), tipped("sunlight"));
    }
}
