use super::*;
use crate::frame::{Frame, decode_png, encode_png};

const W: u32 = 128;
const H: u32 = 96;
const BACKGROUND: [u8; 4] = [0x20, 0x28, 0x30, 0xff];

fn blank() -> Vec<u8> {
    BACKGROUND.repeat((W * H) as usize)
}

fn render(shapes: &[Shape]) -> Vec<u8> {
    let mut px = blank();
    draw(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, shapes, 1.0).expect("draws");
    px
}

fn shape(json: &str) -> Shape {
    serde_json::from_str(json).expect("shape parses")
}

/// Compares a render with `testdata/highlight/<name>.png`, allowing 2 levels per channel for
/// another host's `sin` and `cos`. `SIMEE_UPDATE_GOLDEN=1 cargo test -p simee-core highlight`
/// rewrites the files.
fn golden(name: &str, rgba: Vec<u8>) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("testdata/highlight/{name}.png"));
    let frame = Frame { width: W, height: H, rgba };
    if std::env::var_os("SIMEE_UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, encode_png(&frame).expect("encode")).expect("write golden");
        return;
    }
    let want = decode_png(&std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))).expect("decode");
    assert_eq!((want.width, want.height), (W, H), "{name}: size");
    let off = frame.rgba.iter().zip(&want.rgba).enumerate().find(|(_, (a, b))| a.abs_diff(**b) > 2);
    if let Some((i, (got, want))) = off {
        let p = i / 4;
        panic!("{name}: pixel ({}, {}) channel {} is {got}, golden has {want}", p as u32 % W, p as u32 / W, i % 4);
    }
}

fn pixel(px: &[u8], x: u32, y: u32) -> [u8; 4] {
    let i = ((y * W + x) * 4) as usize;
    [px[i], px[i + 1], px[i + 2], px[i + 3]]
}

#[test]
fn golden_rect() {
    golden("rect", render(&[shape(r#"{"type":"rect","bounds":{"x":20,"y":16,"width":88,"height":60}}"#)]));
}

#[test]
fn golden_circle() {
    golden(
        "circle",
        render(&[shape(r##"{"type":"circle","bounds":{"x":14,"y":12,"width":100,"height":72},"color":"#33cc66","stroke_width":5}"##)]),
    );
}

#[test]
fn golden_hand_drawn_circle() {
    golden(
        "hand_drawn_circle",
        render(&[shape(r#"{"type":"hand_drawn_circle","bounds":{"x":24,"y":18,"width":80,"height":60},"seed":7}"#)]),
    );
}

#[test]
fn golden_label() {
    golden(
        "label",
        render(&[
            shape(r##"{"type":"label","bounds":{"x":8,"y":8,"width":112,"height":20},"text":"Discover","color":"#ffd60a"}"##),
            shape(r#"{"type":"label","bounds":{"x":8,"y":40,"width":112,"height":40},"text":"Tap me"}"#),
        ]),
    );
}

#[test]
fn golden_scaled_and_translucent() {
    // Boxes from a 256x192 screenshot land at half size; a translucent rect lets the circle show.
    golden(
        "scaled",
        render(&[
            shape(
                r#"{"type":"hand_drawn_circle","bounds":{"x":40,"y":40,"width":176,"height":112,"sourceWidth":256,"sourceHeight":192},"seed":1}"#,
            ),
            shape(
                r##"{"type":"rect","bounds":{"x":64,"y":64,"width":128,"height":64,"source_width":256,"source_height":192},"color":"#0a84ff80","stroke_width":12}"##,
            ),
        ]),
    );
}

#[test]
fn colors_parse_and_print() {
    assert_eq!(Color::parse("#FF0000"), Ok(Color::RED));
    assert_eq!(Color::parse("0a84ff80"), Ok(Color([0x0a, 0x84, 0xff, 0x80])));
    assert_eq!(String::from(Color([1, 2, 3, 255])), "#010203");
    assert_eq!(String::from(Color([1, 2, 3, 4])), "#01020304");
    for bad in ["red", "#12345", "#1234567", "#gg0000", "", "#ééé"] {
        let err = Color::parse(bad).expect_err(bad);
        assert!(err.contains("#rrggbb"), "{err}");
    }
}

#[test]
fn shapes_round_trip_through_json() {
    let shapes = vec![
        Shape::Rect { bounds: Bounds::new(1, 2, 3, 4), color: Some(Color([1, 2, 3, 4])), stroke_width: Some(2.5) },
        Shape::Circle { bounds: Bounds::new(-5, 0, 10, 10), color: None, stroke_width: None },
        Shape::HandDrawnCircle {
            bounds: Bounds { source_width: Some(100), source_height: Some(200), ..Bounds::new(0, 0, 5, 5) },
            color: None,
            stroke_width: None,
            seed: 42,
        },
        Shape::Label { bounds: Bounds::new(0, 0, 50, 10), text: "hi".into(), color: Some(Color::RED) },
    ];
    let json = serde_json::to_string(&shapes).expect("serialize");
    assert!(json.contains(r#""type":"hand_drawn_circle""#) && json.contains(r#""source_width":100"#), "{json}");
    assert!(!json.contains("null"), "absent fields are left out: {json}");
    let back: Vec<Shape> = serde_json::from_str(&json).expect("parse");
    assert_eq!(back, shapes);
}

#[test]
fn json_refuses_unknown_types_and_fields() {
    let parse = |s: &str| serde_json::from_str::<Shape>(s).expect_err(s).to_string();
    assert!(parse(r#"{"type":"star","bounds":{"x":0,"y":0,"width":1,"height":1}}"#).contains("unknown variant"));
    assert!(parse(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":1,"height":1},"radius":3}"#).contains("unknown field"));
    assert!(parse(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":1,"height":1,"z":3}}"#).contains("unknown field"));
    assert!(parse(r#"{"type":"label","bounds":{"x":0,"y":0,"width":1,"height":1}}"#).contains("text"));
    assert!(parse(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":1,"height":1},"color":"blue"}"#).contains("#rrggbb"));
}

#[test]
fn check_names_what_is_wrong() {
    let err = |s: Shape| s.check().expect_err("must fail");
    assert!(err(shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":0,"height":5}}"#)).contains("positive width"));
    assert!(err(shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":5,"height":5,"source_width":10}}"#)).contains("go together"));
    assert!(
        err(shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":5,"height":5,"source_width":0,"source_height":10}}"#))
            .contains("from 1 to")
    );
    assert!(err(shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":5,"height":5},"stroke_width":0}"#)).contains("stroke_width"));
    assert!(err(shape(r#"{"type":"circle","bounds":{"x":0,"y":0,"width":5,"height":5},"stroke_width":65}"#)).contains("stroke_width"));
    assert!(err(shape(r#"{"type":"rect","bounds":{"x":0,"y":-70000,"width":5,"height":5}}"#)).contains("within"));
    assert!(err(shape(r#"{"type":"label","bounds":{"x":0,"y":0,"width":5,"height":5},"text":"  "}"#)).contains("needs text"));
    assert!(err(shape(r#"{"type":"label","bounds":{"x":0,"y":0,"width":5,"height":5},"text":"a\nb"}"#)).contains("one line"));
    let long = Shape::Label { bounds: Bounds::new(0, 0, 5, 5), text: "x".repeat(MAX_LABEL_CHARS + 1), color: None };
    assert!(err(long).contains("at most"));

    let good = shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":5,"height":5}}"#);
    let bad = shape(r#"{"type":"rect","bounds":{"x":0,"y":0,"width":5,"height":0}}"#);
    assert_eq!(check(&[good.clone(), good.clone()]), Ok(()));
    assert!(check(&[good.clone(), bad]).expect_err("bad").starts_with("shapes[1]: "));
    assert!(check(&vec![good; MAX_SHAPES + 1]).expect_err("too many").contains("at most 32"));
}

#[test]
fn bounds_scale_from_their_source() {
    let b = Bounds { source_width: Some(200), source_height: Some(100), ..Bounds::new(20, 10, 100, 50) };
    assert_eq!(b.on_frame(400, 300), [40.0, 30.0, 200.0, 150.0]);
    assert_eq!(Bounds::new(20, 10, 100, 50).on_frame(400, 300), [20.0, 10.0, 100.0, 50.0]);
}

#[test]
fn a_shape_draws_only_near_its_outline() {
    let px = render(&[shape(r#"{"type":"rect","bounds":{"x":20,"y":16,"width":88,"height":60}}"#)]);
    assert_eq!(pixel(&px, 20, 40), [255, 0, 0, 255], "on the left edge");
    assert_eq!(pixel(&px, 64, 48), BACKGROUND, "the middle is untouched");
    assert_eq!(pixel(&px, 2, 2), BACKGROUND, "far outside is untouched");
}

#[test]
fn hand_drawn_circles_follow_their_seed() {
    let one = |seed: u64| render(&[Shape::HandDrawnCircle { bounds: Bounds::new(24, 18, 80, 60), color: None, stroke_width: None, seed }]);
    assert_eq!(one(3), one(3));
    assert_ne!(one(3), one(4));
}

#[test]
fn hand_drawn_strokes_are_thicker_at_the_top_than_the_sides() {
    let px = render(&[Shape::HandDrawnCircle { bounds: Bounds::new(14, 8, 100, 80), color: None, stroke_width: None, seed: 0 }]);
    let red = |x: u32, y: u32| pixel(&px, x, y)[0] > 0x80;
    let side = (0..W / 2).filter(|&x| red(x, H / 2)).count();
    let top = (0..H / 2).filter(|&y| red(W / 2, y)).count();
    assert!(top > side + 4, "top {top}px, side {side}px");
}

#[test]
fn bgra_is_rgba_with_red_and_blue_swapped() {
    let shapes = [shape(r##"{"type":"circle","bounds":{"x":10,"y":10,"width":60,"height":40},"color":"#3366cc"}"##)];
    let rgba = render(&shapes);
    let mut bgra: Vec<u8> = blank().chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    draw(&mut Canvas { width: W, height: H, pixels: &mut bgra, order: Order::Bgra }, &shapes, 1.0).expect("draws");
    let swapped: Vec<u8> = bgra.chunks(4).flat_map(|p| [p[2], p[1], p[0], p[3]]).collect();
    assert_eq!(swapped, rgba);
}

#[test]
fn nothing_draws_at_zero_opacity_off_canvas_or_on_a_short_buffer_which_is_an_error() {
    let circle = shape(r#"{"type":"circle","bounds":{"x":10,"y":10,"width":60,"height":40}}"#);
    let mut px = blank();
    draw(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, std::slice::from_ref(&circle), 0.0).expect("draws");
    assert_eq!(px, blank());
    draw(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, std::slice::from_ref(&circle), f32::NAN).expect("draws");
    assert_eq!(px, blank());
    let far = shape(r#"{"type":"hand_drawn_circle","bounds":{"x":-5000,"y":9000,"width":60,"height":40}}"#);
    let label = shape(r#"{"type":"label","bounds":{"x":-500,"y":-500,"width":60,"height":40},"text":"x"}"#);
    assert_eq!(render(&[far, label]), blank());
    let mut short = vec![0u8; 16];
    let err = draw(&mut Canvas { width: W, height: H, pixels: &mut short, order: Order::Rgba }, &[circle], 1.0).expect_err("short");
    assert!(err.contains("needs 49152 bytes, not 16"), "{err}");
    assert_eq!(short, vec![0u8; 16]);
}

#[test]
fn invalid_shapes_are_skipped_when_drawing() {
    let bad = Shape::Rect { bounds: Bounds::new(10, 10, 50, 50), color: None, stroke_width: Some(f32::INFINITY) };
    assert_eq!(render(&[bad]), blank());
}

#[test]
fn half_opacity_blends_halfway() {
    let mut px = blank();
    let rect = shape(r##"{"type":"label","bounds":{"x":0,"y":0,"width":4,"height":4},"text":"."}"##);
    draw(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, &[rect], 0.5).expect("draws");
    // The label's fill at its corner, away from the glyph: halfway from the background to red.
    assert_eq!(pixel(&px, 0, 0), [0x90, 0x14, 0x18, 0xff]);
}

#[test]
fn an_oversized_canvas_is_an_error_not_a_wrapped_size() {
    assert_eq!(canvas_len(W, H), Ok((W * H * 4) as usize));
    assert_eq!(canvas_len(0, 5), Ok(0));
    let circle = shape(r#"{"type":"circle","bounds":{"x":10,"y":10,"width":60,"height":40}}"#);
    let mut px = blank();
    let mut empty: [u8; 0] = [];
    assert_eq!(
        draw(&mut Canvas { width: 0, height: H, pixels: &mut empty, order: Order::Rgba }, std::slice::from_ref(&circle), 1.0),
        Ok(())
    );
    // u32::MAX squared times 4 overflows a 64-bit usize too, so this runs the overflow path on every host.
    let err =
        draw(&mut Canvas { width: u32::MAX, height: u32::MAX, pixels: &mut px, order: Order::Rgba }, &[circle], 1.0).expect_err("overflow");
    assert!(err.contains("too large"), "{err}");
    assert_eq!(px, blank(), "nothing drawn");
    if usize::BITS == 32 {
        assert!(canvas_len(65_536, 16_384).is_err(), "4 GiB does not fit a 32-bit usize");
    }
}

#[test]
fn a_shape_crossing_the_canvas_edge_draws_its_visible_part() {
    let px = render(&[
        shape(r#"{"type":"rect","bounds":{"x":-40,"y":-30,"width":80,"height":60}}"#),
        shape(r#"{"type":"hand_drawn_circle","bounds":{"x":90,"y":60,"width":200,"height":200}}"#),
        shape(r#"{"type":"label","bounds":{"x":100,"y":-10,"width":60,"height":24},"text":"edge"}"#),
    ]);
    assert_eq!(pixel(&px, 40, 10), [255, 0, 0, 255], "the rect's right edge, inside the canvas");
    assert_eq!(pixel(&px, 10, 10), BACKGROUND, "inside the rect, away from its outline");
    assert_eq!(pixel(&px, 101, 0), [255, 0, 0, 255], "the label's fill left of its text, clipped at the top");
    assert!((0..W).any(|x| pixel(&px, x, H - 1) != BACKGROUND), "the circle's top arc reaches the bottom rows");
}

#[test]
fn drawing_on_a_scaled_device_frame_matches_drawing_the_scaled_shape() {
    // A 256x192 device shown in a 128x96 frame: device pixels halve, strokes too.
    let on_device = shape(r#"{"type":"rect","bounds":{"x":40,"y":32,"width":176,"height":120},"stroke_width":10}"#);
    let direct = shape(r#"{"type":"rect","bounds":{"x":20,"y":16,"width":88,"height":60},"stroke_width":5}"#);
    let mut a = blank();
    draw_on_device(
        &mut Canvas { width: W, height: H, pixels: &mut a, order: Order::Rgba },
        std::slice::from_ref(&on_device),
        1.0,
        (256, 192),
    )
    .expect("draws");
    assert_eq!(a, render(&[direct]));
    // At the device's own size, and for a shape that names its own source image, nothing changes.
    let mut b = blank();
    draw_on_device(&mut Canvas { width: W, height: H, pixels: &mut b, order: Order::Rgba }, std::slice::from_ref(&on_device), 1.0, (W, H))
        .expect("draws");
    assert_eq!(b, render(&[on_device]));
}

#[test]
fn a_stroked_line_covers_its_width_once_and_ends_round() {
    let red = Color([255, 0, 0, 255]);
    let mut px = blank();
    let mut line = |points: &[[f32; 2]], width| {
        stroke_line(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, points, width, red).expect("draws");
    };
    line(&[[f32::NAN, 1.0], [5.0, 5.0]], 4.0);
    line(&[[20.0, 40.0], [60.0, 40.0], [60.0, 70.0]], 6.0);
    assert_eq!([pixel(&px, 40, 40), pixel(&px, 60, 55), pixel(&px, 18, 40)], [[255, 0, 0, 255]; 3], "both legs and the cap");
    assert_eq!([pixel(&px, 40, 45), pixel(&px, 15, 40), pixel(&px, 2, 2)], [BACKGROUND; 3], "outside it");
    // Half a color over a joint is half, not more.
    let mut px = blank();
    let half = Color([255, 255, 255, 128]);
    let points = [[20.0, 40.0], [60.0, 40.0], [60.0, 70.0]];
    stroke_line(&mut Canvas { width: W, height: H, pixels: &mut px, order: Order::Rgba }, &points, 6.0, half).expect("draws");
    assert_eq!(pixel(&px, 60, 40), pixel(&px, 40, 40));
    let mut short = vec![0; 8];
    let canvas = &mut Canvas { width: W, height: H, pixels: &mut short, order: Order::Rgba };
    assert!(stroke_line(canvas, &points, 6.0, red).expect_err("short").contains("bytes"));
}
