//! A device's 3D scene as a client sees it (#156): `scene_describe`'s answer and `scene_render`'s
//! picture, from what the API gathers (the device's body, its saved finish, the scene's camera
//! and the device's turn, a slot size). Pure: the API reads the device and the stores, and this
//! decides the rest, through the same placement and camera the desktop draws with ([`super::frame`]).

use std::sync::Arc;

use serde_json::{Value, json};

use super::camera::{self, Camera};
use super::frame::{self, Placement, Shot, Subject};
use super::glasses::Glasses;
use super::pick::{Pick, Solid, Target};
use super::raster::{self, Look, Second};
use super::{CameraPose, Turn};
use crate::body::{self, Body, Detail, Display, Face, Finish, Mesh, Source, Surface};
use sim_core::frame::{Frame, Frame16};
use sim_core::rotation::Rotation;

/// The slot a client gets when it names no size: a laptop window's 3D stage.
pub const DEFAULT_SIZE: (u32, u32) = (1280, 800);

/// What a client asks about one device.
#[derive(Clone)]
pub struct Ask {
    pub body: Arc<Body>,
    /// The finish it is drawn in (`finish::resolve` of its saved choice).
    pub finish: Finish,
    pub pose: CameraPose,
    pub turn: Turn,
    /// The slot, pixels.
    pub size: (u32, u32),
    /// The live frame's size, upright, as `screen` reports it (a folded foldable's outer screen, a
    /// landscape frame): which screen it goes on and how the body rolls. None: the body's first
    /// front screen, upright.
    pub shown: Option<(u32, u32)>,
    /// The angle the hinge is drawn at, degrees; none for where the placement rests.
    pub hinge: Option<f32>,
    /// The turn as the renderer's angles partway through a change ([`super::Scene::at`]); none
    /// for `turn`'s own.
    pub angles: Option<camera::Turn>,
}

/// An [`Ask`] solved: the body's mesh, where the frame lies, and the camera for the slot.
pub struct Solved {
    pub mesh: Arc<Mesh>,
    pub placement: Placement,
    pub hinge: f32,
    /// The flat screen's rect in the slot (`[x, y, w, h]`): where face on at 1:1 puts the screen.
    pub flat: [f32; 4],
    pub shot: Shot,
    /// An open lens's draws across its pupil ([`Camera::solve_lens`]), what a picture averages;
    /// empty for a pinhole, which draws `shot` alone.
    pub lens: Vec<Shot>,
}

/// The size a client asked for: each side `raster::MIN_SIDE..=raster::MAX_SIDE`, the default's
/// where it names none.
pub fn size(width: Option<u64>, height: Option<u64>) -> Result<(u32, u32), String> {
    let side = |v: Option<u64>, default: u32, name: &str| -> Result<u32, String> {
        let v = v.unwrap_or(u64::from(default));
        if (u64::from(raster::MIN_SIDE)..=u64::from(raster::MAX_SIDE)).contains(&v) {
            Ok(v as u32)
        } else {
            Err(format!("`{name}` is {} to {} pixels, not {v}", raster::MIN_SIDE, raster::MAX_SIDE))
        }
    };
    Ok((side(width, DEFAULT_SIZE.0, "width")?, side(height, DEFAULT_SIZE.1, "height")?))
}

/// A hinge angle a client asked for, checked against the body: only a foldable has one, within its
/// range.
pub fn hinge(body: &Body, angle: Option<f64>) -> Result<Option<f32>, String> {
    let Some(a) = angle else { return Ok(None) };
    let Some(f) = &body.fold else { return Err(format!("`hinge` is for a foldable; {} doesn't fold", body.name)) };
    let (lo, hi) = f.hinge.range;
    if !a.is_finite() || a < f64::from(lo) || a > f64::from(hi) {
        return Err(format!("`hinge` for {} is {lo} to {hi} degrees, not {a}", body.name));
    }
    Ok(Some(a as f32))
}

/// The scene's camera pose as the camera (degrees to radians, the f-number to its inverse).
pub fn camera_of(p: CameraPose) -> Camera {
    Camera {
        yaw: p.yaw.to_radians(),
        pitch: p.pitch.to_radians(),
        zoom: p.zoom,
        pan: p.pan,
        one_to_one: p.one_to_one,
        lens_mm: p.lens_mm,
        focus: p.focus,
        aperture: p.f_number.map_or(0.0, |n| 1.0 / n),
    }
}

/// The scene's turn as the renderer's angles.
pub fn turn_of(t: Turn) -> camera::Turn {
    camera::Turn { flip: t.flip_angle_near(0.0), spin: t.spin_angle_near(0.0) }
}

/// Places, frames and solves `a`.
pub fn solve(a: &Ask) -> Result<Solved, String> {
    solve_with(a, camera_of(a.pose), a.angles.unwrap_or_else(|| turn_of(a.turn)))
}

/// [`solve`] with the camera and the turn given as the renderer takes them, mid-motion if need be
/// (`a.pose` and `a.turn` are what a still scene says): a frame of a recorded take.
pub fn solve_with(a: &Ask, camera: Camera, turn: camera::Turn) -> Result<Solved, String> {
    let b = &a.body;
    let shown = match a.shown {
        Some(s) => s,
        None => b.screens.iter().find(|s| s.face == Face::Front).or(b.screens.first()).map(|s| s.px).ok_or("the body has no screen")?,
    };
    let placement = frame::place(b, shown, Rotation::Deg0).ok_or_else(|| format!("{} has no screen to show a frame on", b.name))?;
    Ok(solve_placed(a, placement, a.hinge.unwrap_or(placement.hinge), shown, camera, turn))
}

/// [`solve_with`] for a body whose two screens each show a picture: `g` says which display is live
/// and the hinge's angle, and `a.shown` and `a.hinge` aren't read.
pub fn solve_glasses(a: &Ask, g: &Glasses, camera: Camera, turn: camera::Turn) -> Result<Solved, String> {
    let shown = g.shown(&a.body).ok_or_else(|| format!("{} has no {} screen", a.body.name, display_name(g.live.display)))?;
    Ok(solve_placed(a, g.live, g.hinge, shown, camera, turn))
}

fn solve_placed(a: &Ask, placement: Placement, hinge: f32, shown: (u32, u32), camera: Camera, turn: camera::Turn) -> Solved {
    let b = &a.body;
    let mesh = body::cached_mesh_at(b, Detail::High);
    let s = Subject { body: b, mesh: &mesh, placement, hinge };
    let size = (a.size.0 as f32, a.size.1 as f32);
    let aspect = shown.0 as f32 / shown.1.max(1) as f32;
    let flat = frame::stage(&s, size, aspect);
    let shot = frame::solve_staged(&s, &camera, turn, size, aspect);
    let lens = if shot.pupil_mm > 0.0 {
        camera::lens_samples(camera::LENS_SAMPLES)
            .into_iter()
            .map(|at| frame::solve_staged_lens(&s, &camera, turn, size, aspect, at))
            .collect()
    } else {
        Vec::new()
    };
    Solved { mesh, placement, hinge, flat, shot, lens }
}

pub fn display_name(d: Display) -> &'static str {
    match d {
        Display::Main => "main",
        Display::Inner => "inner",
        Display::Outer => "outer",
    }
}

pub fn face_name(f: Face) -> &'static str {
    match f {
        Face::Front => "front",
        Face::Back => "back",
    }
}

pub fn surface_name(s: Surface) -> &'static str {
    match s {
        Surface::Aluminum => "aluminum",
        Surface::Polished => "polished",
        Surface::Titanium => "titanium",
        Surface::Glass => "glass",
        Surface::MatteGlass => "matte_glass",
        Surface::Ceramic => "ceramic",
        Surface::Plastic => "plastic",
        Surface::Fabric => "fabric",
    }
}

/// A linear color as `#rrggbb`.
fn hex(c: [f32; 3]) -> String {
    let [r, g, b] = raster::to_srgb(c);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Rounded for a reader: a tenth of a millimeter or a pixel, a thousandth for a ratio.
fn r3(v: f32) -> f64 {
    (f64::from(v) * 1000.0).round() / 1000.0
}

/// `scene_describe`'s answer for `a`, solved as `s`: the body, its finish, the camera and turn,
/// where the frame lies, each screen on the body and the projection into the slot.
pub fn describe(a: &Ask, s: &Solved) -> Value {
    let b = &a.body;
    let (source, note) = match b.source {
        Source::Published(n) => ("published", n),
        Source::Generic(n) => ("generic", n),
    };
    let screens: Vec<Value> = b
        .screens
        .iter()
        .map(|sc| {
            json!({
                "display": display_name(sc.display),
                "face": face_name(sc.face),
                "px": [sc.px.0, sc.px.1],
                "ppi": r3(sc.ppi),
                "size_mm": sc.size().map(r3),
                // Left, right, bottom and top: body millimeters, y up, origin at the body's center.
                "rect_mm": sc.rect().map(r3),
                "center_mm": sc.center.map(r3),
                "diagonal_in": r3(sc.diagonal_inches()),
                "live": sc.display == s.placement.display,
            })
        })
        .collect();
    let shot = &s.shot;
    json!({
        "body": {
            "id": b.id,
            "name": b.name,
            "source": source,
            "note": note,
            "size_mm": b.size.map(r3),
            "foldable": b.fold.is_some(),
            "hinge_range": b.fold.as_ref().map(|f| [r3(f.hinge.range.0), r3(f.hinge.range.1)]),
        },
        "finish": {
            "frame": surface_name(a.finish.frame),
            "frame_color": hex(a.finish.frame_color),
            "back": surface_name(a.finish.back),
            "back_color": hex(a.finish.back_color),
        },
        "camera": a.pose.to_json(),
        "turn": {"flip": a.turn.flipped, "spin": a.turn.spin},
        "placement": {
            "display": display_name(s.placement.display),
            "face": face_name(s.placement.face),
            "quarters": s.placement.quarters,
            "hinge": r3(s.hinge),
        },
        "screens": screens,
        "slot": {"width": a.size.0, "height": a.size.1},
        "projection": {
            "fovy_deg": r3(camera_of(a.pose).fovy().to_degrees()),
            // Where the lens focuses, mm from the eye along the view, and its pupil's width (0, a
            // pinhole: all sharp).
            "focus_mm": r3(shot.focus_mm),
            "pupil_mm": r3(shot.pupil_mm),
            "eye_mm": shot.eye.map(r3),
            "target_mm": shot.framing.center.map(r3),
            "from_behind": shot.back,
            // Column-major, world millimeters to clip space with depth 0 to 1, full precision.
            "view_proj": shot.view_proj.iter().flatten().copied().collect::<Vec<f32>>(),
            // Where the flat view draws the screen, slot pixels: face on at 1:1 lands on it.
            "flat_screen": s.flat.map(r3),
            // The live screen's corners in the slot (top-left, top-right, bottom-right, bottom-left
            // as its picture reads), null when it faces away.
            "screen_corners": shot.screen.map(|c| c.map(|p| p.map(r3))),
        },
    })
}

/// `scene_render`'s picture of `a`, solved as `s`: the live screen showing `screen` (dark glass
/// without), on the stage's color or transparent. An open lens averages its draws across the
/// pupil: what lies off the focus plane blurs by its circle of confusion.
pub fn render(a: &Ask, s: &Solved, screen: Option<&Frame>, transparent: bool) -> Frame {
    render_with(a, s, screen, transparent, None)
}

/// [`render`] with `ss` samples a pixel along each axis (1 to `raster::MAX_SUPERSAMPLE`; none is
/// `raster::DEFAULT_SUPERSAMPLE`).
pub fn render_with(a: &Ask, s: &Solved, screen: Option<&Frame>, transparent: bool, ss: Option<u32>) -> Frame {
    let (look, shots) = look_of(a, s, screen, None, transparent);
    raster::render_with(&s.mesh, shots, a.size, &look, ss)
}

/// [`render_with`] at 16 bits per channel.
pub fn render_deep(a: &Ask, s: &Solved, screen: Option<&Frame>, transparent: bool, ss: Option<u32>) -> Frame16 {
    let (look, shots) = look_of(a, s, screen, None, transparent);
    raster::render_deep(&s.mesh, shots, a.size, &look, ss)
}

/// [`render_with`] of a body solved by [`solve_glasses`]: the live screen shows `live` and the other
/// one its last picture, `other`, as lit as `g` says; without a picture a screen is dark glass.
pub fn render_glasses(
    a: &Ask,
    s: &Solved,
    g: &Glasses,
    live: Option<&Frame>,
    other: Option<&Frame>,
    transparent: bool,
    ss: Option<u32>,
) -> Frame {
    let (look, shots) = look_of(a, s, live, second(g, other), transparent);
    raster::render_with(&s.mesh, shots, a.size, &look, ss)
}

/// [`render_glasses`] at 16 bits per channel.
pub fn render_glasses_deep(
    a: &Ask,
    s: &Solved,
    g: &Glasses,
    live: Option<&Frame>,
    other: Option<&Frame>,
    transparent: bool,
    ss: Option<u32>,
) -> Frame16 {
    let (look, shots) = look_of(a, s, live, second(g, other), transparent);
    raster::render_deep(&s.mesh, shots, a.size, &look, ss)
}

fn second<'a>(g: &Glasses, picture: Option<&'a Frame>) -> Option<Second<'a>> {
    let (o, picture) = g.other.zip(picture)?;
    Some(Second { display: o.display, quarters: o.quarters, light: o.light, picture })
}

fn look_of<'a>(a: &Ask, s: &'a Solved, screen: Option<&'a Frame>, other: Option<Second<'a>>, transparent: bool) -> (Look<'a>, &'a [Shot]) {
    let look = Look {
        finish: a.finish,
        live: s.placement.display,
        quarters: s.placement.quarters,
        screen,
        other,
        background: (!transparent).then_some(raster::STAGE),
    };
    (look, if s.lens.is_empty() { std::slice::from_ref(&s.shot) } else { &s.lens[..] })
}

/// Where slot point `at` (pixels from the slot's top-left) lands on `a`'s live screen, solved as
/// `s`: the upright frame's UV ((0, 0) its top-left, (1, 1) its bottom-right), cast through the
/// drawn mesh as the desktop's pointer is ([`super::pick`]). None off the screen, and on a screen
/// seen from behind, edge on or under another part of the body.
pub fn locate(a: &Ask, s: &Solved, at: [f32; 2]) -> Option<[f32; 2]> {
    let screen = a.body.screen(s.placement.display)?;
    let solid = Solid::new(Target::Device, s.mesh.clone(), s.shot.models, screen.display, screen.rect(), screen.face, s.placement.quarters);
    Pick::new(&s.shot.view_proj, (a.size.0 as f32, a.size.1 as f32), vec![solid])?.at(at).map(|hit| hit.uv)
}

/// Where the point `uv` of `a`'s upright frame is drawn in the slot, solved as `s`: the path
/// [`locate`] undoes. None when that point of the screen faces away from the eye.
pub fn project(a: &Ask, s: &Solved, uv: [f32; 2]) -> Option<[f32; 2]> {
    let b = &a.body;
    let screen = b.screen(s.placement.display)?;
    let [l, r, bottom, top] = screen.rect();
    // The frame's point on the face: undo the roll, then the mirror of a back face.
    let [u, v] = frame::frame_uv(uv, (4 - s.placement.quarters % 4) % 4);
    let u = if screen.face == Face::Front { u } else { 1.0 - u };
    let (x, y) = (l + u * (r - l), top - v * (top - bottom));
    let (z, normal) = if screen.face == Face::Front { (b.size[2] / 2.0, 1.0) } else { (-b.size[2] / 2.0, -1.0) };
    let model = &s.shot.models[b.panel_at([x, y])];
    let at = camera::apply(model, [x, y, z]);
    // Seen from the side the screen faces, or not at all.
    let facing = camera::turn(model, [0.0, 0.0, normal]);
    let to_eye: [f32; 3] = std::array::from_fn(|k| s.shot.eye[k] - at[k]);
    if facing.iter().zip(to_eye).map(|(n, e)| n * e).sum::<f32>() <= 0.0 {
        return None;
    }
    let [cx, cy, _] = camera::apply(&s.shot.view_proj, at);
    Some([(cx + 1.0) / 2.0 * a.size.0 as f32, (1.0 - cy) / 2.0 * a.size.1 as f32])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::View;

    fn ask(id: &str) -> Ask {
        let body = body::get(id).expect("a body");
        Ask {
            finish: body.finish,
            body,
            pose: CameraPose::default(),
            turn: Turn::default(),
            size: (640, 400),
            shown: None,
            hinge: None,
            angles: None,
        }
    }

    #[test]
    fn sizes_default_and_hold_their_limits() {
        assert_eq!(size(None, None), Ok(DEFAULT_SIZE));
        assert_eq!(size(Some(300), None), Ok((300, DEFAULT_SIZE.1)));
        assert!(size(Some(4), None).expect_err("too small").contains("`width` is 16 to 4096"));
        assert!(size(None, Some(99_999)).expect_err("too big").contains("`height`"));
    }

    #[test]
    fn a_hinge_is_for_a_foldable_within_its_range() {
        let phone = body::get("pixel_9").expect("a phone");
        assert_eq!(hinge(&phone, None), Ok(None));
        assert!(hinge(&phone, Some(90.0)).expect_err("no hinge").contains("doesn't fold"));
        let fold = body::all().iter().find(|b| b.fold.is_some()).expect("a foldable").clone();
        let (lo, hi) = fold.fold.as_ref().expect("fold").hinge.range;
        assert_eq!(hinge(&fold, Some(f64::from(lo))), Ok(Some(lo)));
        assert!(hinge(&fold, Some(f64::from(hi) + 1.0)).is_err());
        assert!(hinge(&fold, Some(f64::NAN)).is_err());
    }

    #[test]
    fn a_description_names_the_body_its_screen_and_where_it_lands() {
        let a = Ask { pose: CameraPose::preset(View::Face), ..ask("pixel_9") };
        let s = solve(&a).expect("solved");
        let d = describe(&a, &s);
        assert_eq!(d["body"]["id"], "pixel_9");
        assert_eq!(d["body"]["source"], "published");
        assert_eq!(d["placement"], json!({"display": "main", "face": "front", "quarters": 0, "hinge": 180.0}));
        assert_eq!(d["screens"][0]["live"], true);
        assert_eq!(d["projection"]["view_proj"].as_array().expect("matrix").len(), 16);
        assert_eq!(d["camera"]["one_to_one"], 1.0);
        // Face on at 1:1 the corners are the flat screen's.
        let flat = &d["projection"]["flat_screen"];
        let corners = &d["projection"]["screen_corners"];
        let (x, y) = (flat[0].as_f64().expect("x"), flat[1].as_f64().expect("y"));
        assert!((corners[0][0].as_f64().expect("x") - x).abs() < 0.5 && (corners[0][1].as_f64().expect("y") - y).abs() < 0.5, "{d}");
        assert!(d["finish"]["frame_color"].as_str().expect("hex").starts_with('#'));
    }

    #[test]
    fn a_turned_away_screen_has_no_corners() {
        let a = Ask { turn: Turn { flipped: true, spin: 0 }, pose: CameraPose::preset(View::Front), ..ask("pixel_9") };
        let d = describe(&a, &solve(&a).expect("solved"));
        assert_eq!(d["turn"], json!({"flip": true, "spin": 0}));
        assert!(d["projection"]["screen_corners"].is_null());
        assert_eq!(d["projection"]["from_behind"], false, "the camera looks at the front; the device turned over");
    }

    #[test]
    fn a_landscape_frame_rolls_the_body_a_quarter() {
        let a = Ask { shown: Some((2424, 1080)), ..ask("pixel_9") };
        let s = solve(&a).expect("solved");
        assert_eq!(s.placement.quarters, 3, "the panel's portrait size, turned: the body rolls with it");
    }

    #[test]
    fn a_render_is_the_slot_size_and_transparent_when_asked() {
        let a = Ask { size: (64, 48), ..ask("iPhone-17-Pro") };
        let s = solve(&a).expect("solved");
        let opaque = render(&a, &s, None, false);
        assert_eq!((opaque.width, opaque.height), (64, 48));
        assert!(opaque.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
        let clear = render(&a, &s, None, true);
        assert_eq!(clear.rgba[3], 0, "a corner is clear");
    }

    /// The upright frame's points a client might press: near each corner (inside its rounding,
    /// which isn't screen), the center, and points off any axis.
    const UVS: [[f32; 2]; 7] = [[0.15, 0.08], [0.85, 0.08], [0.85, 0.92], [0.15, 0.92], [0.5, 0.5], [0.3, 0.7], [0.9, 0.3]];

    /// Every point of `a`'s screen drawn and then located comes back within one device pixel.
    fn round_trips(a: &Ask, what: &str) {
        let s = solve(a).expect("solved");
        let px = a.body.screen(s.placement.display).expect("its screen").px;
        let pixel = 1.0 / px.0.max(px.1) as f32;
        for uv in UVS {
            let at = project(a, &s, uv).unwrap_or_else(|| panic!("{what}: {uv:?} is drawn"));
            let back = locate(a, &s, at).unwrap_or_else(|| panic!("{what}: {uv:?} drawn at {at:?} is on the screen"));
            assert!((back[0] - uv[0]).abs() <= pixel && (back[1] - uv[1]).abs() <= pixel, "{what}: {uv:?} came back as {back:?}");
        }
    }

    #[test]
    fn a_point_on_a_tilted_screen_lands_on_its_pixel() {
        for (yaw, pitch) in [(28.0, 14.0), (45.0, 30.0), (-50.0, -20.0), (60.0, 45.0)] {
            let a = Ask { pose: CameraPose { yaw, pitch, ..CameraPose::default() }, ..ask("iPhone-17-Pro") };
            round_trips(&a, &format!("iPhone at {yaw}/{pitch}"));
        }
        let zoomed = Ask { pose: CameraPose { zoom: 1.5, pan: [0.2, -0.1], ..CameraPose::default() }, ..ask("pixel_9") };
        round_trips(&zoomed, "zoomed and panned");
    }

    #[test]
    fn through_any_lens_open_or_not_a_point_lands_on_its_pixel() {
        for (lens_mm, f_number) in [(24.0, None), (135.0, Some(1.4)), (50.0, Some(8.0))] {
            let pose =
                CameraPose { yaw: 35.0, pitch: 15.0, lens_mm, f_number, focus: crate::scene::Focus::DEVICE, ..CameraPose::default() };
            let a = Ask { pose, ..ask("iPhone-17-Pro") };
            round_trips(&a, &format!("{lens_mm} mm at {f_number:?}"));
        }
    }

    #[test]
    fn a_description_reports_the_lens() {
        let pose = CameraPose { lens_mm: 85.0, f_number: Some(2.0), ..CameraPose::preset(View::Face) };
        let a = Ask { pose, ..ask("pixel_9") };
        let s = solve(&a).expect("solved");
        assert_eq!(s.lens.len(), camera::LENS_SAMPLES);
        let d = describe(&a, &s);
        assert_eq!(
            (d["camera"]["lens_mm"].clone(), d["camera"]["focus"].clone(), d["camera"]["f_number"].clone()),
            (json!(85.0), json!("screen"), json!(2.0))
        );
        let fovy = d["projection"]["fovy_deg"].as_f64().expect("fovy");
        assert!((fovy - 2.0 * (12.0f64 / 85.0).atan().to_degrees()).abs() < 1e-2, "{fovy}");
        assert!((d["projection"]["pupil_mm"].as_f64().expect("pupil") - 42.5).abs() < 1e-3);
        // Focused on the screen: its plane's distance from the eye.
        let eye = &d["projection"]["eye_mm"];
        let to_screen = (eye[2].as_f64().expect("z") - f64::from(a.body.size[2]) / 2.0).abs();
        assert!((d["projection"]["focus_mm"].as_f64().expect("focus") - to_screen).abs() < 1.0, "{d}");
        assert!(solve(&ask("pixel_9")).expect("solved").lens.is_empty(), "a pinhole draws once");
    }

    /// How sharp a picture is: the mean step between neighboring pixels.
    fn sharpness(f: &Frame) -> f64 {
        let at = |x: u32, y: u32, k: usize| f64::from(f.rgba[((y * f.width + x) * 4) as usize + k]);
        let mut sum = 0.0;
        for y in 0..f.height - 1 {
            for x in 0..f.width - 1 {
                sum += (0..3).map(|k| (at(x + 1, y, k) - at(x, y, k)).abs() + (at(x, y + 1, k) - at(x, y, k)).abs()).sum::<f64>();
            }
        }
        sum / f64::from(f.width * f.height)
    }

    #[test]
    fn an_open_lens_blurs_what_is_off_its_focus_and_keeps_what_is_on_it() {
        // A checkerboard on the screen: sharp edges everywhere it is in focus.
        let (w, h) = (64u32, 128u32);
        let rgba = (0..h)
            .flat_map(|y| (0..w).flat_map(move |x| if (x / 8 + y / 8) % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }))
            .collect();
        let board = Frame { width: w, height: h, rgba };
        let draw = |f_number: Option<f32>, focus: crate::scene::Focus| {
            let pose = CameraPose { lens_mm: 135.0, f_number, focus, ..CameraPose::preset(View::Face) };
            let a = Ask { pose, size: (120, 200), ..ask("pixel_9") };
            render(&a, &solve(&a).expect("solved"), Some(&board), false)
        };
        let pinhole = draw(None, crate::scene::Focus::SCREEN);
        let focused = draw(Some(1.4), crate::scene::Focus::SCREEN);
        let near = draw(Some(1.4), crate::scene::Focus::at_mm(100.0));
        let (p, f, n) = (sharpness(&pinhole), sharpness(&focused), sharpness(&near));
        assert!((f - p).abs() < 0.1 * p, "focused on the screen, it is as sharp as a pinhole: {f} vs {p}");
        assert!(n < 0.6 * p, "focused well in front of it, the screen blurs: {n} vs {p}");
        assert_eq!(draw(Some(1.4), crate::scene::Focus::at_mm(100.0)), near, "the same every time");
    }

    #[test]
    fn a_spun_or_landscape_body_lands_through_its_roll() {
        for spin in 0..4 {
            let a = Ask { turn: Turn { flipped: false, spin }, ..ask("pixel_9") };
            round_trips(&a, &format!("spun {spin}"));
        }
        round_trips(&Ask { shown: Some((2424, 1080)), ..ask("pixel_9") }, "landscape");
        // Spun a quarter, the frame's top-left is drawn where the upright one's bottom-left was.
        let upright = Ask { pose: CameraPose::preset(View::Face), ..ask("pixel_9") };
        let spun = Ask { turn: Turn { flipped: false, spin: 1 }, ..upright.clone() };
        let top_left = project(&spun, &solve(&spun).expect("solved"), [0.0, 0.0]).expect("drawn");
        let corners = solve(&spun).expect("solved").shot.screen.expect("faces the eye");
        assert!((top_left[0] - corners[0][0]).abs() < 1.0 && (top_left[1] - corners[0][1]).abs() < 1.0, "{top_left:?} vs {corners:?}");
    }

    #[test]
    fn both_panels_of_a_half_folded_foldable_land_on_their_pixels() {
        let fold = body::all()
            .iter()
            .find(|b| b.fold.is_some() && b.screens.iter().any(|s| s.display == Display::Inner))
            .expect("a book foldable");
        let inner = fold.screens.iter().find(|s| s.display == Display::Inner).expect("inner").px;
        for hinge in [180.0, 150.0, 120.0] {
            let a = Ask { shown: Some(inner), hinge: Some(hinge), pose: CameraPose::preset(View::Front), ..ask(&fold.id) };
            assert_eq!(solve(&a).expect("solved").placement.display, Display::Inner);
            round_trips(&a, &format!("{} at {hinge}", fold.id));
        }
    }

    #[test]
    fn a_point_off_the_screen_or_on_its_back_lands_nowhere() {
        let a = ask("pixel_9");
        let s = solve(&a).expect("solved");
        assert_eq!(locate(&a, &s, [2.0, 2.0]), None, "the slot's corner is the stage");
        let behind = Ask { pose: CameraPose::preset(View::Back), ..ask("pixel_9") };
        let s = solve(&behind).expect("solved");
        let center = [behind.size.0 as f32 / 2.0, behind.size.1 as f32 / 2.0];
        assert_eq!(locate(&behind, &s, center), None, "the body's back hides the screen");
        assert_eq!(project(&behind, &s, [0.5, 0.5]), None, "and nothing of it is drawn");
    }

    /// A point of `scene_render`'s picture locates to the frame's point drawn there: the picture
    /// shows a frame whose red is its u, green its v and blue 128, and every slot pixel well inside
    /// the drawn screen that shows it reads back as the UV `locate` gives it.
    #[test]
    fn a_rendered_point_locates_to_the_pixel_drawn_there() {
        let (w, h) = (256u32, 512u32);
        let rgba =
            (0..h).flat_map(|y| (0..w).flat_map(move |x| [(x * 255 / (w - 1)) as u8, (y * 255 / (h - 1)) as u8, 128, 255])).collect();
        let frame = Frame { width: w, height: h, rgba };
        let a = Ask { pose: CameraPose { yaw: 35.0, pitch: 20.0, ..CameraPose::default() }, size: (480, 360), ..ask("pixel_9") };
        let s = solve(&a).expect("solved");
        let picture = render(&a, &s, Some(&frame), false);
        let mut checked = 0;
        for y in (4..a.size.1 - 4).step_by(9) {
            for x in (4..a.size.0 - 4).step_by(9) {
                let at = [x as f32 + 0.5, y as f32 + 0.5];
                let Some(uv) = locate(&a, &s, at) else { continue };
                // Away from the screen's edge, where a pixel blends with the bezel.
                if [[-2.0, 0.0], [2.0, 0.0], [0.0, -2.0], [0.0, 2.0]].iter().any(|d| locate(&a, &s, [at[0] + d[0], at[1] + d[1]]).is_none())
                {
                    continue;
                }
                let i = ((y * a.size.0 + x) * 4) as usize;
                // The punch-hole camera is drawn over the screen (a press on it still reaches it).
                if picture.rgba[i + 2].abs_diff(128) > 2 {
                    continue;
                }
                let drawn = [f32::from(picture.rgba[i]) / 255.0, f32::from(picture.rgba[i + 1]) / 255.0];
                assert!(
                    (drawn[0] - uv[0]).abs() < 0.01 && (drawn[1] - uv[1]).abs() < 0.01,
                    "slot ({x}, {y}): drawn {drawn:?}, located {uv:?}"
                );
                checked += 1;
            }
        }
        assert!(checked > 200, "the screen covers the slot: {checked} points");
    }
}
