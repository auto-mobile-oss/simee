//! Watch bodies: the Apple Watch rows (published case sizes and display areas) and the generic
//! watch (Wear OS, an unlisted Apple Watch) built from the screen simee reports.
//!
//! The form factor's module, as [`super::table`] asks of each: [`ENABLED`], [`rows`] and
//! [`generic`]. Straps, lugs and extra rows go here (as [`super::Body::extras`]), nowhere else.

use super::colors;
use super::table::{GENERIC, Spec, reference_shape};
use super::*;

/// Watches have bodies ([`super::has_body`]).
pub(super) const ENABLED: bool = true;

/// Whether the generic body's screen is drawn at the dpi simee reports for the Android reference
/// profile (a watch is sized at the dpi simee reports). When false, the shared test checks only the aspect.
#[cfg(test)]
pub(super) const SIZES_BY_DPI: bool = true;

const APPLE_WATCH: &str = "Apple tech specs (apple.com/watch/compare): case size and display area; corner radii, the crystal's curve, crown, back crystal, button positions, lugs and band estimated (Apple publishes which bands fit each case, not their width in mm)";

const WEAR_SDK: &str = "Android SDK devices.xml (wear.xml): pixel size and xhdpi (320 dpi) density as simee reports them, no published dimensions (the SDK's diagonal-length is not a round screen's diameter); case, domed crystal, bezel, crown, button, lugs and band estimated";

struct Watch {
    id: &'static str,
    name: &'static str,
    /// Case width, height, depth, mm.
    size: [f32; 3],
    px: (u32, u32),
    /// Apple's published display area, mm².
    area: f32,
    corner: f32,
    screen_radius: f32,
    bevel: f32,
    crown: f32,
    /// The Action button on the left (Ultra).
    action: bool,
    /// The band's width at the lugs, mm.
    band: f32,
    /// What it is sold in, its finish first ([`colors::colorways`]): the case's metal, back and
    /// sides alike, the sensors under a dark crystal in the back's middle.
    colors: &'static [Colorway],
}

/// A Wear OS case with no row: a Pixel Watch's polished silver aluminum under a domed crystal.
const WEAR_CASE: Finish = colors::PIXEL_WATCH_45[0].finish;

const fn apple_watch(id: &'static str, name: &'static str, size: [f32; 3], px: (u32, u32), area: f32, corner: f32) -> Watch {
    Watch {
        id,
        name,
        size,
        px,
        area,
        corner,
        screen_radius: corner - 3.4,
        bevel: 3.1,
        crown: 6.2,
        action: false,
        band: apple_band(size[1]),
        colors: colors::APPLE_WATCH_SERIES_10,
    }
}

/// The width of an Apple Watch band at the lugs, mm. Apple publishes two band families (38, 40,
/// 41 and 42mm cases; 44, 45, 46 and 49mm cases) that fit across their members, not a width;
/// retail band guides give about 20mm for the small family and 22mm for the large one, which is
/// what these are (an estimate).
const fn apple_band(case_height: f32) -> f32 {
    if case_height <= 42.0 { 20.0 } else { 22.0 }
}

const WATCHES: &[Watch] = &[
    apple_watch("Apple-Watch-Series-10-46mm", "Apple Watch Series 10 (46mm)", [39.0, 46.0, 9.7], (416, 496), 1220.0, 12.5),
    apple_watch("Apple-Watch-Series-10-42mm", "Apple Watch Series 10 (42mm)", [36.0, 42.0, 9.7], (374, 446), 989.0, 11.5),
    Watch {
        colors: colors::APPLE_WATCH_SERIES_11,
        ..apple_watch("Apple-Watch-Series-11-46mm", "Apple Watch Series 11 (46mm)", [39.0, 46.0, 9.7], (416, 496), 1220.0, 12.5)
    },
    Watch {
        colors: colors::APPLE_WATCH_SERIES_11,
        ..apple_watch("Apple-Watch-Series-11-42mm", "Apple Watch Series 11 (42mm)", [36.0, 42.0, 9.7], (374, 446), 989.0, 11.5)
    },
    Watch {
        screen_radius: 6.0,
        bevel: 1.3,
        crown: 7.2,
        action: true,
        colors: colors::APPLE_WATCH_ULTRA,
        ..apple_watch("Apple-Watch-Ultra-2-49mm", "Apple Watch Ultra 2 (49mm)", [44.0, 49.0, 14.4], (410, 502), 1185.0, 9.5)
    },
    // Ultra 3 (Apple tech specs: 49mm case as the Ultra 2's, 422x514 at 1245 mm²) and SE 3 (the
    // SE 2's cases and displays). The ids follow CoreSimulator's naming; a type whose id differs
    // still gets these dimensions by name or falls back to a generic body.
    Watch {
        screen_radius: 6.0,
        bevel: 1.3,
        crown: 7.2,
        action: true,
        colors: colors::APPLE_WATCH_ULTRA,
        ..apple_watch("Apple-Watch-Ultra-3-49mm", "Apple Watch Ultra 3 (49mm)", [44.0, 49.0, 14.4], (422, 514), 1245.0, 9.5)
    },
    Watch {
        bevel: 3.0,
        colors: colors::APPLE_WATCH_SE_3,
        ..apple_watch("Apple-Watch-SE-3-44mm", "Apple Watch SE 3 (44mm)", [38.0, 44.0, 10.7], (368, 448), 977.0, 11.5)
    },
    Watch {
        bevel: 3.0,
        colors: colors::APPLE_WATCH_SE_3,
        ..apple_watch("Apple-Watch-SE-3-40mm", "Apple Watch SE 3 (40mm)", [34.0, 40.0, 10.7], (324, 394), 759.0, 10.5)
    },
    Watch {
        bevel: 3.0,
        colors: colors::APPLE_WATCH_SE_2,
        ..apple_watch(
            "Apple-Watch-SE-44mm-2nd-generation",
            "Apple Watch SE (44mm) (2nd generation)",
            [38.0, 44.0, 10.7],
            (368, 448),
            977.0,
            11.5,
        )
    },
    Watch {
        bevel: 3.0,
        colors: colors::APPLE_WATCH_SE_2,
        ..apple_watch(
            "Apple-Watch-SE-40mm-2nd-generation",
            "Apple Watch SE (40mm) (2nd generation)",
            [34.0, 40.0, 10.7],
            (324, 394),
            759.0,
            10.5,
        )
    },
];

/// The watch rows of the table.
pub(super) fn rows() -> Vec<Body> {
    let mut out: Vec<Body> = WATCHES.iter().map(watch).collect();
    out.extend(WEAR.iter().map(wear));
    out
}

/// An Android SDK Wear OS hardware profile: (id, name, pixels, round, band width mm). Names and
/// pixels are `wear.xml` in the SDK's `sdklib` (`wearos_small_round` 384x384, `wearos_large_round`
/// 454x454, `wearos_xl_round` 480x480, `wearos_square` 360x360, `wearos_rect` 402x476), all xhdpi.
/// simee infers a round screen unless the id has `square` or `rect`. The bands are estimates.
type WearRow = (&'static str, &'static str, (u32, u32), bool, f32);

const WEAR: &[WearRow] = &[
    ("wearos_small_round", "Wear OS Small Round", (384, 384), true, 18.0),
    ("wearos_large_round", "Wear OS Large Round", (454, 454), true, 22.0),
    ("wearos_xl_round", "Wear OS XL Round", (480, 480), true, 22.0),
    ("wearos_square", "Wear OS Square", (360, 360), false, 18.0),
    ("wearos_rect", "Wear OS Rectangular", (402, 476), false, 20.0),
];

/// The density the SDK gives every Wear OS profile (xhdpi), dpi.
const WEAR_DPI: f32 = 320.0;

fn wear(&(id, name, px, round, band): &WearRow) -> Body {
    let shape = if round { Shape::Round } else { Shape::Rectangle };
    let screen = Screen {
        display: Display::Main,
        face: Face::Front,
        px,
        ppi: WEAR_DPI,
        center: [0.0, 0.0],
        shape,
        corner_radius: 0.0,
        cutout: None,
        published: None,
    };
    let [sw, sh] = screen.size();
    let screen = Screen { corner_radius: if round { sw.min(sh) / 2.0 } else { 0.0 }, ..screen };
    let mut body = wear_case(Platform::Android, id, name.to_owned(), screen, Source::Generic(WEAR_SDK), 4.5);
    body.finish = colors::colorways(id).first().map_or(WEAR_CASE, |c| c.finish);
    with_band(&mut body, band);
    body
}

fn watch(p: &Watch) -> Body {
    let [w, h, t] = p.size;
    // Apple publishes the display's area, not its density: the width that area gives at the
    // screen's aspect sets the density.
    let width = (p.area * p.px.0 as f32 / p.px.1 as f32).sqrt();
    let screen = Screen {
        display: Display::Main,
        face: Face::Front,
        px: p.px,
        ppi: p.px.0 as f32 * MM_PER_INCH / width,
        center: [0.0, 0.0],
        shape: reference_shape(Platform::Ios, FormFactor::Watch),
        corner_radius: p.screen_radius,
        cutout: None,
        published: Some(Published::Area(p.area)),
    };
    // The side button lies nearly flush below the crown. An Ultra's crown and side button sit in
    // a guard that stands off the case's right side, and its Action button is on the left.
    let guard = if p.action { 1.8 } else { 0.0 };
    let mut buttons =
        vec![Button { name: "side", side: Side::Right, at: -0.14 * h, length: 0.2 * h, depth: guard + 0.25, width: 0.34 * t }];
    if p.action {
        buttons.push(Button { name: "action", side: Side::Left, at: 0.02 * h, length: 0.27 * h, depth: 0.5, width: 0.3 * t });
    }
    let mut body = Body {
        id: p.id.to_owned(),
        aliases: Vec::new(),
        name: p.name.to_owned(),
        platform: Platform::Ios,
        form_factor: FormFactor::Watch,
        source: Source::Published(APPLE_WATCH),
        size: [w, h, t],
        corner: Corner::continuous(p.corner),
        bevel: p.bevel,
        screens: vec![screen],
        bump: None,
        buttons,
        crown: Some(Crown { side: Side::Right, at: 0.16 * h, diameter: p.crown, length: guard + 2.2 }),
        fold: None,
        extras: Vec::new(),
        rings: Vec::new(),
        sculpts: Vec::new(),
        finish: p.colors[0].finish,
    };
    body.extras = straps(&body, p.band);
    body.extras.extend(apple_back(&body, 0.72 * w.min(h)));
    if p.action {
        // The crown guard: a block of the case's metal the crown and side button stand out of.
        let guard_block = [guard + 1.2, 0.56 * h, 0.66 * t];
        body.extras.push(Block::new(Role::Bump, [w / 2.0 + (guard - 1.2) / 2.0, 0.01 * h, 0.0], guard_block, Corner::round(1.4), 1.2));
    } else {
        // The microphone's hole in the right side, between the crown and the side button.
        let crown_low = 0.16 * h - p.crown / 2.0;
        let button_high = -0.14 * h + 0.1 * h;
        body.extras.push(Block::new(
            Role::Trim,
            [w / 2.0 - 0.2, (crown_low + button_high) / 2.0, 0.0],
            [0.6, 1.0, 1.0],
            Corner::round(0.3),
            0.1,
        ));
    }
    body.extras.extend(speaker_slots(&body));
    body
}

/// An Apple Watch's back (#1470): the case's metal round the dark sensor crystal, the heart-rate
/// sensors in a machined ring in its middle, and the two band-release buttons near the top and
/// bottom edges, each a satin pill in a dark slot.
fn apple_back(body: &Body, dome: f32) -> Vec<Block> {
    let [_, h, t] = body.size;
    let mut out = vec![back_crystal(t, dome)];
    out.extend(sensors(-t / 2.0 - DOME, dome));
    let y = h / 2.0 - body.bevel - 1.6;
    for sign in [1.0, -1.0] {
        out.push(pill(Role::Trim, [0.0, sign * y], -t / 2.0, [9.0, 2.6], 0.06, 0.3));
        out.push(pill(Role::Satin, [0.0, sign * y], -t / 2.0, [7.4, 1.5], 0.22, 0.3));
    }
    out
}

/// How far the back crystal stands proud of the back, mm.
const DOME: f32 = 0.9;

/// The optical heart-rate sensor on top of a back crystal `dome` wide whose top is at `z`: a
/// polished ring of the case's metal, black glass inside it, four photodiodes round the LEDs in the middle.
fn sensors(z: f32, dome: f32) -> Vec<Block> {
    let mut out = vec![
        Block::on_back(Role::Polish, [0.0, 0.0], z, 0.46 * dome, 0.06, 0.1),
        Block::on_back(Role::Lens, [0.0, 0.0], z, 0.40 * dome, 0.1, 0.1),
    ];
    let r = 0.12 * dome;
    for (x, y) in [(r, r), (-r, r), (-r, -r), (r, -r)] {
        out.push(Block::on_back(Role::Camera, [x, y], z - 0.1, 0.07 * dome, 0.04, 0.05));
    }
    out.push(Block::on_back(Role::Flash, [0.0, 0.0], z - 0.1, 0.08 * dome, 0.04, 0.05));
    out
}

/// A rounded slot or pill lying on the back face at `z`, `size` across (x) and down (y), standing
/// `proud` and sunk `sink` into the back.
fn pill(role: Role, at: [f32; 2], z: f32, size: [f32; 2], proud: f32, sink: f32) -> Block {
    let corner = Corner::round(size[0].min(size[1]) / 2.0);
    Block::new(role, [at[0], at[1], z + (sink - proud) / 2.0], [size[0], size[1], proud + sink], corner, (0.3 * proud).min(0.1))
}

/// The speaker's two slots along the left side, one above the other, on the side's straight
/// (clear of the corners' curve) and below an Action button when there is one.
fn speaker_slots(body: &Body) -> Vec<Block> {
    let [w, h, t] = body.size;
    // The straight part of the left side, and of it what an Action button leaves.
    let flat = if body.corner.radius >= w.min(h) / 2.0 { 3.5 } else { (h / 2.0 - body.corner.radius).max(1.5) };
    let (low, high) = match body.buttons.iter().find(|k| k.side == Side::Left) {
        Some(k) => (-flat + 0.5, k.at - k.length / 2.0 - 1.0),
        None => (-flat + 0.5, flat - 0.5),
    };
    let length = (high - low).min(10.0);
    if length < 2.0 {
        return Vec::new();
    }
    let y = (low + high) / 2.0;
    let z = (0.08 * t).min(0.8);
    [z, -z].map(|z| Block::new(Role::Trim, [-w / 2.0 + 0.25, y, z], [0.8, length, 0.7], Corner::round(0.35), 0.1)).to_vec()
}

/// The back crystal a watch's sensors sit under: a shallow glass dome on the back.
fn back_crystal(t: f32, diameter: f32) -> Block {
    let mut dome = Block::on_back(Role::Lens, [0.0, 0.0], -t / 2.0, diameter, DOME, 0.3);
    dome.bevel = 0.8;
    dome
}

/// A Wear OS watch's back (a Pixel Watch's): the dark sensor dome in a polished collar, the
/// heart-rate sensors in its middle and the four charging pins below them.
fn wear_back(t: f32, dome: f32) -> Vec<Block> {
    let mut out = vec![back_crystal(t, dome), Block::on_back(Role::Polish, [0.0, 0.0], -t / 2.0, dome + 1.8, 0.45, 0.3)];
    let top = -t / 2.0 - DOME;
    out.extend(sensors(top, dome));
    for i in 0..4 {
        out.push(Block::on_back(Role::Polish, [-3.3 + 2.2 * i as f32, -0.30 * dome], top, 1.1, 0.08, 0.1));
    }
    out
}

/// A watch with no published dimensions: the screen at its density in a generic case, round
/// for a round screen (a crown at 3 o'clock and a side button below it), else rounded (a crown
/// and a button), with lugs and a band top and bottom.
pub(super) fn generic(g: &Spec) -> Option<Body> {
    // Screen corner radius for a rounded screen.
    let screen = g.screen(6.0);
    let mut body = wear_case(g.platform, g.id, g.name.clone(), screen, Source::Generic(GENERIC), 3.5);
    let [w, h, _] = body.size;
    // Apple Watch bands by case height as the rows' ([`apple_band`]); a Wear OS band is about
    // half the case's narrower side (an estimate), 16 to 24mm.
    let band = if g.platform == Platform::Ios { apple_band(h) } else { (w.min(h) * 0.5).clamp(16.0, 24.0).round() };
    with_band(&mut body, band);
    Some(body)
}

/// The case, bump, crown and buttons around a watch screen: `side` is the bezel to the case's
/// edge, mm. Round screens get a round case.
fn wear_case(platform: Platform, id: &str, name: String, screen: Screen, source: Source, side: f32) -> Body {
    let round = screen.shape == Shape::Round;
    // A round case is a pebble: a crystal that domes from the screen's edge down to a band half
    // way through its thickness. A square one is flatter.
    let (t, bevel) = if round { (12.3, (side - MIN_RADIUS - 0.1).min(4.4)) } else { (11.0, (side - MIN_RADIUS - 0.1).min(2.6)) };
    let [sw, sh] = screen.size();
    let (size, corner) = if round {
        let d = sw.max(sh) + 2.0 * side;
        ([d, d, t], Corner::round(d / 2.0))
    } else {
        let corner = if screen.shape == Shape::Rounded {
            Corner::continuous(screen.corner_radius.max(2.0) + side)
        } else {
            Corner::round(2.0 + side)
        };
        ([sw + 2.0 * side, sh + 2.0 * side, t], corner)
    };
    let [w, h, _] = size;
    let buttons = if round {
        vec![round_side_button(w / 2.0)]
    } else {
        vec![Button { name: "button", side: Side::Right, at: -0.2 * h, length: 0.17 * h, depth: 0.3, width: 2.8 }]
    };
    let crown = Crown { side: Side::Right, at: if round { 0.0 } else { 0.1 * h }, diameter: 6.0, length: 2.2 };
    let mut body = Body {
        id: id.to_owned(),
        aliases: Vec::new(),
        name,
        platform,
        form_factor: FormFactor::Watch,
        source,
        size,
        corner,
        bevel,
        screens: vec![screen],
        bump: None,
        buttons,
        crown: Some(crown),
        fold: None,
        extras: wear_back(t, 0.62 * w.min(h)),
        rings: Vec::new(),
        sculpts: Vec::new(),
        finish: WEAR_CASE,
    };
    let slots = speaker_slots(&body);
    body.extras.extend(slots);
    body
}

/// The side button of a round Wear OS case, below the crown at 3 o'clock (Pixel Watch style).
/// The mesh sets a key into the case's outline where the key is, so it follows the circle.
fn round_side_button(radius: f32) -> Button {
    Button { name: "button", side: Side::Right, at: -0.17 * 2.0 * radius, length: 0.12 * 2.0 * radius, depth: 0.45, width: 2.8 }
}

/// How far a case's outline stands in from its bounding box at a distance `x` from the center
/// line, at the top and bottom edges, mm (corners taken as circular arcs).
fn edge_inset(size: [f32; 3], corner: Corner, x: f32) -> f32 {
    let r = corner.radius;
    let dx = x - (size[0] / 2.0 - r);
    if dx <= 0.0 {
        0.0
    } else {
        r - (r * r - {
            let d = dx.min(r);
            d * d
        })
        .sqrt()
    }
}

/// Puts the band's parts first among `body`'s extras (the checks and the scene find the lug there).
fn with_band(body: &mut Body, band: f32) {
    let mut extras = straps(body, band);
    extras.append(&mut body.extras);
    body.extras = extras;
}

/// How many segments each end of the band is drawn as, and how long each is, mm.
const BAND_SEGMENTS: usize = 7;
const BAND_SEGMENT: f32 = 7.0;

/// The lugs and the band, above and below the case: for each end a lug that sinks into the case
/// (past the outline's inset at the band's edge), then the band as [`BAND_SEGMENTS`] flat
/// segments that lean further back one after another, so it drapes away behind the case the way
/// a band hangs on a stand.
fn straps(body: &Body, band: f32) -> Vec<Block> {
    let [w, h, t] = body.size;
    let inset = edge_inset(body.size, body.corner, band / 2.0);
    // The lug reaches 3mm past the case's edge at the center line; the band starts inside it.
    let (lug_len, lug_t) = (inset + 1.5 + 3.0, 0.5 * t);
    let band_t = 2.6;
    let strap_w = band.min(w - 4.0);
    let corner = Corner::round(1.2);
    let mut out = Vec::new();
    for sign in [1.0, -1.0] {
        let edge = sign * h / 2.0;
        // From 1.5mm + inset inside the edge, 3mm beyond it.
        let lug_mid = edge + sign * (3.0 - lug_len / 2.0);
        out.push(Block::new(Role::Strap, [0.0, lug_mid, -0.1 * t], [strap_w, lug_len, lug_t], corner, 1.0));
        // The band leaves the lug's end and leans back a little more with every segment.
        let (mut y, mut z) = (edge + sign * 2.0, -0.1 * t);
        for i in 0..BAND_SEGMENTS {
            let lean = (8.0 + 12.0 * i as f32).to_radians();
            let (dy, dz) = (sign * lean.cos(), -lean.sin());
            let center = [0.0, y + dy * BAND_SEGMENT / 2.0, z + dz * BAND_SEGMENT / 2.0];
            // Each overlaps the last by its thickness, so the bend shows no gap.
            let size = [strap_w - 1.0, BAND_SEGMENT + band_t, band_t];
            out.push(Block { tilt: sign * lean, ..Block::new(Role::Strap, center, size, corner, 1.0) });
            (y, z) = (y + dy * BAND_SEGMENT, z + dz * BAND_SEGMENT);
        }
    }
    out
}

// What holds on every platform: screens, shapes, strap clearances. The fingerprint pins are in
// `tests`.
#[cfg(test)]
mod checks {
    use super::*;
    use sim_core::form_factor::Kind;

    /// The bodies the pins and checks below run over: the table's watches, the generic Wear OS
    /// shapes, a small round Wear OS and an Apple Watch the table doesn't list.
    pub(super) fn watch_bodies() -> Vec<Arc<Body>> {
        let watch = Kind::new(Platform::Android, FormFactor::Watch).expect("Wear OS").profile();
        let with_shape = |shape| {
            let mut p = watch.clone();
            p.shape = shape;
            for_profile(&p).expect("a watch")
        };
        let apple = DeviceTypeInfo {
            identifier: "com.apple.CoreSimulator.SimDeviceType.Apple-Watch-Series-12-46mm".into(),
            name: "Apple Watch Series 12 (46mm)".into(),
            model: String::new(),
            product_family: "Apple Watch".into(),
            screen_width: 416.0,
            screen_height: 496.0,
            screen_scale: 2.0,
            platform: Platform::Ios,
            form_factor: Some(FormFactor::Watch),
        };
        let mut bodies: Vec<Arc<Body>> = all().iter().filter(|b| b.form_factor == FormFactor::Watch).cloned().collect();
        bodies.extend([
            with_shape(Shape::Rectangle),
            with_shape(Shape::Rounded),
            for_profile(&watch.with_screen(384, 384, Density::Dpi(320))).expect("a small round watch"),
            for_apple_type(&apple).expect("an unlisted Apple Watch"),
        ]);
        bodies
    }

    fn box_xy(x: f32, y: f32, w: f32, h: f32) -> [f32; 4] {
        [x - w / 2.0, x + w / 2.0, y - h / 2.0, y + h / 2.0]
    }

    fn overlap(a: [f32; 4], b: [f32; 4]) -> bool {
        a[0] < b[1] && b[0] < a[1] && a[2] < b[3] && b[2] < a[3]
    }

    /// The crown's and each button's footprint on the front view, body coordinates.
    fn key_boxes(b: &Body) -> Vec<(&'static str, [f32; 4])> {
        let mut keys: Vec<(&'static str, Side, f32, f32, f32)> =
            b.buttons.iter().map(|k| (k.name, k.side, k.at, k.length, k.depth)).collect();
        if let Some(c) = &b.crown {
            keys.push(("crown", c.side, c.at, c.diameter, c.length));
        }
        keys.into_iter()
            .map(|(name, side, at, along, out)| {
                let [w, h, _] = b.size;
                let r = match side {
                    Side::Right => box_xy(w / 2.0 + out / 2.0, at, out, along),
                    Side::Left => box_xy(-w / 2.0 - out / 2.0, at, out, along),
                    Side::Top => box_xy(at, h / 2.0 + out / 2.0, along, out),
                    Side::Bottom => box_xy(at, -h / 2.0 - out / 2.0, along, out),
                };
                (name, r)
            })
            .collect()
    }

    const SDK_WEAR: &[(&str, (u32, u32), bool)] = &[
        ("wearos_small_round", (384, 384), true),
        ("wearos_large_round", (454, 454), true),
        ("wearos_xl_round", (480, 480), true),
        ("wearos_square", (360, 360), false),
        ("wearos_rect", (402, 476), false),
    ];

    #[test]
    fn sdk_wear_profiles_have_rows_that_match_the_screen_simee_reports() {
        for &(id, px, round) in SDK_WEAR {
            let b = get(id).unwrap_or_else(|| panic!("{id} has a row"));
            assert_eq!((b.platform, b.form_factor), (Platform::Android, FormFactor::Watch), "{id}");
            let s = &b.screens[0];
            assert_eq!(s.px, px, "{id}");
            assert_eq!(s.shape, if round { Shape::Round } else { Shape::Rectangle }, "{id}");
            let [w, h] = s.size();
            assert!((w / h - px.0 as f32 / px.1 as f32).abs() < 1e-4, "{id}: aspect");
            assert!((s.ppi - 320.0).abs() < 1e-3, "{id}: xhdpi");
            // The AVD simee builds from that profile shows the row's screen.
            let mut profile =
                Kind::new(Platform::Android, FormFactor::Watch).expect("Wear OS").profile().with_screen(px.0, px.1, Density::Dpi(320));
            profile.shape = s.shape;
            let avd = for_android(id, &profile).expect("a body");
            assert_eq!(avd.id, id, "an AVD with this hardware profile gets its row");
        }
    }

    #[test]
    fn a_round_screen_is_a_circle() {
        let mut round = 0;
        for b in watch_bodies() {
            let s = &b.screens[0];
            if s.shape != Shape::Round {
                continue;
            }
            round += 1;
            let [w, h] = s.size();
            assert!((w - h).abs() < 1e-3, "{}: square bounds", b.id);
            assert!((s.corner_radius - w / 2.0).abs() < 1e-3, "{}: corner radius is the radius", b.id);
            // The case is a circle around it, the screen inside.
            assert!((b.size[0] - b.size[1]).abs() < 1e-3 && (b.corner.radius - b.size[0] / 2.0).abs() < 1e-3, "{}", b.id);
            assert!(w < b.size[0], "{}: screen inside the case", b.id);
        }
        assert!(round >= 5, "the round watches were checked: {round}");
    }

    #[test]
    fn round_wear_os_has_a_side_button_below_the_crown() {
        for &(id, _, round) in SDK_WEAR.iter().filter(|w| w.2) {
            let b = get(id).expect("row");
            assert!(round);
            let crown = b.crown.expect("crown");
            let key = b.buttons.iter().find(|k| k.name == "button").unwrap_or_else(|| panic!("{id}: a side button"));
            assert_eq!((key.side, crown.side), (Side::Right, Side::Right), "{id}");
            assert!(key.at + key.length / 2.0 < crown.at - crown.diameter / 2.0, "{id}: below the crown, not touching it");
            // The mesh sets it into the circle where it is: it only says how far it stands proud.
            assert!((0.2..=1.0).contains(&key.depth), "{id}: stands {} mm proud", key.depth);
        }
        let g = for_profile(&Kind::new(Platform::Android, FormFactor::Watch).expect("Wear OS").profile()).expect("generic");
        assert!(g.buttons.iter().any(|k| k.name == "button"), "the generic round Wear OS watch has one too");
    }

    /// A body's band: its lugs and segments.
    fn band(b: &Body) -> Vec<&Block> {
        b.extras.iter().filter(|x| x.role == Role::Strap).collect()
    }

    #[test]
    fn the_band_is_a_lug_and_draped_segments_above_and_below_clear_of_the_keys() {
        for b in watch_bodies() {
            let id = &b.id;
            let band = band(&b);
            assert_eq!(band.len(), 2 * (1 + BAND_SEGMENTS), "{id}: a lug and the band's segments at each end");
            assert!(b.extras.iter().take(band.len()).all(|x| x.role == Role::Strap), "{id}: the band comes first");
            let [w, h, t] = b.size;
            let keys = key_boxes(&b);
            let (mut up, mut down) = (0, 0);
            for x in &band {
                let r = box_xy(x.center[0], x.center[1], x.size[0], x.size[1]);
                assert!(x.size[0] < w, "{id}: narrower than the case");
                assert!(x.size[2] <= t, "{id}: within the case's thickness");
                assert!(x.center[0].abs() < 1e-6, "{id}: on the center line");
                if x.center[1] > 0.0 {
                    up += 1;
                } else {
                    down += 1;
                }
                for (name, k) in &keys {
                    assert!(!overlap(r, *k), "{id}: band block at {:?} touches the {name}", x.center);
                }
            }
            assert_eq!(up, down, "{id}");
            // Each end: an upright lug, then segments that lean back further one after another,
            // each starting where the last ended, the same on both ends.
            for (sign, end) in [(1.0, &band[..band.len() / 2]), (-1.0, &band[band.len() / 2..])] {
                assert_eq!(end[0].tilt, 0.0, "{id}: the lug is upright");
                let mut last = 0.0;
                for x in &end[1..] {
                    let lean = sign * x.tilt;
                    assert!(lean > last && lean < std::f32::consts::FRAC_PI_2, "{id}: leans {lean} after {last}");
                    assert!(x.center[2] < end[0].center[2] + 1e-3, "{id}: behind the lug");
                    last = lean;
                }
                let far = end.last().expect("a segment");
                assert!(sign * far.center[1] > h / 2.0 + 15.0, "{id}: the band goes well past the case");
            }
            for (a, z) in band[..band.len() / 2].iter().zip(&band[band.len() / 2..]) {
                assert!((a.center[1] + z.center[1]).abs() < 1e-4 && (a.center[2] - z.center[2]).abs() < 1e-4, "{id}: symmetric");
            }
            // The sensors' crystal is on the back, in the middle.
            let crystal = b.extras.iter().find(|x| x.role == Role::Lens).unwrap_or_else(|| panic!("{id}: a back crystal"));
            assert!(crystal.center[2] < 0.0 && crystal.center[0] == 0.0 && crystal.center[1] == 0.0, "{id}");
        }
    }

    #[test]
    fn an_ultra_has_a_crown_guard_and_a_flat_crystal() {
        for id in ["Apple-Watch-Ultra-2-49mm", "Apple-Watch-Ultra-3-49mm"] {
            let b = get(id).expect("row");
            assert!(!b.finish.glass_wraps && b.finish.frame == Surface::Titanium, "{id}");
            let guard = b.extras.iter().find(|x| x.role == Role::Bump).unwrap_or_else(|| panic!("{id}: a crown guard"));
            let reach = guard.center[0] + guard.size[0] / 2.0 - b.size[0] / 2.0;
            assert!(reach > 1.0, "{id}: stands {reach} mm off the right side");
            let crown = b.crown.expect("crown");
            let side = b.buttons.iter().find(|k| k.name == "side").expect("side button");
            assert!(crown.length > reach && side.depth > reach, "{id}: the crown and side button stand out of the guard");
        }
        // The others' crystal curves down to the band.
        assert!(get("Apple-Watch-Series-10-46mm").expect("row").finish.glass_wraps);
        assert!(get("wearos_large_round").expect("row").finish.glass_wraps);
    }

    #[test]
    fn the_lug_covers_the_case_outline_at_its_edges() {
        // On a round case the outline curves away from the lug's corners: the lug must still
        // reach the circle there, or a gap shows between lug and case.
        for b in watch_bodies() {
            let lug = &b.extras[0];
            let half = lug.size[0] / 2.0;
            let inner = lug.center[1] - lug.size[1] / 2.0;
            let outline = b.size[1] / 2.0 - edge_inset(b.size, b.corner, half);
            assert!(inner < outline - 1.0, "{}: lug starts at {inner}, the outline is at {outline}", b.id);
        }
    }

    #[test]
    fn apple_straps_use_the_band_families() {
        let width = |id: &str| get(id).expect("row").extras[1].size[0];
        // Stubs are a millimeter narrower than the lugs.
        assert_eq!(width("Apple-Watch-Series-10-42mm"), 19.0);
        assert_eq!(width("Apple-Watch-SE-40mm-2nd-generation"), 19.0);
        assert_eq!(width("Apple-Watch-Series-10-46mm"), 21.0);
        assert_eq!(width("Apple-Watch-Ultra-3-49mm"), 21.0);
    }

    #[test]
    fn newer_apple_watches_are_listed() {
        let u3 = get("Apple-Watch-Ultra-3-49mm").expect("Ultra 3");
        assert!(u3.shows((422, 514)));
        assert!(u3.buttons.iter().any(|k| k.name == "action"));
        for id in ["Apple-Watch-SE-3-44mm", "Apple-Watch-SE-3-40mm"] {
            assert!(get(id).is_some(), "{id}");
        }
    }
}

// The pins hash a body's fields on the shared fingerprint's grid (#1532), so every host takes the
// same values and they run everywhere (#1557).
#[cfg(test)]
mod tests {
    use super::checks::watch_bodies;
    use super::*;
    use crate::body::tests::{FINE, floats_on_grid};

    /// FNV-1a over a body's every field (its `Debug`), each float on the grid first. Not the mesh,
    /// as `super::super::tests::fingerprint` also takes: the shared mesh tests cover the triangles.
    fn fingerprint(b: &Body) -> u64 {
        let fields = format!("{b:?}").replace(", rings: []", "").replace(", sculpts: []", "");
        floats_on_grid(&fields, FINE).bytes().fold(0xcbf2_9ce4_8422_2325, |h: u64, x| (h ^ u64::from(x)).wrapping_mul(0x0100_0000_01b3))
    }

    /// Every watch body's fields. #500 pinned these (with their meshes) as the code moved out of
    /// `table.rs`; straps, the round side button and the new rows (#501) changed them on purpose,
    /// and #1557 retook them on the grid. A change here is a change to a watch's look: update the
    /// values with the change.
    #[test]
    fn watch_body_fingerprints() {
        assert!(PINS.windows(2).all(|w| w[0].0 < w[1].0), "PINS is sorted by id, one entry a line");
        let bodies = watch_bodies();
        let by_id: std::collections::HashMap<&str, u64> = bodies.iter().map(|b| (b.id.as_str(), fingerprint(b))).collect();
        assert_eq!(by_id.len(), PINS.len(), "every watch body has one pin");
        let got: Vec<(&str, u64)> = PINS.iter().map(|&(id, _)| (id, by_id.get(id).copied().unwrap_or_default())).collect();
        assert_eq!(got, PINS, "{got:#x?}");
    }

    const PINS: &[(&str, u64)] = &[
        ("Apple-Watch-SE-3-40mm", 0x892cda4125708188),
        ("Apple-Watch-SE-3-44mm", 0xb26d9eee81c8b9e7),
        ("Apple-Watch-SE-40mm-2nd-generation", 0xfee24c601e50efb2),
        ("Apple-Watch-SE-44mm-2nd-generation", 0x4b1725b7662ea595),
        ("Apple-Watch-Series-10-42mm", 0x8daf3a3b9a4963ff),
        ("Apple-Watch-Series-10-46mm", 0x6e55ca2aeb70a987),
        ("Apple-Watch-Series-11-42mm", 0x8b61caea5f6aa58f),
        ("Apple-Watch-Series-11-46mm", 0x8b89f3c952ce33c3),
        ("Apple-Watch-Ultra-2-49mm", 0x56999b32b8dbaaec),
        ("Apple-Watch-Ultra-3-49mm", 0xba93cc4036d22239),
        ("android-watch-384x384-320dpi-round", 0xd947398f9e82a17d),
        ("android-watch-454x454-320dpi-rectangle", 0x9c28c9edfa2dcb91),
        ("android-watch-454x454-320dpi-round", 0x3fb994af01792a90),
        ("android-watch-454x454-320dpi-rounded", 0x404b23c4ee681b9e),
        ("ios-watch-416x496-2x-rounded", 0x3b5ed3b914672ce8),
        ("wearos_large_round", 0xf62bf60d11155869),
        ("wearos_rect", 0x2d1e1f25dde9d175),
        ("wearos_small_round", 0x568c0ef7d12dded6),
        ("wearos_square", 0xf2d8f6128ac382dd),
        ("wearos_xl_round", 0x6b4060aa60922243),
    ];
}
