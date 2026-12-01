//! The cabin round a car head unit (#1376): the dash it is set into, an instrument cluster, a
//! steering wheel, a center console, vents, trim and ambient light, and a windshield onto a soft
//! environment. As the rest of a body, it is data: [`Block`]s and [`Ring`]s the mesh draws and the
//! scene shades by [`Role`], with no brand marks and no carmaker's design.
//!
//! The design follows what recent interiors show off, as a generic composition: a landscape
//! display set flush in the dash behind a thin even bezel, layered surfaces (a soft-touch crown
//! over a wood or leather fascia over a console), slim vents, a hooded cluster and ambient light
//! under the lips. The cabin is a vignette, not a car at 1:1: the display is the subject, so the
//! cluster and wheel are drawn smaller than a real cabin's to keep the whole scene a few
//! screen-widths wide (the 3D view's stage makes room for the whole body, and the screen has to
//! stay big enough to read and tap).
//!
//! Everything is sized from the housing (`w` x `h` x `t`, mm) through one unit `u`, the mean of
//! its width and height, so a landscape, a portrait and an ultrawide unit each get a cabin in
//! proportion. Parts under [`Role::Detail`] and minor rings are what [`super::Detail::Low`] leaves out.

use super::{Block, Corner, Ring, Role};

/// What the cabin is made of, to the scene.
pub(super) struct Cabin {
    pub blocks: Vec<Block>,
    pub rings: Vec<Ring>,
}

/// The unit the cabin is sized by: the housing's mean side, within what a real dash can be.
pub(super) fn unit(w: f32, h: f32) -> f32 {
    ((w + h) / 2.0).clamp(150.0, 300.0)
}

/// How far the cabin reaches past the housing's side, in [`unit`]s.
pub(super) const SIDE_REACH: f32 = 0.85;
/// How far the crown reaches above the housing's top, in [`unit`]s.
pub(super) const UP_REACH: f32 = 0.30;
/// How far the console reaches below the housing's bottom, in [`unit`]s.
pub(super) const DOWN_REACH: f32 = 0.45;
/// The cluster glass's width over its height: its dials are drawn from the block's UVs, so the
/// scene's shader holds the same number (`CLUSTER_ASPECT` in scene.wgsl).
pub const CLUSTER_ASPECT: f32 = 2.6;
/// The windshield leans back this far, radians.
const RAKE: f32 = 0.55;

fn round(radius: f32) -> Corner {
    Corner { radius, exponent: 2.0 }
}

struct Builder {
    blocks: Vec<Block>,
    rings: Vec<Ring>,
}

impl Builder {
    fn block(&mut self, role: Role, center: [f32; 3], size: [f32; 3], radius: f32, bevel: f32) {
        self.blocks.push(Block::new(role, center, size, round(radius), bevel));
    }

    fn leaning(&mut self, role: Role, center: [f32; 3], size: [f32; 3], radius: f32, bevel: f32, tilt: f32) {
        self.blocks.push(Block { tilt, ..Block::new(role, center, size, round(radius), bevel) });
    }

    /// A round part (a knob, a hub): a block whose corners are its half width.
    fn disc(&mut self, role: Role, center: [f32; 3], diameter: f32, depth: f32, bevel: f32) {
        self.block(role, center, [diameter, diameter, depth], diameter / 2.0, bevel);
    }

    fn ring(&mut self, role: Role, center: [f32; 3], radius: f32, tube: f32, tilt: f32, minor: bool) {
        self.rings.push(Ring { role, center, radius, tube, tilt, minor });
    }
}

/// The cabin round a housing `w` x `h` x `t` mm, its screen face at z = t/2, centred on the origin.
pub(super) fn cabin(w: f32, h: f32, t: f32) -> Cabin {
    let u = unit(w, h);
    let mut b = Builder { blocks: Vec::new(), rings: Vec::new() };
    let (zf, top, bottom) = (t / 2.0, h / 2.0, -h / 2.0);
    // The dash's half width, the crown's and the console's heights.
    let reach = w / 2.0 + SIDE_REACH * u;
    let crown_top = top + UP_REACH * u;
    let crown_bottom = top + 0.10 * u;
    let floor = bottom - DOWN_REACH * u;
    let lip = zf + 0.07 * u;
    let back = -0.65 * u;

    // The bulkhead the dash is built on: a dark, hard plastic panel, its face a little behind the
    // glass, which stands through it.
    let face = zf - 9.0;
    b.block(Role::Trim, [0.0, (crown_top + floor) / 2.0, face - 8.0], [2.0 * reach, crown_top - floor, 16.0], 0.04 * u, 2.0);
    // The two side walls close the dash, so it has no open end seen from the side.
    for s in [-1.0, 1.0] {
        b.block(
            Role::Trim,
            [s * (reach + 0.015 * u), (crown_top + floor) / 2.0, (lip + back) / 2.0 - 0.1 * u],
            [0.03 * u, crown_top - floor, lip - back],
            0.02 * u,
            1.0,
        );
    }
    // The footwell's floor and the dark under the console.
    b.block(Role::Trim, [0.0, floor - 2.0, (zf + 0.45 * u + back) / 2.0], [2.0 * reach, 4.0, zf + 0.45 * u - back], 0.03 * u, 1.0);

    // The crown: a soft-touch pad over the whole dash, its front lip hanging over the fascia and
    // its top running back to the windshield.
    b.block(
        Role::Leather,
        [0.0, (crown_top + crown_bottom) / 2.0, (lip + back) / 2.0],
        [2.0 * reach, crown_top - crown_bottom, lip - back],
        0.05 * u,
        3.0,
    );
    // Stitching along the lip's face, and the ambient strip tucked under its edge.
    for (y, k) in [(crown_top - 0.045 * u, 1.0), (crown_top - 0.075 * u, 1.0)] {
        b.block(Role::Detail, [0.0, y, lip + 0.1], [2.0 * reach - 0.12 * u, 0.9, 0.5 * k], 0.25, 0.1);
    }
    b.block(Role::Light, [0.0, crown_bottom - 1.2, lip - 3.0], [2.0 * reach - 0.1 * u, 2.4, 3.0], 1.0, 0.5);

    // The fascia either side of the display: a soft-touch panel on the driver's side, open-pore
    // wood on the other, their faces level with the display's glass. A frame of aluminium round
    // the housing, a hair behind its glass.
    let wing_bottom = bottom - 0.02 * u;
    let wing_top = crown_bottom - 0.012 * u;
    let wing_width = reach - (w / 2.0 + 5.0);
    for (s, role) in [(-1.0, Role::Leather), (1.0, Role::Wood)] {
        b.block(
            role,
            [s * (w / 2.0 + 5.0 + wing_width / 2.0), (wing_top + wing_bottom) / 2.0, zf - 6.0],
            [wing_width, wing_top - wing_bottom, 12.0],
            0.02 * u,
            1.2,
        );
    }
    b.block(Role::Metal, [0.0, 0.0, zf - 3.6], [w + 6.0, h + 6.0, 6.0], 3.5, 0.8);

    // The driver's side: a hooded cluster in the leather, and the wheel in front of it.
    let cx = -(w / 2.0 + 0.45 * u);
    let cluster = [CLUSTER_ASPECT * 0.20 * u, 0.20 * u];
    let cy = top - 0.04 * u;
    b.block(Role::Trim, [cx, cy, zf - 1.5], [cluster[0] + 0.05 * u, cluster[1] + 0.05 * u, 3.0], 0.03 * u, 0.6);
    b.block(Role::Gauge, [cx, cy, zf - 0.2], [cluster[0], cluster[1], 2.0], 0.02 * u, 0.4);
    // The hood over it: a brow and two cheeks standing forward of the leather.
    let hood = 0.07 * u;
    b.block(
        Role::Leather,
        [cx, cy + cluster[1] / 2.0 + 0.04 * u, zf + hood / 2.0 - 2.0],
        [cluster[0] + 0.1 * u, 0.04 * u, hood + 4.0],
        0.015 * u,
        1.0,
    );
    for s in [-1.0, 1.0] {
        b.block(
            Role::Leather,
            [cx + s * (cluster[0] / 2.0 + 0.035 * u), cy + 0.01 * u, zf + hood / 2.0 - 2.0],
            [0.03 * u, cluster[1] + 0.06 * u, hood + 4.0],
            0.012 * u,
            1.0,
        );
    }
    // The wheel stands in front of the cluster's lower half, leaning back: a leather rim on a hub
    // with three spokes, and a thumb rest of aluminium trim on each side.
    let lean: f32 = 0.28;
    let wheel = [cx, cy - 0.43 * u, zf + 0.30 * u];
    let rim = 0.29 * u;
    let tube = 0.036 * u;
    // A point on the wheel's plane, `dx` right and `dy` up of its centre and `dz` out of it.
    let on_wheel = |dx: f32, dy: f32, dz: f32| {
        let (s, c) = lean.sin_cos();
        [wheel[0] + dx, wheel[1] + dy * c + dz * s, wheel[2] - dy * s + dz * c]
    };
    b.ring(Role::Leather, wheel, rim, tube, lean, false);
    b.ring(Role::Metal, on_wheel(0.0, 0.0, 0.0), rim - tube - 0.006 * u, 0.006 * u, lean, true);
    b.leaning(Role::Leather, on_wheel(0.0, 0.0, 0.0), [2.0 * rim - tube, 0.05 * u, 0.026 * u], 0.012 * u, 1.0, lean);
    b.leaning(Role::Leather, on_wheel(0.0, -0.13 * u, 0.0), [0.05 * u, 0.2 * u, 0.026 * u], 0.012 * u, 1.0, lean);
    let hub = 0.17 * u;
    b.blocks.push(Block {
        tilt: lean,
        ..Block::new(Role::Leather, on_wheel(0.0, 0.0, 0.012 * u), [hub, hub, 0.05 * u], round(hub / 2.0), 3.0)
    });
    b.blocks.push(Block {
        tilt: lean,
        ..Block::new(Role::Metal, on_wheel(0.0, 0.0, 0.04 * u), [0.1 * u, 0.1 * u, 0.012 * u], round(0.05 * u), 0.6)
    });
    for s in [-1.0, 1.0] {
        b.blocks.push(Block {
            tilt: lean,
            ..Block::new(Role::Metal, on_wheel(s * 0.11 * u, 0.0, 0.016 * u), [0.05 * u, 0.026 * u, 0.012 * u], round(0.006 * u), 0.5)
        });
    }

    // The passenger's side: a wide vent in the wood, an aluminium bezel round slats, and a strip
    // of light under it.
    let vx = w / 2.0 + 5.0 + wing_width * 0.5;
    let vy = top - 0.03 * u;
    let vent = [(wing_width * 0.82).min(0.62 * u), 0.085 * u];
    b.block(Role::Metal, [vx, vy, zf + 0.6], [vent[0], vent[1], 1.6], 0.012 * u, 0.5);
    b.block(Role::Trim, [vx, vy, zf + 1.5], [vent[0] - 0.014 * u, vent[1] - 0.014 * u, 1.0], 0.008 * u, 0.2);
    for i in 0..6 {
        let x = vx - vent[0] / 2.0 + 0.03 * u + i as f32 * (vent[0] - 0.06 * u) / 5.0;
        b.block(Role::Detail, [x, vy, zf + 2.4], [1.1, vent[1] - 0.026 * u, 1.4], 0.4, 0.2);
    }
    b.block(Role::Light, [vx, vy - vent[1] / 2.0 - 0.016 * u, zf + 0.1], [vent[0], 2.0, 1.2], 0.9, 0.3);
    // A round vent at each end of the dash: a ring of aluminium round slats.
    for s in [-1.0, 1.0] {
        let x = s * (reach - 0.055 * u);
        let y = crown_bottom - 0.065 * u;
        let r = 0.034 * u;
        b.disc(Role::Trim, [x, y, zf + 0.4], 2.0 * r, 1.4, 0.3);
        b.ring(Role::Metal, [x, y, zf + 1.2], r, 1.3, 0.0, false);
        for k in 0..3 {
            let y = y + (k as f32 - 1.0) * r * 0.55;
            b.block(Role::Detail, [x, y, zf + 1.4], [1.7 * r, 1.2, 1.2], 0.5, 0.2);
        }
    }

    // The center stack under the display: a panel of dark leather with the physical keys and a
    // rotary knob, an aluminium edge, and a light along its foot.
    let stack_width = w + 0.16 * u;
    let stack_top = bottom - 0.018 * u;
    let stack_bottom = bottom - 0.28 * u;
    let stack_face = zf + 0.014 * u;
    b.block(
        Role::Leather,
        [0.0, (stack_top + stack_bottom) / 2.0, (stack_face + face) / 2.0],
        [stack_width, stack_top - stack_bottom, stack_face - face],
        0.02 * u,
        1.5,
    );
    b.block(Role::Metal, [0.0, stack_top - 0.5, stack_face + 0.2], [stack_width - 0.04 * u, 1.0, 0.8], 0.3, 0.2);
    b.block(Role::Light, [0.0, stack_bottom - 0.2, stack_face - 1.0], [stack_width - 0.02 * u, 2.0, 2.2], 0.8, 0.3);
    // Home, back and volume at the left of the strip, the knob at its right: they shrink on a
    // narrow unit so none touches another.
    let key_y = (stack_top + stack_bottom) / 2.0;
    let f = ((stack_width - 0.04 * u) / 90.0).min(1.0);
    for i in 0..3 {
        let x = -stack_width / 2.0 + 0.02 * u + 7.0 * f + i as f32 * 18.0 * f;
        b.block(Role::Button, [x, key_y, stack_face + 1.0], [14.0 * f, 9.0 * f, 3.5], 2.0, 0.8);
    }
    b.disc(Role::Knob, [stack_width / 2.0 - 0.02 * u - 11.0 * f, key_y, stack_face + 5.0], 22.0 * f, 14.0, 1.5);

    // The console: a leather slab reaching toward the driver under the stack, its edges lit, a
    // strip of wood let into its top, and two cup holders ringed in aluminium.
    let console_top = bottom - 0.30 * u;
    let console_front = zf + 0.42 * u;
    let console_width = 0.62 * u + 0.4 * w;
    b.block(
        Role::Leather,
        [0.0, console_top - 0.035 * u, (console_front + face) / 2.0],
        [console_width, 0.07 * u, console_front - face],
        0.03 * u,
        3.0,
    );
    b.block(Role::Wood, [0.0, console_top + 0.4, console_front - 0.13 * u], [console_width * 0.55, 1.2, 0.07 * u], 0.01 * u, 0.3);
    for s in [-1.0, 1.0] {
        b.block(
            Role::Light,
            [s * (console_width / 2.0 + 0.2), console_top - 0.035 * u, console_front - 0.2 * u],
            [1.6, 2.2, 0.28 * u],
            0.7,
            0.3,
        );
        b.ring(Role::Metal, [s * 0.1 * u, console_top + 0.5, console_front - 0.28 * u], 0.032 * u, 1.2, std::f32::consts::FRAC_PI_2, false);
        b.disc(Role::Trim, [s * 0.1 * u, console_top + 0.2, console_front - 0.28 * u], 0.064 * u, 0.6, 0.1);
    }
    // The shift selector: a disc of aluminium on the console's top.
    b.disc(Role::Metal, [0.0, console_top + 0.025 * u, console_front - 0.12 * u], 0.05 * u, 0.05 * u, 2.0);

    // The windshield: a pane onto the soft environment beyond it, leaning back from behind the
    // crown, in a frame of two pillars and a header. It only reaches a little above the crown, to
    // keep the whole body in frame.
    let (sin, cos) = RAKE.sin_cos();
    let glass = 0.34 * u;
    let base = [crown_top - 2.0, back - 2.0];
    let along = |a: f32| [base[0] + a * cos, base[1] - a * sin];
    let mid = along(glass / 2.0);
    b.leaning(Role::Window, [0.0, mid[0], mid[1]], [2.0 * reach, glass, 3.0], 0.02 * u, 0.5, RAKE);
    for s in [-1.0, 1.0] {
        let at = along(glass / 2.0 + 0.02 * u);
        b.leaning(
            Role::Leather,
            [s * (reach - 0.032 * u), at[0], at[1] + 3.0],
            [0.064 * u, glass + 0.04 * u, 0.05 * u],
            0.012 * u,
            1.2,
            RAKE,
        );
    }
    let at = along(glass + 0.025 * u);
    b.leaning(Role::Leather, [0.0, at[0], at[1] + 3.0], [2.0 * reach, 0.05 * u, 0.05 * u], 0.012 * u, 1.2, RAKE);

    Cabin { blocks: b.blocks, rings: b.rings }
}
