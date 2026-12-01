//! Car head-unit bodies (Android Automotive, CarPlay): a housing around the screen at its
//! density, a front strip of keys and a rotary knob, and the dash surround it sits in.
//!
//! The form factor's module, as [`super::table`] asks of each: [`ENABLED`], [`rows`] and
//! [`generic`]. The keys (home, back, volume) are `Role::Button` [`super::Block`]s on the front
//! face, the knob a round `Role::Knob`, and the dash a `Role::Trim` slab behind the unit with vent
//! slots (more `Trim`), matching [`crate::form_factor::InputMethod::HeadUnit`]. The desktop's
//! `carplay` scene shows the device type `CarPlay-800x480` in the iPhone's place, and the
//! `carplay-pair` scene beside the iPhone.
//!
//! Nobody publishes a head unit's casing, so every body here is an estimate around a screen: the
//! housing is the screen in even bezels over a control strip, the dash a generic surround.

use super::table::{GENERIC, Spec, reference_shape};
use super::*;
use super::{interior, mesh};

/// Car head units have bodies ([`super::has_body`]).
pub(super) const ENABLED: bool = true;

/// The generic body's screen is drawn at the dpi simee reports: a head unit is as big as its
/// pixels at that density say.
#[cfg(test)]
pub(super) const SIZES_BY_DPI: bool = true;

const AAOS: &str = "Android SDK automotive.xml hardware profiles (developer.android.com/training/cars/testing/emulator): \
     the screen's pixel size; density, housing, keys, knob and dash estimated";
const CARPLAY: &str = "CarPlay's 800x480 minimum display (Apple CarPlay guidelines) at a nominal 7.5 inch head unit; \
     housing, keys, knob and dash estimated";

/// A listed head unit: its screen as the profile gives it and the density it is drawn at.
struct Unit {
    id: &'static str,
    name: &'static str,
    platform: Platform,
    px: (u32, u32),
    ppi: f32,
    /// The diagonal the SDK profile gives, inches: the row publishes its screen. None where only
    /// a density is known (or estimated), and the row is `Generic`.
    diagonal: Option<f32>,
    source: &'static str,
}

/// The SDK's automotive profiles (landscape, portrait, ultrawide) and CarPlay's reference
/// display. The 1024p profile gives a diagonal (8.4 inches), so its density is the one that makes
/// its pixels that size. The others give a density in `automotive.xml` (ldpi 120 for the 1080p
/// landscape and portrait profiles, mdpi 160 for the large portrait); the ultrawide's 240 and
/// CarPlay's 7.5 inch panel are estimates. Those rows are `Generic`.
const UNITS: [Unit; 7] = [
    Unit {
        id: "automotive_1024p_landscape",
        name: "Automotive (1024p landscape)",
        platform: Platform::Android,
        px: (1024, 768),
        ppi: 152.38,
        diagonal: Some(8.4),
        source: AAOS,
    },
    Unit {
        id: "automotive_1080p_landscape",
        name: "Automotive (1080p landscape)",
        platform: Platform::Android,
        px: (1080, 600),
        ppi: 120.0,
        diagonal: None,
        source: AAOS,
    },
    Unit {
        id: "automotive_portrait",
        name: "Automotive Portrait",
        platform: Platform::Android,
        px: (800, 1280),
        ppi: 120.0,
        diagonal: None,
        source: AAOS,
    },
    Unit {
        id: "automotive_large_portrait",
        name: "Automotive Large Portrait",
        platform: Platform::Android,
        px: (1280, 1606),
        ppi: 160.0,
        diagonal: None,
        source: AAOS,
    },
    Unit {
        id: "automotive_ultrawide",
        name: "Automotive Ultrawide",
        platform: Platform::Android,
        px: (3904, 1320),
        ppi: 240.0,
        diagonal: None,
        source: AAOS,
    },
    // 800x480 is 933 px on the diagonal: 7.5 inches is 124.4 ppi.
    Unit {
        id: "CarPlay-800x480",
        name: "CarPlay (800x480)",
        platform: Platform::Ios,
        px: (800, 480),
        ppi: CARPLAY_PPI,
        diagonal: None,
        source: CARPLAY,
    },
    // An iOS 27 runtime's car display (carplay::IOS27_WIDTH): the same height and density, narrower.
    Unit {
        id: "CarPlay-720x480",
        name: "CarPlay (720x480)",
        platform: Platform::Ios,
        px: (720, 480),
        ppi: CARPLAY_PPI,
        diagonal: None,
        source: CARPLAY,
    },
];

/// The density a CarPlay display is drawn at, pixels per inch: 800x480 on a nominal 7.5 inch panel.
/// A generic CarPlay body takes it whatever density the simulator reports (a scale factor says
/// nothing about the glass's size).
const CARPLAY_PPI: f32 = 124.4;

/// The head-unit rows of the table.
pub(super) fn rows() -> Vec<Body> {
    let mut rows: Vec<Body> = UNITS
        .iter()
        .map(|u| {
            let shape = reference_shape(u.platform, FormFactor::Auto);
            let (source, published) = match u.diagonal {
                Some(inches) => (Source::Published(u.source), Some(Published::Diagonal(inches))),
                None => (Source::Generic(u.source), None),
            };
            head_unit(u.id, u.name, u.platform, source, published, u.px, u.ppi, shape)
        })
        .collect();
    // The unit alone, for a scene that stands it beside an iPhone at real size (#506): a cabin
    // round it would make the phone a speck.
    let carplay = rows.iter().find(|b| b.id == "CarPlay-800x480").expect("the CarPlay row").clone();
    rows.push(Body {
        id: PAIR_UNIT.into(),
        name: "CarPlay (800x480), unit alone".into(),
        extras: Vec::new(),
        rings: Vec::new(),
        ..carplay
    });
    rows
}

/// The id of the CarPlay head unit without its cabin (a row of the table).
pub const PAIR_UNIT: &str = "CarPlay-800x480-unit";

/// A head unit with no row: the screen at its density in the same housing, keys, knob and dash.
pub(super) fn generic(g: &Spec) -> Option<Body> {
    let ppi = if g.platform == Platform::Ios { CARPLAY_PPI } else { g.ppi };
    Some(head_unit(g.id, &g.name, g.platform, Source::Generic(GENERIC), None, g.px, ppi, g.shape))
}

/// The even bezel round the display, mm: the glass border between the display's edge and the
/// housing's, the same on all four sides.
pub(super) const BEZEL: f32 = 4.5;
/// The housing's depth, mm.
const DEPTH: f32 = 30.0;

/// A head unit: the display set in a thin even bezel of glass whose outer corner is the display's
/// own radius plus the bezel (the two outlines concentric), in the cabin round it
/// ([`super::interior`]). The opening in the glass is the display's rect exactly, so the screen
/// fills it edge to edge at the aspect of its pixels.
#[allow(clippy::too_many_arguments)]
fn head_unit(
    id: &str,
    name: &str,
    platform: Platform,
    source: Source,
    published: Option<Published>,
    px: (u32, u32),
    ppi: f32,
    shape: Shape,
) -> Body {
    let spec = Spec { id, name: name.to_owned(), platform, form_factor: FormFactor::Auto, px, ppi, shape, image_tag: "" };
    let mut screen = spec.screen(2.0);
    screen.published = published;
    let [sw, sh] = screen.size();
    let (w, h) = (sw + 2.0 * BEZEL, sh + 2.0 * BEZEL);
    let radius = mesh::opening_radius(&screen, 2.0) + BEZEL;
    let cabin = interior::cabin(w, h, DEPTH);
    Body {
        id: id.to_owned(),
        aliases: Vec::new(),
        name: name.to_owned(),
        platform,
        form_factor: FormFactor::Auto,
        source,
        size: [w, h, DEPTH],
        corner: Corner { radius, exponent: 2.0 },
        bevel: 1.5,
        screens: vec![screen],
        bump: None,
        buttons: Vec::new(),
        crown: None,
        fold: None,
        extras: cabin.blocks,
        rings: cabin.rings,
        // Gloss black glass over the display and a dark molded back.
        finish: Finish::new(Surface::Plastic, [0.016, 0.016, 0.018], Surface::Plastic, [0.02, 0.02, 0.022]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::form_factor::Kind;

    fn close(a: f32, b: f32, tolerance: f32) -> bool {
        (a - b).abs() <= tolerance
    }

    /// Every listed head unit with its cabin.
    fn cabins() -> Vec<Arc<Body>> {
        all().iter().filter(|b| b.form_factor == FormFactor::Auto && b.id != PAIR_UNIT).cloned().collect()
    }

    fn unit(id: &str) -> Arc<Body> {
        get(id).unwrap_or_else(|| panic!("{id} has a row"))
    }

    /// Whether a block's footprint (x, y) overlaps a screen's rect.
    fn overlaps(x: &Block, s: &Screen) -> bool {
        let [l, r, b, t] = s.rect();
        let (xl, xr) = (x.center[0] - x.size[0] / 2.0, x.center[0] + x.size[0] / 2.0);
        let (yb, yt) = (x.center[1] - x.size[1] / 2.0, x.center[1] + x.size[1] / 2.0);
        xl < r && xr > l && yb < t && yt > b
    }

    #[test]
    fn the_default_head_unit_is_the_screen_at_its_density() {
        let b = unit("automotive_1024p_landscape");
        let s = &b.screens[0];
        assert_eq!(s.px, (1024, 768));
        let [w, h] = s.size();
        // The SDK's 8.4 inch diagonal: 170.7 x 128.0 mm.
        assert!(close(w, 170.7, 0.1) && close(h, 128.0, 0.1), "{w}x{h}");
        assert!(close(s.diagonal_inches(), 8.4, 0.01));
        assert!(close(w / h, 4.0 / 3.0, 1e-3));
        // The housing is the screen plus its bezels and the control strip.
        assert!(b.size[0] > w && b.size[1] > h);
        assert!(b.shows((1024, 768)));
    }

    #[test]
    fn every_row_draws_its_own_pixels_in_its_housing() {
        for u in &UNITS {
            let b = unit(u.id);
            assert_eq!(b.platform, u.platform);
            let s = &b.screens[0];
            assert_eq!(s.px, u.px, "{}", b.id);
            let [l, r, bottom, t] = s.rect();
            let [w, h, _] = b.size;
            assert!(l > -w / 2.0 && r < w / 2.0 && bottom > -h / 2.0 && t < h / 2.0, "{}: the screen is in the housing", b.id);
        }
        // Landscape, portrait and ultrawide are all there.
        let aspect = |id: &str| {
            let [w, h] = unit(id).screens[0].size();
            w / h
        };
        assert!(aspect("automotive_1080p_landscape") > 1.0 && aspect("automotive_portrait") < 1.0 && aspect("automotive_ultrawide") > 2.5);
        // CarPlay's 800x480 at a nominal 7.5 inch panel.
        let carplay = unit("CarPlay-800x480");
        assert_eq!(carplay.platform, Platform::Ios);
        assert!(close(carplay.screens[0].diagonal_inches(), 7.5, 0.05));
        assert!(carplay.screens[0].diagonal_inches() > 7.0 && carplay.screens[0].diagonal_inches() < 8.0);
    }

    #[test]
    fn keys_and_knob_stand_clear_of_the_screen_on_the_stack_below_it() {
        for b in cabins().into_iter().chain(generic_units()) {
            let s = &b.screens[0];
            let count = |role| b.extras.iter().filter(|x| x.role == role).count();
            assert_eq!((count(Role::Button), count(Role::Knob)), (3, 1), "{}: home, back, volume and a knob", b.id);
            let [_, _, bottom, _] = s.rect();
            let controls: Vec<&Block> = b.extras.iter().filter(|x| x.role == Role::Button).collect();
            // The stack's panel under the display: each control sits on its face and stands off it.
            for x in b.extras.iter().filter(|x| matches!(x.role, Role::Button | Role::Knob)) {
                assert!(!overlaps(x, s), "{}: {:?} at {:?} is clear of the screen", b.id, x.role, x.center);
                assert!(x.center[1] + x.size[1] / 2.0 < bottom, "{}: {:?} is under the display", b.id, x.role);
                let on = |p: &&Block| {
                    p.role == Role::Leather
                        && (p.center[0] - x.center[0]).abs() + x.size[0] / 2.0 < p.size[0] / 2.0
                        && (p.center[1] - x.center[1]).abs() + x.size[1] / 2.0 < p.size[1] / 2.0
                };
                let panel = b.extras.iter().find(on).unwrap_or_else(|| panic!("{}: {:?} is on a panel", b.id, x.role));
                let face = panel.center[2] + panel.size[2] / 2.0;
                assert!(
                    x.center[2] + x.size[2] / 2.0 > face && x.center[2] - x.size[2] / 2.0 < face,
                    "{}: {:?} stands off the panel's face",
                    b.id,
                    x.role
                );
            }
            // No two controls touch, even on a narrow unit.
            let knob = b.extras.iter().find(|x| x.role == Role::Knob).expect("knob");
            let controls: Vec<&Block> = controls.into_iter().chain([knob]).collect();
            for (i, a) in controls.iter().enumerate() {
                for c in &controls[i + 1..] {
                    let apart = (a.center[0] - c.center[0]).abs() >= (a.size[0] + c.size[0]) / 2.0;
                    assert!(apart, "{}: {:?} at {:?} touches {:?} at {:?}", b.id, a.role, a.center, c.role, c.center);
                }
            }
            assert_eq!(knob.size[0], knob.size[1], "{}: the knob is round", b.id);
            assert_eq!(knob.corner.radius, knob.size[0] / 2.0);
        }
    }

    /// The cabin: every layer a dash has, behind the unit's front, within a reach that keeps the
    /// screen big in the 3D view's stage.
    #[test]
    fn the_cabin_has_a_dash_cluster_wheel_console_vents_trim_light_and_a_windshield() {
        for b in cabins().into_iter().chain(generic_units()) {
            let has = |role| b.extras.iter().any(|x| x.role == role) || b.rings.iter().any(|r| r.role == role);
            for (role, what) in [
                (Role::Trim, "the dash"),
                (Role::Leather, "leather"),
                (Role::GlossBlack, "glossy black glass"),
                (Role::Metal, "brushed aluminum"),
                (Role::Titanium, "titanium trim"),
                (Role::Light, "ambient light"),
                (Role::Gauge, "the cluster"),
                (Role::Window, "the windshield"),
                (Role::Detail, "vent slats"),
                (Role::Knob, "the knob"),
            ] {
                assert!(has(role), "{}: no {what}", b.id);
            }
            assert!(b.rings.iter().any(|r| r.role == Role::Leather && r.radius > 30.0), "{}: a steering wheel", b.id);
            let wheel = b.rings.iter().find(|r| r.role == Role::Leather).expect("wheel");
            assert!(wheel.flat > 0.5 && wheel.flat < 1.0, "{}: a flat-bottomed wheel", b.id);
            // The titanium line sweeps down the passenger's side: an open arc.
            assert!(b.rings.iter().any(|r| r.role == Role::Titanium && r.arc[1] - r.arc[0] < 1.0), "{}: the sweep", b.id);
            let cluster = b.extras.iter().find(|x| x.role == Role::Gauge).expect("cluster");
            assert!(cluster.center[0] < -b.size[0] / 2.0, "{}: the cluster is on the driver's side of the unit", b.id);
            assert!(close(wheel.center[0], cluster.center[0], 0.01), "{}: the wheel is in front of the cluster", b.id);
            assert!(wheel.center[2] > b.size[2] / 2.0, "{}: the wheel stands in front of the dash", b.id);
            // The windshield is behind the unit and above the crown.
            let glass = b.extras.iter().find(|x| x.role == Role::Window).expect("windshield");
            assert!(glass.center[2] + glass.size[2] / 2.0 < 0.0 && glass.center[1] > b.size[1] / 2.0, "{}", b.id);
            // The whole body stays within the reach the stage budgets for it.
            let u = interior::unit(b.size[0], b.size[1]);
            let reach = b.extras.iter().map(|x| x.center[0].abs() + x.size[0] / 2.0).fold(0.0, f32::max);
            assert!(reach < b.size[0] / 2.0 + (interior::SIDE_REACH + 0.1) * u, "{}: {reach} mm to the side", b.id);
            let (up, down) = b.extras.iter().fold((0.0f32, 0.0f32), |(up, down), x| {
                let half = x.size[1] / 2.0 * x.tilt.cos() + x.size[2] / 2.0 * x.tilt.sin().abs();
                (up.max(x.center[1] + half), down.min(x.center[1] - half))
            });
            assert!(up < b.size[1] / 2.0 + (interior::UP_REACH + 0.5) * u, "{}: {up} mm up", b.id);
            assert!(down > -b.size[1] / 2.0 - (interior::DOWN_REACH + 0.1) * u, "{}: {down} mm down", b.id);
        }
    }

    /// The display's opening is the display: for each CarPlay size and each Android unit, the
    /// screen part of the mesh covers the display's rect exactly, in a bezel of the same width on
    /// all four sides whose outer corner is the display's own radius plus the bezel.
    #[test]
    fn the_opening_is_the_display_in_a_thin_even_bezel() {
        const { assert!(BEZEL <= 5.0) };
        let carplay = Kind::new(Platform::Ios, FormFactor::Auto).expect("carplay").profile();
        let android = Kind::new(Platform::Android, FormFactor::Auto).expect("automotive").profile();
        // CarPlay's standard, iOS 27's, a wide and a portrait display; every Android unit; and an
        // Android display no row lists.
        let mut bodies: Vec<(String, Arc<Body>)> = [(800, 480), (720, 480), (1920, 720), (480, 800), (1280, 480)]
            .into_iter()
            .map(|px| (format!("carplay {px:?}"), for_carplay(px).expect("a head unit")))
            .collect();
        bodies.extend(UNITS.iter().filter(|u| u.platform == Platform::Android).map(|u| (u.id.to_owned(), unit(u.id))));
        bodies.push(("odd android".into(), for_profile(&android.with_screen(1920, 720, Density::Dpi(213))).expect("generic")));
        bodies.push(("carplay at scale 3".into(), for_profile(&carplay.with_screen(1920, 720, Density::Scale(3))).expect("generic")));
        for (what, b) in bodies {
            let s = &b.screens[0];
            let [w, h, _] = b.size;
            let [l, r, bottom, t] = s.rect();
            // The same bezel on the four sides, and a thin one: a few millimeters.
            let sides = [l + w / 2.0, w / 2.0 - r, bottom + h / 2.0, h / 2.0 - t];
            assert!(sides.iter().all(|d| close(*d, BEZEL, 1e-3)), "{what}: bezel {sides:?}");
            // The opening has the display's size: the screen part spans the rect, no more or less.
            let m = mesh(&b);
            let part = m.parts.iter().find(|p| p.role == Role::Screen(Display::Main)).expect("the screen");
            let (lo, hi) = (0..2).fold(([f32::MAX; 2], [f32::MIN; 2]), |(mut lo, mut hi), k| {
                for p in m.part_positions(part) {
                    lo[k] = lo[k].min(p[k]);
                    hi[k] = hi[k].max(p[k]);
                }
                (lo, hi)
            });
            assert!(
                close(lo[0], l, 1e-3) && close(hi[0], r, 1e-3) && close(lo[1], bottom, 1e-3) && close(hi[1], t, 1e-3),
                "{what}: {lo:?} {hi:?} vs {:?}",
                s.rect()
            );
            // Its aspect is the pixels' (never stretched).
            assert!(close((hi[0] - lo[0]) / (hi[1] - lo[1]), s.px.0 as f32 / s.px.1 as f32, 1e-3), "{what}: aspect");
            // The glass is flush with the screen: the screen face is the housing's front.
            let z = m.part_positions(part).iter().map(|p| p[2]).fold(f32::MIN, f32::max);
            assert!(close(z, b.size[2] / 2.0, 1e-4), "{what}: glass over the screen");
            // The outer corner is the display's radius and the bezel: concentric outlines.
            assert!(close(b.corner.radius, mesh::opening_radius(s, 2.0) + BEZEL, 1e-4), "{what}: corner {}", b.corner.radius);
            assert_eq!(b.corner.exponent, 2.0);
            // The screen is centered in its housing, not lifted over a strip.
            assert_eq!(s.center, [0.0, 0.0], "{what}");
        }
    }

    #[test]
    fn the_unit_alone_is_the_carplay_row_without_its_cabin() {
        let (row, alone) = (unit("CarPlay-800x480"), unit(PAIR_UNIT));
        assert!(alone.extras.is_empty() && alone.rings.is_empty() && !row.extras.is_empty());
        assert_eq!((alone.size, &alone.screens, alone.corner), (row.size, &row.screens, row.corner));
        // Asking for a CarPlay display's body gets the cabin's row, never the bare one.
        assert_eq!(for_carplay((800, 480)).expect("row").id, "CarPlay-800x480");
    }

    #[test]
    fn carplay_sizes_get_the_row_or_a_head_unit_at_their_own_aspect() {
        assert_eq!(for_carplay((800, 480)).expect("row").id, "CarPlay-800x480");
        assert_eq!(for_carplay((720, 480)).expect("row").id, "CarPlay-720x480");
        let wide = for_carplay((1920, 720)).expect("generic");
        assert!(matches!(wide.source, Source::Generic(_)) && wide.platform == Platform::Ios);
        // The nominal density, not the 2x scale's: a generic 800x480 is the row's 163 mm wide.
        let row = for_carplay((800, 480)).expect("row");
        assert!(close(for_carplay((800, 481)).expect("generic").screens[0].size()[0], row.screens[0].size()[0], 1e-3));
        assert!(close(wide.screens[0].size()[0] / wide.screens[0].size()[1], 1920.0 / 720.0, 1e-3));
        assert!(close(wide.screens[0].ppi, CARPLAY_PPI, 1e-4));
        assert!(for_carplay((0, 480)).is_none(), "no pixels, no body");
    }

    /// The low-detail level keeps the glass, the screen and the big parts, and leaves out the
    /// small ones: far fewer triangles for a scene of many devices or drawn in software.
    #[test]
    fn low_detail_is_a_fraction_of_the_triangles_with_the_same_screen() {
        for b in &cabins() {
            let (high, low) = (mesh_at(b, Detail::High), mesh_at(b, Detail::Low));
            assert!(
                high.indices.len() > 100_000 && high.indices.len() < 600_000,
                "{}: {} indices at high detail",
                b.id,
                high.indices.len()
            );
            assert!(low.indices.len() * 4 < high.indices.len(), "{}: {} vs {}", b.id, low.indices.len(), high.indices.len());
            assert!(low.parts.iter().all(|p| p.role != Role::Detail), "{}: no small parts at low detail", b.id);
            // Each part is a draw: the sports cabin (#1450) draws no more than the cabin before it
            // (67 parts at high detail and 52 at low, the unit's own included).
            assert!(high.parts.len() <= 67 && low.parts.len() <= 52, "{}: {} and {} parts", b.id, high.parts.len(), low.parts.len());
            for role in [
                Role::Screen(Display::Main),
                Role::Glass,
                Role::Shell,
                Role::Window,
                Role::Gauge,
                Role::Leather,
                Role::GlossBlack,
                Role::Light,
            ] {
                assert!(low.parts.iter().any(|p| p.role == role), "{}: {role:?} stays at low detail", b.id);
            }
            // The screen is the same rect, UV for UV, at both levels.
            let bounds = |m: &Mesh| {
                let part = m.parts.iter().find(|p| p.role == Role::Screen(Display::Main)).expect("screen");
                m.part_positions(part)
                    .iter()
                    .fold([f32::MAX, f32::MIN, f32::MAX, f32::MIN], |a, p| [a[0].min(p[0]), a[1].max(p[0]), a[2].min(p[1]), a[3].max(p[1])])
            };
            assert_eq!(bounds(&high), bounds(&low), "{}", b.id);
            // Each level is built once and shared.
            assert!(Arc::ptr_eq(&cached_mesh_at(b, Detail::Low), &cached_mesh_at(b, Detail::Low)));
            assert!(!Arc::ptr_eq(&cached_mesh_at(b, Detail::Low), &cached_mesh_at(b, Detail::High)));
        }
        // A body with no small parts has the same parts at both levels, with coarser corners.
        let phone = get("pixel_9").expect("row");
        assert!(!phone.has_small_parts() && cabins().iter().all(|b| b.has_small_parts()));
        assert!(mesh_at(&phone, Detail::Low).indices.len() < mesh_at(&phone, Detail::High).indices.len(), "coarser corners");
        assert_eq!(phone.head_unit_bezel(), None);
        for b in &cabins() {
            let [across, down] = b.head_unit_bezel().expect("a head unit");
            let [w, h] = b.screens[0].size();
            assert!(close(across * w, BEZEL, 1e-3) && close(down * h, BEZEL, 1e-3), "{}", b.id);
        }
    }

    #[test]
    fn simee_kinds_and_unlisted_screens_get_a_head_unit() {
        for platform in Platform::ALL {
            let Ok(k) = Kind::new(platform, FormFactor::Auto) else { continue };
            let p = k.profile();
            let b = for_profile(&p).unwrap_or_else(|| panic!("{platform:?} has a body"));
            assert_eq!(b.screens[0].px, (p.width, p.height));
            assert!(b.shows((p.width, p.height)));
        }
        let android = Kind::new(Platform::Android, FormFactor::Auto).expect("automotive").profile();
        // The SDK profile's AVD gets its row; a different screen gets a generic body for it.
        assert_eq!(for_android("automotive_1024p_landscape", &android).expect("row").id, "automotive_1024p_landscape");
        let odd = android.with_screen(1920, 720, Density::Dpi(213));
        let g = for_android("automotive_1024p_landscape", &odd).expect("generic");
        assert!(g.id.starts_with("android-auto-1920x720") && g.shows((1920, 720)));
        assert!(matches!(g.source, Source::Generic(_)));
    }

    /// Unlisted screens: a wide Android one, a small one (640x360 at 320 dpi is 51 mm wide), and a
    /// generic CarPlay display.
    fn generic_units() -> Vec<Arc<Body>> {
        let android = Kind::new(Platform::Android, FormFactor::Auto).expect("automotive").profile();
        let carplay = Kind::new(Platform::Ios, FormFactor::Auto).expect("carplay").profile();
        [
            for_profile(&android.clone().with_screen(1920, 720, Density::Dpi(213))),
            for_profile(&android.with_screen(640, 360, Density::Dpi(320))),
            for_profile(&carplay.with_screen(800, 480, Density::Scale(2))),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    #[test]
    fn carplay_device_type_gets_its_row() {
        let info = DeviceTypeInfo {
            identifier: "com.apple.CoreSimulator.SimDeviceType.CarPlay-800x480".into(),
            name: "CarPlay (800x480)".into(),
            model: String::new(),
            product_family: "CarPlay".into(),
            screen_width: 800.0,
            screen_height: 480.0,
            screen_scale: 2.0,
            platform: Platform::Ios,
            form_factor: Some(FormFactor::Auto),
        };
        assert_eq!(for_apple_type(&info).expect("a head unit").id, "CarPlay-800x480");
    }
}
