//! The cabin round a car head unit (#1376): the dash it is set into, an instrument cluster, a
//! steering wheel, a center console, vents, trim and ambient light, and a windshield onto a soft
//! environment. As the rest of a body, it is data: [`Block`]s and [`Ring`]s the mesh draws and the
//! scene shades by [`Role`], with no brand marks and no carmaker's design.
//!
//! The design is a generic modern sports car's cabin (#1450), in metal, glass and leather: a low,
//! wide dash under a stitched leather top, a titanium line across it and a lit line sweeping down
//! the passenger's side over glossy black glass, slim blade vents, a floating glass cluster behind
//! a flat-bottomed wheel (a thick leather rim on brushed spokes, with paddles behind it), and a
//! console that rises toward the display with a glass and metal shifter area, ambient light along
//! its edges. The cabin is a vignette, not a car at 1:1: the display is the subject, so the
//! cluster and wheel are drawn smaller than a real cabin's to keep the whole scene a few
//! screen-widths wide (the 3D view's stage makes room for the whole body, and the screen has to
//! stay big enough to read and tap).
//!
//! Everything is sized from the housing (`w` x `h` x `t`, mm) through one unit `u`, the mean of
//! its width and height, so a landscape, a portrait and an ultrawide unit each get a cabin in
//! proportion. Parts under [`Role::Detail`] and minor rings are what [`super::Detail::Low`] leaves out.

use std::f32::consts::{FRAC_PI_2, TAU};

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
pub(super) const UP_REACH: f32 = 0.22;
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

    /// A line of `role` along an arc of the circle of `radius` round `center`, in the dash's plane:
    /// from angle `from` to `to` (radians from +x toward +y).
    fn arc(&mut self, role: Role, center: [f32; 3], radius: f32, tube: f32, [from, to]: [f32; 2]) {
        self.rings.push(Ring { role, center, radius, tube, tilt: 0.0, minor: false, flat: 0.0, arc: [from, to] });
    }
}

/// The cabin round a housing `w` x `h` x `t` mm, its screen face at z = t/2, centered on the origin.
pub(super) fn cabin(w: f32, h: f32, t: f32) -> Cabin {
    let u = unit(w, h);
    let mut b = Builder { blocks: Vec::new(), rings: Vec::new() };
    let (zf, top, bottom) = (t / 2.0, h / 2.0, -h / 2.0);
    // The dash's half width, the top's and the console's heights.
    let reach = w / 2.0 + SIDE_REACH * u;
    let crown_top = top + UP_REACH * u;
    let crown_bottom = top + 0.085 * u;
    let floor = bottom - DOWN_REACH * u;
    let lip = zf + 0.06 * u;
    let back = -0.6 * u;

    // The bulkhead the dash is built on: a dark panel, its face a little behind the glass, which
    // stands through it.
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

    // The top: a low pad of dark leather over the whole dash, its front lip hanging over the
    // fascia and its top running back to the windshield, a seam stitched along the lip and an
    // ambient strip tucked under it.
    b.block(
        Role::Leather,
        [0.0, (crown_top + crown_bottom) / 2.0, (lip + back) / 2.0],
        [2.0 * reach, crown_top - crown_bottom, lip - back],
        0.05 * u,
        5.0,
    );
    for y in [crown_top - 0.045 * u, crown_bottom + 0.045 * u] {
        b.block(Role::Detail, [0.0, y, lip + 0.1], [2.0 * reach - 0.12 * u, 0.7, 0.5], 0.25, 0.1);
    }
    b.block(Role::Light, [0.0, crown_bottom - 1.2, lip - 3.0], [2.0 * reach - 0.1 * u, 2.4, 3.0], 1.0, 0.5);

    // The fascia either side of the display, its faces level with the display's glass: dark
    // leather on the driver's side, glossy black glass on the other. A titanium frame round the
    // housing, a hair behind its glass.
    let wing_bottom = bottom - 0.02 * u;
    let wing_top = crown_bottom - 0.01 * u;
    let wing_width = reach - (w / 2.0 + 5.0);
    for (s, role) in [(-1.0, Role::Leather), (1.0, Role::GlossBlack)] {
        b.block(
            role,
            [s * (w / 2.0 + 5.0 + wing_width / 2.0), (wing_top + wing_bottom) / 2.0, zf - 6.0],
            [wing_width, wing_top - wing_bottom, 12.0],
            0.02 * u,
            1.2,
        );
    }
    b.block(Role::Titanium, [0.0, 0.0, zf - 3.6], [w + 6.0, h + 6.0, 6.0], 3.5, 0.8);
    // Under the fascia, either side of the center stack: a lower panel of leather set back in the
    // fascia's shadow, a dark metal line along its top edge.
    let stack_width = w + 0.16 * u;
    let (low_top, low_bottom, low_face) = (wing_bottom - 0.01 * u, floor + 0.02 * u, zf - 4.0);
    let low_width = reach - stack_width / 2.0 - 0.01 * u;
    for s in [-1.0, 1.0] {
        let x = s * (reach - low_width / 2.0);
        b.block(
            Role::Leather,
            [x, (low_top + low_bottom) / 2.0, (low_face + face) / 2.0],
            [low_width, low_top - low_bottom, low_face - face],
            0.015 * u,
            1.0,
        );
        b.block(Role::Detail, [x, low_top - 0.8, low_face + 0.3], [low_width - 0.02 * u, 1.6, 1.2], 0.6, 0.3);
    }

    // The line across the dash: titanium running straight over the driver's side and the display,
    // then sweeping down the passenger's side over the glass, a lit line under the sweep.
    let line_y = top + 0.045 * u;
    let turn = w / 2.0 + 0.02 * u;
    let start = -reach + 0.04 * u;
    b.block(Role::Titanium, [(start + turn) / 2.0, line_y, zf + 0.4], [turn - start, 1.8, 1.6], 0.6, 0.3);
    let sweep = 1.6 * u;
    let fall = FRAC_PI_2 - ((reach - 0.04 * u - turn) / sweep).asin();
    b.arc(Role::Titanium, [turn, line_y - sweep, zf + 0.4], sweep, 0.9, [fall, FRAC_PI_2]);
    b.arc(Role::Light, [turn, line_y - sweep - 3.5, zf + 0.2], sweep, 0.7, [fall, FRAC_PI_2 - 0.02]);

    // The driver's side: a floating glass cluster on a slim mount, lit from under it, and the
    // wheel in front of it.
    let cx = -(w / 2.0 + 0.45 * u);
    let cluster = [CLUSTER_ASPECT * 0.20 * u, 0.20 * u];
    let cy = top - 0.035 * u;
    let cz = zf + 0.05 * u;
    b.block(Role::Detail, [cx, cy - 0.02 * u, (zf + cz) / 2.0 - 2.0], [0.3 * cluster[0], 0.08 * u, cz - zf + 2.0], 0.02 * u, 1.0);
    b.block(Role::GlossBlack, [cx, cy, cz], [cluster[0] + 0.02 * u, cluster[1] + 0.02 * u, 3.0], 0.03 * u, 0.8);
    b.block(Role::Gauge, [cx, cy, cz + 1.6], [cluster[0], cluster[1], 0.8], 0.022 * u, 0.2);
    b.block(Role::Light, [cx, cy - cluster[1] / 2.0 - 0.03 * u, zf + 0.4], [cluster[0] * 0.8, 1.6, 1.0], 0.7, 0.2);

    // The wheel stands in front of the cluster's lower half, leaning back: a thick leather rim cut
    // flat across its bottom, brushed spokes (two across and a pair down to the flat), a leather
    // boss, a marker at twelve o'clock, paddles behind the rim and the column it stands on.
    let lean: f32 = 0.30;
    let wheel = [cx, cy - 0.45 * u, zf + 0.32 * u];
    let rim = 0.28 * u;
    let tube = 0.042 * u;
    let flat = 0.80;
    // A point on the wheel's plane, `dx` right and `dy` up of its center and `dz` out of it.
    let on_wheel = |dx: f32, dy: f32, dz: f32| {
        let (s, c) = lean.sin_cos();
        [wheel[0] + dx, wheel[1] + dy * c + dz * s, wheel[2] - dy * s + dz * c]
    };
    b.rings.push(Ring { role: Role::Leather, center: wheel, radius: rim, tube, tilt: lean, minor: false, flat, arc: [0.0, TAU] });
    let (boss, boss_h) = (0.15 * u, 0.12 * u);
    for s in [-1.0, 1.0] {
        let run = rim - boss / 2.0;
        b.leaning(
            Role::Titanium,
            on_wheel(s * (boss / 2.0 + run / 2.0 - 0.01 * u), -0.01 * u, 0.0),
            [run, 0.036 * u, 0.018 * u],
            0.012 * u,
            0.8,
            lean,
        );
        let down = flat * rim - boss_h / 2.0;
        b.leaning(
            Role::Titanium,
            on_wheel(s * 0.035 * u, -(boss_h / 2.0 + down / 2.0), 0.0),
            [0.022 * u, down, 0.016 * u],
            0.008 * u,
            0.6,
            lean,
        );
        b.leaning(
            Role::Detail,
            on_wheel(s * rim * 0.80, 0.05 * u, -tube - 0.012 * u),
            [0.13 * u, 0.07 * u, 0.008 * u],
            0.025 * u,
            0.5,
            lean,
        );
    }
    b.leaning(Role::Leather, on_wheel(0.0, 0.0, 0.012 * u), [boss, boss_h, 0.05 * u], 0.045 * u, 3.0, lean);
    b.leaning(Role::Titanium, on_wheel(0.0, 0.0, 0.038 * u), [0.06 * u, 0.022 * u, 0.006 * u], 0.011 * u, 0.4, lean);
    b.leaning(Role::Detail, on_wheel(0.0, rim, tube * 0.8), [0.022 * u, tube * 1.2, tube * 0.6], 0.004 * u, 0.4, lean);
    let column = 0.28 * u;
    b.leaning(Role::Trim, on_wheel(0.0, 0.0, -column / 2.0 - 0.01 * u), [0.09 * u, 0.09 * u, column], 0.04 * u, 2.0, lean);

    // The passenger's side: a slim blade vent under the sweep, a dark slot with a brushed blade
    // and louvers in it, and a strip of light under it.
    let vx = w / 2.0 + 5.0 + wing_width * 0.5;
    let vy = top - 0.25 * u;
    let vent = [wing_width * 0.8, 0.04 * u];
    b.block(Role::Trim, [vx, vy, zf + 0.4], [vent[0], vent[1], 1.6], vent[1] / 2.0, 0.3);
    b.block(Role::Metal, [vx, vy, zf + 1.4], [vent[0] - 0.01 * u, 0.012 * u, 1.4], 0.006 * u, 0.3);
    for k in [-1.0, 1.0] {
        b.block(Role::Detail, [vx, vy + k * 0.012 * u, zf + 1.0], [vent[0] - 0.03 * u, 0.6, 1.0], 0.3, 0.1);
    }
    b.block(Role::Light, [vx, vy - vent[1] / 2.0 - 0.016 * u, zf + 0.1], [vent[0], 1.6, 1.2], 0.7, 0.3);

    // The center stack under the display: a panel of dark leather with the physical keys and a
    // rotary knob, a brushed edge, and a light along its foot.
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

    // The console: a leather slab reaching toward the driver under the stack, its top rising
    // toward the display, with titanium rails, a glossy glass panel round a brushed shifter on a
    // titanium plate, drive-mode keys, and its edges lit.
    let rise: f32 = 0.24;
    let console_top = bottom - 0.30 * u;
    let console_front = zf + 0.45 * u;
    let console_width = 0.5 * u + 0.3 * w;
    let (depth, thick) = (console_front - face, console_top - floor);
    let mid = [0.0, console_top - thick / 2.0, (console_front + face) / 2.0];
    // A point `dx` across the console's top, `along` toward the driver and `above` over its top.
    let on_console = |dx: f32, along: f32, above: f32| {
        let (s, c) = rise.sin_cos();
        let up = thick / 2.0 + above;
        [mid[0] + dx, mid[1] + up * c - along * s, mid[2] + up * s + along * c]
    };
    b.leaning(Role::Leather, mid, [console_width, thick, depth], 0.03 * u, 3.0, -rise);
    b.leaning(Role::GlossBlack, on_console(0.0, 0.0, 0.3), [console_width * 0.62, 1.2, depth * 0.62], 0.02 * u, 0.4, -rise);
    let shift = 0.12 * depth;
    b.leaning(Role::Titanium, on_console(0.0, shift, 1.0), [0.11 * u, 1.0, 0.15 * u], 0.025 * u, 0.3, -rise);
    b.leaning(Role::Metal, on_console(0.0, shift, 0.04 * u), [0.06 * u, 0.08 * u, 0.1 * u], 0.025 * u, 3.0, -rise);
    for k in [-1.0, 0.0, 1.0] {
        b.leaning(Role::Detail, on_console(k * 0.05 * u, -0.16 * depth, 1.0), [0.03 * u, 1.4, 0.018 * u], 0.006 * u, 0.3, -rise);
    }
    for s in [-1.0, 1.0] {
        b.leaning(
            Role::Titanium,
            on_console(s * (console_width / 2.0 - 0.012 * u), 0.0, 0.2),
            [0.012 * u, 1.6, depth * 0.94],
            0.005 * u,
            0.3,
            -rise,
        );
        b.leaning(Role::Light, on_console(s * (console_width / 2.0 + 0.2), 0.0, -0.02 * u), [1.6, 2.2, depth * 0.8], 0.7, 0.3, -rise);
    }

    // The windshield: a pane onto the soft environment beyond it, leaning back from behind the
    // top, in a frame of two pillars and a header. It only reaches a little above the top, to
    // keep the whole body in frame.
    let (sin, cos) = RAKE.sin_cos();
    let glass = 0.34 * u;
    let base = [crown_top - 2.0, back - 2.0];
    let along = |a: f32| [base[0] + a * cos, base[1] - a * sin];
    let middle = along(glass / 2.0);
    b.leaning(Role::Window, [0.0, middle[0], middle[1]], [2.0 * reach, glass, 3.0], 0.02 * u, 0.5, RAKE);
    for s in [-1.0, 1.0] {
        let at = along(glass / 2.0 + 0.02 * u);
        b.leaning(Role::Trim, [s * (reach - 0.032 * u), at[0], at[1] + 3.0], [0.064 * u, glass + 0.04 * u, 0.05 * u], 0.012 * u, 1.2, RAKE);
    }
    let at = along(glass + 0.025 * u);
    b.leaning(Role::Trim, [0.0, at[0], at[1] + 3.0], [2.0 * reach, 0.05 * u, 0.05 * u], 0.012 * u, 1.2, RAKE);

    Cabin { blocks: b.blocks, rings: b.rings }
}
