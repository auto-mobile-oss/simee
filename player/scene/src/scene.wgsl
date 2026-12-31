// The device body under a studio: metallic/roughness shading against an analytic environment
// (soft boxes and a sky-to-floor gradient fixed to the camera), Fresnel on everything, and a soft
// contact shadow on the floor under the body. The live screen shows the flat view's picture
// (sampled from Rune's backdrop copy) exactly, with only the cover glass's reflection added over
// it: the scene's light never multiplies a device pixel, and face on the reflection is off.

struct Frame {
    view_proj: mat4x4f,
    // xyz: the eye (world); w: how much of the glass's reflection the live screen shows (0 face on).
    eye: vec4f,
    // The camera's right, up and toward-the-viewer axes in the world: the studio turns with it.
    // A car cabin's w: cam_x the height of its pad's underside, cam_y how far its nose reaches
    // (body mm): what lies under the pad is in its shadow; cam_z the floor's height, the footwell
    // darker toward it.
    cam_x: vec4f,
    cam_y: vec4f,
    cam_z: vec4f,
    // The screen's rect in the backdrop, in its UVs: x, y, w, h.
    uv_rect: vec4f,
    // x: the backdrop holds sRGB-encoded values; y: quarter turns the body is rolled by; z: 1 for a
    // car cabin (its light through the windshield and its film curve); w: the quality materials are
    // drawn at (0 low, 1 medium, 2 high).
    flags: vec4f,
    // rgb: the stage's color (linear); a: how dark the contact shadow gets at its middle.
    stage: vec4f,
    // The body's footprint on the floor: center x, center z, half width, half depth (world, mm).
    foot: vec4f,
    // The studio light (#2157): xyz the key, fill and rim multipliers (1 as it always was).
    studio: vec4f,
    // xyz: the key's direction in the camera's frame (unit).
    key_dir: vec4f,
    // The environment (#1378), as environment.wgsl lays it out; env[0].x is 0 with none. The
    // glass's slots, which every environment shares.
    env: array<vec4f, 14>,
    // x: the KIND of the one environment whose block env_extra is (environment_<preset>.wgsl's
    // `<PRESET>_KIND`), 0 for none; yzw zero.
    env_kind: vec4u,
    // That environment's own block: one preset applies at a time, so they share it (#1766).
    env_extra: array<vec4f, 7>,
}

struct Draw {
    model: mat4x4f,
    // rgb: linear base color; a: 0 a lit surface, 1 the live screen, 2 the floor's shadow,
    // 3 a camera lens (a lit surface whose UVs run 0..1 across the lens), 4 a light that shines,
    // 5 an instrument cluster's dials, 6 the sky seen through a windshield, 7 brushed metal,
    // 8 carbon fiber, 9 leather, 10 suede, 11 perforated leather, 12 a speaker grille, 13 ribbed
    // leather, 14 worn painted metal, 15 knit fabric.
    base: vec4f,
    // x: metallic, y: roughness, z: a dielectric's reflectance at normal incidence,
    // w: the shadow's blur (mm).
    params: vec4f,
}

@group(0) @binding(0) var<uniform> fr: Frame;
@group(0) @binding(1) var screen: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
@group(1) @binding(0) var<uniform> dr: Draw;

struct V {
    @builtin(position) pos: vec4f,
    @location(0) world: vec3f,
    // At the covered part of the pixel: a rounded edge's triangles are thinner than a pixel, and past
    // their edge the normal runs on to one the body has nowhere.
    @location(1) @interpolate(perspective, centroid) n: vec3f,
    @location(2) uv: vec2f,
    // The body's own frame (mm), where procedural textures are drawn, and its normal there.
    @location(3) local: vec3f,
    @location(4) nloc: vec3f,
    // Ambient occlusion baked into the mesh (sim_core's Mesh::ao): 1 open, 0 hidden.
    @location(5) ao: f32,
}

@vertex fn vs(@location(0) p: vec3f, @location(1) n: vec3f, @location(2) uv: vec2f, @location(3) ao: f32) -> V {
    let w = dr.model * vec4f(p, 1.0);
    var o: V;
    o.pos = fr.view_proj * w;
    o.world = w.xyz;
    o.n = (dr.model * vec4f(n, 0.0)).xyz;
    o.uv = uv;
    o.local = p;
    o.nloc = n;
    o.ao = ao;
    return o;
}

fn decode(c: vec3f) -> vec3f {
    return select(pow((c + 0.055) / 1.055, vec3f(2.4)), c / 12.92, c <= vec3f(0.04045));
}

// Where a screen-face UV falls in the upright frame with the body rolled q quarters clockwise
// (scene::frame_uv).
fn turned(uv: vec2f, q: f32) -> vec2f {
    if (q < 0.5) { return uv; }
    if (q < 1.5) { return vec2f(1.0 - uv.y, uv.x); }
    if (q < 2.5) { return vec2f(1.0 - uv.x, 1.0 - uv.y); }
    return vec2f(uv.y, 1.0 - uv.x);
}

// A world direction in the camera's frame: x right, y up, z toward the viewer.
fn to_camera(d: vec3f) -> vec3f {
    return vec3f(dot(d, fr.cam_x.xyz), dot(d, fr.cam_y.xyz), dot(d, fr.cam_z.xyz));
}

// A rectangular soft box seen in direction d (camera frame): k points at its middle, `half` is its
// half size as tangents of the angles it spans, `soft` how far its edges fade.
fn soft_box(d: vec3f, k: vec3f, half: vec2f, soft: f32) -> f32 {
    let c = dot(d, k);
    if (c <= 0.02) { return 0.0; }
    let right = normalize(cross(vec3f(0.0, 1.0, 0.0), k) + vec3f(1e-4, 0.0, 0.0));
    let up = cross(k, right);
    let p = abs(vec2f(dot(d, right), dot(d, up)) / c);
    let e = vec2f(1.0) - smoothstep(half - vec2f(soft), half + vec2f(soft), p);
    return e.x * e.y;
}

const RIM: vec3f = vec3f(0.80, 0.22, -0.56);
const BOUNCE: vec3f = vec3f(-0.72, -0.40, 0.56);
const FILL: vec3f = vec3f(0.62, 0.05, 0.78);
// Across the bounce card: the side of this plane the card is lit on.
const SLANT: vec3f = vec3f(0.0, 0.66, -0.752);
const WINDOW: vec3f = vec3f(-0.10, 0.20, 0.97);

// The studio's radiance in camera-frame direction d, blurred for a surface of `rough`ness.
fn studio(d: vec3f, rough: f32) -> f32 {
    let soft = 0.012 + rough;
    // A dim room: darker toward the floor, a little lighter overhead.
    var l = mix(0.035, 0.30, smoothstep(-0.7, 0.9, d.y));
    // The key: a large box up and to the left of the camera.
    l += 3.2 * fr.studio.x * soft_box(d, fr.key_dir.xyz, vec2f(0.55, 0.42), soft);
    // A strip behind and to the right: the rim along the body's far edges.
    l += 2.6 * fr.studio.z * soft_box(d, normalize(RIM), vec2f(0.22, 0.95), soft);
    // A panel overhead, reaching back: the top edge.
    l += 1.5 * soft_box(d, vec3f(0.0, 1.0, 0.0), vec2f(1.6, 1.9), soft + 0.15);
    // A card low on each side, its upper edge running on a slant: what a face turned toward a
    // 3/4 camera mirrors, so a sheet of glass there shows a sheen with an edge across it.
    let low = vec3f(-abs(d.x), d.y, d.z);
    let card = soft_box(low, normalize(BOUNCE), vec2f(0.9, 0.8), soft + 0.25);
    l += 1.1 * fr.studio.y * card * smoothstep(-soft, soft, dot(low, normalize(SLANT)) + 0.58);
    // A window behind the camera's left shoulder: the glint in the corner of a face seen square on.
    l += 1.2 * soft_box(d, normalize(WINDOW), vec2f(0.10, 0.13), soft);
    // A weak fill from the right front.
    l += 0.35 * fr.studio.y * soft_box(d, normalize(FILL), vec2f(0.5, 0.7), soft + 0.3);
    return l;
}

// What a matte surface facing n (camera frame) gathers from the studio.
fn gathered(n: vec3f) -> f32 {
    let sky = mix(0.06, 0.34, n.y * 0.5 + 0.5);
    let key = 0.95 * fr.studio.x * max(dot(n, fr.key_dir.xyz), 0.0);
    let rim = 0.30 * fr.studio.z * max(dot(n, normalize(RIM)), 0.0);
    let fill = fr.studio.y * (0.22 * max(dot(n, normalize(FILL)), 0.0) + 0.16 * max(dot(n, normalize(BOUNCE)), 0.0));
    return sky + key + rim + fill;
}

// How much of what its cover glass mirrors a lit screen shows: a screen's own light drowns most
// of a reflection.
const SCREEN_SHEEN: f32 = 0.45;

// How far p is outside a box of half size b round the origin (negative inside).
fn outside(p: vec2f, b: vec2f) -> f32 {
    let q = abs(p) - b;
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0);
}


// The cluster block's width over its height (sim_core's body::CLUSTER_ASPECT; a test holds the two).
const CLUSTER_ASPECT: f32 = 2.6;

fn hash21(p: vec2f) -> f32 {
    return fract(sin(dot(p, vec2f(127.1, 311.7))) * 43758.5453);
}

fn value_noise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    return mix(mix(hash21(i), hash21(i + vec2f(1.0, 0.0)), u.x), mix(hash21(i + vec2f(0.0, 1.0)), hash21(i + vec2f(1.0, 1.0)), u.x), u.y);
}

// Brushed metal: fine streaks along the part (across v), as a gain on its color.
fn brushed(uv: vec2f) -> f32 {
    let fine = value_noise(vec2f(uv.x * 6.0, uv.y * 900.0));
    let coarse = value_noise(vec2f(uv.x * 2.0, uv.y * 140.0));
    return 0.86 + 0.16 * fine + 0.1 * coarse;
}

// The cabin's lights (#1450): amber instruments with yellow-green and red readouts, the one yellow
// accent line, a little teal only in the cluster's hologram, and the cool night through the
// windshield.
const AMBER: vec3f = vec3f(1.0, 0.52, 0.06);
const VFD: vec3f = vec3f(0.62, 1.0, 0.22);
const SIGNAL: vec3f = vec3f(1.0, 0.09, 0.03);
const LINE: vec3f = vec3f(1.0, 0.80, 0.08);
const TEAL: vec3f = vec3f(0.08, 0.85, 0.92);
const NIGHT: vec3f = vec3f(0.55, 0.66, 0.95);

// One layer of a skyline (v grows down): towers `cols` to the glass's width rising from `base` up to
// `tall`, each its own height; 1 inside a tower. `id` is which tower, `top` where its roof is.
fn towers(uv: vec2f, cols: f32, base: f32, tall: f32, seed: f32) -> vec3f {
    let x = uv.x * cols;
    let id = floor(x);
    let h = hash21(vec2f(id, seed));
    let top = base - tall * (0.25 + 0.75 * h * h);
    // Some towers step back near their top.
    let edge = abs(fract(x) - 0.5);
    let setback = select(0.0, tall * 0.08, edge > 0.32 && hash21(vec2f(id, seed + 3.0)) > 0.5);
    return vec3f(step(top + setback, uv.y), id, top + setback);
}

// Knit fabric (a headset's light seal and band; u along it, v across): wales along u, stitches
// across them and a little fuzz, as a gain on the base.
fn knit(uv: vec2f) -> f32 {
    let p = uv * vec2f(150.0, 14.0);
    let wale = 0.5 + 0.5 * cos(p.x * 6.2831853);
    let stitch = 0.5 + 0.5 * cos((p.y + 0.25 * wale) * 6.2831853 * 2.0);
    let fuzz = value_noise(p * vec2f(0.7, 3.0));
    return clamp(0.82 + 0.16 * wale * stitch + 0.1 * fuzz, 0.7, 1.15);
}

// The city at night beyond the windshield (v grows down): a navy sky into a warm sodium haze, two
// layers of towers with lit windows and the odd amber or teal sign, and a dark street.
fn environment(uv: vec2f) -> vec3f {
    let q = fr.flags.w;
    var c = mix(vec3f(0.003, 0.005, 0.016), vec3f(0.035, 0.045, 0.075), smoothstep(0.0, 0.7, uv.y));
    c = mix(c, vec3f(0.16, 0.10, 0.06), smoothstep(0.6, 0.88, uv.y));
    // The far towers, hazed into the sky.
    let far = towers(uv, 70.0, 0.88, 0.42, 1.0);
    if (far.x > 0.5) {
        c = mix(c, vec3f(0.04, 0.04, 0.055), 0.75);
        if (q >= 1.0) {
            let w = vec2f(uv.x * 900.0, uv.y * 120.0);
            let lit = step(0.74, hash21(floor(w))) * step(0.25, fract(w.x)) * step(0.3, fract(w.y));
            c += vec3f(0.30, 0.20, 0.10) * lit * 0.35;
        }
    }
    // The near towers: darker, with windows and the odd sign.
    let near = towers(uv + vec2f(0.013, 0.0), 26.0, 0.93, 0.62, 7.0);
    if (near.x > 0.5) {
        c = vec3f(0.010, 0.011, 0.016) + 0.04 * vec3f(0.5, 0.35, 0.2) * smoothstep(0.55, 0.93, uv.y);
        let w = vec2f(uv.x * 520.0, uv.y * 70.0);
        let lit = step(0.68, hash21(floor(w) + near.y)) * step(0.3, fract(w.x)) * step(0.35, fract(w.y));
        let warm = select(vec3f(0.95, 0.62, 0.30), vec3f(0.75, 0.85, 0.95), hash21(floor(w) * 1.7) > 0.75);
        c += warm * lit * select(0.12, 0.28, q >= 1.0);
        // A sign: a glowing panel hung on one tower in six, amber or teal.
        let pick = hash21(vec2f(near.y, 11.0));
        if (pick > 0.82) {
            let x = fract((uv.x + 0.013) * 26.0);
            let y = (uv.y - near.z) / 0.62;
            let sign = step(0.2, x) * step(x, 0.42) * step(0.08, y) * step(y, 0.08 + 0.18 * hash21(vec2f(near.y, 5.0)));
            let hue = select(AMBER, TEAL, pick > 0.93);
            c = mix(c, hue * 1.1, sign);
            c += hue * 0.08 * (1.0 - smoothstep(0.0, 0.2, abs(x - 0.31))) * (1.0 - smoothstep(0.0, 0.3, y)) * select(0.5, 1.0, q >= 1.0);
        }
    }
    // The street, and the city's sodium glow over the skyline.
    c = mix(c, vec3f(0.015, 0.012, 0.012), smoothstep(0.93, 0.95, uv.y));
    c += vec3f(0.30, 0.15, 0.05) * exp(-pow((uv.y - 0.9) * 9.0, 2.0)) * 0.45;
    return c;
}

// One dial of the cluster at c (in height units, y down): a ring, ticks over a 270 degree sweep,
// the share of it `value` has swept and a needle.
fn dial(p: vec2f, c: vec2f, value: f32) -> f32 {
    let q = p - c;
    let r = length(q);
    let sweep = fract((atan2(q.y, q.x) - 2.3562) / 6.2832);
    let inside = step(sweep, 0.75);
    let ring = (1.0 - smoothstep(0.008, 0.016, abs(r - 0.37))) * 0.35;
    let arc = (1.0 - smoothstep(0.012, 0.02, abs(r - 0.345))) * inside * step(sweep, value * 0.75) * 1.0;
    let t = fract(sweep / 0.075);
    let ticks = (1.0 - smoothstep(0.0, 0.07, min(t, 1.0 - t))) * step(0.285, r) * step(r, 0.325) * inside * 0.7;
    let a = 2.3562 + 6.2832 * 0.75 * value;
    let tip = vec2f(cos(a), sin(a)) * 0.27;
    let along = clamp(dot(q, tip) / dot(tip, tip), 0.0, 1.0);
    let needle = 1.0 - smoothstep(0.006, 0.014, length(q - tip * along));
    return clamp(ring + arc + ticks + needle * 0.9, 0.0, 1.0);
}

// A ring of `count` segments round c, radius r, `w` thick, over a 270 degree sweep, those up to
// `value` of it lit: x the lit share, y the unlit (dim) share.
fn segments(p: vec2f, c: vec2f, r: f32, w: f32, count: f32, value: f32) -> vec2f {
    let q = p - c;
    let sweep = fract((atan2(q.y, q.x) - 2.3562) / 6.2832) / 0.75;
    let band = (1.0 - smoothstep(w * 0.5 - 0.006, w * 0.5, abs(length(q) - r))) * step(sweep, 1.0);
    let cell = fract(sweep * count);
    let gap = smoothstep(0.0, 0.08, cell) * smoothstep(1.0, 0.82, cell);
    let on = step(sweep, value);
    return vec2f(band * gap * on, band * gap * (1.0 - on));
}

// A strip of `n` segments in the box from `a` (its top-left) of `size`, those up to `level` of
// its length lit: x the lit share, y the unlit (a VFD's segments show faintly when off).
fn strip(p: vec2f, a: vec2f, size: vec2f, n: f32, level: f32) -> vec2f {
    let q = (p - a) / size;
    let inside = step(0.0, q.x) * step(q.x, 1.0) * step(0.0, q.y) * step(q.y, 1.0);
    let cell = fract(q.x * n);
    let gap = step(0.16, cell) * step(cell, 0.9);
    let on = step(q.x, level);
    return vec2f(inside * gap * on, inside * gap * (1.0 - on));
}

// A VFD's dot mesh: round dots `pitch` apart, faded to their average where a pixel (`fp`, in the
// same units) is too coarse to show them.
fn dots(p: vec2f, pitch: f32, fp: f32) -> f32 {
    let d = length(fract(p / pitch) - vec2f(0.5));
    return mix(1.0 - smoothstep(0.3, 0.42, d), 0.55, smoothstep(0.25, 0.7, fp / pitch));
}

// The cluster's readouts at `p` (height units, y down, the glass's middle at 0; no lettering):
// three long amber bar strips on the left, a dot-matrix bar graph in yellow-green on the right,
// a row of square lamps and a long thin strip across the foot.
fn readouts(p: vec2f, fp: f32) -> vec3f {
    var c = vec3f(0.0);
    var ghost = 0.0;
    let levels = array<f32, 3>(0.72, 0.46, 0.88);
    for (var i = 0; i < 3; i++) {
        let s = strip(p, vec2f(-1.2, -0.36 + f32(i) * 0.15), vec2f(0.74, 0.07), 22.0, levels[i]);
        c += AMBER * s.x;
        ghost += s.y;
    }
    // The bar graph: columns of square dots, each its own height.
    let g = (p - vec2f(0.44, -0.38)) / vec2f(0.76, 0.56);
    if (g.x > 0.0 && g.x < 1.0 && g.y > 0.0 && g.y < 1.0) {
        let col = floor(g.x * 14.0);
        let tall = 0.25 + 0.7 * fract(sin(col * 12.9898 + 4.0) * 43758.5453);
        let cell = fract(vec2f(g.x * 14.0, g.y * 10.0));
        let sq = step(0.14, cell.x) * step(cell.x, 0.86) * step(0.14, cell.y) * step(cell.y, 0.86);
        let on = step(1.0 - tall, g.y);
        c += mix(VFD, AMBER, step(0.85, 1.0 - g.y) * on) * sq * on;
        ghost += sq * (1.0 - on);
    }
    // The lamps: eight squares under the strips, two of them red.
    for (var i = 0; i < 8; i++) {
        let box = 1.0 - smoothstep(0.0, 0.006, outside(p - vec2f(-1.15 + f32(i) * 0.095, 0.2), vec2f(0.03, 0.03)));
        let lit = select(0.0, 1.0, fract(sin(f32(i) * 7.31) * 913.7) > 0.35);
        c += select(AMBER, SIGNAL, i == 2 || i == 6) * box * lit * 0.9;
        ghost += box * (1.0 - lit);
    }
    // The long strip across the foot.
    let foot = strip(p, vec2f(-1.2, 0.34), vec2f(2.4, 0.05), 60.0, 0.63);
    c += AMBER * foot.x * 0.9;
    ghost += foot.y;
    return c * dots(p, 0.022, fp) + AMBER * 0.035 * ghost;
}

// The hologram in the cluster's middle, the only teal in the cabin: a segmented ring round a stack
// of bars, framed in a thin line.
fn hologram(p: vec2f) -> vec3f {
    let q = p - vec2f(0.0, -0.02);
    let ring = segments(p, vec2f(0.0, -0.02), 0.3, 0.05, 24.0, 0.7);
    var c = TEAL * (ring.x * 1.2 + ring.y * 0.1);
    let inner = segments(p, vec2f(0.0, -0.02), 0.235, 0.01, 1.0, 1.0);
    c += TEAL * inner.x * 0.4;
    for (var i = 0; i < 3; i++) {
        let bar = 1.0 - smoothstep(0.0, 0.008, outside(q - vec2f(0.0, -0.06 + f32(i) * 0.065), vec2f(0.13 - 0.025 * f32(i), 0.02)));
        c += mix(TEAL, vec3f(0.9), 0.3) * bar * (1.0 - 0.25 * f32(i));
    }
    let box = 1.0 - smoothstep(0.0, 0.008, abs(outside(q, vec2f(0.37, 0.4))));
    return c + TEAL * box * 0.35;
}

// The cluster on dark glass: its readouts, its hologram (at high quality, the hologram's colors
// split a hair apart), a faint mesh over everything at medium quality and up.
fn gauges(uv: vec2f, fp: f32) -> vec3f {
    let q = fr.flags.w;
    let p = (uv - vec2f(0.5)) * vec2f(CLUSTER_ASPECT, 1.0);
    var c = readouts(p, fp);
    var h = hologram(p);
    if (q >= 2.0) {
        let split = vec2f(0.006, 0.0);
        h = vec3f(hologram(p + split).r, h.g, hologram(p - split).b);
    }
    if (q >= 1.0) {
        h *= 0.75 + 0.25 * sin(uv.y * 340.0) * sin(uv.y * 340.0);
        // Light spilling into the glass round what is lit.
        c += readouts(p * 0.985, 1.0) * 0.1;
    }
    let base = vec3f(0.006, 0.005, 0.004) + AMBER * 0.006 * (1.0 - uv.y);
    return base + c + h;
}

fn hash31(p: vec3f) -> f32 {
    return fract(sin(dot(p, vec3f(127.1, 311.7, 74.7))) * 43758.5453);
}

// Value noise in 3D, about one feature per unit.
fn noise3(p: vec3f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(mix(hash31(i), hash31(i + vec3f(1.0, 0.0, 0.0)), u.x), mix(hash31(i + vec3f(0.0, 1.0, 0.0)), hash31(i + vec3f(1.0, 1.0, 0.0)), u.x), u.y);
    let b = mix(
        mix(hash31(i + vec3f(0.0, 0.0, 1.0)), hash31(i + vec3f(1.0, 0.0, 1.0)), u.x),
        mix(hash31(i + vec3f(0.0, 1.0, 1.0)), hash31(i + vec3f(1.0, 1.0, 1.0)), u.x),
        u.y
    );
    return mix(a, b, u.z);
}

// Leather's pebbled grain at a point (mm): ridges between soft pebbles about a millimeter across.
fn grain(p: vec3f) -> f32 {
    let a = noise3(p * 1.35);
    let b = noise3(p * 3.3 + vec3f(17.0));
    return 0.7 * (1.0 - abs(2.0 * a - 1.0)) + 0.3 * b;
}

// A normal bent by a height field whose change across the pixel is dh1 (x) and dh2 (y), the
// surface's own change across it dp1 and dp2 (Mikkelsen's surface gradient).
fn bumped(n: vec3f, dp1: vec3f, dp2: vec3f, dh1: f32, dh2: f32) -> vec3f {
    let r1 = cross(dp2, n);
    let r2 = cross(n, dp1);
    let det = dot(dp1, r1);
    if (abs(det) < 1e-12) { return n; }
    let g = sign(det) * (dh1 * r1 + dh2 * r2);
    return normalize(abs(det) * n - g);
}

// How much of a point (mm, on a plane) is a hole of a grid `pitch` apart, every other row offset,
// each `r` across: a coverage blend where the pixel (`foot` mm) is too coarse to show them.
fn holes(p: vec2f, pitch: f32, r: f32, foot: f32) -> f32 {
    var q = p / pitch;
    let row = floor(q.y);
    q.x += 0.5 * (row - 2.0 * floor(row * 0.5));
    let d = length(fract(q) - vec2f(0.5)) * pitch;
    let aa = max(foot, 0.02);
    let hole = 1.0 - smoothstep(r - aa, r + aa, d);
    let coverage = 3.14159 * r * r / (pitch * pitch);
    return mix(hole, coverage, smoothstep(0.25, 0.6, foot / pitch));
}

// A 2x2 twill of tows `tw` mm wide on a plane: x the tow's shading across it (0 at its edges),
// y 1 where the tow runs along the plane's u, 0 along its v.
fn twill(p: vec2f, tw: f32) -> vec2f {
    let g = p / tw;
    let c = floor(g);
    let f = fract(g);
    let k = c.x + c.y;
    let along_u = select(0.0, 1.0, k - 4.0 * floor(k * 0.25) < 2.0);
    let across = mix(f.x, f.y, along_u);
    // Each tow rounded across its width, a dark gap at its edges.
    let shade = sqrt(max(sin(3.14159 * across), 0.0)) * smoothstep(0.0, 0.08, across) * smoothstep(1.0, 0.92, across);
    return vec2f(shade, along_u);
}

// Ribbed padding: channels 11 mm apart along the plane's v, each puffed round between sunken
// seams: x how puffed the point is (1 at a channel's middle, 0 at its seams), y how much of it is
// a seam.
fn ribs(p: vec2f) -> vec2f {
    let f = fract(p.y / 11.0);
    let puff = sqrt(max(sin(3.14159 * f), 0.0));
    return vec2f(puff, 1.0 - smoothstep(0.0, 0.07, min(f, 1.0 - f)));
}

// What the cabin's instruments (#1450) give a surface facing `d` (body frame): a warm amber
// glow off the dash, onto what faces it.
fn instrument_fill(d: vec3f) -> vec3f {
    return AMBER * 0.05 * smoothstep(-0.3, 0.9, d.z) * smoothstep(-0.6, 0.4, d.y + 0.2);
}

// What a surface mirrors of the cabin's lights in direction `d` (body frame): the yellow line
// across the dash ahead, the amber of the instruments under it, and the night through the glass.
fn instrument_mirror(d: vec3f, rough: f32) -> vec3f {
    let soft = 0.03 + rough;
    let line = soft_box(d, normalize(vec3f(0.0, 0.3, -1.0)), vec2f(1.6, 0.03), soft);
    let amber = soft_box(d, normalize(vec3f(-0.35, 0.05, -1.0)), vec2f(0.35, 0.12), soft);
    let spread = 1.0 / (1.0 + 6.0 * rough);
    return (LINE * 0.7 * line + AMBER * 0.35 * amber) * spread + NIGHT * 0.05 * smoothstep(0.0, 0.8, -d.z) * smoothstep(-0.2, 0.6, d.y);
}

// The light through a cabin's windshield, in the body's frame: from above, a little ahead and to
// the driver's side.
const CABIN_KEY: vec3f = vec3f(-0.25, 0.9, -0.36);

// How much of the windshield's light reaches a point (body mm): what lies under the pad, back of
// where its nose's shadow falls, is shaded, softer the further below it.
fn pad_shadow(p: vec3f) -> f32 {
    let under = fr.cam_x.w;
    let nose = fr.cam_y.w;
    if (p.y >= under) { return 1.0; }
    let k = normalize(CABIN_KEY);
    let drop = under - p.y;
    let hit = p.z + drop * k.z / k.y;
    let soft = 1.5 + 0.22 * drop;
    return mix(0.08, 1.0, smoothstep(nose - soft, nose + soft, hit));
}

// A filmic curve (Narkowicz's fit of ACES): rich blacks, highlights rolling off to white.
fn film(x: vec3f) -> vec3f {
    return clamp((x * (2.51 * x + 0.03)) / (x * (2.43 * x + 0.59) + 0.14), vec3f(0.0), vec3f(1.0));
}

@fragment fn fs(v: V, @builtin(front_facing) facing: bool) -> @location(0) vec4f {
    let t = clamp(turned(v.uv, fr.flags.y), vec2f(0.0), vec2f(1.0));
    var frame = textureSample(screen, samp, fr.uv_rect.xy + t * fr.uv_rect.zw).rgb;
    if (fr.flags.x > 0.5) { frame = decode(frame); }

    if (abs(dr.base.a - 2.0) < 0.5) {
        // The floor: what is behind it (the stage's color, or an environment's backdrop, #1530),
        // darkened under the body by blending black over it. Seen from below there is none.
        let blur = max(dr.params.w, 1.0);
        let d = outside(v.world.xz - fr.foot.xy, fr.foot.zw) / blur;
        let fall = clamp(1.0 - d, 0.0, 1.0);
        let a = fr.stage.a * fall * fall * (3.0 - 2.0 * fall);
        if (!facing || a < 0.004) { discard; }
        return vec4f(0.0, 0.0, 0.0, a);
    }

    // A light that shines, and the sky beyond the windshield: their own color, whatever lights them.
    if (abs(dr.base.a - 4.0) < 0.5) {
        // Its hue rolls off toward white instead of clipping; at medium quality and up in a cabin,
        // a lamp's face toward the eye burns a little whiter and its edges fall to the saturated hue.
        var glow = dr.base.rgb * 2.2;
        if (fr.flags.w >= 1.0 && fr.flags.z > 0.5) {
            let ng = select(-1.0, 1.0, facing) * normalize(v.n);
            let core = pow(max(dot(ng, normalize(fr.eye.xyz - v.world)), 0.0), 2.0);
            let peak = max(dr.base.r, max(dr.base.g, dr.base.b));
            glow = dr.base.rgb * (0.9 + 0.9 * core) + vec3f(0.15 * peak * core * core);
        }
        return vec4f(vec3f(1.0) - exp(-glow), 1.0);
    }
    if (abs(dr.base.a - 6.0) < 0.5) { return vec4f(windshield_view(v.uv), 1.0); }

    let quality = fr.flags.w;
    let cabin = fr.flags.z > 0.5;
    var n = normalize(v.n);
    if (!facing) { n = -n; }
    var base = dr.base.rgb;
    var reflectance = dr.params.z;
    var rough = clamp(dr.params.y, 0.02, 1.0);
    // How much of the surface mirrors (a hole doesn't), and a soft sheen at grazing angles (suede).
    var gloss = 1.0;
    var sheen = 0.0;
    // How the body's frame and the world change across the pixel; a pixel's footprint on the body,
    // mm (patterns finer than it fade to their average); and the plane a pattern is drawn on: the
    // body's axes the surface faces most, and those axes in the world. Only the patterned
    // materials read them (carbon, the leathers, the grille, worn paint: 8, 9 and 11 to 14), so
    // every other body skips the setup (#1532). `dr` is a uniform, so the branch keeps the
    // derivatives in uniform control flow, as are the earlier returns.
    let patterned = dr.base.a > 7.5 && dr.base.a < 14.5 && abs(dr.base.a - 10.0) >= 0.5;
    var dl1 = vec3f(0.0);
    var dl2 = vec3f(0.0);
    var dp1 = vec3f(0.0);
    var dp2 = vec3f(0.0);
    var foot = 0.0;
    var plane = vec2f(0.0);
    var dplane1 = vec2f(0.0);
    var dplane2 = vec2f(0.0);
    var pu = vec3f(0.0);
    var pv = vec3f(0.0);
    if (patterned) {
        dl1 = dpdx(v.local);
        dl2 = dpdy(v.local);
        dp1 = dpdx(v.world);
        dp2 = dpdy(v.world);
        foot = max(length(dl1), length(dl2));
        let nl = abs(v.nloc);
        plane = v.local.xy;
        dplane1 = dl1.xy;
        dplane2 = dl2.xy;
        pu = dr.model[0].xyz;
        pv = dr.model[1].xyz;
        if (nl.x > nl.y && nl.x > nl.z) {
            plane = v.local.zy;
            dplane1 = dl1.zy;
            dplane2 = dl2.zy;
            pu = dr.model[2].xyz;
        } else if (nl.y > nl.z) {
            plane = v.local.xz;
            dplane1 = dl1.xz;
            dplane2 = dl2.xz;
            pv = dr.model[2].xyz;
        }
        pu = normalize(pu);
        pv = normalize(pv);
    }
    let e = normalize(fr.eye.xyz - v.world);

    if (abs(dr.base.a - 7.0) < 0.5) { base = base * brushed(v.uv); }
    if (abs(dr.base.a - 15.0) < 0.5) { base = base * knit(v.uv); }
    // What the surface gives off itself.
    let emit = vec3f(0.0);
    // How much of a painted part is worn through to the steel under it.
    var bare = 0.0;
    let hide = abs(dr.base.a - 9.0) < 0.5 || abs(dr.base.a - 11.0) < 0.5 || abs(dr.base.a - 13.0) < 0.5;
    if (hide && quality >= 1.0) {
        // Leather: a pebbled grain bending the normal, darker and rougher in its creases, and worn
        // in broad patches: paler and polished where hands and knees have rubbed it.
        let h = grain(v.local);
        let amp = 0.16 * (1.0 - smoothstep(0.35, 1.1, foot));
        n = bumped(n, dp1, dp2, amp * (grain(v.local + dl1) - h), amp * (grain(v.local + dl2) - h));
        let worn = smoothstep(0.66, 0.9, noise3(v.local * 0.06 + vec3f(3.1))) * (0.6 + 0.4 * noise3(v.local * 0.6));
        base = base * (0.8 + 0.4 * h) * (1.0 + 0.3 * worn);
        rough = mix(mix(0.62, 0.45, h), 0.36, worn);
    }
    if (abs(dr.base.a - 13.0) < 0.5) {
        // Ribbed: padded channels 11 mm apart, each puffed round between sunken seams.
        let rb = ribs(plane);
        base = base * (1.0 - 0.7 * rb.y) * (0.72 + 0.28 * rb.x);
        if (quality >= 1.0) {
            let amp = 1.4 * (1.0 - smoothstep(0.8, 3.0, foot));
            n = bumped(n, dp1, dp2, amp * (ribs(plane + dplane1).x - rb.x), amp * (ribs(plane + dplane2).x - rb.x));
        }
    }
    if (abs(dr.base.a - 14.0) < 0.5) {
        // Worn paint: chalky and uneven, chipped through to bare steel in patches and along fine
        // scratches, grimier in the creases (medium quality and up; low is the flat color).
        let ao_v = clamp(v.ao, 0.0, 1.0);
        if (quality >= 1.0) {
            let small = noise3(v.local * 0.5);
            let big = noise3(v.local * 0.09 + vec3f(11.0));
            bare = smoothstep(0.7, 0.76, 0.7 * big + 0.3 * small);
            let s = vec2f(plane.x * 0.8 + plane.y * 0.25, plane.y * 0.8 - plane.x * 0.25);
            let lane = floor(s.y / 1.7);
            let scratch = (1.0 - smoothstep(0.0, 0.09, abs(fract(s.y / 1.7) - 0.5) - 0.42)) * step(0.82, hash21(vec2f(lane, floor(s.x / 23.0))));
            bare = max(bare, scratch * (1.0 - smoothstep(0.5, 1.5, foot)) * 0.85);
            base = base * (0.72 + 0.5 * small) * (1.0 + 0.35 * big);
        }
        base = mix(base, vec3f(0.22, 0.22, 0.23), bare) * mix(0.4, 1.0, ao_v);
        rough = mix(0.62, 0.3, bare);
    }
    if (abs(dr.base.a - 11.0) < 0.5) {
        // Perforated: holes 0.9 mm across on a 2.4 mm grid, black and dull.
        let hole = holes(plane, 2.4, 0.45, foot);
        base = base * (1.0 - 0.95 * hole);
        gloss = 1.0 - hole;
    }
    if (abs(dr.base.a - 10.0) < 0.5) {
        // Suede: a fine nap, lighter where the fibers lie toward the eye, brightening at grazing angles.
        let nap = select(0.5, noise3(v.local * 2.4), quality >= 1.0);
        base = base * (0.82 + 0.36 * nap);
        sheen = 0.9;
        gloss = 0.5;
    }
    if (abs(dr.base.a - 12.0) < 0.5) {
        // A grille: 1.1 mm holes on a 1.8 mm grid.
        let hole = holes(plane, 1.8, 0.55, foot);
        base = base * (1.0 - 0.97 * hole);
        gloss = 1.0 - hole;
    }
    var fiber = vec3f(0.0);
    var weave = 0.0;
    // A clear coat over the surface: a second, sharp reflection (carbon's resin).
    var coat = 0.0;
    if (abs(dr.base.a - 8.0) < 0.5) {
        // Carbon: a twill of 1.4 mm tows under the clear coat, each tow's own sheen along its fibers.
        let tw = twill(plane, 1.4);
        let fade = smoothstep(0.5, 1.2, foot / 1.4);
        weave = mix(tw.x, 0.62, fade);
        fiber = select(pv, pu, tw.y > 0.5);
        base = mix(vec3f(0.004, 0.0042, 0.005), vec3f(0.022, 0.023, 0.026), weave);
        // The weave itself is satin; the coat over it is the gloss.
        if (quality >= 1.0) {
            rough = 0.3;
            coat = 1.0;
        }
    }
    if (abs(dr.base.a - 3.0) < 0.5) {
        // A lens: its front element bulges, so what it mirrors bends across it; a dark barrel
        // round a coated element, with a faint ring where the two meet.
        let c = (v.uv - vec2f(0.5)) * 2.0;
        let r = length(c);
        let bulge = normalize(dr.model[0].xyz) * c.x - normalize(dr.model[1].xyz) * c.y;
        n = normalize(n + 0.55 * bulge);
        let element = 1.0 - smoothstep(0.50, 0.58, r);
        base = mix(vec3f(0.0015, 0.0015, 0.002), vec3f(0.004, 0.007, 0.022), element);
        base += vec3f(0.02) * (1.0 - smoothstep(0.0, 0.035, abs(r - 0.66)));
        reflectance = mix(0.04, dr.params.z, element);
    }
    // A surface that turns within the pixel mirrors a spread of directions: blur what it mirrors.
    let turn_x = (dr.model * vec4f(dpdx(v.nloc), 0.0)).xyz;
    let turn_y = (dr.model * vec4f(dpdy(v.nloc), 0.0)).xyz;
    rough = min(rough + 0.3 * sqrt(max(dot(turn_x, turn_x), dot(turn_y, turn_y))), 1.0);
    let nv = max(dot(n, e), 0.0);
    let r_world = reflect(-e, n);
    let mirrored = to_camera(r_world);
    let grazing = pow(1.0 - nv, 5.0);

    if (abs(dr.base.a - 5.0) < 0.5) {
        // The cluster: its readouts, and the glass's reflection over them.
        let glass = (reflectance + (1.0 - reflectance) * grazing) * studio(mirrored, rough);
        let fp = max(length(dpdx(v.uv)), length(dpdy(v.uv)));
        return vec4f(gauges(v.uv, fp) + vec3f(min(glass, 0.2) * 0.6), 1.0);
    }

    if (abs(dr.base.a - 1.0) < 0.5) {
        // The live screen: its own pixels, and over them what the cover glass mirrors.
        if (fr.env[0].x > 0.5) {
            // An environment lights the glass: its own reflection, not the studio's (environment.wgsl).
            let lit = frame * (1.0 - clamp(dr.params.w, 0.0, 1.0));
            return vec4f(environment_glass(lit, n, e, v.uv), 1.0);
        }
        let glass = (reflectance + (1.0 - reflectance) * grazing) * studio(mirrored, rough);
        // params.w dims a display turning off as a fold ends (0 full, 1 dark).
        let shown = frame * (1.0 - clamp(dr.params.w, 0.0, 1.0));
        return vec4f(shown + vec3f(min(glass, 0.2) * SCREEN_SHEEN * fr.eye.w), 1.0);
    }

    let metallic = max(dr.params.x, bare);
    let f0 = mix(vec3f(reflectance), base, metallic);
    // A rough surface's grazing reflection is weaker than a mirror's.
    let fresnel = (f0 + (max(vec3f(1.0 - rough), f0) - f0) * grazing) * gloss;
    let nc = to_camera(n);
    // What it mirrors: brushed metal stretches the reflection across its streaks (along the
    // direction its UVs' u runs), sampled more finely at higher quality.
    var mirror = studio(mirrored, rough);
    if (abs(dr.base.a - 7.0) < 0.5 && quality >= 1.0) {
        let tg = dpdx(v.world) * dpdy(v.uv).y - dpdy(v.world) * dpdx(v.uv).y;
        if (dot(tg, tg) > 1e-12) {
            let tangent = normalize(tg - n * dot(tg, n));
            let taps = select(3, 5, quality >= 2.0);
            var sum = 0.0;
            for (var i = 0; i < taps; i++) {
                let s = (f32(i) / f32(taps - 1) - 0.5) * 0.9;
                sum += studio(to_camera(normalize(r_world + tangent * s)), rough * 0.45);
            }
            mirror = sum / f32(taps);
        }
    }
    var diffuse_light = vec3f(gathered(nc));
    var spec_light = vec3f(mirror);
    var ao = 1.0;
    // The body's own frame: the surface's normal and what it mirrors (the cabin's lights are fixed
    // to it, not to the camera). Only a cabin reads them.
    var n_body = vec3f(0.0);
    var r_body = vec3f(0.0);
    if (cabin) {
        let model_axes = mat3x3f(normalize(dr.model[0].xyz), normalize(dr.model[1].xyz), normalize(dr.model[2].xyz));
        n_body = normalize(transpose(model_axes) * n);
        r_body = transpose(model_axes) * r_world;
        // The cabin at night: a soft key from over the camera's shoulder so its shapes read, the
        // night's cool light through the windshield (shaded under the pad), the instruments'
        // amber, the occlusion baked into the mesh.
        let key = to_camera(normalize((dr.model * vec4f(CABIN_KEY, 0.0)).xyz));
        let lit_by_key = pad_shadow(v.local);
        ao = clamp(v.ao, 0.0, 1.0);
        // The footwell: darker toward the floor, under the dash.
        let well = mix(0.3, 1.0, smoothstep(fr.cam_z.w, fr.cam_z.w + 55.0, v.local.y) * 0.5 + 0.5 * lit_by_key);
        let soft = vec3f(1.0, 0.95, 0.88);
        diffuse_light = (0.36 * diffuse_light * soft + 0.28 * max(dot(nc, key), 0.0) * lit_by_key * NIGHT + instrument_fill(n_body)) * well;
        // Gloss mirrors the studio's boxes (dimmed), the glasshouse's night and the dash's lights.
        let glasshouse = (0.06 * smoothstep(-0.3, 0.9, mirrored.y) + 0.04 * smoothstep(0.5, 0.95, abs(mirrored.x))) * NIGHT;
        let night = 0.25 * soft_box(mirrored, key, vec2f(0.7, 0.45), 0.02 + rough) * lit_by_key * NIGHT;
        spec_light = (0.42 * spec_light * soft + glasshouse + night + instrument_mirror(r_body, rough)) * well;
    }
    var diffuse = base * (1.0 - metallic) * diffuse_light;
    // Suede's nap catches light at grazing angles.
    diffuse += base * sheen * pow(1.0 - nv, 2.5) * (0.6 + diffuse_light);
    var lit = diffuse * ao + fresnel * spec_light * mix(1.0, ao, 0.7);
    if (cabin && quality >= 1.0) {
        let key = to_camera(normalize((dr.model * vec4f(CABIN_KEY, 0.0)).xyz));
        let well = smoothstep(fr.cam_z.w, fr.cam_z.w + 80.0, v.local.y);
        // A cool rim: edges turned away from the eye catch the night through the glass.
        let rim = 0.07 * pow(1.0 - nv, 3.0) * well * gloss;
        lit += NIGHT * rim * (0.3 + base) * ao;
        // The yellow line under the pad's nose washes the fascia below it, and the instruments'
        // amber pools low in the cabin: light that spills off them like a glow.
        let below = fr.cam_x.w - v.local.y;
        let strip = select(0.0, exp(-below / 16.0), below > 0.0) * max(n_body.z * 0.5 + 0.5, 0.0) * smoothstep(-10.0, 10.0, v.local.z - fr.cam_y.w + 40.0);
        let above = v.local.y - fr.cam_z.w;
        let pool = exp(-max(above, 0.0) / 40.0) * max(n_body.y * 0.6 + 0.4, 0.0);
        let spill = LINE * 0.05 * strip + AMBER * 0.015 * pool;
        lit += spill * (base * 8.0 + vec3f(0.04)) * (1.0 - metallic * 0.6) * ao;
        if (coat > 0.0) {
            // The clear coat: a dielectric's Fresnel over everything under it, mirroring sharply.
            let fc = 0.04 + 0.96 * grazing;
            let room = 0.07 * studio(mirrored, 0.02) + 0.04 * smoothstep(-0.3, 0.9, mirrored.y);
            let sun = 0.6 * soft_box(mirrored, key, vec2f(0.7, 0.45), 0.03) * pad_shadow(v.local);
            let seen = vec3f(room) * vec3f(0.9, 0.9, 0.95) + sun * NIGHT + instrument_mirror(r_body, 0.02);
            lit = lit * (1.0 - fc) + fc * seen * mix(1.0, ao, 0.7) * coat;
        }
    }
    if (abs(dr.base.a - 8.0) < 0.5 && quality >= 1.0) {
        // Each tow's fibers mirror the room along a line across them (the weave's shimmer).
        let along = dot(fiber, r_world);
        let shimmer = pow(max(1.0 - along * along, 0.0), 6.0) * weave;
        lit += vec3f(0.035, 0.036, 0.04) * shimmer * studio(mirrored, 0.35) * ao;
    }
    if (cabin) {
        // Night: a little cool in the blacks, the rest through the film curve.
        return vec4f(film(lit * 1.35 + emit + vec3f(0.0015, 0.0017, 0.0025)), 1.0);
    }
    // Highlights roll off instead of clipping.
    return vec4f(lit / (1.0 + 0.18 * lit), 1.0);
}
