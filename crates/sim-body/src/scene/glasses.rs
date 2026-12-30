//! A foldable's two glasses in the 3D scene, each with a picture of its own (#6295): the live
//! display's is the frame it shows now, the other's is the last it showed, or none (dark glass).
//!
//! The desktop's own view draws a device whose other screen is a copy it kept
//! ([`crate::screen_hold::Hold`]). A recording and a web player have both pictures at hand:
//! [`crate::screen_hold::Replay`] says which frame each glass shows, [`Held`] how a recording's
//! device-state track says the device was held, and [`Glasses::new`] places both pictures on the
//! body. The software renderer ([`super::describe::render_glasses`]) and the GPU pass draw from it.

use super::frame::{self, Placement};
use crate::body::{Body, Display};
use crate::hinge;

/// How a device was held at one time, as its device-state track says it. The track itself is
/// `sim_recording`'s, whose `DeviceStates::at` draws the angle between two rows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    /// The hinge's angle, degrees; none where the device doesn't say it.
    pub angle: Option<f64>,
    /// Whether the screen is on (locked counts as on, and so does a device that doesn't say).
    pub on: bool,
}

impl Default for Held {
    fn default() -> Self {
        Held { angle: None, on: true }
    }
}

impl Held {
    /// The angle to draw `body`'s hinge at, within its range: the script's where one moves it
    /// (`super::record::Pose::hinge`), else the track's. None for a body that doesn't fold, and
    /// where neither says: the hinge then rests as the live display has it.
    pub fn hinge(&self, body: &Body, script: Option<f32>) -> Option<f32> {
        let range = body.fold.as_ref()?.hinge.range;
        let angle = script.or(self.angle.map(|a| a as f32)).filter(|a| a.is_finite())?;
        Some(hinge::clamp(angle, range))
    }
}

/// The display that isn't live, and how its last picture lies on it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Other {
    pub display: Display,
    /// Its picture's own roll ([`Placement::quarters`]): the device may have turned since.
    pub quarters: u32,
    /// How lit it is, 0 (dark glass: off, faded, or with nothing shown yet) to 1.
    pub light: f32,
}

/// Both glasses of a body for one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Glasses {
    /// The live display, which the camera frames and the body is rolled for.
    pub live: Placement,
    /// The hinge's angle as drawn, degrees.
    pub hinge: f32,
    /// None for a body with one screen.
    pub other: Option<Other>,
}

impl Glasses {
    /// `body` with a frame of `size` live on `live`, and on its other display a last picture of
    /// `other`'s size (none: it has shown nothing). `hinge` is [`Held::hinge`]'s, and `on`
    /// [`Held::on`]: with the screen off the other glass is dark, and [`crate::screen_hold::Replay`]
    /// has no frame for the live one either. None when `body` has no such display.
    ///
    /// The other picture fades as the hinge reaches the end where its display is off
    /// ([`hinge::face_light`]); the live one never does.
    pub fn new(
        body: &Body,
        (live, size): (Display, (u32, u32)),
        other: Option<(u32, u32)>,
        hinge: Option<f32>,
        on: bool,
    ) -> Option<Glasses> {
        let live = frame::place_on(body, live, size)?;
        let hinge = hinge.unwrap_or(live.hinge);
        let second = body.screens.iter().find(|s| s.display != live.display);
        let other = second.zip(body.fold.as_ref()).map(|(screen, fold)| {
            let display = screen.display;
            let range = fold.hinge.range;
            let opened = hinge::opened(hinge::profile(&body.id), range);
            let placed = other.and_then(|size| frame::place_on(body, display, size));
            let light = if on && placed.is_some() { hinge::face_light(display, hinge, range, opened) } else { 0.0 };
            Other { display, quarters: placed.map_or(0, |p| p.quarters), light }
        });
        Some(Glasses { live, hinge, other })
    }

    /// The live frame's size as `body`'s screen has it, upright: the stage's shape, the same for
    /// every size the frame is scaled to.
    pub fn shown(&self, body: &Body) -> Option<(u32, u32)> {
        let (w, h) = body.screen(self.live.display)?.px;
        Some(if self.live.quarters % 2 == 1 { (h, w) } else { (w, h) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body;
    use crate::scene::camera::{Camera, Turn};
    use crate::scene::describe::{self, Ask};
    use crate::scene::{CameraPose, View};
    use sim_core::frame::Frame;

    const OUTER: [u8; 4] = [220, 30, 30, 255];
    const INNER: [u8; 4] = [30, 60, 220, 255];

    fn plain((width, height): (u32, u32), c: [u8; 4]) -> Frame {
        Frame { width, height, rgba: c.repeat((width * height) as usize) }
    }

    /// The two displays' frames as a recording has them: upright, scaled down.
    fn sizes(id: &str) -> [(u32, u32); 2] {
        match id {
            "iPhone-Duo" => [(328, 480), (480, 336)],
            _ => [(246, 480), (480, 400)],
        }
    }

    fn ask(id: &str, yaw: f32) -> Ask {
        let body = body::get(id).expect("a body");
        let pose = CameraPose { yaw, pitch: 8.0, ..CameraPose::preset(View::Front) };
        Ask { finish: body.finish, body, pose, turn: Default::default(), size: (240, 200), shown: None, hinge: None, angles: None }
    }

    /// How many pixels of `f` are clearly `c`.
    fn count(f: &Frame, c: [u8; 4]) -> usize {
        f.rgba.as_chunks::<4>().0.iter().filter(|p| (0..3).all(|k| p[k].abs_diff(c[k]) < 12)).count()
    }

    fn draw(a: &Ask, g: &Glasses, live: &Frame, other: Option<&Frame>) -> Frame {
        let s = describe::solve_glasses(a, g, describe::camera_of(a.pose), Turn::default()).expect("solved");
        describe::render_glasses(a, &s, g, Some(live), other, false, None)
    }

    /// Half open, each glass shows its own picture, whichever is live: seen from the cover's side
    /// the outer one's, from the other side the inner one's.
    #[test]
    fn half_open_each_glass_shows_its_own_picture() {
        for id in ["iPhone-Duo", "pixel_fold"] {
            let [outer, inner] = sizes(id);
            let (red, blue) = (plain(outer, OUTER), plain(inner, INNER));
            for live in [Display::Outer, Display::Inner] {
                let (first, second) = if live == Display::Outer { (&red, &blue) } else { (&blue, &red) };
                let size = |f: &Frame| (f.width, f.height);
                let sees = |yaw| {
                    let a = ask(id, yaw);
                    let g = Glasses::new(&a.body, (live, size(first)), Some(size(second)), Some(90.0), true).expect("two glasses");
                    assert_eq!(g.live.display, live);
                    let f = draw(&a, &g, first, Some(second));
                    (count(&f, OUTER), count(&f, INNER))
                };
                let (from_cover, from_inside) = (sees(-60.0), sees(50.0));
                assert!(from_cover.0 > 1500 && from_cover.0 > from_cover.1, "{id}, {live:?} live, the cover's side: {from_cover:?}");
                assert!(from_inside.1 > 1500 && from_inside.1 > from_inside.0, "{id}, {live:?} live, the inside: {from_inside:?}");
            }
        }
    }

    #[test]
    fn a_display_that_showed_nothing_and_a_screen_that_is_off_are_dark() {
        let [outer, inner] = sizes("pixel_fold");
        let (red, blue) = (plain(outer, OUTER), plain(inner, INNER));
        let a = ask("pixel_fold", -60.0);
        let live = (Display::Inner, inner);
        let nothing = Glasses::new(&a.body, live, None, Some(90.0), true).expect("placed");
        assert_eq!(nothing.other, Some(Other { display: Display::Outer, quarters: 0, light: 0.0 }));
        assert_eq!(count(&draw(&a, &nothing, &blue, None), OUTER), 0);
        let off = Glasses::new(&a.body, live, Some(outer), Some(90.0), false).expect("placed");
        assert_eq!(off.other.map(|o| o.light), Some(0.0));
        let dark = draw(&a, &off, &blue, Some(&red));
        assert_eq!(count(&dark, OUTER), 0, "off, its last picture is gone");
        assert_eq!(dark, draw(&a, &nothing, &blue, None), "and it is the same dark glass");
    }

    /// The other glass goes dark towards the end of the fold where its display is off; the live
    /// one stays lit at every angle.
    #[test]
    fn the_other_glass_fades_where_its_display_is_off() {
        let b = body::get("pixel_fold").expect("a body");
        let [outer, inner] = sizes("pixel_fold");
        let light = |live, hinge| {
            let (size, other) = if live == Display::Inner { (inner, outer) } else { (outer, inner) };
            Glasses::new(&b, (live, size), Some(other), Some(hinge), true).and_then(|g| g.other).expect("the other").light
        };
        assert_eq!([90.0, 180.0].map(|h| light(Display::Inner, h)), [1.0, 0.0], "the cover, open flat");
        assert_eq!([90.0, 0.0].map(|h| light(Display::Outer, h)), [1.0, 0.0], "the inner screen, shut");
        let part = light(Display::Outer, 13.5);
        assert!((part - 0.5).abs() < 1e-3, "half way through the fade: {part}");
    }

    /// The swap of the live display moves neither the camera nor the body: in a recording the body
    /// unfolds through it.
    #[test]
    fn a_swap_of_screens_moves_nothing() {
        for id in ["iPhone-Duo", "pixel_fold"] {
            let [outer, inner] = sizes(id);
            let a = ask(id, 28.0);
            let at = |live, size| {
                let g = Glasses::new(&a.body, (live, size), None, Some(85.0), true).expect("placed");
                describe::solve_glasses(&a, &g, Camera::default(), Turn::default()).expect("solved").shot
            };
            let (before, after) = (at(Display::Outer, outer), at(Display::Inner, inner));
            assert_eq!(before.models, after.models, "{id}");
            let apart = before.view_proj.iter().flatten().zip(after.view_proj.iter().flatten()).map(|(a, b)| (a - b).abs());
            assert!(apart.fold(0.0, f32::max) < 1e-4, "{id}: {:?} and {:?}", before.view_proj, after.view_proj);
        }
    }

    #[test]
    fn a_picture_lies_by_its_own_turn() {
        // The device was turned with the cover live, and is upright now.
        let b = body::get("iPhone-Duo").expect("a body");
        let [(w, h), inner] = sizes("iPhone-Duo");
        let g = Glasses::new(&b, (Display::Inner, inner), Some((h, w)), None, true).expect("placed");
        assert_eq!((g.live.quarters, g.other.map(|o| o.quarters)), (0, Some(3)));
        assert_eq!(g.hinge, 180.0, "no angle: as the inner screen rests");
        assert_eq!(g.shown(&b), Some((2853, 2007)));
    }

    #[test]
    fn a_script_moves_the_hinge_over_the_track_and_a_phone_has_none() {
        let fold = body::get("pixel_fold").expect("a body");
        let held = Held { angle: Some(85.3), on: true };
        assert_eq!(held.hinge(&fold, None), Some(85.3));
        assert_eq!(held.hinge(&fold, Some(120.0)), Some(120.0));
        assert_eq!(Held { angle: Some(400.0), on: true }.hinge(&fold, None), Some(180.0), "held to the hinge's range");
        assert_eq!(Held { angle: Some(f64::NAN), on: true }.hinge(&fold, None), None);
        assert_eq!(Held::default().hinge(&fold, None), None);
        let phone = body::get("pixel_9").expect("a body");
        assert_eq!(held.hinge(&phone, None), None);
        // One screen: one glass, as without any of this.
        let g = Glasses::new(&phone, (Display::Main, (1080, 2424)), Some((1080, 2424)), None, true).expect("placed");
        assert_eq!((g.other, g.hinge), (None, 180.0));
        assert_eq!(Glasses::new(&phone, (Display::Outer, (1080, 2424)), None, None, true), None);
    }
}
