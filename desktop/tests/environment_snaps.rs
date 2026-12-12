//! Coarse pixel checks on the environment scenes (#1440): each renders headless through the
//! binary's own `--snap`, and a region of the picture must have the luma and tint the scene is
//! about. The bounds are wide (a driver's rounding, a font) and the contrasts between scenes are
//! what is pinned. Needs a Vulkan or Metal adapter: CI's desktop-linux job installs Mesa's lavapipe
//! (a software Vulkan) for it; a host without one says SKIP, unless `SIMEE_REQUIRE_GPU` is set
//! (a skip is silent otherwise, so set it wherever the adapter is expected).

use std::path::Path;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

/// Each snap's own folder: tests run in parallel and two of them snap the same scene ("forest"),
/// so a folder named by scene alone was removed under the other's PNG (#2059).
static SNAPS: AtomicUsize = AtomicUsize::new(0);

/// A snapshot's pixels.
struct Shot {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

/// What a region of a snapshot averages to: luma (0..1, Rec. 709 on the stored values) and the
/// mean of each channel.
#[derive(Debug, Clone, Copy)]
struct Mean {
    luma: f32,
    rgb: [f32; 3],
}

impl Shot {
    /// The mean over the box `[x0, y0, x1, y1]` given as fractions of the picture.
    fn mean(&self, [x0, y0, x1, y1]: [f32; 4]) -> Mean {
        let (xa, xb) = ((x0 * self.w as f32) as usize, (x1 * self.w as f32) as usize);
        let (ya, yb) = ((y0 * self.h as f32) as usize, (y1 * self.h as f32) as usize);
        let mut sum = [0.0f64; 3];
        let mut n = 0.0;
        for y in ya..yb.min(self.h) {
            for x in xa..xb.min(self.w) {
                let i = (y * self.w + x) * 4;
                for (c, total) in sum.iter_mut().enumerate() {
                    *total += f64::from(self.rgba[i + c]) / 255.0;
                }
                n += 1.0;
            }
        }
        assert!(n > 0.0, "empty region");
        let rgb = sum.map(|v| (v / n) as f32);
        Mean { luma: 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2], rgb }
    }
}

impl Shot {
    /// The standard deviation of luma over the box `[x0, y0, x1, y1]` (fractions of the picture).
    fn luma_spread(&self, [x0, y0, x1, y1]: [f32; 4]) -> f32 {
        let (xa, xb) = ((x0 * self.w as f32) as usize, (x1 * self.w as f32) as usize);
        let (ya, yb) = ((y0 * self.h as f32) as usize, (y1 * self.h as f32) as usize);
        let lumas: Vec<f64> = (ya..yb.min(self.h))
            .flat_map(|y| (xa..xb.min(self.w)).map(move |x| (y * self.w + x) * 4))
            .map(|i| {
                let c = |k: usize| f64::from(self.rgba[i + k]) / 255.0;
                0.2126 * c(0) + 0.7152 * c(1) + 0.0722 * c(2)
            })
            .collect();
        assert!(!lumas.is_empty(), "empty region");
        let n = lumas.len() as f64;
        let mean = lumas.iter().sum::<f64>() / n;
        (lumas.iter().map(|l| (l - mean).powi(2)).sum::<f64>() / n).sqrt() as f32
    }

    /// The mean absolute difference per channel (0..1) from `other`, which is the same size.
    fn distance(&self, other: &Shot) -> f32 {
        assert_eq!((self.w, self.h), (other.w, other.h), "same size");
        let sum: u64 = self.rgba.iter().zip(&other.rgba).map(|(a, b)| u64::from(a.abs_diff(*b))).sum();
        sum as f32 / (255.0 * self.rgba.len() as f32)
    }
}

fn snap(scene: &str) -> Option<Shot> {
    let n = SNAPS.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("simee-envsnap-{}-{n}-{scene}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("shot.png");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--snap"])
        .arg(&out)
        .args(["--scene", scene])
        .env("SIMEE_VIEW", "3d")
        .output()
        .expect("the binary starts");
    let shot = if run.status.success() && Path::new(&out).exists() { Some(decode(&out)) } else { None };
    if shot.is_none() {
        let err = String::from_utf8_lossy(&run.stderr);
        assert!(
            err.contains("no GPU adapter") && std::env::var_os("SIMEE_REQUIRE_GPU").is_none(),
            "{scene}: --snap failed ({}): {err}",
            run.status
        );
        eprintln!("SKIP {scene}: no GPU adapter");
    }
    let _ = std::fs::remove_dir_all(&dir);
    shot
}

fn decode(path: &Path) -> Shot {
    let mut r = png::Decoder::new(std::fs::File::open(path).expect("png")).read_info().expect("header");
    let mut buf = vec![0; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).expect("frame");
    let (w, h) = (info.width as usize, info.height as usize);
    let rgba = match info.color_type {
        png::ColorType::Rgba => buf,
        png::ColorType::Rgb => buf.chunks(3).flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("unexpected color type {other:?}"),
    };
    Shot { w, h, rgba }
}

const SCENES: [&str; 7] = [
    "environment",
    "environment-glare",
    "environment-coated",
    "environment-rain",
    "environment-low",
    "environment-medium",
    "environment-moving",
];
/// Where the afternoon sun's glint lies on the glossy phone's glass, and a clean patch of glass.
const GLINT: [f32; 4] = [0.33, 0.38, 0.37, 0.52];
const CLEAN: [f32; 4] = [0.42, 0.62, 0.5, 0.8];
/// The whole stage.
const STAGE: [f32; 4] = [0.2, 0.06, 0.66, 0.96];

/// Every scene's sky is cool: the stage is bluer than red.
fn assert_cool(scene: &str, m: Mean) {
    assert!(m.rgb[2] > m.rgb[0] + 0.03, "{scene}: stage {m:?} should tint blue");
}

#[test]
fn each_environment_scene_draws_what_it_is_about() {
    let Some(shots) = SCENES.iter().map(|s| snap(s).map(|p| (*s, p))).collect::<Option<Vec<_>>>() else { return };
    let get = |name: &str| &shots.iter().find(|(s, _)| *s == name).expect("scene").1;
    for (name, p) in &shots {
        assert_cool(name, p.mean(STAGE));
    }
    let m = |name: &str| {
        let p = get(name);
        (p.mean(GLINT).luma, p.mean(CLEAN).luma, p.mean(STAGE).luma)
    };
    // Margins are between scenes where they can be, and wide: a GPU's rounding (lavapipe, Metal)
    // moves a mean by a few hundredths, never by these.
    let (noon_glint, noon_clean, _) = m("environment");
    assert!(noon_clean > 0.9, "noon: clean {noon_clean}");
    // The afternoon sun mirrored by glossy glass: the glint is blown out, the rest is the picture,
    // and noon facing away from the sun has less glint.
    let (glint, clean, glare_stage) = m("environment-glare");
    assert!(glint > 0.95 && clean > 0.9, "glare: glint {glint}, clean {clean}");
    assert!(glint > noon_glint + 0.03, "glare glint {glint} against noon's {noon_glint}");
    // Anti-reflective glass washes the picture out less than glossy glass.
    let (_, coated_clean, coated_stage) = m("environment-coated");
    assert!(coated_clean < clean - 0.08, "coated: clean {coated_clean} against glossy {clean}");
    assert!(coated_stage < glare_stage - 0.03, "coated stage {coated_stage} against glossy's {glare_stage}");
    // Rain: an overcast sky is darker over the whole stage and over the glass.
    let (_, rain_clean, rain_stage) = m("environment-rain");
    assert!(rain_stage < glare_stage - 0.1, "rain stage {rain_stage} against {glare_stage}");
    assert!(rain_clean < clean - 0.05, "rain: clean {rain_clean} against {clean}");
    // Low and medium draw the same afternoon: the glint is there and the stage matches.
    for name in ["environment-low", "environment-medium"] {
        let (g, _, stage) = m(name);
        assert!(g > 0.95 && (stage - glare_stage).abs() < 0.05, "{name}: glint {g}, stage {stage} against {glare_stage}");
    }
    // #1480: high adds the sun's scatter halo, so the same afternoon differs between them (0.004 on
    // a Mac), though the glint and the stage stay.
    let d = get("environment-medium").distance(get("environment-glare"));
    eprintln!("medium vs high distance {d}");
    assert!(d > 0.001, "medium and high draw the same daylight (distance {d})");
    // The sway runs on the wall clock, so where the glint lies is not pinned: the glass is lit and
    // the picture is there.
    let (_, c, moving_stage) = m("environment-moving");
    assert!(c > 0.9 && (moving_stage - glare_stage).abs() < 0.05, "moving: clean {c}, stage {moving_stage}");
    night_city_draws_its_lights(get("environment-glare"));
}

/// The night city's scenes (#1380), against the afternoon's `glare` shot.
const NIGHT_SCENES: [&str; 4] = ["night-city", "night-city-street", "night-city-low", "night-city-dim"];
/// A patch of bare stage, clear of the device and the HUD.
const CORNER: [f32; 4] = [0.2, 0.06, 0.28, 0.12];
/// Where the street scene's passing car's headlight lies on the glass, and the 3/4 shots' glass.
/// Which street slots hold a car comes from the city's integer hash (`city_hash`), the same on
/// every GPU; with the sine hash it had before, a GitHub macOS VM's GPU parked no car here and the
/// box read the bare screen (0.50).
const HEADLIGHT: [f32; 4] = [0.4, 0.53, 0.427, 0.57];
const GLASS: [f32; 4] = [0.33, 0.2, 0.5, 0.85];

fn night_city_draws_its_lights(glare: &Shot) {
    let Some(shots) = NIGHT_SCENES.iter().map(|s| snap(s).map(|p| (*s, p))).collect::<Option<Vec<_>>>() else { return };
    let get = |name: &str| &shots.iter().find(|(s, _)| *s == name).expect("scene").1;
    // The stage is exposed for a dark-adapted eye: far darker than the afternoon's (0.12 against
    // 0.61 on lavapipe), and warm under the city's sodium and LED glow.
    let (night, day) = (get("night-city").mean(CORNER), glare.mean(CORNER));
    assert!(night.luma < day.luma - 0.3, "night stage {night:?} against the day's {day:?}");
    for name in NIGHT_SCENES {
        let m = get(name).mean(CORNER);
        assert!(m.rgb[0] > m.rgb[2] + 0.04, "{name}: stage {m:?} should tint warm");
    }
    // A passing car's headlight, mirrored by the glass held upright, blows out to white (0.97).
    let head = get("night-city-street").mean(HEADLIGHT).luma;
    assert!(head > 0.9, "street: headlight {head}");
    // The same lights over a screen at its floor stand out more than over one at 35 cd/m².
    let (lit, dim) = (get("night-city").mean(GLASS).luma, get("night-city-dim").mean(GLASS).luma);
    assert!(dim > lit, "dim screen: glass {dim} against {lit}");
    let d = get("night-city").distance(get("night-city-dim"));
    assert!(d > 0.001, "the dim screen changes the shot (distance {d})");
    // High's rims and fringes differ from low's flat discs, though the stage is the same.
    let d = get("night-city").distance(get("night-city-low"));
    eprintln!("night city low vs high distance {d}");
    assert!(d > 0.0001, "low and high draw the same night (distance {d})");
}

/// #1381: the forest's scenes. At the pattern's time 0 a sunfleck lies across the phone's lower
/// screen and its top is in the leaves' shade (the pattern hashes integers, so every GPU draws it
/// the same).
const FOREST_SCENES: [&str; 4] = ["forest", "forest-low", "forest-overcast", "forest-walking"];
/// The lower screen, in the fleck, and the upper, in shade.
const FLECK: [f32; 4] = [0.36, 0.58, 0.48, 0.78];
const SHADE: [f32; 4] = [0.36, 0.2, 0.48, 0.4];
/// The stage left of the phone: its backdrop alone.
const BACKDROP: [f32; 4] = [0.2, 0.08, 0.29, 0.6];

#[test]
fn the_forest_scenes_draw_green_light_and_a_sunfleck_on_the_screen() {
    let Some(shots) = FOREST_SCENES.iter().map(|s| snap(s).map(|p| (*s, p))).collect::<Option<Vec<_>>>() else { return };
    let get = |name: &str| &shots.iter().find(|(s, _)| *s == name).expect("scene").1;
    // Under leaves the stage is green, not the open sky's blue.
    for (name, p) in &shots {
        let m = p.mean(BACKDROP);
        assert!(m.rgb[1] > m.rgb[0] + 0.01 && m.rgb[1] > m.rgb[2] + 0.01, "{name}: stage {m:?} should tint green");
    }
    // The fleck is what full cloud takes away: against the overcast scene the fleck's region gains
    // far more than the shade's (whose difference is only the leaves' brighter light in the sun).
    let gain = |name: &str, region| get(name).mean(region).luma - get("forest-overcast").mean(region).luma;
    for name in ["forest", "forest-low"] {
        let (fleck, shade) = (gain(name, FLECK), gain(name, SHADE));
        assert!(fleck > shade + 0.1, "{name}: the fleck's gain {fleck} against the shade's {shade}");
        assert!(get(name).mean(FLECK).luma > 0.85, "{name}: a fleck washes the screen out");
    }
    // Low draws one layer of leaves with hard edges; high three, with a penumbra: they differ.
    let d = get("forest-low").distance(get("forest"));
    eprintln!("forest low vs high distance {d}");
    assert!(d > 0.0005, "low and high draw the same canopy (distance {d})");
}

/// The highway (#1382) from a CarPlay head unit in its cabin, straight on: the windshield's strip
/// and the screen.
const WINDSHIELD: [f32; 4] = [0.27, 0.355, 0.58, 0.385];
const HEAD_UNIT: [f32; 4] = [0.37, 0.48, 0.48, 0.58];

#[test]
fn the_highway_scenes_show_the_road_by_day_at_night_and_in_the_rain() {
    let scenes = ["highway-day", "highway-night", "highway-rain", "highway-mount"];
    let Some(shots) = scenes.iter().map(|s| snap(s)).collect::<Option<Vec<_>>>() else { return };
    let [day, night, rain, _mount] = [&shots[0], &shots[1], &shots[2], &shots[3]];
    let (dw, nw, rw) = (day.mean(WINDSHIELD), night.mean(WINDSHIELD), rain.mean(WINDSHIELD));
    eprintln!("windshield day {dw:?} night {nw:?} rain {rw:?}");
    // The road beyond the windshield: a bright afternoon, a dark night, a gray rain.
    assert!(dw.luma > nw.luma + 0.25, "day {dw:?} against night {nw:?}");
    assert!(rw.luma < dw.luma - 0.05 && rw.luma > nw.luma, "rain {rw:?} between day {dw:?} and night {nw:?}");
    let spread = |m: Mean| m.rgb.iter().copied().fold(0.0, f32::max) - m.rgb.iter().copied().fold(1.0, f32::min);
    assert!(spread(rw) < spread(dw), "the rain grays the scene: {rw:?} against {dw:?}");
    // The afternoon sun and sky through the windows lift the screen's blacks; at night nothing does.
    let (ds, ns) = (day.mean(HEAD_UNIT), night.mean(HEAD_UNIT));
    eprintln!("screen day {ds:?} night {ns:?}");
    assert!(ds.luma > ns.luma + 0.05, "day screen {ds:?} against night {ns:?}");
}

/// #1383: the trail behind a runner's device. The screen is never blurred; the trail is, more at
/// high than at low; it is darker under the trees than in the sun.
#[test]
fn the_jogging_scenes_draw_a_trail_behind_a_sharp_screen() {
    let names = ["jogging", "jogging-low", "jogging-shade", "environment"];
    let Some(shots) = names.iter().map(|s| snap(s).map(|p| (*s, p))).collect::<Option<Vec<_>>>() else { return };
    let get = |name: &str| &shots.iter().find(|(s, _)| *s == name).expect("scene").1;
    // Beside the phone: trees, so the stage is greener than blue (daylight's stage is a cool sky).
    let side = [0.2, 0.3, 0.27, 0.6];
    let trees = get("jogging").mean(side);
    assert!(trees.rgb[1] > trees.rgb[2], "jogging: trees beside the phone {trees:?}");
    assert!(get("environment").mean(side).rgb[2] > get("environment").mean(side).rgb[1], "daylight's plain stage");
    // The ground below the phone: lit in the clearing, darker under the trees.
    let ground = [0.22, 0.8, 0.3, 0.92];
    let (sun, shade) = (get("jogging").mean(ground).luma, get("jogging-shade").mean(ground).luma);
    assert!(sun > shade + 0.03, "ground in the sun {sun} against the shade {shade}");
    // Low takes one sharp sample, high eight along the streak: the pictures differ, but the screen
    // (its clean patch) is the same picture in both.
    let d = get("jogging-low").distance(get("jogging"));
    eprintln!("jogging low vs high distance {d}");
    assert!(d > 0.002, "low and high draw the same trail (distance {d})");
    let (lo, hi) = (get("jogging-low").mean(CLEAN).luma, get("jogging").mean(CLEAN).luma);
    assert!((lo - hi).abs() < 0.05, "the screen: low {lo}, high {hi}");
}

/// #1530: the stage behind the device is the environment's own backdrop, blurred as a phone camera
/// would blur it, not one flat color. Left of the phone, clear of the HUD: its top (sky or canopy)
/// and its middle (the bright sky over the horizon, the understory's shade) differ by more than a
/// GPU's rounding, and the region as a whole varies.
const BACKDROP_TOP: [f32; 4] = [0.2, 0.06, 0.28, 0.2];
const BACKDROP_LOW: [f32; 4] = [0.2, 0.52, 0.28, 0.6];
const BACKDROP_SIDE: [f32; 4] = [0.2, 0.06, 0.28, 0.8];

#[test]
fn the_backdrop_behind_the_device_is_not_flat() {
    let names = ["forest", "environment", "sunlight-noon"];
    let Some(shots) = names.iter().map(|s| snap(s).map(|p| (*s, p))).collect::<Option<Vec<_>>>() else { return };
    for (name, p) in shots {
        let (top, low) = (p.mean(BACKDROP_TOP).luma, p.mean(BACKDROP_LOW).luma);
        let spread = p.luma_spread(BACKDROP_SIDE);
        eprintln!("{name}: backdrop top {top} low {low} spread {spread}");
        assert!((top - low).abs() > 0.04, "{name}: a gradient from top {top} to low {low}");
        assert!(spread > 0.02, "{name}: the backdrop varies (luma spread {spread})");
    }
}
