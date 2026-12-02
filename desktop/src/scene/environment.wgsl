// Environment effects (#1378): the glass over the live screen, lit by the device's environment.
// Appended to scene.wgsl (it reads that file's `fr` and `dr`). Radiance is in cd/m²: the screen's
// own pixels are `screen_nits` at full white, so what the glass reflects is divided by that, and
// glare is just reflected light added to the picture, lifting the blacks and so cutting contrast.
//
// fr.env, in vec4s:
//  0: x on, z quality (0 low, 1 medium, 2 high), w time (s)
//  1: xyz the sun's direction (world), w its illuminance (lux)
//  2: rgb the sun's color, w rain on the glass (0..1)
//  3: rgb the sky overhead, w the glass's F0
//  4: rgb the sky at the horizon, w the glass's roughness
//  5: rgb the ground, w the screen's luminance at white
//  6-8: the device's pose, a rotation applied to the glass's normal (columns)
//  9-10, 11-12: two lamps: xyz direction, w angular radius; rgb radiance, w on
//  13: x wetness (unused by the shader today), y intensity, z the share of reflected light the
//      viewer's lenses pass (1 without polarized ones), w the share of the screen's own light they pass
//  14: a canopy overhead (#1381): x the share of the sky its leaves hide (0: none), y 1 / a
//      sunfleck's diameter (1/m), z the wind's drift (m/s), w the walk's pace (m/s)
//  15-21: the night city's lights (environment_city.wgsl)

// The sun's disk as a Gaussian's sigma, radians (sim_core::environment::SUN_SIGMA).
const SUN_SIGMA: f32 = 0.0023;
// The share of the world the viewer's own body hides from a face-on glass.
const VIEWER_BLOCK: f32 = 0.92;
const TAU: f32 = 6.2831853;

// `hash21` is scene.wgsl's: this file is appended to it (gpu.rs `SCENE_WGSL`), so it must not
// define a name scene.wgsl already does.

// Low's sky: the horizon-to-zenith gradient alone (no ground edge, no blur), a mix and a clamp.
fn env_sky_low(d: vec3f) -> vec3f {
    return mix(fr.env[4].xyz, fr.env[3].xyz, clamp(d.y * 1.2, 0.0, 1.0));
}

// The sky above, the ground below, and the blur a rough glass gives them.
fn env_sky(d: vec3f, rough: f32) -> vec3f {
    let zen = fr.env[3].xyz;
    let hor = fr.env[4].xyz;
    let gnd = fr.env[5].xyz;
    let sky = mix(hor, zen, smoothstep(0.0, 0.85, d.y));
    let l = mix(gnd, sky, smoothstep(-0.04, 0.04, d.y));
    return mix(l, (gnd + hor + zen) / 3.0, clamp(rough * 1.6, 0.0, 0.7));
}

// High's scatter halo: glass is never perfectly clean, and dirt, the coating and the pane's
// micro-roughness send a small share of the sun into a wide tail that a Gaussian lobe (which is
// ~e^-20 a few sigma out) can't draw. It is a (1 + r²/H²)^-1.5 profile of width HALO_WIDTH (radians)
// carrying HALO_SHARE of the sun's illuminance, more on a rougher glass, normalized to that share
// (the profile integrates to 2πH²). It lifts the blacks over the whole screen near the sun's
// reflection, where medium shows only the glint, and it is what makes high cost more than medium
// in daylight (a few extra ALU ops on every glass pixel, and the tail's reach).
const HALO_WIDTH: f32 = 0.16;
const HALO_SHARE: f32 = 0.0035;
fn sun_halo(ang2: f32, rough: f32) -> f32 {
    let x = 1.0 + ang2 / (HALO_WIDTH * HALO_WIDTH);
    return HALO_SHARE * (1.0 + 8.0 * rough) / (TAU * HALO_WIDTH * HALO_WIDTH * x * sqrt(x));
}

// A source of angular sigma `sigma` seen through a glass blurring by `blur`, `ang2` (squared
// radians) from the mirror direction: its radiance scaled by how much of the lobe it fills.
fn lobe(ang2: f32, sigma: f32, blur: f32) -> f32 {
    let s2 = sigma * sigma + blur * blur;
    return (sigma * sigma / s2) * exp(-ang2 / (2.0 * s2));
}

// Rain: drops on the glass bend the normal like small domes, where a cell of the screen holds one.
fn drops(n: vec3f, uv: vec2f, rain: f32, slide: bool, t: f32) -> vec3f {
    let p = uv * vec2f(14.0, 30.0);
    let id = floor(p);
    let h = hash21(id);
    if (h > 0.12 + 0.3 * rain) { return n; }
    var c = vec2f(0.2 + 0.6 * hash21(id + 7.3), 0.2 + 0.6 * hash21(id + 19.1));
    if (slide) { c.y = 0.15 + 0.7 * fract(c.y + t * (0.02 + 0.05 * h)); }
    let off = (fract(p) - c) / (0.2 + 0.2 * hash21(id + 3.7));
    let m = dot(off, off);
    if (m >= 1.0) { return n; }
    let bulge = normalize(dr.model[0].xyz) * off.x - normalize(dr.model[1].xyz) * off.y;
    return normalize(n + 1.3 * m * bulge);
}

// The live screen's picture `shown` behind the glass, with the environment reflected over it.
fn environment_glass(shown: vec3f, n_in: vec3f, e: vec3f, uv: vec2f) -> vec3f {
    let q = fr.env[0].z;
    // The device's pose turns its glass in the world; the viewer and the sky stay put.
    let pose = mat3x3f(fr.env[6].xyz, fr.env[7].xyz, fr.env[8].xyz);
    var n = normalize(pose * n_in);
    let rain = fr.env[2].w;
    if (q >= 1.0 && rain > 0.0) { n = drops(n, uv, rain, q >= 2.0, fr.env[0].w); }
    let f0 = fr.env[3].w;
    let rough = fr.env[4].w;
    let blur = 0.45 * rough;
    let nv = max(dot(n, e), 0.0);
    // Schlick's Fresnel; the fifth power by multiplication (a `pow` is an exp and a log).
    let k = 1.0 - nv;
    let k2 = k * k;
    let fres = f0 + (1.0 - f0) * k2 * k2 * k;
    let r = reflect(-e, n);
    let d = r;
    // Under a canopy the sun reaches only the glass in a gap's sunfleck (`forest_gap`).
    var gap = 1.0;
    if (fr.env[14].x > 0.0) { gap = forest_gap(uv, fr.env[0].w, q); }

    // What each level sheds (docs/benchmarks.md "Desktop: environment effects"): low draws the
    // sky as a plain gradient, skips the viewer's silhouette and takes the sun's lobe only where
    // it is bright; medium adds the ground, the rough blur, the viewer, lamps and rain; high the
    // sliding drops and the sun's scatter halo (`sun_halo`).
    var light = vec3f(0.0);
    if (q >= 1.0) { light = env_sky(d, rough); } else { light = env_sky_low(d); }
    // The sun: its illuminance spread over the lobe, where the lobe is not already ~e^-20.
    let ang2 = 2.0 * max(1.0 - dot(d, normalize(fr.env[1].xyz)), 0.0);
    let s2 = SUN_SIGMA * SUN_SIGMA + blur * blur;
    if (ang2 < 40.0 * s2) {
        light += gap * fr.env[1].w * fr.env[2].xyz * exp(-ang2 / (2.0 * s2)) / (TAU * s2);
    }
    if (q >= 2.0) {
        light += gap * fr.env[1].w * fr.env[2].xyz * sun_halo(ang2, rough);
    }
    if (q >= 1.0) {
        for (var i = 0u; i < 2u; i++) {
            let dir = fr.env[9u + 2u * i];
            let rad = fr.env[10u + 2u * i];
            if (rad.w > 0.5) {
                let a2 = 2.0 * max(1.0 - dot(d, normalize(dir.xyz)), 0.0);
                light += rad.rgb * lobe(a2, max(dir.w * 0.5, 0.001), blur);
            }
        }
    }
    // The night city's lights (#1380, environment_city.wgsl), at every level.
    if (fr.env[CITY_AT].x > 0.0) { light += city_light(d, q, blur, fr.env[0].w); }
    // The viewer stands behind a face-on glass and hides what is there.
    var seen = 1.0;
    if (q >= 1.0) {
        seen = 1.0 - VIEWER_BLOCK * smoothstep(0.86, 0.95, dot(d, normalize(vec3f(0.0, -0.25, 1.0))));
    }
    var c = shown * fr.env[13].w + fres * light * seen * fr.env[13].z / fr.env[5].w;
    if (fr.env[14].x > 0.0) { c += forest_veil(n, gap); }
    // A knee at 0.8 rolls the sum off to white instead of clipping it.
    let over = max(c - vec3f(0.8), vec3f(0.0));
    return min(c, vec3f(0.8)) + 0.2 * (vec3f(1.0) - exp(-over / 0.2));
}

// Forest (#1381): the canopy's gaps as an animated projected pattern over the glass, not a forest
// of geometry. Each gap is a pinhole that throws a sunfleck (an image of the sun's disk) about a
// phone across; the walk carries the pattern down the screen and the wind drifts and flutters it.
// What each level sheds: low draws one layer of leaves with hard edges; medium a second, smaller
// layer and the penumbra a gap's edge has; high a third layer of fluttering leaves.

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
    let c = fr.env[14];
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
