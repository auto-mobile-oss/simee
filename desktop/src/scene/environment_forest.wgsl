// Forest (#1381): the canopy's gaps as an animated projected pattern over the glass, not a forest
// of geometry. Each gap is a pinhole that throws a sunfleck (an image of the sun's disk) about a
// phone across; the walk carries the pattern down the screen and the wind drifts and flutters it.
// What each level sheds: low draws one layer of leaves with hard edges; medium a second, smaller
// layer and the penumbra a gap's edge has; high a third layer of fluttering leaves.

// The shared block's tag under a canopy (scene/environment/forest.rs `KIND`). Its block's one
// vec4: x the share of the sky the leaves hide (0: none), y 1 / a sunfleck's diameter (1/m), z the
// wind's drift (m/s), w the walk's pace (m/s).
const FOREST_KIND: u32 = 2u;

// Whether a canopy is overhead: the shared block is the forest's and its leaves hide some sky.
fn forest_on() -> bool {
    return fr.env_kind.x == FOREST_KIND && fr.env_extra[0].x > 0.0;
}

// Where on the canopy's pattern the walk starts, in fleck sizes: a fleck lies across the screen's
// middle at time 0, so a snapshot (which draws time 0) shows one.
const FOREST_ORIGIN: vec2f = vec2f(19.5, 14.0);

// An integer hash (PCG-style rounds) to 0..1: unlike `hash21`'s sine, every GPU computes it to
// the bit, so the pattern a snapshot pins is the same on lavapipe and a Mac.
fn forest_hash(p: vec2i) -> f32 {
    var v = vec2u(p) * 1664525u + 1013904223u;
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> vec2u(16u));
    v.x += v.y * 1664525u;
    v.y += v.x * 1664525u;
    v = v ^ (v >> vec2u(16u));
    return f32(v.x >> 8u) / 16777215.0;
}

// Value noise over `forest_hash`'s lattice.
fn forest_noise(p: vec2f) -> f32 {
    let i = vec2i(floor(p));
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = mix(forest_hash(i), forest_hash(i + vec2i(1, 0)), u.x);
    let b = mix(forest_hash(i + vec2i(0, 1)), forest_hash(i + vec2i(1, 1)), u.x);
    return mix(a, b, u.y);
}

// A phone's front stack's diffuse reflectance (sim_core::environment::SCREEN_DIFFUSE).
const SCREEN_DIFFUSE: f32 = 0.01;
// The screen the pattern lands on, meters (a phone's): the flecks' size is physical.
const FOREST_SCREEN_M: vec2f = vec2f(0.07, 0.15);

// How much of the sun reaches the glass at `uv` (0 under the leaves, 1 in a sunfleck), `t` seconds
// into the walk at quality `q`. The threshold leaves the canopy's open share lit at each level.
fn forest_gap(uv: vec2f, t: f32, q: f32) -> f32 {
    let c = fr.env_extra[0];
    // Meters on the screen, carried down it by the walk and drifting with the wind, in fleck sizes.
    let walked = vec2f(c.z * (0.6 * t + 0.4 * sin(t * 0.7)), c.w * t);
    let p = (uv * FOREST_SCREEN_M + walked) * c.y + FOREST_ORIGIN;
    var n = forest_noise(p);
    var edge = 0.015;
    if (q >= 1.0) {
        // Lower leaves, nearer the device: smaller gaps that the wind sways on their own.
        let sway = vec2f(sin(t * 1.3), cos(t * 1.1)) * 0.25;
        n = 0.62 * n + 0.38 * forest_noise(p * 2.6 + sway + 17.0);
        edge = 0.04;
    }
    if (q >= 2.0) {
        // Single leaves fluttering in the gaps, a few times a second.
        let flutter = vec2f(sin(t * 5.3 + p.y), cos(t * 4.1 + p.x)) * 0.35;
        n = 0.8 * n + 0.2 * forest_noise(p * 6.3 + flutter + 41.0);
    }
    let open = 1.0 - c.x;
    // Each level's quantile of its own noise (fit by sampling it, good from 5% to 30% open).
    let th = select(select(0.865 - 0.78 * open, 0.758 - 0.567 * open, q >= 1.0), 0.717 - 0.478 * open, q >= 2.0);
    return smoothstep(th - edge, th + edge, n);
}

// The light the screen's surface itself sends back, in screen-white units: the sun's in a fleck and
// the leaves' everywhere, ρE/π (diffuse, so the same from any viewing angle), through the lenses.
fn forest_veil(n: vec3f, gap: f32) -> vec3f {
    let sun = fr.env[1].w * fr.env[2].xyz * max(dot(n, normalize(fr.env[1].xyz)), 0.0) * gap;
    // E/π for the sun; the leaves' and sky's luminance L lights the surface with E = πL, so ρL.
    return SCREEN_DIFFUSE * (sun * 2.0 / TAU + fr.env[3].xyz) * fr.env[13].z / fr.env[5].w;
}
