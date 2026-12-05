// Environment effects (#1378): the glass over the live screen, lit by the device's environment.
// Appended to scene.wgsl (it reads that file's `fr` and `dr`). Radiance is in cd/m²: the screen's
// own pixels are `screen_nits` at full white, so what the glass reflects is divided by that, and
// glare is just reflected light added to the picture, lifting the blacks and so cutting contrast.
//
// Each environment preset's own shading is its own file, appended after this one (gpu.rs
// `SCENE_WGSL`): environment_city.wgsl, environment_forest.wgsl, environment_highway.wgsl and
// environment_jog.wgsl. This file is the glass every environment shares.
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
//
// fr.env_kind.x tags fr.env_extra, the block of the one environment that packs its own (#1766):
// one preset applies at a time, so they share it, each under its `<PRESET>_KIND` and laid out in its
// own file. 0 is none. Each file's `<preset>_on()` reads its block only under its own tag:
//  CITY_KIND: the night city's lights (#1380, environment_city.wgsl)
//  FOREST_KIND: a canopy overhead (#1381, environment_forest.wgsl)
//  HIGHWAY_KIND: the highway drive (#1382, environment_highway.wgsl)
//  JOG_KIND: jogging (#1383, environment_jog.wgsl): 0: x on, y the share of the sun's disk that
//      reaches the glass (the trees' shade), z the world's roll behind the screen (radians), w
//      meters run (wrapped); 1: xy the world's shift behind the screen, zw the streak a frame's
//      exposure leaves of it (both in heights of the backdrop)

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
    if (forest_on()) { gap = forest_gap(uv, fr.env[0].w, q); }

    // What each level sheds (docs/benchmarks.md "Desktop: environment effects"): low draws the
    // sky as a plain gradient, skips the viewer's silhouette and takes the sun's lobe only where
    // it is bright; medium adds the ground, the rough blur, the viewer, lamps and rain; high the
    // sliding drops and the sun's scatter halo (`sun_halo`).
    var light = vec3f(0.0);
    if (q >= 1.0) { light = env_sky(d, rough); } else { light = env_sky_low(d); }
    // The sun: its illuminance spread over the lobe, where the lobe is not already ~e^-20.
    let ang2 = 2.0 * max(1.0 - dot(d, normalize(fr.env[1].xyz)), 0.0);
    let s2 = SUN_SIGMA * SUN_SIGMA + blur * blur;
    // A runner's trees shade the sun's disk (1 off the trail).
    let sun_lux = fr.env[1].w * jog_sun_on_glass(uv, q);
    if (ang2 < 40.0 * s2) {
        light += gap * sun_lux * fr.env[2].xyz * exp(-ang2 / (2.0 * s2)) / (TAU * s2);
    }
    if (q >= 2.0) {
        light += gap * sun_lux * fr.env[2].xyz * sun_halo(ang2, rough);
    }
    // In a car (#1382) the glass mirrors the cabin, and the sky and sun only through its windows.
    if (highway_on()) { light = highway_cabin(light, d, q); }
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
    if (city_on()) { light += city_light(d, q, blur, fr.env[0].w); }
    // The viewer stands behind a face-on glass and hides what is there.
    var seen = 1.0;
    if (q >= 1.0) {
        seen = 1.0 - VIEWER_BLOCK * smoothstep(0.86, 0.95, dot(d, normalize(vec3f(0.0, -0.25, 1.0))));
    }
    var c = shown * fr.env[13].w + fres * light * seen * fr.env[13].z / fr.env[5].w;
    if (forest_on()) { c += forest_veil(n, gap); }
    // A knee at 0.8 rolls the sum off to white instead of clipping it.
    let over = max(c - vec3f(0.8), vec3f(0.0));
    return min(c, vec3f(0.8)) + 0.2 * (vec3f(1.0) - exp(-over / 0.2));
}
