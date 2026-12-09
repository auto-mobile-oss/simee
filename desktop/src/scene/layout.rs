//! What the GPU gets from a body: its mesh as one interleaved vertex buffer, and each part's
//! material, from what the part is (`Role`) and what the body is made of (`Finish`).

use sim_body::body::{Display, Finish, Mesh, Role, Surface};

/// Bytes per vertex: position (3 f32, mm), normal (3 f32), UV (2 f32), ambient occlusion (1 f32).
pub const STRIDE: usize = 36;

/// The mesh's vertices, interleaved as [`STRIDE`] describes, little-endian f32.
pub fn vertices(mesh: &Mesh) -> Vec<u8> {
    let mut out = Vec::with_capacity(mesh.positions.len() * STRIDE);
    for (i, p) in mesh.positions.iter().enumerate() {
        let n = mesh.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
        let uv = mesh.uvs.get(i).copied().unwrap_or([0.0, 0.0]);
        let ao = [mesh.ao.get(i).copied().unwrap_or(1.0)];
        for v in p.iter().chain(&n).chain(&uv).chain(&ao) {
            out.extend_from_slice(&v.to_le_bytes());
        }
    }
    out
}

/// The mesh's indices, u32 little-endian.
pub fn indices(mesh: &Mesh) -> Vec<u8> {
    mesh.indices.iter().flat_map(|i| i.to_le_bytes()).collect()
}

/// What a draw is, for the shader (`Draw.base.a` in scene.wgsl).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A lit surface.
    Lit,
    /// The screen in use: its frame, with only the cover glass's reflection over it.
    Live,
    /// The floor under the body, darkened by its contact shadow.
    Shadow,
    /// A camera lens: lit, with a bulging coated element in a dark barrel drawn from its UVs.
    Lens,
    /// A light that shines: its color, unlit (an ambient strip).
    Glow,
    /// An instrument cluster: dials and a readout drawn from its UVs over dark glass.
    Gauge,
    /// A windshield seen from inside: sky, haze and ground from its UVs, unlit.
    Sky,
    /// Brushed metal: a lit surface whose base color carries fine streaks drawn from its UVs, and
    /// whose highlights stretch across them.
    Brushed,
    /// Carbon fiber: a twill weave of tows under clear coat.
    Carbon,
    /// Leather: a pebbled grain.
    Leather,
    /// Suede: a matte nap that brightens at grazing angles.
    Suede,
    /// Perforated leather: the grain, punched with a grid of holes.
    Perforated,
    /// A speaker grille: dark metal punched with a grid of holes.
    Grille,
    /// Ribbed leather: the grain, sewn into padded horizontal channels.
    Ribbed,
    /// Painted metal, worn through to bare steel in patches and scratches.
    Paint,
    /// Knit fabric: a lit surface whose base color carries stitches drawn from its UVs (a
    /// headset's light seal and band).
    Weave,
}

impl Kind {
    pub fn code(self) -> f32 {
        match self {
            Kind::Lit => 0.0,
            Kind::Live => 1.0,
            Kind::Shadow => 2.0,
            Kind::Lens => 3.0,
            Kind::Glow => 4.0,
            Kind::Gauge => 5.0,
            Kind::Sky => 6.0,
            Kind::Brushed => 7.0,
            Kind::Carbon => 8.0,
            Kind::Leather => 9.0,
            Kind::Suede => 10.0,
            Kind::Perforated => 11.0,
            Kind::Grille => 12.0,
            Kind::Ribbed => 13.0,
            Kind::Paint => 14.0,
            Kind::Weave => 15.0,
        }
    }
}

/// How a part is shaded: a metallic/roughness material (scene.wgsl).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Material {
    /// Linear RGB: a metal's reflectance, anything else's diffuse color.
    pub base: [f32; 3],
    /// 1 for a metal (it only mirrors, tinted by `base`), 0 otherwise.
    pub metallic: f32,
    /// 0 a mirror, 1 fully matte.
    pub roughness: f32,
    /// What a non-metal mirrors at normal incidence (glass is about 0.04).
    pub reflectance: f32,
    pub kind: Kind,
}

impl Material {
    /// Shows the live screen texture instead of a base color.
    #[cfg(test)]
    pub fn live(&self) -> bool {
        self.kind == Kind::Live
    }
}

const fn lit(base: [f32; 3], metallic: f32, roughness: f32, reflectance: f32) -> Material {
    Material { base, metallic, roughness, reflectance, kind: Kind::Lit }
}

/// Cover glass over black: the border round a screen, and a screen that is off.
const BLACK_GLASS: Material = lit([0.003, 0.003, 0.004], 0.0, 0.03, 0.045);
/// The screen in use: its frame under the same glass.
const LIVE_GLASS: Material = Material { kind: Kind::Live, ..BLACK_GLASS };
/// A camera lens: coated glass over a dark barrel, a stronger mirror than plain glass.
const CAMERA: Material = Material { kind: Kind::Lens, ..lit([0.002, 0.003, 0.008], 0.0, 0.03, 0.14) };
/// A screen's cutout: the camera behind the glass, darker and duller than the border.
const CUTOUT: Material = lit([0.001, 0.001, 0.0015], 0.0, 0.35, 0.012);
/// The gap round a key: unlit.
const RECESS: Material = lit([0.004, 0.004, 0.005], 0.0, 0.9, 0.02);
/// A lens's machined ring: dark polished metal that catches a thin highlight.
const LENS_RING: Material = lit([0.055, 0.055, 0.06], 1.0, 0.16, 0.04);
/// A flash's diffuser.
const FLASH: Material = lit([0.80, 0.74, 0.56], 0.0, 0.45, 0.04);
/// Elastomer: a band, a head strap.
const STRAP: Material = lit([0.035, 0.037, 0.043], 0.0, 0.7, 0.035);
/// Soft trim: a light seal, a dash surround.
const TRIM: Material = lit([0.022, 0.023, 0.026], 0.0, 0.8, 0.03);
/// Dark satin metal: a TV's stand, a knob.
const STAND: Material = lit([0.20, 0.20, 0.21], 1.0, 0.38, 0.04);

/// Worn black leather with a warm cast: a dash's top, a console; its grain and wear drawn by the
/// shader.
const LEATHER: Material = Material { kind: Kind::Leather, ..lit([0.026, 0.022, 0.020], 0.0, 0.55, 0.035) };
/// Perforated leather: a yoke's grips.
const PERFORATED: Material = Material { kind: Kind::Perforated, ..LEATHER };
/// Ribbed black-brown leather: a seat, a door card, a glovebox; padded channels between seams.
const RIBBED: Material = Material { kind: Kind::Ribbed, ..lit([0.032, 0.024, 0.019], 0.0, 0.5, 0.04) };
/// Suede: a dark microfiber nap, fully matte.
const SUEDE: Material = Material { kind: Kind::Suede, ..lit([0.026, 0.026, 0.028], 0.0, 0.95, 0.02) };
/// Carbon fiber under a glossy clear coat.
const CARBON: Material = Material { kind: Kind::Carbon, ..lit([0.030, 0.031, 0.034], 0.0, 0.05, 0.05) };
/// A speaker grille: dark satin metal, punched.
const GRILLE: Material = Material { kind: Kind::Grille, ..lit([0.10, 0.10, 0.105], 1.0, 0.45, 0.04) };
/// The instruments' second hue, signal red: a warning lamp, a lit key.
const ACCENT: Material = Material { kind: Kind::Glow, ..lit([1.0, 0.09, 0.03], 0.0, 1.0, 0.0) };
/// Contrast stitching: a burnt-orange thread, the floor's paint in a seam.
const STITCH: Material = lit([0.30, 0.085, 0.02], 0.0, 0.7, 0.03);
/// Glossy black glass trim: a fascia panel, a console's top, a cluster's edge.
const GLOSS_BLACK: Material = lit([0.004, 0.004, 0.005], 0.0, 0.04, 0.05);
/// Bare steel, brushed: bolts, rings, bars, pedals, clamps.
const METAL: Material = Material { kind: Kind::Brushed, ..lit([0.56, 0.57, 0.59], 1.0, 0.24, 0.04) };
/// Gunmetal, brushed: a frame, a hub, a pillar, a bracket, a housing.
const TITANIUM: Material = Material { kind: Kind::Brushed, ..lit([0.11, 0.115, 0.125], 1.0, 0.34, 0.04) };
/// Amber instrument light: readouts, lit keys, rings, shown as it is.
const LIGHT: Material = Material { kind: Kind::Glow, ..lit([1.0, 0.52, 0.06], 0.0, 1.0, 0.0) };
/// The one accent line: a thin yellow strip along the dash's edge.
const NEON: Material = Material { kind: Kind::Glow, ..lit([1.0, 0.80, 0.08], 0.0, 1.0, 0.0) };
/// Burnt-orange paint over steel, worn through by the shader: a floor, a sill, a bottle.
const PAINT: Material = Material { kind: Kind::Paint, ..lit([0.24, 0.06, 0.014], 0.0, 0.55, 0.04) };
/// An instrument cluster's glass over its dials.
const GAUGE: Material = Material { kind: Kind::Gauge, ..lit([0.003, 0.004, 0.006], 0.0, 0.05, 0.04) };
/// The environment beyond the windshield.
const WINDOW: Material = Material { kind: Kind::Sky, ..lit([0.4, 0.5, 0.6], 0.0, 1.0, 0.0) };
/// A small dark-metal part: a vent's louver, a stitch line.
const DETAIL: Material = lit([0.10, 0.10, 0.11], 1.0, 0.45, 0.04);
/// A light seal's gray fabric cushion, its stitches drawn by the shader.
const SEAL: Material = Material { kind: Kind::Weave, ..lit([0.20, 0.20, 0.205], 0.0, 0.92, 0.025) };
/// A knit head band, darker than the seal.
const KNIT: Material = Material { kind: Kind::Weave, ..lit([0.055, 0.056, 0.060], 0.0, 0.9, 0.03) };
/// An audio strap: white soft-touch.
const AUDIO_STRAP: Material = lit([0.66, 0.66, 0.65], 0.0, 0.48, 0.04);

/// A surface of `color`: how metallic, rough and reflective each kind is.
pub fn surface(surface: Surface, color: [f32; 3]) -> Material {
    let (metallic, roughness, reflectance) = match surface {
        Surface::Aluminum => (1.0, 0.40, 0.04),
        Surface::Polished => (1.0, 0.10, 0.04),
        Surface::Titanium => (1.0, 0.32, 0.04),
        Surface::Glass => (0.0, 0.05, 0.05),
        Surface::MatteGlass => (0.0, 0.52, 0.04),
        Surface::Ceramic => (0.0, 0.08, 0.06),
        Surface::Plastic => (0.0, 0.45, 0.04),
        Surface::Fabric => (0.0, 0.95, 0.02),
    };
    let kind = if surface == Surface::Fabric { Kind::Weave } else { Kind::Lit };
    Material { kind, ..lit(color, metallic, roughness, reflectance) }
}

/// The material for a part with `role` of a body finished as `finish`, when `live` is the screen
/// showing the device's frame.
pub fn material(role: Role, live: Display, finish: &Finish) -> Material {
    match role {
        // The band and everything cut from it.
        Role::Shell | Role::Button | Role::Crown | Role::Bump => surface(finish.frame, finish.frame_color),
        Role::Back => surface(finish.back, finish.back_color),
        Role::Polish => surface(Surface::Polished, finish.frame_color),
        Role::Satin => surface(Surface::Aluminum, finish.frame_color),
        Role::LensRing => LENS_RING,
        Role::Glass | Role::Lens => BLACK_GLASS,
        Role::Screen(d) if d == live => LIVE_GLASS,
        Role::Screen(_) => BLACK_GLASS,
        Role::Cutout => CUTOUT,
        Role::Recess => RECESS,
        Role::Camera => CAMERA,
        Role::Flash => FLASH,
        Role::Strap => STRAP,
        Role::Trim => TRIM,
        Role::Stand | Role::Knob => STAND,
        Role::Leather => LEATHER,
        Role::GlossBlack => GLOSS_BLACK,
        Role::Metal => METAL,
        Role::Titanium => TITANIUM,
        Role::Light => LIGHT,
        Role::Gauge => GAUGE,
        Role::Window => WINDOW,
        Role::Detail => DETAIL,
        Role::Carbon => CARBON,
        Role::Suede => SUEDE,
        Role::Perforated => PERFORATED,
        Role::Grille => GRILLE,
        Role::Accent => ACCENT,
        Role::Stitch => STITCH,
        Role::Neon => NEON,
        Role::Ribbed => RIBBED,
        Role::Paint => PAINT,
        Role::Seal => SEAL,
        Role::Knit => KNIT,
        Role::AudioStrap => AUDIO_STRAP,
    }
}

/// The floor's draw: the shader makes its color from the stage's and the body's footprint.
pub const FLOOR: Material = Material { base: [0.0; 3], metallic: 0.0, roughness: 1.0, reflectance: 0.0, kind: Kind::Shadow };

/// A square in the floor's plane (y = 0, facing up), one unit each way from the origin: four
/// vertices as [`vertices`] lays them out, and its two triangles' indices from `first`.
pub fn floor_quad(first: u32) -> (Vec<u8>, Vec<u8>) {
    let mut v = Vec::with_capacity(4 * STRIDE);
    for [x, z] in [[-1.0f32, -1.0], [-1.0, 1.0], [1.0, 1.0], [1.0, -1.0]] {
        for c in [x, 0.0, z, 0.0, 1.0, 0.0, (x + 1.0) / 2.0, (z + 1.0) / 2.0, 1.0] {
            v.extend_from_slice(&c.to_le_bytes());
        }
    }
    let i = [0u32, 1, 2, 0, 2, 3].iter().flat_map(|k| (first + k).to_le_bytes()).collect();
    (v, i)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_body::body::{self, Part};

    fn f32_at(bytes: &[u8], i: usize) -> f32 {
        f32::from_le_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
    }

    #[test]
    fn vertex_buffer_interleaves_position_normal_uv() {
        let mesh = Mesh {
            positions: vec![[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]],
            normals: vec![[0.0, 0.0, 1.0], [1.0, 0.0, 0.0]],
            uvs: vec![[0.25, 0.75], [1.0, 0.0]],
            ao: vec![0.5, 1.0],
            indices: vec![0, 1, 0],
            parts: vec![Part { role: Role::Shell, panel: 0, first: 0, count: 3, vertex_first: 0, vertex_count: 2 }],
        };
        let v = vertices(&mesh);
        assert_eq!(v.len(), 2 * STRIDE);
        let second: Vec<f32> = (9..18).map(|i| f32_at(&v, i)).collect();
        assert_eq!(second, [4.0, 5.0, 6.0, 1.0, 0.0, 0.0, 1.0, 0.0, 1.0]);
        assert_eq!((f32_at(&v, 6), f32_at(&v, 8)), (0.25, 0.5));
        assert_eq!(indices(&mesh), [0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
    }

    #[test]
    fn a_real_body_fills_whole_vertices_and_its_parts_cover_the_indices() {
        let b = body::get("iPhone-17").expect("the table has the iPhone 17");
        let mesh = body::cached_mesh(&b);
        assert_eq!(vertices(&mesh).len(), mesh.positions.len() * STRIDE);
        assert_eq!(indices(&mesh).len(), mesh.indices.len() * 4);
        let covered: u32 = mesh.parts.iter().map(|p| p.count).sum();
        assert_eq!(covered as usize, mesh.indices.len());
        assert!(mesh.parts.iter().any(|p| p.role == Role::Screen(Display::Main)));
    }

    const F: Finish = Finish::GRAPHITE;

    #[test]
    fn only_the_screen_in_use_shows_the_frame() {
        assert!(material(Role::Screen(Display::Inner), Display::Inner, &F).live());
        assert!(!material(Role::Screen(Display::Outer), Display::Inner, &F).live());
        assert!(!material(Role::Shell, Display::Main, &F).live());
        assert_eq!(material(Role::Button, Display::Main, &F), material(Role::Shell, Display::Main, &F));
        // The screen in use and the glass round it are one sheet: the same gloss over both, so a
        // reflection runs across the screen's edge unbroken.
        let (live, border) = (material(Role::Screen(Display::Main), Display::Main, &F), material(Role::Glass, Display::Main, &F));
        assert_eq!((live.roughness, live.reflectance), (border.roughness, border.reflectance));
        assert_eq!(material(Role::Screen(Display::Outer), Display::Inner, &F), border, "a screen that is off is black glass");
    }

    #[test]
    fn extra_blocks_are_solid_finishes() {
        for role in [
            Role::Trim,
            Role::Strap,
            Role::Stand,
            Role::Knob,
            Role::Lens,
            Role::Camera,
            Role::Flash,
            Role::Recess,
            Role::Leather,
            Role::GlossBlack,
            Role::Metal,
            Role::Titanium,
            Role::Light,
            Role::Gauge,
            Role::Window,
            Role::Detail,
            Role::Carbon,
            Role::Suede,
            Role::Perforated,
            Role::Grille,
            Role::Accent,
            Role::Stitch,
            Role::Neon,
            Role::Ribbed,
            Role::Paint,
            Role::Seal,
            Role::Knit,
            Role::AudioStrap,
        ] {
            assert!(!material(role, Display::Main, &F).live(), "{role:?}");
        }
        assert_ne!(material(Role::Strap, Display::Main, &F), material(Role::Shell, Display::Main, &F), "a strap is matte");
        assert!(material(Role::Strap, Display::Main, &F).roughness > 0.5);
        assert_eq!(material(Role::Lens, Display::Main, &F), material(Role::Glass, Display::Main, &F), "a lens is glass");
    }

    #[test]
    fn a_cabins_parts_are_shaded_as_what_they_are() {
        let m = |role| material(role, Display::Main, &F);
        assert_eq!(
            [Role::Light, Role::Window, Role::Gauge, Role::Metal, Role::Titanium].map(|r| m(r).kind),
            [Kind::Glow, Kind::Sky, Kind::Gauge, Kind::Brushed, Kind::Brushed]
        );
        // Aluminum and titanium are metals, titanium the darker; leather and black glass are not,
        // leather matte and the glass a gloss.
        assert_eq!((m(Role::Metal).metallic, m(Role::Titanium).metallic), (1.0, 1.0));
        assert!(m(Role::Titanium).base[0] < m(Role::Metal).base[0]);
        assert_eq!((m(Role::Leather).metallic, m(Role::GlossBlack).metallic), (0.0, 0.0));
        assert!(m(Role::Leather).roughness > 0.5 && m(Role::GlossBlack).roughness < 0.1);
        // Every kind the shader branches on has its code there, and the cluster's dials are drawn
        // for the aspect the body gives its glass.
        let src = include_str!("scene.wgsl");
        assert!(src.contains(&format!("const CLUSTER_ASPECT: f32 = {:?};", body::CLUSTER_ASPECT)), "the shader's aspect is the body's");
        for kind in [
            Kind::Glow,
            Kind::Gauge,
            Kind::Sky,
            Kind::Brushed,
            Kind::Carbon,
            Kind::Leather,
            Kind::Suede,
            Kind::Perforated,
            Kind::Grille,
            Kind::Ribbed,
            Kind::Paint,
            Kind::Weave,
        ] {
            assert!(src.contains(&format!("dr.base.a - {:.1}) < 0.5", kind.code())), "{kind:?} is shaded");
        }
    }

    /// The cabin's materials (#1450): leather, ribbing, carbon and suede are not metals, suede the
    /// most matte and carbon's clear coat a gloss; the floor's paint is burnt orange and its thread
    /// the same hue; its lights are amber instruments, red warnings and one yellow accent line.
    #[test]
    fn the_cabins_materials_are_what_they_are() {
        let m = |role| material(role, Display::Main, &F);
        assert_eq!(
            [Role::Carbon, Role::Leather, Role::Suede, Role::Perforated, Role::Grille, Role::Ribbed, Role::Paint].map(|r| m(r).kind),
            [Kind::Carbon, Kind::Leather, Kind::Suede, Kind::Perforated, Kind::Grille, Kind::Ribbed, Kind::Paint]
        );
        assert!(
            [Role::Carbon, Role::Leather, Role::Suede, Role::Perforated, Role::Ribbed, Role::Paint].iter().all(|r| m(*r).metallic == 0.0)
        );
        assert!(m(Role::Suede).roughness > m(Role::Leather).roughness && m(Role::Carbon).roughness < 0.1);
        assert!(m(Role::Metal).roughness < m(Role::Titanium).roughness, "bare steel is smoother than gunmetal");
        for r in [Role::Light, Role::Neon, Role::Accent] {
            assert_eq!(m(r).kind, Kind::Glow, "{r:?} shines");
        }
        let [r, g, b] = m(Role::Paint).base;
        assert!(r > 3.0 * g && g > 3.0 * b, "the paint is burnt orange");
        let [sr, sg, sb] = m(Role::Stitch).base;
        assert!(m(Role::Stitch).kind == Kind::Lit && sr > 3.0 * sg && sg > 3.0 * sb, "the thread is the paint's hue");
        let [r, g, b] = m(Role::Light).base;
        assert!(r > 0.9 && g > 0.4 && g < 0.7 && b < 0.1, "the instruments are amber");
        let [r, g, b] = m(Role::Neon).base;
        assert!(r > 0.9 && g > 0.7 && b < 0.1, "the accent line is yellow");
        let [r, g, b] = m(Role::Accent).base;
        assert!(r > 0.9 && g < 0.15 && b < 0.1, "the warnings are red");
    }

    #[test]
    fn a_bodys_finish_decides_its_band_and_back() {
        // Metal bands are metallic, smoother when polished; glass backs are not metal, glossy or matte.
        let pro = body::get("iPhone-16-Pro").expect("row");
        let band = material(Role::Shell, Display::Main, &pro.finish);
        assert_eq!((band.metallic, band.base), (1.0, pro.finish.frame_color));
        assert_eq!(material(Role::Bump, Display::Main, &pro.finish), band, "the camera housing is cut from the band's metal");
        let back = material(Role::Back, Display::Main, &pro.finish);
        assert_eq!((back.metallic, back.base), (0.0, pro.finish.back_color));
        assert!(back.roughness > 0.4, "matte glass");
        let pixel = body::get("pixel_8").expect("row");
        assert!(material(Role::Back, Display::Main, &pixel.finish).roughness < 0.1, "glossy glass");
        // A Pixel's visor (#1469): a polished rim and a satin top of the band's color, whatever
        // the band's own finish, and its lenses in dark polished rings.
        for id in ["pixel_9", "pixel_9_pro"] {
            let f = body::get(id).expect("row").finish;
            let (rim, top) = (material(Role::Polish, Display::Main, &f), material(Role::Satin, Display::Main, &f));
            assert_eq!((rim.base, top.base, rim.metallic, top.metallic), (f.frame_color, f.frame_color, 1.0, 1.0), "{id}");
            assert!(rim.roughness < top.roughness, "{id}: the rim is brighter than the top");
        }
        let ring = material(Role::LensRing, Display::Main, &F);
        assert!(ring.metallic == 1.0 && ring.base.iter().all(|c| *c < 0.1) && ring.roughness < 0.3);
        assert!(surface(Surface::Polished, [0.5; 3]).roughness < surface(Surface::Titanium, [0.5; 3]).roughness);
        assert!(surface(Surface::Titanium, [0.5; 3]).roughness < surface(Surface::Aluminum, [0.5; 3]).roughness);
        for s in [Surface::Glass, Surface::MatteGlass, Surface::Ceramic, Surface::Plastic, Surface::Fabric] {
            assert_eq!(surface(s, [0.5; 3]).metallic, 0.0, "{s:?}");
        }
        // Every body's every part has a material in range.
        for b in body::all() {
            for part in &body::cached_mesh(b).parts {
                let m = material(part.role, Display::Main, &b.finish);
                assert!(
                    (0.0..=1.0).contains(&m.roughness)
                        && (0.0..=1.0).contains(&m.metallic)
                        && m.base.iter().all(|c| (0.0..=1.0).contains(c)),
                    "{} {:?}",
                    b.id,
                    part.role
                );
            }
        }
    }

    #[test]
    fn the_floor_quad_is_two_triangles_facing_up() {
        let (v, i) = floor_quad(10);
        assert_eq!((v.len(), i.len()), (4 * STRIDE, 6 * 4));
        // Every vertex lies in y = 0 with its normal +y.
        for k in 0..4 {
            assert_eq!((f32_at(&v, k * 9 + 1), f32_at(&v, k * 9 + 4), f32_at(&v, k * 9 + 8)), (0.0, 1.0, 1.0));
        }
        assert_eq!(u32::from_le_bytes(i[..4].try_into().unwrap()), 10);
        assert_eq!(FLOOR.kind.code(), 2.0);
        assert_eq!((Kind::Lit.code(), Kind::Live.code(), Kind::Lens.code()), (0.0, 1.0, 3.0));
        assert_eq!((Kind::Glow.code(), Kind::Gauge.code(), Kind::Sky.code(), Kind::Brushed.code()), (4.0, 5.0, 6.0, 7.0));
        assert_eq!(Kind::Weave.code(), 15.0);
        // A headset's fabric parts are knit; its audio straps are white and not metal.
        let m = |role| material(role, Display::Main, &F);
        assert_eq!([m(Role::Seal).kind, m(Role::Knit).kind, surface(Surface::Fabric, [0.1; 3]).kind], [Kind::Weave; 3]);
        assert!(m(Role::AudioStrap).base[0] > 0.5 && m(Role::AudioStrap).metallic == 0.0);
        assert_eq!(material(Role::Camera, Display::Main, &F).kind, Kind::Lens);
    }
}
