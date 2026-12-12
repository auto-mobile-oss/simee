//! #1541: full-window sheets as the GPU draws them, through the binary's own `--snap`: the panes
//! beneath a sheet's scrim are dimmed by its alpha, and where the sheet's card reaches over the
//! inspector the card is what shows. `view::sheet_pixels` checks the same on Rune's CPU painter
//! for every sheet; this is the renderer a window uses. Needs a Vulkan or Metal adapter, as
//! `environment_snaps.rs` does: a host without one says SKIP, unless `SIMEE_REQUIRE_GPU` is set.

use std::path::Path;
use std::process::Command;

/// A snapshot's pixels.
struct Shot {
    w: usize,
    h: usize,
    rgba: Vec<u8>,
}

impl Shot {
    /// The pixels of the box `[x0, y0, x1, y1]`, given as fractions of the picture.
    fn pixels(&self, [x0, y0, x1, y1]: [f32; 4]) -> impl Iterator<Item = [f32; 3]> + '_ {
        let (xa, xb) = ((x0 * self.w as f32) as usize, ((x1 * self.w as f32) as usize).min(self.w));
        let (ya, yb) = ((y0 * self.h as f32) as usize, ((y1 * self.h as f32) as usize).min(self.h));
        (ya..yb).flat_map(move |y| (xa..xb).map(move |x| (y * self.w + x) * 4)).map(|i| {
            let p = &self.rgba[i..i + 3];
            [p[0], p[1], p[2]].map(|c| f32::from(c) / 255.0)
        })
    }

    /// The mean of each channel over a box (0..1).
    fn mean(&self, area: [f32; 4]) -> [f32; 3] {
        let (mut sum, mut n) = ([0.0f32; 3], 0.0);
        for p in self.pixels(area) {
            (0..3).for_each(|c| sum[c] += p[c]);
            n += 1.0;
        }
        assert!(n > 0.0, "empty region");
        sum.map(|v| v / n)
    }

    /// How far the farthest pixel of a box is from `color`, in any channel (0..1).
    fn spread(&self, area: [f32; 4], color: [f32; 3]) -> f32 {
        self.pixels(area).map(|p| (0..3).map(|c| (p[c] - color[c]).abs()).fold(0.0, f32::max)).fold(0.0, f32::max)
    }
}

fn snap(scene: &str) -> Option<Shot> {
    let dir = std::env::temp_dir().join(format!("simee-sheetsnap-{}-{scene}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let out = dir.join("shot.png");
    let run = Command::new(env!("CARGO_BIN_EXE_simee-desktop"))
        .args(["--snap"])
        .arg(&out)
        .args(["--scene", scene, "--at", "1.0"])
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

/// The device list's column and the inspector's, clear of every sheet's card and its shadow.
const LIST: [f32; 4] = [0.0, 0.1, 0.17, 0.95];
const INSPECTOR: [f32; 4] = [0.78, 0.1, 1.0, 0.95];

/// In the New device sheet (520 points wide, centered in the 1340-point window): the strip of its
/// card over the inspector's left edge, where the inspector's section icons are (above the card's
/// Next button), and a blank stretch of the card between its Cancel and Back buttons.
const CARD_OVER_INSPECTOR: [f32; 4] = [0.676, 0.30, 0.684, 0.44];
const CARD_BLANK: [f32; 4] = [0.40, 0.457, 0.58, 0.485];

/// What a content dialog's layer lets through (1 minus its alpha) in the look the binary draws
/// (#2021, `palette::dialog_layer`): Windows' smoke (`host_look::neutrals::SMOKE`, read from the
/// source so the two can't drift) under the Windows look, macOS's 0.45 dimming otherwise.
fn dialog_through() -> f32 {
    let windows = cfg!(windows) || std::env::var("SIMEE_LOOK").is_ok_and(|v| v.eq_ignore_ascii_case("windows"));
    if !windows {
        return 0.55;
    }
    let src = include_str!("../src/host_look.rs");
    let tag = "pub const SMOKE: Pair = Pair(\"#";
    let at = src.find(tag).expect("host_look::neutrals::SMOKE") + tag.len();
    let alpha = u8::from_str_radix(&src[at + 6..at + 8], 16).expect("SMOKE's alpha");
    1.0 - f32::from(alpha) / 255.0
}

#[test]
fn sheets_dim_the_panes_and_cover_the_inspector() {
    // Each sheet over the demo window, and what its scrim lets through (1 minus its alpha). The
    // New device sheet and the palette keep their own scrims; the tool's and Delete's
    // confirmations are content dialogs, whose layer follows the look.
    let dialog = dialog_through();
    let scenes = [("new-device", 0.55), ("tool-confirm", dialog), ("palette", 0.65), ("confirm-delete", dialog)];
    let Some(demo) = snap("demo") else { return };
    let Some(shots) = scenes.iter().map(|(s, _)| snap(s)).collect::<Option<Vec<_>>>() else { return };
    for ((scene, through), shot) in scenes.iter().zip(&shots) {
        for (pane, area) in [("list", LIST), ("inspector", INSPECTOR)] {
            let (got, under) = (shot.mean(area), demo.mean(area));
            for c in 0..3 {
                // A driver's rounding moves a channel's mean by a few thousandths, never this.
                assert!(
                    (got[c] - under[c] * through).abs() < 0.012,
                    "{scene}: the {pane} is {got:?} under the scrim, not {under:?} times {through}"
                );
            }
        }
    }
    let sheet = &shots[0];
    let card = sheet.mean(CARD_BLANK);
    let spread = sheet.spread(CARD_OVER_INSPECTOR, card);
    assert!(spread < 0.02, "new-device: the card over the inspector strays {spread} from its own {card:?}");
    // Without the sheet the same strip is the inspector's: its background and section icons.
    let bare = demo.spread(CARD_OVER_INSPECTOR, card);
    assert!(bare > 0.05, "the strip shows the inspector without the sheet ({bare})");
}
