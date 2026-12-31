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

// A phone's front stack's diffuse reflectance (sim_body::environment::SCREEN_DIFFUSE).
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

// The backdrop under the canopy (#1530, environment.wgsl's `fs_backdrop`): the understory and
// trunks at eye height (fr.env[4], the leaves' shade), the lit canopy above (fr.env[3]) with the
// sky in its gaps, as many as the leaves leave open, and the forest floor (fr.env[5]) below. Blurred,
// the gaps are the bright discs a phone's portrait shot of a forest has.
const FOREST_HORIZON: f32 = -0.12;
fn forest_backdrop(p: vec2f, soft: f32, q: f32) -> vec3f {
    let c = fr.env_extra[0];
    let s = max(soft, 0.004);
    let leaves = fr.env[3].xyz;
    let shade = fr.env[4].xyz;
    let litter = fr.env[5].xyz;
    // The canopy closes overhead: shade at eye height, lit leaves up high, mottled by clumps.
    var tex = forest_noise(p * 5.0 + 3.0);
    if (q >= 1.0) { tex = 0.65 * tex + 0.35 * forest_noise(p * 13.0 + 29.0); }
    var l = mix(shade, leaves, smoothstep(FOREST_HORIZON, 0.45, p.y)) * (0.55 + 0.9 * tex);
    // The sky in the canopy's gaps: the sun's light through the haze above, more of it up high.
    let open = 1.0 - c.x;
    let sky = fr.env[1].w / TAU * 0.25 * mix(fr.env[2].xyz, vec3f(0.62, 0.78, 1.0), 0.5);
    let th = 1.0 - open * 1.6 * smoothstep(-0.05, 0.4, p.y);
    let gap = smoothstep(th - s * 4.0, th + s * 4.0, forest_noise(p * 7.0 + 61.0));
    l = mix(l, sky, gap * step(th, 1.0) * open);
    // Trunks: one in each column of the stage at its own place and girth, darker than the shade.
    let col = floor(p.x / 0.22);
    let at = (col + 0.2 + 0.6 * forest_hash(vec2i(i32(col), 7))) * 0.22;
    let girth = 0.012 + 0.03 * forest_hash(vec2i(i32(col), 11));
    let trunk = 1.0 - smoothstep(girth - s, girth + s, abs(p.x - at));
    let reach = 1.0 - smoothstep(0.25 - s, 0.35 + s, p.y);
    l = mix(l, shade * 0.3, trunk * reach);
    // The forest floor, hazed into the understory toward the horizon.
    let ground = mix(litter, shade, exp(-(FOREST_HORIZON - p.y) * 8.0));
    return mix(ground, l, smoothstep(FOREST_HORIZON - s, FOREST_HORIZON + s, p.y));
}
