//! A device's 3D scene as a client sees it (#156): `scene_describe`'s answer and `scene_render`'s
//! picture, from what the API gathers (the device's body, its saved finish, the scene's camera
//! and the device's turn, a slot size). Pure: the API reads the device and the stores, and this
//! decides the rest, through the same placement and camera the desktop draws with ([`super::frame`]).

use std::sync::Arc;

use serde_json::{Value, json};

use super::camera::{self, Camera, FOVY};
use super::frame::{self, Placement, Shot, Subject};
use super::raster::{self, Look};
use super::{CameraPose, Turn};
use crate::body::{self, Body, Detail, Display, Face, Finish, Mesh, Source, Surface};
use crate::frame::Frame;
use crate::rotation::Rotation;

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
}

/// An [`Ask`] solved: the body's mesh, where the frame lies, and the camera for the slot.
pub struct Solved {
    pub mesh: Arc<Mesh>,
    pub placement: Placement,
    pub hinge: f32,
    /// The flat screen's rect in the slot (`[x, y, w, h]`): where face on at 1:1 puts the screen.
    pub flat: [f32; 4],
    pub shot: Shot,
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

/// The scene's camera pose as the camera (degrees to radians).
pub fn camera_of(p: CameraPose) -> Camera {
    Camera { yaw: p.yaw.to_radians(), pitch: p.pitch.to_radians(), zoom: p.zoom, pan: p.pan, one_to_one: p.one_to_one }
}

/// The scene's turn as the renderer's angles.
pub fn turn_of(t: Turn) -> camera::Turn {
    camera::Turn { flip: t.flip_angle_near(0.0), spin: t.spin_angle_near(0.0) }
}

/// Places, frames and solves `a`.
pub fn solve(a: &Ask) -> Result<Solved, String> {
    let b = &a.body;
    let shown = match a.shown {
        Some(s) => s,
        None => b.screens.iter().find(|s| s.face == Face::Front).or(b.screens.first()).map(|s| s.px).ok_or("the body has no screen")?,
    };
    let placement = frame::place(b, shown, Rotation::Deg0).ok_or_else(|| format!("{} has no screen to show a frame on", b.name))?;
    let mesh = body::cached_mesh_at(b, Detail::High);
    let hinge = a.hinge.unwrap_or(placement.hinge);
    let s = Subject { body: b, mesh: &mesh, placement, hinge };
    let size = (a.size.0 as f32, a.size.1 as f32);
    let aspect = shown.0 as f32 / shown.1.max(1) as f32;
    let flat = frame::stage(&s, size, aspect);
    let shot = frame::solve_staged(&s, &camera_of(a.pose), turn_of(a.turn), size, aspect);
    Ok(Solved { mesh: mesh.clone(), placement, hinge, flat, shot })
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
            "fovy_deg": r3(FOVY.to_degrees()),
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
/// without), on the stage's color or transparent.
pub fn render(a: &Ask, s: &Solved, screen: Option<&Frame>, transparent: bool) -> Frame {
    let look = Look {
        finish: a.finish,
        live: s.placement.display,
        quarters: s.placement.quarters,
        screen,
        background: (!transparent).then_some(raster::STAGE),
    };
    raster::render(&s.mesh, &s.shot, a.size, &look)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::View;

    fn ask(id: &str) -> Ask {
        let body = body::get(id).expect("a body");
        Ask { finish: body.finish, body, pose: CameraPose::default(), turn: Turn::default(), size: (640, 400), shown: None, hinge: None }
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
}
