//! Night city lights (#1380): a street at night, its lights seen in the screen's glass. Streetlights
//! overhead, lit windows and neon signs up the facades, and cars passing on the street, each a
//! light the glass reflects. The viewer's eyes are focused on the screen, so every distant light it
//! mirrors is out of focus: a disc, the eye's own bokeh, and all of them the same size (a light's
//! distance barely changes the blur once it is a few meters off). The glass and the screen are the
//! subject; the street is only what they mirror.
//!
//! The numbers, from published practice (docs/desktop.md "Night city lights"):
//! - Defocus: the blur circle's angle is the pupil's diameter times the defocus in diopters
//!   (Thibos et al.; Sprague et al., "The natural statistics of blur", JOV 2016). A dark-adapted
//!   6 mm pupil focused on a screen at 35 cm blurs a light at 12 m into a disc 0.0166 rad across.
//! - The street: 1 cd/m², EN 13201's M3 road class (M1 to M6 run 2.0 to 0.3).
//! - Signs: 300 cd/m², the ILP's PLG05 night limit for an illuminated sign in a city center (E4).
//! - The sky: a city's sky glow, about 17 mag/arcsec² overhead (0.02 cd/m²), brighter toward the
//!   horizon's light dome.
//! - Streetlights switch on as the light falls through dusk: off with the sun up, fully on by the
//!   end of civil twilight (6° down).
//! - Comfort: IES RP-1's luminance ratios, 3:1 between a task and its near surround and 10:1 to a
//!   remote one; a screen far brighter than the street it is read in dazzles a dark-adapted eye.

use super::{Lamp, MotionKind, Preset, Resolved, Settings, Weather, kelvin_rgb};

/// The preset's name.
pub const NAME: &str = "night_city";

/// The pupil of an eye adapted to a lit street, meters.
pub const PUPIL_M: f32 = 0.006;
/// Where the viewer focuses: the screen, held at reading distance, meters.
pub const FOCUS_M: f32 = 0.35;
/// How far off the field of distant lights (windows, signs, far streetlights) is, meters.
pub const FIELD_M: f32 = 60.0;
/// The street's luminance, cd/m² (EN 13201 M3).
pub const STREET_NITS: f32 = 1.0;
/// The sky glow overhead and at the horizon, cd/m².
pub const GLOW_ZENITH_NITS: f32 = 0.02;
pub const GLOW_HORIZON_NITS: f32 = 0.15;
/// The glow's color temperature: sodium and warm LED light scattered by the air.
pub const GLOW_KELVIN: f32 = 3000.0;
/// The screen's brightness when the settings don't give one: a phone dimmed for the night, about
/// 35 cd/m² at full white (`screen_nits`).
pub const NIGHT_BRIGHTNESS: f32 = 0.15;
/// A typical distant light's luminance once its defocus spreads it, cd/m²: the median of the field,
/// which runs from faint windows to far streetlights.
pub const FIELD_NITS: f32 = 300.0;
/// The share of the field's cells that hold a light.
pub const FIELD_DENSITY: f32 = 0.38;
/// The luminance ratios IES RP-1 sets between a task and its near and remote surround.
pub const NEAR_RATIO: f32 = 3.0;
pub const REMOTE_RATIO: f32 = 10.0;

/// A light the glass reflects and how far off it is (its defocus follows from that).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Streetlight {
    pub lamp: Lamp,
    pub distance_m: f32,
}

/// Two streetlights overhead, the ones a phone held at the reading angle mirrors: a white LED head
/// nearby and an older sodium one further down the street. Their faces are about 1e5 cd/m² (a
/// 6000 lm head's peak intensity over its lens); a radius is the lens's half width at that distance.
pub const STREETLIGHTS: [Streetlight; 2] = [
    Streetlight { lamp: Lamp { direction: [0.06, 0.78, 0.62], kelvin: 4000.0, nits: 100_000.0, radius: 0.0125 }, distance_m: 12.0 },
    Streetlight { lamp: Lamp { direction: [-0.22, 0.62, 0.75], kelvin: 2100.0, nits: 60_000.0, radius: 0.0075 }, distance_m: 20.0 },
];

/// A color in the field of distant lights and its share of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hue {
    /// Linear RGB, brightest channel 1.
    pub rgb: [f32; 3],
    pub share: f32,
}

/// What the field of distant lights is made of: warm windows, white LED streetlights, and the
/// neon signs' pink and cyan.
pub fn palette() -> [Hue; 4] {
    [
        Hue { rgb: kelvin_rgb(2700.0), share: 0.45 },
        Hue { rgb: kelvin_rgb(4500.0), share: 0.25 },
        Hue { rgb: [1.0, 0.08, 0.32], share: 0.17 },
        Hue { rgb: [0.08, 0.62, 1.0], share: 0.13 },
    ]
}

/// Cars passing on the street: headlights in the near lane, taillights in the far one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Traffic {
    /// 0..1: the share of the street's slots that hold a car.
    pub density: f32,
    /// How fast they cross the view, radians a second (30 km/h at 15 m is about 0.55).
    pub speed: f32,
    /// A headlight's and a taillight's luminance once defocused, cd/m², seen from the kerb.
    pub headlight_nits: f32,
    pub taillight_nits: f32,
    /// The near lane's lights' elevation, radians (below the eye: the lamps sit at 0.7 m, the eye at
    /// 1.6 m, 12 m off), how much higher the far lane's are, and a car's two lamps apart.
    pub lane: f32,
    pub lane_gap: f32,
    pub pair: f32,
}

pub const TRAFFIC: Traffic =
    Traffic { density: 0.45, speed: 0.55, headlight_nits: 20_000.0, taillight_nits: 600.0, lane: -0.075, lane_gap: 0.02, pair: 0.12 };

/// The city's lights as the shader draws them.
#[derive(Clone, Debug, PartialEq)]
pub struct City {
    /// 0..1: how far the street's lights are on (dusk turns them on).
    pub lit: f32,
    /// The angular radius of a distant light's disc, radians: the eye's defocus.
    pub blur: f32,
    /// The field's median luminance, cd/m², after intensity.
    pub field_nits: f32,
    pub density: f32,
    pub palette: [Hue; 4],
    pub traffic: Traffic,
    /// The street's luminance, cd/m²: what the eye adapts to and the screen is read against.
    pub surround_nits: f32,
    /// Which way the user faces, radians (the settings' `heading`): the street turns with them.
    pub heading: f32,
}

/// The preset.
pub const PRESET: Preset = Preset {
    name: NAME,
    label: "Night city",
    summary: "A city street at night: streetlights, lit windows, neon signs and passing cars mirrored in the glass as out-of-focus discs, with the screen dimmed for the dark.",
    time_of_day: 22.0,
    weather: Weather::Clear,
    coating: super::Coating::Glossy,
    // The streetlights go in on resolve, defocused (`apply`).
    lamps: &[],
    motion: MotionKind::Hand,
};

/// The angular radius of the blur disc a point at `distance_m` makes in an eye of pupil `pupil_m`
/// focused at `focus_m`: half of pupil × defocus (diopters).
pub fn defocus_radius(pupil_m: f32, focus_m: f32, distance_m: f32) -> f32 {
    0.5 * pupil_m * (1.0 / focus_m - 1.0 / distance_m).abs()
}

/// A lamp seen out of focus: its disc grows to cover the blur, and its luminance falls by the same
/// area, so the light it sends (radiance × solid angle) is kept.
pub fn defocused(lamp: Lamp, blur: f32) -> Lamp {
    let r = (lamp.radius * lamp.radius + blur * blur).sqrt();
    Lamp { radius: r, nits: lamp.nits * (lamp.radius / r).powi(2), ..lamp }
}

/// How far the street's lights are on at a sun elevation, degrees: off above the horizon, fully on
/// at the end of civil twilight.
pub fn lit_at(elevation: f32) -> f32 {
    let t = ((-elevation) / 6.0).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// A direction turned about the vertical by `radians` (positive toward the viewer's right, as
/// `heading` turns the sun).
pub fn turned(d: [f32; 3], radians: f32) -> [f32; 3] {
    let (s, c) = radians.sin_cos();
    [d[0] * c + d[2] * s, d[1], d[2] * c - d[0] * s]
}

/// Turns a resolved sky into the night street: its glow over the sky and the lit road for the
/// ground, the streetlights out of focus, the field and the traffic, all turned by the user's
/// `heading`. With no `brightness` in the settings, the night's default dims the screen.
pub fn apply(r: &mut Resolved, settings: &Settings) {
    let heading = settings.heading.unwrap_or(0.0).to_radians();
    let lit = lit_at(r.sun_elevation) * r.intensity;
    let glow = kelvin_rgb(GLOW_KELVIN);
    let street = kelvin_rgb(3500.0);
    for i in 0..3 {
        r.zenith[i] += glow[i] * GLOW_ZENITH_NITS * lit;
        r.horizon[i] += glow[i] * GLOW_HORIZON_NITS * lit;
        r.ground[i] += street[i] * STREET_NITS * lit;
    }
    let field_blur = defocus_radius(PUPIL_M, FOCUS_M, FIELD_M);
    r.lamps = STREETLIGHTS
        .iter()
        .map(|s| {
            let lamp = Lamp { nits: s.lamp.nits * lit, direction: turned(s.lamp.direction, heading), ..s.lamp };
            defocused(lamp, defocus_radius(PUPIL_M, FOCUS_M, s.distance_m))
        })
        .collect();
    if settings.brightness.is_none() {
        r.screen_nits = super::screen_nits(NIGHT_BRIGHTNESS);
    }
    r.city = Some(City {
        lit,
        blur: field_blur,
        field_nits: FIELD_NITS * lit,
        density: FIELD_DENSITY,
        palette: palette(),
        traffic: Traffic { headlight_nits: TRAFFIC.headlight_nits * lit, taillight_nits: TRAFFIC.taillight_nits * lit, ..TRAFFIC },
        surround_nits: (STREET_NITS * lit).max(r.ground.iter().sum::<f32>() / 3.0),
        heading,
    });
}

/// The screen's white against the street it is read in.
pub fn surround_ratio(r: &Resolved, c: &City) -> f32 {
    r.screen_nits / c.surround_nits.max(1e-3)
}

/// The ratio in a word: inside RP-1's near limit, inside its remote one, or past both.
pub fn comfort(ratio: f32) -> &'static str {
    if ratio <= NEAR_RATIO {
        "balanced"
    } else if ratio <= REMOTE_RATIO {
        "comfortable"
    } else {
        "glaring"
    }
}

/// The HUD's and the API's line: "screen 35 cd/m² · 35:1 to the street · glaring".
pub fn readout(r: &Resolved, c: &City) -> String {
    let ratio = surround_ratio(r, c);
    format!("screen {:.0} cd/m² · {ratio:.0}:1 to the street · {}", r.screen_nits, comfort(ratio))
}

/// "night_city at 22:00, lights on, street 1.0 cd/m², glossy glass".
pub fn describe(r: &Resolved, c: &City) -> String {
    let lights = if c.lit >= 0.99 {
        "lights on"
    } else if c.lit > 0.0 {
        "lights coming on"
    } else {
        "lights off"
    };
    format!(
        "{} at {:02}:{:02}, {lights}, street {:.1} cd/m², {} glass",
        r.name,
        r.time_of_day as u32,
        (r.time_of_day.fract() * 60.0) as u32,
        c.surround_nits,
        r.coating.as_str()
    )
}

#[cfg(test)]
mod tests {
    use super::super::{Pose, Quality, Settings, screen_nits};
    use super::*;

    fn city(f: impl FnOnce(&mut Settings)) -> Resolved {
        let mut s = Settings { name: NAME.into(), ..Settings::default() };
        f(&mut s);
        s.resolve().expect("ok").expect("on")
    }

    fn near(a: f32, b: f32, tol: f32) {
        assert!((a - b).abs() <= tol, "{a} vs {b}");
    }

    #[test]
    fn the_eye_focused_on_the_screen_blurs_every_distant_light_to_the_same_disc() {
        // Thibos: 6.5 mm and 4 D is a 0.026 rad disc (diameter).
        near(2.0 * defocus_radius(0.0065, 0.25, f32::INFINITY), 0.026, 1e-4);
        // A light at 12 m and one at 200 m blur to within a few percent of each other.
        let (near_lamp, far) = (defocus_radius(PUPIL_M, FOCUS_M, 12.0), defocus_radius(PUPIL_M, FOCUS_M, 200.0));
        assert!(far > near_lamp && far / near_lamp < 1.04, "{near_lamp} {far}");
        near(2.0 * near_lamp, 0.0166, 1e-4);
        // Something at the focus is sharp.
        near(defocus_radius(PUPIL_M, FOCUS_M, FOCUS_M), 0.0, 1e-7);
    }

    #[test]
    fn defocus_keeps_a_lamps_light_and_spreads_it() {
        let lamp = STREETLIGHTS[0].lamp;
        let blurred = defocused(lamp, 0.01);
        assert!(blurred.radius > lamp.radius && blurred.nits < lamp.nits);
        let flux = |l: Lamp| l.nits * l.radius * l.radius;
        near(flux(blurred), flux(lamp), flux(lamp) * 1e-5);
        assert_eq!(defocused(lamp, 0.0), lamp);
    }

    #[test]
    fn the_lights_come_on_through_dusk() {
        assert_eq!(lit_at(10.0), 0.0);
        assert_eq!(lit_at(0.0), 0.0);
        assert!(lit_at(-3.0) > 0.4 && lit_at(-3.0) < 0.6);
        assert_eq!(lit_at(-6.0), 1.0);
        assert_eq!(lit_at(-60.0), 1.0);
        let day = city(|s| s.time_of_day = Some(13.0));
        let c = day.city.as_ref().expect("city");
        assert_eq!((c.lit, c.field_nits), (0.0, 0.0), "no lights by day");
        assert!(day.lamps.iter().all(|l| l.nits == 0.0));
        assert!(day.describe().contains("lights off"), "{}", day.describe());
    }

    #[test]
    fn night_city_is_a_lit_street_under_a_glowing_sky_with_the_screen_dimmed() {
        let r = city(|_| {});
        let c = r.city.as_ref().expect("city");
        assert_eq!((r.name, r.sun_lux, c.lit), (NAME, 0.0, 1.0));
        assert!(r.motion.moves(), "held in the hand");
        // The sky glows warm and brighter at the horizon; the street is the ground.
        assert!(r.horizon[1] > r.zenith[1] && r.zenith[0] > r.zenith[2], "{:?} {:?}", r.horizon, r.zenith);
        near(r.zenith[0], GLOW_ZENITH_NITS, 2e-3);
        assert!(r.ground[0] > 0.9 && r.ground[0] > r.ground[2], "the lit road, warm: {:?}", r.ground);
        near(c.surround_nits, STREET_NITS, 0.05);
        // Two streetlights, defocused to at least the eye's blur, still far brighter than the screen.
        assert_eq!(r.lamps.len(), 2);
        for (lamp, s) in r.lamps.iter().zip(STREETLIGHTS) {
            assert!(lamp.radius >= defocus_radius(PUPIL_M, FOCUS_M, s.distance_m) && lamp.nits > 100.0 * r.screen_nits);
        }
        near(r.screen_nits, screen_nits(NIGHT_BRIGHTNESS), 1e-3);
        assert!(r.screen_nits > 20.0 && r.screen_nits < 60.0, "{}", r.screen_nits);
        // The brightness the settings give wins over the night's default.
        near(city(|s| s.brightness = Some(1.0)).screen_nits, 1000.0, 1e-3);
        // The palette's shares add up; intensity scales every light.
        near(c.palette.iter().map(|h| h.share).sum(), 1.0, 1e-6);
        let dim = city(|s| s.intensity = Some(0.5));
        let d = dim.city.as_ref().expect("city");
        near(d.field_nits, 0.5 * c.field_nits, 1e-3);
        near(dim.lamps[0].nits, 0.5 * r.lamps[0].nits, 1.0);
        assert!(r.describe().starts_with("night_city at 22:00, lights on"), "{}", r.describe());
    }

    #[test]
    fn the_street_turns_with_the_user() {
        let ahead = city(|_| {});
        let turned_r = city(|s| s.heading = Some(90.0));
        assert_eq!(turned_r.city.as_ref().map(|c| c.heading), Some(std::f32::consts::FRAC_PI_2));
        let (a, b) = (ahead.lamps[0].direction, turned_r.lamps[0].direction);
        // A quarter turn carries a light from behind the viewer (+z) to their right (+x).
        near(b[0], a[2], 1e-5);
        near(b[1], a[1], 1e-6);
        near(b[2], -a[0], 1e-5);
        let z = turned([0.0, 0.0, 1.0], std::f32::consts::FRAC_PI_2);
        near(z[0], 1.0, 1e-6);
    }

    #[test]
    fn the_readout_says_whether_the_screen_dazzles_a_dark_adapted_eye() {
        let r = city(|_| {});
        let c = r.city.as_ref().expect("city");
        assert!(readout(&r, c).ends_with("glaring"), "{}", readout(&r, c));
        // Dimmed toward the floor (Extra Dim's territory), it settles inside RP-1's limits.
        let dim = city(|s| s.brightness = Some(0.0));
        let line = readout(&dim, dim.city.as_ref().expect("city"));
        assert!(line.contains("2:1") && line.ends_with("balanced"), "{line}");
        assert_eq!([comfort(3.0), comfort(10.0), comfort(10.5)], ["balanced", "comfortable", "glaring"]);
    }

    #[test]
    fn a_streetlight_in_the_mirror_cuts_the_contrast_where_it_lands() {
        let r = city(|s| s.quality = Some(Quality::High));
        // Find the pose that mirrors a streetlight to a face-on viewer, and one 20° lower.
        let mut on = Pose::default();
        for p in 0..90 {
            for y in -40..40 {
                let pose = Pose { pitch: p as f32, yaw: y as f32, roll: 0.0 };
                if r.reflected_nits(pose) > r.reflected_nits(on) {
                    on = pose;
                }
            }
        }
        let off = Pose { pitch: on.pitch - 20.0, ..on };
        assert!(r.reflected_nits(on) > 10.0 * r.reflected_nits(off).max(1e-3), "{} {}", r.reflected_nits(on), r.reflected_nits(off));
        assert!(r.contrast_at(on) < 3.0, "{}", r.contrast_at(on));
        assert!(r.contrast_at(off) > 50.0, "{}", r.contrast_at(off));
    }
}
