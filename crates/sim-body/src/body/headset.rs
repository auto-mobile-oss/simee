//! XR bodies (visionOS, Android XR headsets and AI glasses).
//!
//! The form factor's module, as [`super::table`] asks of each: [`ENABLED`], [`rows`] and
//! [`generic`]. The chrome is the device itself with the live frame on its eye-side face (+z), not
//! a second virtual room: the frame already shows the room.
//!
//! A headset is a superellipse visor shell with a heavy bevel, a `Role::Trim` light seal that
//! shows as a lip around the eye-side face, a `Role::Lens` front glass on the outside (-z, what
//! the back view shows) and `Role::Strap` head straps running back toward -z. The frame is one
//! wide display whose density is chosen so it spans the eyepiece area, not the density simee
//! reports for it (a generic body too: [`SIZES_BY_DPI`] is false).
//!
//! The Vision Pro (every visionOS body) is drawn by [`super::vision`] instead: a curved glass
//! front in an aluminum frame, the Light Seal, the audio straps and the Solo Knit Band
//! ([`vision_pro`]).
//!
//! Glasses (the SDK's `ai_glasses_device`, [`ANDROID_GLASSES_SCREEN`]) are a front bar with two
//! `Role::Lens` lenses, `Role::Strap` temples toward -z, and the HUD as the screen in the right
//! lens (+x as the eye-side face is seen).

use super::table::{GENERIC, Spec};
use super::*;
use sim_core::form_factor::{ANDROID_GLASSES_SCREEN, is_glasses_tag};

/// Headsets and glasses have bodies ([`super::has_body`]).
pub(super) const ENABLED: bool = true;

/// A headset's frame spans the eyepiece area (a width and height it fits), and the glasses' HUD
/// fits the lens, whatever dpi simee reports for the screen.
#[cfg(test)]
pub(super) const SIZES_BY_DPI: bool = false;

/// The widest and tallest a frame is drawn on a headset's face, mm: the eyepiece area.
const EYEPIECE: [f32; 2] = [150.0, 112.0];
/// The width of the glasses' HUD on the lens, mm.
const HUD_SPAN: f32 = 32.0;

const VISION_PRO: &str = "Apple publishes the Vision Pro's display (23 million pixels, 3660x3200 per eye) and weight (600-650 g) but no outer size: the glass's width, height and curve, the frame, Light Seal, audio straps and Solo Knit Band are estimates from its product images, and the frame is drawn at a density that fits the glass above the nose";
const XR_HEADSET: &str = "no published dimensions for the SDK's xr_headset_device: width, height, depth, visor shape, seal and strap are estimates, and the frame is drawn at a density that spans the eyepiece area";
const GLASSES: &str = "no published dimensions for the SDK's ai_glasses_device: front bar, lenses and temples are estimates, and the HUD is drawn at a density that fits the right lens";

const fn corner(radius: f32, exponent: f32) -> Corner {
    Corner { radius, exponent }
}

fn block(role: Role, center: [f32; 3], size: [f32; 3], corner: Corner, bevel: f32) -> Block {
    Block::new(role, center, size, corner, bevel)
}

/// A headset row: the visor's size, and the width the frame spans on its eye-side face.
struct Headset {
    id: &'static str,
    /// Other identifiers it answers to: the default visionOS device type is `Apple-Vision-Pro-4K`.
    aliases: &'static [&'static str],
    name: &'static str,
    platform: Platform,
    source: &'static str,
    /// Width, height, depth, mm (estimates).
    size: [f32; 3],
    px: (u32, u32),
    /// Width of the frame on the face, mm.
    span: f32,
}

const HEADSETS: &[Headset] = &[
    Headset {
        id: "Apple-Vision-Pro",
        aliases: &["Apple-Vision-Pro-4K"],
        name: "Apple Vision Pro",
        platform: Platform::Ios,
        source: VISION_PRO,
        size: [200.0, 135.0, 85.0],
        px: (2732, 2048),
        span: 150.0,
    },
    Headset {
        id: "xr_headset_device",
        aliases: &[],
        name: "Android XR headset",
        platform: Platform::Android,
        source: XR_HEADSET,
        size: [190.0, 130.0, 95.0],
        px: (2560, 2558),
        span: 112.0,
    },
];

/// The parts every headset has, from its size (#1470, after the first Android XR headset sold,
/// the Galaxy XR): the light seal, the glossy black front glass with the passthrough and tracking
/// cameras and the depth sensor on it, the forehead rest, and the halo band: an arm down each side
/// to a cradle round the back of the head, with the fit dial on it.
fn headset_extras([w, h, t]: [f32; 3]) -> Vec<Block> {
    let radius = 0.2 * h;
    let seal_depth = 0.18 * t;
    let reach = 1.1 * t + 0.6 * w;
    let arm = [0.05 * w, 0.16 * h, reach];
    // The arms rise toward the back of the head, `lift` at their far ends.
    let rise = 0.22_f32;
    let lift = reach * rise.sin();
    let cradle = [w + 2.0 * arm[0], 0.18 * h, 0.08 * w];
    let back = -reach + cradle[2] / 2.0;
    let glass = -t / 2.0 - 2.0;
    let arm_block = |x: f32| Block { tilt: -rise, ..block(Role::Strap, [x, lift / 2.0, -reach / 2.0], arm, corner(0.02 * w, 2.0), 1.5) };
    let mut out = vec![
        // A lip around the eye-side face: its front sits just behind the face, so only the rim
        // beyond the shell shows.
        block(Role::Trim, [0.0, 0.0, t / 2.0 - 2.0 - seal_depth / 2.0], [w + 6.0, h + 6.0, seal_depth], corner(radius + 3.0, 3.0), 0.0),
        // The glass across nearly the whole outside, the frame's metal a rim round it.
        block(Role::Lens, [0.0, 0.0, -t / 2.0 - 0.5], [0.9 * w, 0.8 * h, 3.0], corner(0.28 * h, 3.0), 0.8),
        arm_block(-w / 2.0),
        arm_block(w / 2.0),
        block(Role::Strap, [0.0, lift, back], cradle, corner(0.1 * h, 2.5), 4.0),
        // The fit dial on the cradle's back.
        Block::on_back(Role::Knob, [0.0, lift], back - cradle[2] / 2.0, 0.18 * h, 7.0, 1.0),
        // The forehead rest: a cushion on the shell's top edge reaching toward the face.
        block(Role::Seal, [0.0, h / 2.0 + 4.0, t / 2.0 - 12.0], [0.45 * w, 14.0, 26.0], corner(7.0, 2.0), 5.0),
    ];
    // Two passthrough cameras low on the glass, a tracking camera toward each corner and the depth
    // sensor in the middle, each lens in a dark ring.
    let camera = |at: [f32; 2], d: f32| {
        [Block::on_back(Role::LensRing, at, glass, d + 3.0, 0.5, 0.3), Block::on_back(Role::Camera, at, glass - 0.5, d, 0.2, 0.3)]
    };
    for (at, d) in [
        ([0.17 * w, -0.12 * h], 10.0),
        ([-0.17 * w, -0.12 * h], 10.0),
        ([0.36 * w, 0.24 * h], 5.0),
        ([-0.36 * w, 0.24 * h], 5.0),
        ([0.36 * w, -0.22 * h], 5.0),
        ([-0.36 * w, -0.22 * h], 5.0),
        ([0.0, 0.18 * h], 4.0),
    ] {
        out.extend(camera(at, d));
    }
    out
}

/// The visor shell around a frame of `px` at `ppi` centered on the face, `size` its outline.
fn headset(id: &str, name: String, platform: Platform, source: Source, size: [f32; 3], screen: Screen) -> Body {
    let [_, h, _] = size;
    let [sw, sh] = screen.size();
    // The shell's corner keeps the frame's corners on the flat face, inside the outline inset by
    // the bevel: a corner at the margin `m` from the edge is inside while R(k - 1) <= k m - bevel,
    // k being the superellipse's 2^(1/n) reach along its diagonal.
    let margin = ((size[0] - sw) / 2.0).min((h - sh) / 2.0);
    let bevel = (0.8 * margin).min(8.0);
    let k = 2.0_f32.powf(1.0 / 3.0);
    let radius = (0.45 * h).min(0.9 * (k * margin - bevel) / (k - 1.0));
    Body {
        id: id.to_owned(),
        aliases: Vec::new(),
        name,
        platform,
        form_factor: FormFactor::Vision,
        source,
        size,
        corner: corner(radius, 3.0),
        bevel,
        screens: vec![screen],
        bump: None,
        // The volume keys toward the right of the top edge, the top button toward the left.
        buttons: [("volume-up", 0.36), ("volume-down", 0.27), ("top", -0.3)]
            .map(|(name, at)| Button { name, side: Side::Top, at: at * size[0], length: 12.0, depth: 1.0, width: 0.07 * size[2] })
            .to_vec(),
        crown: None,
        fold: None,
        extras: headset_extras(size),
        rings: Vec::new(),
        sculpts: Vec::new(),
        // Silver Shadow: a satin silver frame; the outside is the front glass block over it.
        finish: super::colors::XR_HEADSET[0].finish,
    }
}

/// A Vision Pro around a frame of `px` (see [`super::vision`]): the screen fits the curved glass
/// above the nose, the crown and top button stand on the frame's top.
fn vision_pro(id: &str, name: String, source: Source, px: (u32, u32)) -> Body {
    let (ppi, center) = super::vision::screen_fit(px);
    let screen = Screen {
        display: Display::Main,
        face: Face::Front,
        px,
        ppi,
        center,
        shape: reference_shape(Platform::Ios),
        corner_radius: 0.0,
        cutout: None,
        published: None,
    };
    let size = super::vision::size();
    let [bl, bw, bh] = super::vision::BUTTON;
    let [cd, ch] = super::vision::CROWN;
    Body {
        id: id.to_owned(),
        aliases: Vec::new(),
        name,
        platform: Platform::Ios,
        form_factor: FormFactor::Vision,
        source,
        size,
        corner: corner(0.3 * size[1], 3.4),
        bevel: 5.0,
        screens: vec![screen],
        bump: None,
        buttons: vec![Button { name: "top button", side: Side::Top, at: super::vision::BUTTON_AT, length: bl, depth: bh, width: bw }],
        crown: Some(Crown { side: Side::Top, at: super::vision::CROWN_AT, diameter: cd, length: ch }),
        fold: None,
        extras: Vec::new(),
        rings: Vec::new(),
        sculpts: Vec::new(),
        // A silver aluminum frame; the eye side behind the lenses is dark fabric.
        finish: Finish::new(Surface::Aluminum, [0.34, 0.345, 0.355], Surface::Fabric, [0.016, 0.016, 0.018]),
    }
}

/// The rows of the table: the Vision Pro, the SDK's headset and its glasses.
pub(super) fn rows() -> Vec<Body> {
    let mut out: Vec<Body> = HEADSETS
        .iter()
        .map(|p| {
            if p.platform == Platform::Ios {
                let mut body = vision_pro(p.id, p.name.to_owned(), Source::Generic(p.source), p.px);
                body.aliases = p.aliases.to_vec();
                return body;
            }
            let ppi = p.px.0 as f32 * MM_PER_INCH / p.span;
            let screen = Screen {
                display: Display::Main,
                face: Face::Front,
                px: p.px,
                ppi,
                center: [0.0, 0.0],
                shape: reference_shape(p.platform),
                corner_radius: 0.0,
                cutout: None,
                published: None,
            };
            let mut body = headset(p.id, p.name.to_owned(), p.platform, Source::Generic(p.source), p.size, screen);
            body.aliases = p.aliases.to_vec();
            body
        })
        .collect();
    let (w, h, _) = ANDROID_GLASSES_SCREEN;
    out.push(ai_glasses("ai_glasses_device", "Android XR AI glasses".to_owned(), Platform::Android, Source::Generic(GLASSES), (w, h)));
    out
}

fn reference_shape(platform: Platform) -> Shape {
    super::table::reference_shape(platform, FormFactor::Vision)
}

/// Glasses: a front bar, a lens each side, temples toward -z, the HUD of `px` fitted to the right
/// lens.
fn ai_glasses(id: &str, name: String, platform: Platform, source: Source, px: (u32, u32)) -> Body {
    let (lens_w, lens_h) = (50.0_f32, 40.0_f32);
    let eye = 36.0_f32;
    let lens_y = 2.0;
    let mut screen = Screen {
        display: Display::Main,
        face: Face::Front,
        px,
        ppi: px.0.max(px.1) as f32 * MM_PER_INCH / HUD_SPAN,
        center: [0.0, 0.0],
        shape: reference_shape(platform),
        corner_radius: 0.0,
        cutout: None,
        published: None,
    };
    let [sw, sh] = screen.size();
    // The lens holds the HUD, however tall or wide it is.
    let (lens_w, lens_h) = (lens_w.max(sw + 6.0), lens_h.max(sh + 6.0));
    let eye = eye.max(lens_w / 2.0 + 2.0);
    screen.center = [eye, lens_y];
    let (w, h, t) = (2.0 * (eye + lens_w / 2.0) + 16.0, lens_h + 12.0, 8.0);
    let lens_corner = corner(0.3 * lens_h, 2.5);
    let temple = [4.0, 7.0, 120.0];
    let mut extras: Vec<Block> =
        [-eye, eye].iter().map(|&x| block(Role::Lens, [x, lens_y, -t / 2.0 - 0.5], [lens_w, lens_h, 2.4], lens_corner, 0.6)).collect();
    extras.extend([-1.0, 1.0].map(|s| block(Role::Strap, [s * (w / 2.0 - 2.0), 0.0, -temple[2] / 2.0], temple, corner(1.5, 2.0), 0.8)));
    // On the outside (#1470): a raised rim of the frame round each lens, the hinges' metal where
    // the temples meet the front, and the camera and its privacy light high on the front's ends.
    let rim = corner(0.3 * lens_h + 2.0, 2.5);
    extras.extend([-eye, eye].map(|x| block(Role::Bump, [x, lens_y, -t / 2.0 - 0.3], [lens_w + 4.0, lens_h + 4.0, 1.6], rim, 0.5)));
    extras.extend(
        [-1.0, 1.0].map(|s| block(Role::Metal, [s * (w / 2.0 - 2.0), 0.0, -t / 2.0 - 2.5], [4.6, 6.0, 5.0], corner(1.2, 2.0), 0.5)),
    );
    let high = lens_y + lens_h / 2.0 + 2.2;
    let face = -t / 2.0 - 1.1;
    extras.push(Block::on_back(Role::LensRing, [-(w / 2.0 - 13.0), high], face, 3.6, 0.3, 0.3));
    extras.push(Block::on_back(Role::Camera, [-(w / 2.0 - 13.0), high], face - 0.3, 2.4, 0.1, 0.2));
    extras.push(Block::on_back(Role::Flash, [w / 2.0 - 13.0, high], face, 2.0, 0.15, 0.3));
    // On the eye side, the frame round both lenses: the bridge, the end pieces, and a rim above
    // and below each lens, each reaching 2 mm over the lens's edge and never over the HUD (the
    // lens is 6 mm wider and taller than it).
    let (inner, outer) = (eye - lens_w / 2.0, eye + lens_w / 2.0);
    let (top, bottom, m) = (lens_y + lens_h / 2.0, lens_y - lens_h / 2.0, 3.0);
    let front = |x0: f32, x1: f32, y0: f32, y1: f32| {
        block(Role::Bump, [(x0 + x1) / 2.0, (y0 + y1) / 2.0, t / 2.0], [x1 - x0, y1 - y0, 0.8], corner(1.0, 2.0), 0.3)
    };
    extras.push(front(-inner - 2.0, inner + 2.0, -h / 2.0 + m + 2.0, h / 2.0 - m));
    for s in [-1.0, 1.0] {
        let (x0, x1) = if s > 0.0 { (inner, outer) } else { (-outer, -inner) };
        extras.push(front(x0, x1, top - 2.0, h / 2.0 - m));
        extras.push(front(x0, x1, -h / 2.0 + m, bottom + 2.0));
        let (e0, e1) = if s > 0.0 { (outer - 2.0, w / 2.0 - m) } else { (-w / 2.0 + m, -outer + 2.0) };
        extras.push(front(e0, e1, -h / 2.0 + 9.0, h / 2.0 - 9.0));
    }
    Body {
        id: id.to_owned(),
        aliases: Vec::new(),
        name,
        platform,
        form_factor: FormFactor::Vision,
        source,
        size: [w, h, t],
        corner: corner(0.4 * h, 2.5),
        bevel: 2.0,
        screens: vec![screen],
        bump: None,
        buttons: Vec::new(),
        crown: None,
        fold: None,
        extras,
        rings: Vec::new(),
        sculpts: Vec::new(),
        // Black acetate frames.
        finish: super::colors::AI_GLASSES[0].finish,
    }
}

/// A headset or glasses with no row: Android XR glasses (the `ai-glasses` image) get a front bar
/// around the HUD, else a visor around the frame, which spans the eyepiece area.
pub(super) fn generic(g: &Spec) -> Option<Body> {
    if g.platform == Platform::Android && is_glasses_tag(g.image_tag) {
        return Some(ai_glasses(g.id, g.name.clone(), g.platform, Source::Generic(GENERIC), g.px));
    }
    if g.platform == Platform::Ios {
        return Some(vision_pro(g.id, g.name.clone(), Source::Generic(GENERIC), g.px));
    }
    let (px, py) = (g.px.0 as f32, g.px.1 as f32);
    let span = EYEPIECE[0].min(EYEPIECE[1] * px / py);
    let mut screen = g.screen(0.0);
    screen.ppi = px * MM_PER_INCH / span;
    let [sw, sh] = screen.size();
    let margin = (0.08 * sw.max(sh)).max(10.0);
    let (w, h) = (sw + 2.0 * margin, sh + 2.0 * margin);
    let t = (0.45 * h).clamp(40.0, 120.0);
    Some(headset(g.id, g.name.clone(), g.platform, Source::Generic(GENERIC), [w, h, t], screen))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::form_factor::{Density, Kind};

    fn row(id: &str) -> Arc<Body> {
        get(id).unwrap_or_else(|| panic!("{id} is a row"))
    }

    fn aspect(b: &Body) -> f32 {
        let [w, h] = b.screens[0].size();
        w / h
    }

    fn extras(b: &Body, role: Role) -> Vec<&Block> {
        b.extras.iter().filter(|x| x.role == role).collect()
    }

    #[test]
    fn the_rows_are_in_the_table() {
        assert!(has_body(FormFactor::Vision));
        for (id, platform) in
            [("Apple-Vision-Pro", Platform::Ios), ("xr_headset_device", Platform::Android), ("ai_glasses_device", Platform::Android)]
        {
            let b = row(id);
            assert_eq!((b.platform, b.form_factor), (platform, FormFactor::Vision), "{id}");
            assert!(!b.source.note().is_empty());
        }
        // The full CoreSimulator identifier finds the Vision Pro too.
        assert_eq!(
            get("com.apple.CoreSimulator.SimDeviceType.Apple-Vision-Pro").map(|b| b.id.clone()).as_deref(),
            Some("Apple-Vision-Pro")
        );
        // The simulator's default visionOS type (`Apple-Vision-Pro-4K`) is the same body.
        assert_eq!(
            get("com.apple.CoreSimulator.SimDeviceType.Apple-Vision-Pro-4K").map(|b| b.id.clone()).as_deref(),
            Some("Apple-Vision-Pro")
        );
        // The Vision Pro's note says what Apple publishes and that the rest is estimated.
        let note = row("Apple-Vision-Pro").source.note().to_owned();
        assert!(note.contains("23 million pixels") && note.contains("estimates"), "{note}");
    }

    #[test]
    fn the_frame_has_the_aspect_simee_reports() {
        let want = [("Apple-Vision-Pro", 2732.0 / 2048.0), ("xr_headset_device", 2560.0 / 2558.0), ("ai_glasses_device", 1.0)];
        for (id, a) in want {
            let b = row(id);
            assert!((aspect(&b) - a).abs() < 1e-4, "{id}: {} vs {a}", aspect(&b));
            // Square pixels: face-on, one frame pixel is one pixel whatever the density.
            let s = &b.screens[0];
            let [w, h] = s.size();
            assert!((w / s.px.0 as f32 - h / s.px.1 as f32).abs() < 1e-5, "{id}");
        }
        for (platform, px, a) in [(Platform::Ios, (2732, 2048), 2732.0 / 2048.0), (Platform::Android, (2560, 2558), 2560.0 / 2558.0)] {
            let p = Kind::new(platform, FormFactor::Vision).expect("kind").profile();
            assert_eq!((p.width, p.height), px);
            let b = for_profile(&p).expect("generic headset");
            assert!((aspect(&b) - a).abs() < 1e-4);
        }
        assert_eq!(ANDROID_GLASSES_SCREEN.0, ANDROID_GLASSES_SCREEN.1);
    }

    #[test]
    fn the_frame_is_one_display_on_the_eye_side_face() {
        for id in ["Apple-Vision-Pro", "xr_headset_device", "ai_glasses_device"] {
            let b = row(id);
            assert_eq!(b.screens.len(), 1, "{id}");
            let s = &b.screens[0];
            assert_eq!((s.display, s.face), (Display::Main, Face::Front), "{id}");
        }
        // A headset's frame is centered and fills most of the visor's width; the Vision Pro's
        // sits above the nose cut.
        let vp = row("Apple-Vision-Pro");
        let s = &vp.screens[0];
        assert!(s.center[0] == 0.0 && s.center[1] > 0.0, "{:?}", s.center);
        assert!(s.size()[0] > 0.45 * vp.size[0] && s.size()[0] < vp.size[0]);
        {
            let id = "xr_headset_device";
            let b = row(id);
            let s = &b.screens[0];
            assert_eq!(s.center, [0.0, 0.0], "{id}");
            assert!(s.size()[0] > 0.5 * b.size[0] && s.size()[0] < b.size[0], "{id}: spans the eyepieces");
        }
    }

    #[test]
    fn a_headset_has_a_seal_a_front_glass_and_straps_behind() {
        {
            let id = "xr_headset_device";
            let b = row(id);
            let [_, _, t] = b.size;
            assert!(b.bevel >= 4.0, "{id}: a heavy bevel");
            assert_eq!(b.corner.exponent, 3.0, "{id}: a superellipse");
            let seal = extras(&b, Role::Trim);
            assert_eq!(seal.len(), 1, "{id}");
            // The seal's front stays behind the face, so it never covers the frame.
            assert!(seal[0].center[2] + seal[0].size[2] / 2.0 < t / 2.0, "{id}");
            assert!(seal[0].size[0] > b.size[0] && seal[0].size[1] > b.size[1], "{id}: a lip around the shell");
            let straps = extras(&b, Role::Strap);
            assert!(straps.len() >= 2, "{id}");
            for s in straps {
                assert!(s.center[2] < 0.0 && s.center[2] - s.size[2] / 2.0 < -t / 2.0 - 50.0, "{id}: runs toward -z");
            }
        }
    }

    #[test]
    fn the_back_view_shows_the_visor() {
        {
            let id = "xr_headset_device";
            let b = row(id);
            // The only screen faces +z, so flipping to the back shows the outside: a front glass
            // on the -z face.
            assert!(b.screens.iter().all(|s| s.face == Face::Front), "{id}");
            let glass = extras(&b, Role::Lens);
            assert_eq!(glass.len(), 1, "{id}");
            let g = glass[0];
            assert!(g.center[2] < -b.size[2] / 2.0 + g.size[2] / 2.0 && g.center[2] < 0.0, "{id}");
            assert!(g.size[0] < b.size[0] && g.size[1] < b.size[1], "{id}: inside the outline");
            let mesh = mesh(&b);
            let (lens, seal) = (Role::Lens, Role::Trim);
            assert!(mesh.parts.iter().any(|p| p.role == lens) && mesh.parts.iter().any(|p| p.role == seal), "{id}");
            // Nothing but the front glass and shell faces -z at the back: no screen there.
            assert!(mesh.parts.iter().all(|p| p.role != Role::Screen(Display::Outer)), "{id}");
        }
    }

    #[test]
    fn glasses_have_two_lenses_temples_and_the_hud_in_the_right_one() {
        let b = row("ai_glasses_device");
        let lenses = extras(&b, Role::Lens);
        assert_eq!(lenses.len(), 2);
        assert!(lenses[0].center[0] < 0.0 && lenses[1].center[0] > 0.0);
        let s = &b.screens[0];
        assert_eq!(s.px, (450, 450));
        let right = lenses[1];
        assert_eq!(s.center, [right.center[0], right.center[1]], "the HUD is in the right lens");
        let [l, r, bottom, top] = s.rect();
        assert!(l >= right.center[0] - right.size[0] / 2.0 && r <= right.center[0] + right.size[0] / 2.0, "within the lens");
        assert!(bottom >= right.center[1] - right.size[1] / 2.0 && top <= right.center[1] + right.size[1] / 2.0, "within the lens");
        let temples = extras(&b, Role::Strap);
        assert_eq!(temples.len(), 2);
        assert!(temples.iter().all(|t| t.center[2] < 0.0 && t.size[2] > 80.0), "toward -z");
        assert!(b.size[0] > 100.0 && b.size[2] < 20.0, "a front bar");
    }

    #[test]
    fn a_generic_body_fits_the_eyepiece_and_the_image_tag_picks_glasses() {
        let (w, h, dpi) = ANDROID_GLASSES_SCREEN;
        let glasses = Kind::new(Platform::Android, FormFactor::Vision).expect("xr").image_profile("ai-glasses");
        assert_eq!((glasses.width, glasses.height, glasses.density), (w, h, Density::Dpi(dpi)));
        let b = for_android_image("custom_glasses", &glasses, None, "ai-glasses").expect("glasses body");
        assert!(matches!(b.source, Source::Generic(_)) && b.shows((w, h)));
        assert_eq!(extras(&b, Role::Lens).len(), 2, "glasses, not a visor");
        let hud = &b.screens[0];
        assert!((hud.size()[0] - HUD_SPAN).abs() < 1e-3, "the HUD fits the lens, not {dpi} dpi");
        assert!(Arc::ptr_eq(&b, &for_android_image("custom_glasses", &glasses, None, "ai-glasses").expect("again")), "cached");
        // The same 450x450 screen on another image is a headset, a different body.
        let visor = for_android_image("custom", &glasses, None, "google-xr").expect("visor");
        assert_ne!(visor.id, b.id);
        assert!(extras(&visor, Role::Lens).len() == 1 && visor.screens[0].size()[0] <= EYEPIECE[0]);
        // The SDK's own device names get their rows.
        assert_eq!(
            for_android_image("ai_glasses_device", &glasses, None, "ai-glasses").map(|b| b.id.clone()).as_deref(),
            Some("ai_glasses_device")
        );
        let headset = Kind::new(Platform::Android, FormFactor::Vision).expect("xr").profile();
        assert_eq!(for_android("xr_headset_device", &headset).map(|b| b.id.clone()).as_deref(), Some("xr_headset_device"));
        // A generic headset's frame spans the eyepiece area at the aspect simee reports.
        {
            let (platform, aspect) = (Platform::Android, 2560.0 / 2558.0);
            let p = Kind::new(platform, FormFactor::Vision).expect("kind").profile();
            let g = for_profile(&p).expect("generic headset");
            let [sw, sh] = g.screens[0].size();
            assert!(sw <= EYEPIECE[0] + 1e-3 && sh <= EYEPIECE[1] + 1e-3 && (sw / sh - aspect).abs() < 1e-4, "{platform:?}: {sw}x{sh}");
            assert!(sw.max(sh * aspect) > 0.99 * EYEPIECE[0].min(EYEPIECE[1] * aspect), "{platform:?} fills it");
        }
    }

    #[test]
    fn every_screen_sits_inside_the_shell_outline() {
        let mut bodies: Vec<Arc<Body>> = all().iter().filter(|b| b.form_factor == FormFactor::Vision).cloned().collect();
        for platform in Platform::ALL {
            if let Ok(k) = Kind::new(platform, FormFactor::Vision) {
                bodies.extend(for_profile(&k.profile()));
            }
        }
        assert!(bodies.len() >= 5);
        for b in bodies {
            if super::super::vision::draws(&b) {
                // Along the curved glass, clear of its roll over the edge.
                let [l, r, bottom, top] = b.screens[0].rect();
                for p in [[l, bottom], [l, top], [r, bottom], [r, top], [0.0, bottom]] {
                    assert!(super::super::vision::inside(p, 5.0), "{}: {p:?} is off the glass", b.id);
                }
                continue;
            }
            let [w, h, _] = b.size;
            let (a, c) = (w / 2.0 - b.corner.radius, h / 2.0 - b.corner.radius);
            let n = b.corner.exponent;
            let [l, r, bottom, top] = b.screens[0].rect();
            for (x, y) in [(l, bottom), (l, top), (r, bottom), (r, top)] {
                let (dx, dy) = ((x.abs() - a).max(0.0), (y.abs() - c).max(0.0));
                let norm = (dx.powf(n) + dy.powf(n)).powf(1.0 / n);
                assert!(norm <= b.corner.radius - b.bevel, "{}: the frame's corner is off the flat face", b.id);
            }
        }
    }

    /// The Vision Pro (#1463): a curved front unit with the screen along its glass, the Light Seal,
    /// the audio straps, the Solo Knit Band and its Fit Dial, the crown and top button on top.
    #[test]
    fn a_vision_pro_is_curved_glass_in_a_frame_with_a_seal_and_a_knit_band() {
        let p = Kind::new(Platform::Ios, FormFactor::Vision).expect("kind").profile();
        let generic = for_profile(&p).expect("generic visionOS body");
        for b in [row("Apple-Vision-Pro"), generic] {
            let m = mesh(&b);
            let count = |role| m.parts.iter().filter(|p| p.role == role).count();
            for role in [Role::Screen(Display::Main), Role::Glass, Role::Shell, Role::Back, Role::Seal, Role::Knit, Role::Knob] {
                assert_eq!(count(role), 1, "{}: {role:?}", b.id);
            }
            assert_eq!((count(Role::Crown), count(Role::Button), count(Role::Camera)), (1, 1, 1), "{}", b.id);
            assert_eq!(b.crown.map(|c| c.side), Some(Side::Top));
            assert!(b.crown.expect("crown").at > 0.0 && b.buttons[0].at < 0.0, "the crown on the right, the button on the left");
            let bounds = |role| {
                let part = m.parts.iter().find(|p| p.role == role).expect("part");
                m.part_positions(part).iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |(lo, hi), p| {
                    (std::array::from_fn(|k| lo[k].min(p[k])), std::array::from_fn(|k| hi[k].max(p[k])))
                })
            };
            // The glass curves back at the sides: its edges are well behind its middle.
            let (glo, ghi) = bounds(Role::Glass);
            assert!(ghi[2] - glo[2] > 18.0, "{}: {glo:?} {ghi:?}", b.id);
            // The screen is in front, on the glass's flat.
            let (slo, shi) = bounds(Role::Screen(Display::Main));
            assert!(slo[2] == b.size[2] / 2.0 && shi[2] == slo[2] && shi[2] >= ghi[2], "{}", b.id);
            // The seal is behind the frame, the band behind the seal, the straps between.
            let (seal, band, straps) = (bounds(Role::Seal), bounds(Role::Knit), bounds(Role::AudioStrap));
            assert!(seal.0[2] < bounds(Role::Shell).0[2] && band.0[2] < straps.0[2] - 50.0, "{}", b.id);
            assert!(band.0[2] < -150.0 && straps.0[0] < -70.0 && straps.1[0] > 70.0, "{}", b.id);
        }
    }

    /// The screen lies in the flat of the glass, so face on it is the flat view's pixel for pixel
    /// and a pick lands on the pixel it is drawn from; the glass curves away beyond it.
    #[test]
    fn the_vision_pros_screen_is_flat_in_its_curved_glass() {
        let b = row("Apple-Vision-Pro");
        let m = mesh(&b);
        let part = m.parts.iter().find(|p| p.role == Role::Screen(Display::Main)).expect("screen");
        let [l, r, bottom, top] = b.screens[0].rect();
        for &[x, y, z] in m.part_positions(part) {
            assert!(z == b.size[2] / 2.0 && (l - 1e-3..=r + 1e-3).contains(&x) && (bottom - 1e-3..=top + 1e-3).contains(&y));
        }
        let glass = m.parts.iter().find(|p| p.role == Role::Glass).expect("glass");
        let flat = m.part_positions(glass).iter().filter(|p| (p[2] - b.size[2] / 2.0).abs() < 1e-4).count();
        assert!(flat > 0 && flat < m.part_positions(glass).len() / 2, "flat round the screen, curved beyond");
    }

    /// Low detail drops the small parts and the knit's ribs, and the full mesh costs about what a
    /// phone's does.
    #[test]
    fn a_vision_pro_sheds_its_small_parts_at_low_detail() {
        let b = row("Apple-Vision-Pro");
        assert!(b.has_small_parts(), "software rendering takes Low");
        let (high, low) = (mesh_at(&b, Detail::High), mesh_at(&b, Detail::Low));
        for role in [Role::Crown, Role::Button, Role::Knob, Role::Recess] {
            assert!(high.parts.iter().any(|p| p.role == role) && !low.parts.iter().any(|p| p.role == role), "{role:?}");
        }
        let tris = |m: &Mesh| m.indices.len() / 3;
        let phone = tris(&mesh(&get("iPhone-17-Pro").expect("row")));
        assert!(tris(&low) * 4 < tris(&high), "{} vs {}", tris(&low), tris(&high));
        assert!(tris(&high) < 6 * phone, "{} triangles against a phone's {phone}", tris(&high));
        assert!(tris(&low) < 2 * phone, "{} triangles against a phone's {phone}", tris(&low));
    }
}
