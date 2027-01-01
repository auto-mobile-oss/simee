#![allow(clippy::unwrap_used)]

use super::*;

const API36: &str = include_str!("../../../../sim-core/testdata/observe/android-settings-api36.json");

fn solid(w: u32, h: u32, c: [u8; 4]) -> Frame {
    Frame { width: w, height: h, rgba: c.iter().copied().cycle().take((w * h * 4) as usize).collect() }
}

fn fill(f: &mut Frame, x: u32, y: u32, w: u32, h: u32, c: [u8; 4]) {
    for yy in y..y + h {
        for xx in x..x + w {
            let i = ((yy * f.width + xx) * 4) as usize;
            f.rgba[i..i + 4].copy_from_slice(&c);
        }
    }
}

const WHITE: [u8; 4] = [255, 255, 255, 255];
const BLACK: [u8; 4] = [0, 0, 0, 255];

/// Black text-like stripes on white: structure, so a change to it is content.
fn striped(w: u32, h: u32) -> Frame {
    let mut f = solid(w, h, WHITE);
    for y in (0..h).step_by(4) {
        fill(&mut f, 0, y, w, 2, BLACK);
    }
    f
}

#[test]
fn identical_frames_have_no_regions() {
    let a = striped(40, 40);
    let d = diff(&a, &a.clone(), &Options::default()).unwrap();
    assert!(d.is_empty());
    assert_eq!((d.compared, d.differing, d.antialiased), (1600, 0, 0));
}

#[test]
fn a_size_mismatch_or_a_short_buffer_is_an_error() {
    let err = diff(&solid(4, 4, WHITE), &solid(5, 4, WHITE), &Options::default()).unwrap_err();
    assert!(err.contains("4x4 against 5x4"), "{err}");
    let bad = Frame { width: 4, height: 4, rgba: vec![0; 10] };
    assert!(diff(&bad, &bad.clone(), &Options::default()).is_err());
}

#[test]
fn a_rectangle_of_other_content_is_one_content_region_with_its_box() {
    let a = striped(60, 60);
    let mut b = a.clone();
    fill(&mut b, 10, 20, 16, 12, [200, 30, 30, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.regions.len(), 1);
    let r = &d.regions[0];
    assert_eq!((r.x, r.y, r.width, r.height), (10, 20, 16, 12));
    assert_eq!(r.class, Class::Content);
    assert!(r.ssim < DEFAULT_CONTENT_SSIM, "{}", r.ssim);
    assert_eq!(d.content().count(), 1);
}

#[test]
fn a_small_color_step_under_the_threshold_is_not_a_difference() {
    let a = solid(20, 20, [100, 100, 100, 255]);
    let b = solid(20, 20, [102, 101, 100, 255]);
    assert!(diff(&a, &b, &Options::default()).unwrap().is_empty());
    let strict = Options { threshold: 0.0, ..Options::default() };
    assert!(!diff(&a, &b, &strict).unwrap().is_empty());
}

#[test]
fn a_faint_change_that_clears_the_threshold_is_noise_by_ssim() {
    let a = striped(40, 40);
    let mut b = a.clone();
    // The same stripes, a hair lighter where they were black: over the YIQ threshold on a
    // tight setting, structurally identical.
    for y in (0..40).step_by(4) {
        fill(&mut b, 0, y, 40, 2, [8, 8, 8, 255]);
    }
    let d = diff(&a, &b, &Options { threshold: 0.02, ..Options::default() }).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert_eq!(d.regions[0].class, Class::Noise);
    assert!(d.regions[0].ssim >= DEFAULT_CONTENT_SSIM);
    assert_eq!(d.content().count(), 0);
}

#[test]
fn an_equal_brightness_hue_change_is_content() {
    // Red to green at the same luminance: luminance SSIM alone scores it 1.
    let mut a = solid(40, 40, WHITE);
    let mut b = a.clone();
    fill(&mut a, 8, 8, 24, 24, [255, 0, 0, 255]);
    fill(&mut b, 8, 8, 24, 24, [0, 130, 0, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.content().count(), 1, "{d:?}");
}

#[test]
fn a_large_flat_tint_is_content() {
    let a = solid(40, 40, WHITE);
    let b = solid(40, 40, [215, 215, 215, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert_eq!(d.regions[0].class, Class::Content, "{d:?}");
}

#[test]
fn a_huge_gap_is_clamped_and_equal_frames_skip_the_scan() {
    let a = striped(40, 40);
    let mut b = a.clone();
    fill(&mut b, 0, 0, 2, 2, [255, 0, 0, 255]);
    fill(&mut b, 38, 38, 2, 2, [255, 0, 0, 255]);
    let d = diff(&a, &b, &Options { gap: u32::MAX, ..Options::default() }).unwrap();
    assert_eq!(d.regions.len(), 2);
    let masks = vec![Bounds { x: 0, y: 0, width: 10, height: 10 }];
    assert_eq!(diff(&a, &a.clone(), &Options { masks, ..Options::default() }).unwrap().compared, 1500);
}

#[test]
fn alpha_is_blended_onto_white() {
    let a = solid(8, 8, [0, 0, 0, 0]);
    assert!(diff(&a, &solid(8, 8, WHITE), &Options::default()).unwrap().is_empty());
    assert!(!diff(&a, &solid(8, 8, BLACK), &Options::default()).unwrap().is_empty());
}

#[test]
fn anti_aliased_edge_pixels_are_set_aside_unless_asked_for() {
    // A diagonal edge drawn with a one-pixel gray step in one frame and not in the other.
    let (w, h) = (24u32, 24u32);
    let mut a = solid(w, h, WHITE);
    let mut b = solid(w, h, WHITE);
    for y in 0..h {
        fill(&mut a, 0, y, 8 + y / 3, 1, BLACK);
        fill(&mut b, 0, y, 8 + y / 3, 1, BLACK);
        fill(&mut a, 8 + y / 3, y, 1, 1, [128, 128, 128, 255]);
        if y % 3 == 0 {
            fill(&mut b, 8 + y / 3, y, 1, 1, [150, 150, 150, 255]);
        }
    }
    let quiet = diff(&a, &b, &Options { threshold: 0.0, ..Options::default() }).unwrap();
    let loud = diff(&a, &b, &Options { threshold: 0.0, include_aa: true, ..Options::default() }).unwrap();
    assert!(quiet.antialiased > 0, "{quiet:?}");
    assert!(quiet.differing < loud.differing);
    assert_eq!(quiet.differing + quiet.antialiased, loud.differing);
    assert_eq!(loud.antialiased, 0);
}

#[test]
fn nearby_differences_join_into_one_region_and_far_ones_do_not() {
    let a = striped(80, 40);
    let mut b = a.clone();
    fill(&mut b, 5, 5, 3, 3, [255, 0, 0, 255]);
    fill(&mut b, 10, 5, 3, 3, [255, 0, 0, 255]); // 2 px gap
    fill(&mut b, 60, 30, 3, 3, [255, 0, 0, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.regions.len(), 2);
    assert_eq!((d.regions[0].x, d.regions[0].width), (5, 8));
    assert_eq!((d.regions[1].x, d.regions[1].y), (60, 30));
    let apart = diff(&a, &b, &Options { gap: 1, ..Options::default() }).unwrap();
    assert_eq!(apart.regions.len(), 3);
}

/// The scan skips rows that hold the same bytes, so a region that spans some and the count of
/// compared pixels on them are checked here.
#[test]
fn rows_that_match_are_counted_and_do_not_split_a_region() {
    let a = solid(40, 40, WHITE);
    let mut b = a.clone();
    fill(&mut b, 5, 10, 8, 1, [0, 0, 0, 255]);
    fill(&mut b, 5, 14, 8, 1, [0, 0, 0, 255]);
    let opts = Options { masks: vec![Bounds { x: 0, y: 20, width: 40, height: 5 }], ..Options::default() };
    let d = diff(&a, &b, &opts).expect("diff");
    assert_eq!((d.compared, d.differing), (40 * 35, 16));
    assert_eq!(d.regions.iter().map(|r| (r.x, r.y, r.width, r.height, r.pixels)).collect::<Vec<_>>(), [(5, 10, 8, 5, 16)]);
    let apart = diff(&a, &b, &Options { gap: 3, ..opts }).expect("diff");
    assert_eq!(apart.regions.len(), 2);
}

/// `group` against a flood fill, on scattered pixels that chain and merge late.
#[test]
fn groups_are_the_connected_pixels() {
    let mut seed = 0x9e37_79b9_u32;
    for case in 0..200usize {
        let (w, h, gap) = (1 + case % 37, 1 + case % 23, case % 5);
        let hit: Vec<bool> = (0..w * h)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 16) as usize % 100 < 2 + case % 40
            })
            .collect();
        let mut seen = vec![false; w * h];
        let mut want = Vec::new();
        for start in 0..w * h {
            if !hit[start] || seen[start] {
                continue;
            }
            seen[start] = true;
            let (mut todo, mut member) = (vec![start], Vec::new());
            while let Some(i) = todo.pop() {
                member.push((i % w, i / w));
                for j in 0..w * h {
                    if hit[j] && !seen[j] && (i % w).abs_diff(j % w) <= gap && (i / w).abs_diff(j / w) <= gap {
                        seen[j] = true;
                        todo.push(j);
                    }
                }
            }
            let (xs, ys) = (member.iter().map(|m| m.0), member.iter().map(|m| m.1));
            want.push((xs.clone().min(), ys.clone().min(), xs.max(), ys.max(), member.len() as u32));
        }
        let rows: Vec<usize> = (0..h).filter(|y| hit[y * w..(y + 1) * w].contains(&true)).collect();
        let got: Vec<_> = group(&hit, &rows, w, gap).iter().map(|g| (Some(g.x0), Some(g.y0), Some(g.x1), Some(g.y1), g.pixels)).collect();
        assert_eq!(got, want, "case {case}: {w}x{h}, gap {gap}");
    }
}

#[test]
fn masks_blank_both_frames() {
    let a = striped(60, 60);
    let mut b = a.clone();
    fill(&mut b, 10, 20, 16, 12, [200, 30, 30, 255]);
    let masks = vec![Bounds { x: 8, y: 18, width: 20, height: 16 }];
    let d = diff(&a, &b, &Options { masks, ..Options::default() }).unwrap();
    assert!(d.is_empty());
    assert_eq!(d.compared, 3600 - 20 * 16);
}

#[test]
fn a_mask_partly_off_the_frame_is_clipped() {
    let a = solid(10, 10, WHITE);
    let masks = vec![Bounds { x: -5, y: 8, width: 100, height: 100 }];
    assert_eq!(diff(&a, &a.clone(), &Options { masks, ..Options::default() }).unwrap().compared, 80);
}

fn observe() -> ObserveFrame {
    ObserveFrame::from_value(&serde_json::from_str(API36).unwrap()).unwrap()
}

fn screen(f: &ObserveFrame) -> (u32, u32) {
    let w = f.windows.iter().map(|w| w.bounds.x + w.bounds.width).max().unwrap();
    let h = f.windows.iter().map(|w| w.bounds.y + w.bounds.height).max().unwrap();
    (w as u32, h as u32)
}

/// A node with a box inside the screen and no child covering it entirely, from the first window
/// that has a root.
fn leaf(f: &ObserveFrame) -> &Node {
    f.windows
        .iter()
        .filter_map(|w| w.root.as_ref())
        .flat_map(|r| r.walk())
        .find(|n| n.children.is_empty() && n.bounds.is_some_and(|b| b.width > 4 && b.height > 4))
        .unwrap()
}

#[test]
fn a_region_is_named_by_the_deepest_node_containing_it() {
    let obs = observe();
    let (w, h) = screen(&obs);
    let target = leaf(&obs);
    let b = target.bounds.unwrap();
    let a = striped(w, h);
    let mut shot = a.clone();
    fill(&mut shot, (b.x + 1) as u32, (b.y + 1) as u32, 3, 3, [255, 0, 0, 255]);
    let mut d = diff(&a, &shot, &Options::default()).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert!(d.regions[0].node.is_none());
    name_regions(&mut d, &obs);
    let named = d.regions[0].node.as_ref().expect("named");
    // The leaf, not one of the ancestors that also contain the box.
    assert_eq!(named.id, target.id);
}

#[test]
fn a_region_outside_every_node_stays_unnamed() {
    let obs = observe();
    let mut d = PixelDiff {
        width: 1,
        height: 1,
        compared: 1,
        differing: 1,
        antialiased: 0,
        regions: vec![Region {
            x: 99_000,
            y: 99_000,
            width: 2,
            height: 2,
            pixels: 4,
            ssim: 0.0,
            shift: 0.0,
            class: Class::Content,
            node: None,
        }],
    };
    name_regions(&mut d, &obs);
    assert!(d.regions[0].node.is_none());
}

#[test]
fn masks_come_from_system_windows_and_masked_nodes() {
    let mut obs = observe();
    let system = obs.windows.iter().filter(|w| matches!(w.kind.as_str(), "system" | "status_bar")).count();
    let none = masks_from_frame(&obs, &[]);
    assert_eq!(none.len(), system);
    let named = obs.windows.iter_mut().filter_map(|w| w.root.as_mut()).flat_map(|r| [r]).next().unwrap();
    named.identifier = Some("clock".into());
    named.bounds = Some(Bounds { x: 1, y: 2, width: 3, height: 4 });
    let with = masks_from_frame(&obs, &["clock".to_owned()]);
    assert_eq!(with.len(), system + 1);
    assert!(with.contains(&Bounds { x: 1, y: 2, width: 3, height: 4 }));
}

/// Gray with a few units of tint on one block: chroma stays far under `NOISE_SHIFT`, so only SSIM
/// can call it content, and its luminance term must not mistake a near-zero chroma for structure.
#[test]
fn a_faint_tint_on_a_gray_surface_is_noise() {
    let a = solid(40, 40, [128, 128, 128, 255]);
    let mut b = a.clone();
    fill(&mut b, 10, 10, 20, 20, [134, 128, 128, 255]);
    let d = diff(&a, &b, &Options { threshold: 0.01, ..Options::default() }).unwrap();
    assert_eq!(d.regions.len(), 1);
    let r = &d.regions[0];
    assert!(r.shift < NOISE_SHIFT, "shift {}", r.shift);
    assert!(r.ssim >= DEFAULT_CONTENT_SSIM, "ssim {}", r.ssim);
    assert_eq!(r.class, Class::Noise);
}

/// Neighboring behavior: a tint past the shift gate on the same gray is still content.
#[test]
fn a_strong_tint_on_a_gray_surface_is_still_content() {
    let a = solid(40, 40, [128, 128, 128, 255]);
    let mut b = a.clone();
    fill(&mut b, 10, 10, 20, 20, [200, 128, 128, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.content().count(), 1);
}

/// A masked pixel inside a region's context scores as identical on both sides.
#[test]
fn a_mask_inside_a_regions_context_adds_no_difference() {
    let a = striped(40, 40);
    let mut b = a.clone();
    fill(&mut b, 5, 5, 4, 4, [200, 0, 0, 255]);
    fill(&mut b, 20, 20, 4, 4, [200, 0, 0, 255]);
    let masks = vec![Bounds { x: 20, y: 20, width: 4, height: 4 }];
    let d = diff(&a, &b, &Options { masks, ..Options::default() }).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert_eq!((d.regions[0].x, d.regions[0].y), (5, 5));
}

/// Pin: identical frames, and a content rectangle, score as before the chroma offset.
#[test]
fn identical_regions_score_one_and_a_rectangle_keeps_its_score_shape() {
    let a = striped(40, 40);
    let mut b = a.clone();
    fill(&mut b, 10, 10, 10, 10, [200, 30, 30, 255]);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert!(d.regions[0].ssim < DEFAULT_CONTENT_SSIM);
    assert!(d.regions[0].shift > NOISE_SHIFT);
}

/// HSV to an opaque RGBA color (h in degrees).
fn hsv(h: f64, s: f64, v: f64) -> [u8; 4] {
    let (c, hp) = (v * s, h / 60.0);
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = match hp as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = v - c;
    [r, g, b].map(|n| ((n + m) * 255.0).round() as u8).into_iter().chain([255]).collect::<Vec<_>>().try_into().unwrap()
}

/// Every chroma, not just gray: a faint tint on a surface of any color is noise, and text on it is
/// content. A plane value near 0 in SSIM (I runs to about -152 at cyan) would flip the first.
#[test]
fn a_faint_tint_is_noise_and_text_is_content_on_surfaces_of_every_color() {
    let mut bases = vec![
        [0, 255, 255, 255],
        [0, 229, 255, 255],
        [3, 169, 244, 255],
        [0, 200, 230, 255],
        [255, 0, 0, 255],
        [0, 255, 0, 255],
        [0, 0, 255, 255],
        [255, 255, 0, 255],
        [255, 0, 255, 255],
        [128, 128, 128, 255],
    ];
    for h in (0..360).step_by(15) {
        for s in [0.25, 0.6, 1.0] {
            for v in [0.3, 0.65, 1.0] {
                bases.push(hsv(f64::from(h), s, v));
            }
        }
    }
    for base in bases {
        let a = solid(40, 40, base);
        let mut tint = a.clone();
        let r = if base[0] <= 249 { base[0] + 6 } else { base[0] - 6 };
        fill(&mut tint, 10, 10, 20, 20, [r, base[1], base[2], 255]);
        let d = diff(&a, &tint, &Options { threshold: 0.01, ..Options::default() }).unwrap();
        assert_eq!(d.regions.len(), 1, "{base:?}");
        let r = &d.regions[0];
        assert!(r.shift < NOISE_SHIFT, "{base:?} shift {}", r.shift);
        assert_eq!(r.class, Class::Noise, "{base:?} ssim {}", r.ssim);

        let ink = if 0.299 * f64::from(base[0]) + 0.587 * f64::from(base[1]) + 0.114 * f64::from(base[2]) < 128.0 { WHITE } else { BLACK };
        let mut text = a.clone();
        for y in (10..30).step_by(4) {
            fill(&mut text, 10, y, 20, 2, ink);
        }
        let d = diff(&a, &text, &Options::default()).unwrap();
        assert_eq!(d.content().count(), 1, "{base:?}");
    }
}

/// A tint of `step` levels on `channel` of a black block of a black surface (dark mode).
fn black_tint(step: u8, channel: usize) -> (Frame, Frame) {
    let a = solid(40, 40, BLACK);
    let mut b = a.clone();
    let mut c = BLACK;
    c[channel] = step;
    fill(&mut b, 10, 10, 20, 20, c);
    (a, b)
}

/// Light text-like stripes of `level` gray on black: structure, so content.
fn text_on_black(level: u8) -> (Frame, Frame) {
    let a = solid(40, 40, BLACK);
    let mut b = a.clone();
    for y in (10..30).step_by(4) {
        fill(&mut b, 10, y, 20, 2, [level, level, level, 255]);
    }
    (a, b)
}

/// Black has a mean of 0, where SSIM's luminance term is C1 / (mean^2 + C1): a tint of a few levels
/// must not read as structure. Sweeps each channel's steps up to two just-noticeable differences
/// (CIEDE2000), at a threshold low enough that the tint is a differing pixel.
#[test]
fn a_faint_tint_on_black_is_noise() {
    for channel in 0..3 {
        for step in 1..=11u8 {
            let (a, b) = black_tint(step, channel);
            let d = diff(&a, &b, &Options { threshold: 0.0, ..Options::default() }).unwrap();
            assert_eq!(d.regions.len(), 1, "channel {channel} step {step}");
            let r = &d.regions[0];
            let mut rgb = [0.0; 3];
            rgb[channel] = f64::from(step);
            if delta_e::between([0.0; 3], rgb) <= 2.0 * DEFAULT_DELTA_E {
                assert_eq!(r.class, Class::Noise, "channel {channel} step {step}: ssim {} shift {}", r.ssim, r.shift);
            }
        }
    }
}

/// The same sweep under CIEDE2000: a tint of up to two just-noticeable differences on black is noise.
#[test]
fn a_just_noticeable_tint_on_black_is_noise_by_delta_e() {
    let opts = Options { metric: Metric::DeltaE, ..Options::default() };
    let mut seen = 0;
    for step in 1..=12u8 {
        let (a, b) = black_tint(step, 1);
        let d = diff(&a, &b, &opts).unwrap();
        if d.regions.is_empty() {
            continue;
        }
        seen += 1;
        let de = delta_e::between([0.0; 3], [0.0, f64::from(step), 0.0]);
        if de < DEFAULT_DELTA_E * DELTA_E_CONTENT_FACTOR {
            assert_eq!(d.content().count(), 0, "step {step} (delta E {de}) {d:?}");
        }
    }
    assert!(seen > 0);
}

/// Brightness alone: a flat gray tint on black has no chroma, so only the Y plane's luminance term
/// scores it, and it must not read as structure.
#[test]
fn a_few_levels_of_brightness_over_black_keep_the_ssim_score_high() {
    for step in 1..=4u8 {
        let a = solid(40, 40, BLACK);
        let mut b = a.clone();
        fill(&mut b, 10, 10, 20, 20, [step, step, step, 255]);
        let d = diff(&a, &b, &Options { threshold: 0.0, ..Options::default() }).unwrap();
        assert_eq!(d.regions.len(), 1, "step {step}");
        assert!(d.regions[0].ssim >= DEFAULT_CONTENT_SSIM, "step {step}: ssim {}", d.regions[0].ssim);
    }
}

/// The just-noticeable cutoff is for near black only: a step of a few delta E on a bright or deeply
/// saturated surface is a different color.
#[test]
fn a_small_color_step_on_a_bright_or_saturated_surface_is_still_a_change() {
    let pairs = [([0, 255, 255, 255], [0x77, 255, 255, 255]), ([0, 0, 0x99, 255], [0x33, 0, 0x99, 255])];
    for (from, to) in pairs {
        let (a, b) = (solid(30, 30, from), solid(30, 30, to));
        let (p, q) = (rgb(from), rgb(to));
        // Both are under two just-noticeable steps (3.98 and 3.23, against 4.6), so only being too
        // light to be near black keeps them changes: one side's lightness is above the cutoff.
        let de = delta_e::between(p, q);
        assert!(de < DEFAULT_DELTA_E * DELTA_E_CONTENT_FACTOR, "{from:?} to {to:?}: delta E {de}");
        assert!(delta_e::lab(p).l.max(delta_e::lab(q).l) > DARK_L, "{from:?} to {to:?} is near black");
        for metric in [Metric::Pixel, Metric::Ssim, Metric::DeltaE] {
            let d = diff(&a, &b, &Options { metric, threshold: 0.0, ..Options::default() }).unwrap();
            assert_eq!(d.regions.len(), 1, "{from:?} to {to:?} {metric:?}");
            if metric != Metric::Ssim {
                assert_eq!(d.content().count(), 1, "{from:?} to {to:?} {metric:?}: {d:?}");
            }
        }
    }
}

/// Neighboring behavior: real content on black (text of any visible gray, a colored icon) is content.
#[test]
fn real_content_on_black_is_content() {
    for level in [40u8, 64, 96, 128, 192, 255] {
        let (a, b) = text_on_black(level);
        for opts in [
            Options::default(),
            Options { metric: Metric::Ssim, ..Options::default() },
            Options { metric: Metric::DeltaE, ..Options::default() },
        ] {
            let d = diff(&a, &b, &opts).unwrap();
            assert_eq!(d.content().count(), 1, "level {level} {:?}", opts.metric);
        }
    }
    for color in [[200, 30, 30, 255], [30, 200, 30, 255], [30, 30, 200, 255]] {
        let a = solid(40, 40, BLACK);
        let mut b = a.clone();
        fill(&mut b, 10, 10, 12, 12, color);
        assert_eq!(diff(&a, &b, &Options::default()).unwrap().content().count(), 1, "{color:?}");
    }
}

#[test]
fn mismatch_is_the_share_of_compared_pixels_that_differ() {
    let a = solid(10, 10, WHITE);
    assert_eq!(diff(&a, &a.clone(), &Options::default()).unwrap().mismatch(), 0.0, "identical frames score 0");
    let mut b = a.clone();
    fill(&mut b, 0, 0, 5, 2, BLACK);
    let d = diff(&a, &b, &Options::default()).unwrap();
    assert_eq!(d.differing + d.antialiased, 10);
    assert!((d.mismatch() - d.differing as f64 / 100.0).abs() < 1e-12, "differing over compared: {}", d.mismatch());
    let all = diff(&a, &solid(10, 10, BLACK), &Options::default()).unwrap();
    assert_eq!(all.mismatch(), 1.0, "every pixel differs");
}

#[test]
fn mismatch_leaves_masked_pixels_out_and_is_zero_with_nothing_compared() {
    let a = solid(10, 10, WHITE);
    let mut b = a.clone();
    fill(&mut b, 0, 0, 10, 5, BLACK);
    let masks = vec![Bounds { x: 0, y: 5, width: 10, height: 5 }];
    let d = diff(&a, &b, &Options { masks, ..Options::default() }).unwrap();
    assert_eq!(d.compared, 50);
    assert_eq!(d.mismatch(), d.differing as f64 / 50.0, "the masked half isn't in the denominator");
    let none = PixelDiff { width: 0, height: 0, compared: 0, differing: 0, antialiased: 0, regions: Vec::new() };
    assert_eq!(none.mismatch(), 0.0);
}

fn delta_e_opts() -> Options {
    Options { metric: Metric::DeltaE, ..Options::default() }
}

#[test]
fn delta_e_scores_identical_images_one() {
    let a = striped(40, 40);
    let d = diff(&a, &a.clone(), &delta_e_opts()).unwrap();
    assert!(d.is_empty());
    assert_eq!(d.score(), 1.0);
    assert_eq!((d.compared, d.differing), (1600, 0));
}

#[test]
fn delta_e_catches_a_pure_hue_change_that_pixel_misses() {
    // A gray panel turned a warm gray of the same brightness: under the YIQ threshold, a clear
    // difference in CIELAB.
    let a = solid(30, 30, [120, 120, 120, 255]);
    let b = solid(30, 30, [150, 105, 120, 255]);
    let pixel = diff(&a, &b, &Options::default()).unwrap();
    assert!(pixel.is_empty(), "{pixel:?}");
    assert_eq!(pixel.score(), 1.0);
    let de = diff(&a, &b, &delta_e_opts()).unwrap();
    assert_eq!(de.differing, 900);
    assert_eq!(de.score(), 0.0);
    assert_eq!(de.content().count(), 1);
}

#[test]
fn delta_e_forgives_a_difference_under_one_just_noticeable_step() {
    let a = solid(20, 20, [100, 100, 100, 255]);
    let b = solid(20, 20, [101, 100, 100, 255]);
    assert!(diff(&a, &b, &delta_e_opts()).unwrap().is_empty());
    let strict = Options { delta_e: 0.0, ..delta_e_opts() };
    assert!(!diff(&a, &b, &strict).unwrap().is_empty());
}

#[test]
fn delta_e_keeps_anti_aliased_font_shifts_as_noise() {
    // The edge of the anti-aliasing test: a glyph's gray step drawn a shade lighter on some rows.
    let (w, h) = (24u32, 24u32);
    let mut a = solid(w, h, WHITE);
    let mut b = solid(w, h, WHITE);
    for y in 0..h {
        fill(&mut a, 0, y, 8 + y / 3, 1, BLACK);
        fill(&mut b, 0, y, 8 + y / 3, 1, BLACK);
        fill(&mut a, 8 + y / 3, y, 1, 1, [128, 128, 128, 255]);
        if y % 3 == 0 {
            fill(&mut b, 8 + y / 3, y, 1, 1, [150, 150, 150, 255]);
        }
    }
    let d = diff(&a, &b, &delta_e_opts()).unwrap();
    assert!(d.antialiased > 0, "{d:?}");
    assert_eq!(d.differing, 0);
    assert_eq!(d.score(), 1.0);
    assert!(d.is_empty());
}

#[test]
fn delta_e_uses_masks_like_the_pixel_metric() {
    let a = solid(30, 30, [120, 120, 120, 255]);
    let b = solid(30, 30, [150, 105, 120, 255]);
    let masks = vec![Bounds { x: 0, y: 0, width: 30, height: 30 }];
    let d = diff(&a, &b, &Options { masks, ..delta_e_opts() }).unwrap();
    assert_eq!((d.compared, d.differing), (0, 0));
}

#[test]
fn the_ssim_metric_judges_a_region_by_structure_alone() {
    // A flat tint over the whole of a surface: a large mean shift, no structure change.
    let a = solid(30, 30, [120, 120, 120, 255]);
    let b = solid(30, 30, [150, 105, 120, 255]);
    let pixel = Options { threshold: 0.0, ..Options::default() };
    assert_eq!(diff(&a, &b, &pixel).unwrap().content().count(), 1);
    let ssim = Options { metric: Metric::Ssim, ..pixel };
    let d = diff(&a, &b, &ssim).unwrap();
    assert_eq!(d.regions.len(), 1);
    assert_eq!(d.content().count(), 0, "{d:?}");
}

#[test]
fn the_metric_names_parse_from_json() {
    for (name, want) in [("pixel", Metric::Pixel), ("ssim", Metric::Ssim), ("delta_e", Metric::DeltaE)] {
        assert_eq!(serde_json::from_str::<Metric>(&format!("\"{name}\"")).unwrap(), want);
    }
    assert!(serde_json::from_str::<Metric>("\"lab\"").is_err());
    assert_eq!(Metric::default(), Metric::Pixel);
}

fn rgb(c: [u8; 4]) -> [f64; 3] {
    [f64::from(c[0]), f64::from(c[1]), f64::from(c[2])]
}

/// The iOS dark surface (#1C1C1E, L* 10.3) is just above black, and the dark-mode surfaces a tint
/// is noise on are the two a capture shows most: pure black and that gray.
const DARK_SURFACES: [[u8; 4]; 2] = [BLACK, [0x1c, 0x1c, 0x1e, 255]];

/// A faint tint is noise on every dark-mode surface, in every metric, in each channel (3 lifts all
/// three, a gray step of the surface): up to two just-noticeable steps on black (the brightest,
/// green +8, is L* 1.6) and up to one on #1C1C1E, which is above black's own cutoff (green +2, ΔE 2.4,
/// is L* 11.1; the gray +7 lift, ΔE 2.2, L* 14.0).
#[test]
fn a_faint_tint_on_a_dark_mode_surface_is_noise() {
    for (surface, steps) in [(DARK_SURFACES[0], 2.0), (DARK_SURFACES[1], 1.0)] {
        for channel in 0..4 {
            for step in 1..=16u8 {
                let a = solid(40, 40, surface);
                let mut b = a.clone();
                let mut c = surface;
                for (k, v) in c.iter_mut().enumerate().take(3) {
                    if channel == 3 || k == channel {
                        *v += step;
                    }
                }
                // Stripes, so the tint has edges: structure for SSIM, which is what the cutoff forgives.
                for y in (10..30).step_by(4) {
                    fill(&mut b, 10, y, 20, 2, c);
                }
                let de = delta_e::between(rgb(surface), rgb(c));
                if de > steps * DEFAULT_DELTA_E {
                    continue;
                }
                for metric in [Metric::Pixel, Metric::Ssim, Metric::DeltaE] {
                    let opts = Options { metric, threshold: 0.0, ..Options::default() };
                    let d = diff(&a, &b, &opts).unwrap();
                    assert_eq!(d.content().count(), 0, "{surface:?} channel {channel} step {step} {metric:?} (delta E {de}): {d:?}");
                }
            }
        }
    }
}

/// Android's dark surfaces: Material 2's #121212 and its elevation overlays, and Material 3's
/// surface and surface-container tones. A card or sheet that appears on one is a step of 2.7 to 4.1
/// delta E, under two just-noticeable steps and still a change, so a card going from #121212 to
/// #1E1E1E (3.58) or #141218 to #211F26 (4.07) must be content.
#[test]
fn a_card_appearing_on_an_android_dark_surface_is_content() {
    let pairs: [(u32, u32); 9] = [
        (0x121212, 0x1E1E1E),
        (0x141218, 0x211F26),
        (0x141218, 0x1D1B20),
        (0x1D1B20, 0x2B2930),
        (0x211F26, 0x2B2930),
        (0x2B2930, 0x36343B),
        (0x0F0D13, 0x1D1B20),
        (0x1E1E1E, 0x272727),
        (0x121212, 0x222222),
    ];
    let color = |h: u32| [(h >> 16) as u8, (h >> 8) as u8, h as u8, 255];
    for (from, to) in pairs {
        let de = delta_e::between(rgb(color(from)), rgb(color(to)));
        assert!(de > DEFAULT_DELTA_E, "{from:06X}->{to:06X} is delta E {de}, a step under one just-noticeable difference");
        let a = solid(40, 40, color(from));
        let mut b = a.clone();
        fill(&mut b, 8, 8, 24, 24, color(to));
        for metric in [Metric::Pixel, Metric::Ssim, Metric::DeltaE] {
            let d = diff(&a, &b, &Options { metric, threshold: 0.0, ..Options::default() }).unwrap();
            assert_eq!(d.content().count(), 1, "{from:06X}->{to:06X} (delta E {de:.2}) {metric:?}: {d:?}");
        }
    }
}

/// Neighboring behavior: gray and white text on a dark-mode surface, and a brighter step of the
/// surface (#2C2C2E, an elevated card, delta E 5.04 from #1C1C1E), stay content.
#[test]
fn text_and_real_changes_on_a_dark_mode_surface_are_content() {
    for surface in DARK_SURFACES {
        for level in [[0x8e, 0x8e, 0x93, 255], [255, 255, 255, 255], [0x3a, 0x3a, 0x3c, 255]] {
            let a = solid(40, 40, surface);
            let mut b = a.clone();
            for y in (10..30).step_by(4) {
                fill(&mut b, 10, y, 20, 2, level);
            }
            for metric in [Metric::Pixel, Metric::Ssim, Metric::DeltaE] {
                let d = diff(&a, &b, &Options { metric, ..Options::default() }).unwrap();
                assert_eq!(d.content().count(), 1, "{surface:?} text {level:?} {metric:?}");
            }
        }
    }
    let a = solid(40, 40, DARK_SURFACES[1]);
    let mut b = a.clone();
    fill(&mut b, 10, 10, 20, 20, [0x2c, 0x2c, 0x2e, 255]);
    for metric in [Metric::Pixel, Metric::DeltaE] {
        let d = diff(&a, &b, &Options { metric, threshold: 0.0, ..Options::default() }).unwrap();
        assert_eq!(d.content().count(), 1, "{metric:?}");
    }
}

/// The cheap pre-check may only skip the color math for a pixel that is not near black: over a
/// grid of the whole RGB cube, no pixel it calls far from black is within the cutoff.
#[test]
fn the_luma_precheck_never_rules_out_a_near_black_pixel() {
    for r in (0..=255u16).step_by(5) {
        for g in (0..=255u16).step_by(5) {
            for b in (0..=255u16).step_by(5) {
                let c = [f64::from(r), f64::from(g), f64::from(b)];
                if far_from_black(c) {
                    assert!(delta_e::lab(c).l > DARK_L, "{c:?} is L* {}", delta_e::lab(c).l);
                }
            }
        }
    }
    assert!(!far_from_black([28.0, 28.0, 30.0]) && far_from_black([142.0, 142.0, 147.0]));
}

/// Wall time of a full-screen compare (1290x2796, an iPhone Pro Max capture) for four kinds of
/// change, the median of 7 runs of each: `cargo test -p simee-core --release --lib diff::pixels::tests::bench_full_screen -- --ignored --nocapture`.
/// The work it times is the per-pixel color-difference math of the near-black cutoff.
#[test]
#[ignore = "a timing, not a check: run it by hand with --release"]
fn bench_full_screen_compare() {
    let (w, h) = (1290u32, 2796u32);
    let base = solid(w, h, DARK_SURFACES[1]);
    // Content: a light status bar, a card and text-like stripes.
    let mut content = base.clone();
    fill(&mut content, 0, 0, w, 120, [0x2c, 0x2c, 0x2e, 255]);
    for y in (300..2400).step_by(40) {
        fill(&mut content, 60, y, 1000, 14, [0x8e, 0x8e, 0x93, 255]);
    }
    // Noise: a faint gray lift over the whole screen.
    let noise = solid(w, h, [0x20, 0x20, 0x22, 255]);
    // Fully different: every pixel differs.
    let all = solid(w, h, [255, 255, 255, 255]);
    // A toggle or a clock: nearly every row is the same.
    let mut small = base.clone();
    fill(&mut small, 400, 1200, 300, 60, [0x8e, 0x8e, 0x93, 255]);
    for (name, other) in [("a small block", &small), ("content", &content), ("faint tint everywhere", &noise), ("every pixel", &all)] {
        for metric in [Metric::Pixel, Metric::DeltaE] {
            let opts = Options { metric, ..Options::default() };
            let mut ms = Vec::new();
            for _ in 0..7 {
                let t = std::time::Instant::now();
                let d = diff(&base, other, &opts).unwrap();
                ms.push(t.elapsed().as_secs_f64() * 1000.0);
                std::hint::black_box(d);
            }
            ms.sort_by(f64::total_cmp);
            println!("BENCH {name:22} {metric:?}: median {:.1} ms (min {:.1}, max {:.1})", ms[3], ms[0], ms[6]);
        }
    }
}

/// The extra work of the near-black cutoff on its own, in one process so host noise cancels: for a
/// full-screen region of text-like stripes (every differing pixel hit), the median of 7 runs of
/// `mean_delta_e` with the whole color math (`need_mean`) and with the luma pre-check, against the
/// whole `Metric::Pixel` compare: `cargo test -p simee-core --release --lib bench_cutoff_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a timing, not a check: run it by hand with --release"]
fn bench_cutoff_cost() {
    let (w, h) = (1290usize, 2796usize);
    let a = solid(w as u32, h as u32, DARK_SURFACES[1]);
    let mut b = a.clone();
    for y in (300..2400).step_by(40) {
        fill(&mut b, 60, y as u32, 1000, 14, [0x8e, 0x8e, 0x93, 255]);
    }
    let hit: Vec<bool> = (0..w * h).map(|i| a.rgba[i * 4..i * 4 + 3] != b.rgba[i * 4..i * 4 + 3]).collect();
    let pixels = hit.iter().filter(|&&x| x).count() as u32;
    let g = Group { x0: 0, y0: 0, x1: w - 1, y1: h - 1, pixels };
    let median = |f: &dyn Fn()| {
        let mut ms = Vec::new();
        for _ in 0..7 {
            let t = std::time::Instant::now();
            f();
            ms.push(t.elapsed().as_secs_f64() * 1000.0);
        }
        ms.sort_by(f64::total_cmp);
        ms[3]
    };
    for round in 0..3 {
        let full = median(&|| {
            std::hint::black_box(mean_delta_e(&a.rgba, &b.rgba, &hit, w, &g, true));
        });
        let pre = median(&|| {
            std::hint::black_box(mean_delta_e(&a.rgba, &b.rgba, &hit, w, &g, false));
        });
        let whole = median(&|| {
            std::hint::black_box(diff(&a, &b, &Options::default()).unwrap());
        });
        println!(
            "BENCH2 round {round}: {pixels} hit pixels; full color math {full:.1} ms, luma pre-check {pre:.1} ms, whole Pixel compare {whole:.1} ms"
        );
    }
}
