//! Coarse pixel checks on the environment scenes (#1440): each renders headless through the
//! binary's own `--snap`, and a region of the picture must have the luma and tint the scene is
//! about. The bounds are wide (a driver's rounding, a font) and the contrasts between scenes are
//! what is pinned. Needs a Vulkan driver (Mesa's lavapipe on Linux CI); without one the run says
//! SKIP, unless `SIMEE_REQUIRE_GPU` is set.

use std::path::Path;
use std::process::Command;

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

fn snap(scene: &str) -> Option<Shot> {
    let dir = std::env::temp_dir().join(format!("simee-envsnap-{}-{scene}", std::process::id()));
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
    // Noon, facing away from the sun: no glint on the glass yet.
    let (g, c, _) = m("environment");
    assert!(g < 0.96 && c > 0.95, "noon: glint {g}, clean {c}");
    // The afternoon sun mirrored by glossy glass: the glint is blown out, the rest is the picture.
    let (g, c, glare_stage) = m("environment-glare");
    assert!(g > 0.97 && c > 0.95, "glare: glint {g}, clean {c}");
    // Anti-reflective glass keeps the picture's colors where glossy glass would wash them out
    // (the coating's reflections are a quarter of bare glass's).
    let (_, coated_clean, coated_stage) = m("environment-coated");
    assert!(coated_clean < 0.9 && coated_clean < c - 0.08, "coated: clean {coated_clean} against glossy {c}");
    assert!(coated_stage < glare_stage - 0.03, "coated stage {coated_stage} is darker than glossy's {glare_stage}");
    // Rain: an overcast sky is darker over the whole stage, and no sun glint.
    let (_, rain_clean, rain_stage) = m("environment-rain");
    assert!(rain_stage < 0.6 && rain_stage < glare_stage - 0.1, "rain stage {rain_stage}");
    assert!(rain_clean < 0.9, "rain: clean {rain_clean}");
    // Low is a cheaper draw of the same afternoon: the glint is there and the stage matches.
    let (g, _, low_stage) = m("environment-low");
    assert!(g > 0.97, "low: glint {g}");
    assert!((low_stage - glare_stage).abs() < 0.03, "low stage {low_stage} against high's {glare_stage}");
    // Medium draws the same afternoon with the ground, blur and viewer back in.
    let (g, _, medium_stage) = m("environment-medium");
    assert!(g > 0.97 && (medium_stage - glare_stage).abs() < 0.03, "medium: glint {g}, stage {medium_stage}");
    // The sway runs on the wall clock, so where the glint lies is not pinned: the glass is lit and
    // the picture is there.
    let (_, c, moving_stage) = m("environment-moving");
    assert!(c > 0.9 && (moving_stage - glare_stage).abs() < 0.05, "moving: clean {c}, stage {moving_stage}");
}
