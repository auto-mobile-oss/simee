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
//  15-21: the night city's lights (environment_city.wgsl), 22-23 reserved for jogging (#1383)
//  24-25: the highway drive (#1382), laid out with its section below; zero elsewhere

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
    // In a car (#1382) the glass mirrors the cabin, and the sky and sun only through its windows.
    if (fr.env[24].x > 0.5) { light = highway_cabin(light, d, q); }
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

// ---- Highway drive (#1382) ----------------------------------------------------------------------
// fr.env[24]: x on, y night (0..1), z rain on the windshield (0..1), w the road's curvature (1/m)
// fr.env[25]: x the car's heading (radians from where it started), y speed (m/s), z distance (m)
//
// The windshield shows a pseudo-3D road, not a 3D world: every row below the horizon is a distance
// (z = eye height x focal / rows below the horizon, the classic racing-game road), so the lanes,
// dashes and roadside stream past as the distance grows, and the curve is a lateral offset that
// grows with z². Things off the road (the tree line, the median's poles) are tested per pixel on a
// line at a fixed lateral distance, which is all the parallax a 60 fps vignette needs. The glass
// of the device inside mirrors the cabin, and the world only through its windows.
//
// What each level draws: low the sky, hills, the road and its lines, one oncoming car, the wipers
// and the rain's haze; medium adds the tree line, the median's poles and their lamps, the car ahead,
// a second oncoming car, drops on the windshield and the light flickering through the side windows;
// high a second octave of hills, a third oncoming car, headlight flares and drops blown up the glass.

// The windshield's width over its height in its UVs (about the cabin's pane), the horizon's row
// (v grows down), the eye's height over the road (m) and the focal length in pane heights.
const HW_ASPECT: f32 = 6.0;
const HW_HORIZON: f32 = 0.55;
const HW_EYE: f32 = 1.2;
const HW_F: f32 = 1.5;
// The share of the sky's light the cabin returns (sim_core::environment::CABIN_FILL).
const HW_CABIN_FILL: f32 = 0.05;
// US lanes are 12 ft (3.66 m); broken lines are 10 ft dashes in a 40 ft cycle (MUTCD 3A).
const HW_LANE: f32 = 3.66;
const HW_DASH: f32 = 12.19;

// Light in cd/m² as the windshield shows it: an exposure for a bright day, the scene's `environment`
// range.
fn hw_expose(n: vec3f) -> vec3f {
    return 0.9 * (vec3f(1.0) - exp(-n / 6000.0));
}

// The road's lateral offset at distance z (m) on a curvature k.
fn hw_curve(z: f32, k: f32) -> f32 {
    return 0.5 * k * z * z;
}

// The share of the world the device's glass mirrors through the car's tinted windows in direction
// d (sim_core::environment::cabin_open; HW_WINDOW is its WINDOW_TRANSMISSION).
const HW_WINDOW: f32 = 0.5;
fn hw_cabin_open(d: vec3f) -> f32 {
    return HW_WINDOW * smoothstep(-0.10, -0.02, d.y) * (1.0 - smoothstep(0.42, 0.52, d.y));
}

// The distance (m) of oncoming car j at time t: each closes from 420 m at about 60 m/s and passes.
fn hw_oncoming(j: f32, t: f32) -> f32 {
    let period = 7.0 + 2.3 * j;
    return mix(420.0, 3.0, fract(t / period + 0.37 * j));
}

// A light of angular size `size` (pane heights) at `at`, seen through glass that `rain` smears down.
fn hw_glow(p: vec2f, at: vec2f, size: f32, rain: f32) -> f32 {
    let d = (p - at) / vec2f(size, size * (1.0 + 3.0 * rain));
    let r2 = dot(d, d);
    return exp(-r2) + 0.04 / (1.0 + r2);
}

// A broken or solid line `half` m wide either side of `at` (m), soft by the pixel's footprint.
fn hw_line(wx: f32, at: f32, half: f32, soft: f32) -> f32 {
    return 1.0 - smoothstep(half - soft, half + soft, abs(wx - at));
}

// How long since a wiper on `pivot` (pane units, y up from the pane's bottom) last passed p, and
// how much of its blade covers p.
fn hw_wiper(p: vec2f, pivot: vec2f, t: f32) -> vec2f {
    // About 43 sweeps a minute, a wiper's normal speed.
    let period = 1.4;
    let sweep = 2.3;
    let length_ = 2.3;
    let v = vec2f(p.x - pivot.x, pivot.y - p.y);
    let r = length(v);
    if (r > length_ || r < 0.2) { return vec2f(100.0, 0.0); }
    let phi = atan2(v.y, v.x);
    let theta = TAU * fract(t / period);
    let a = 0.05 + sweep * (0.5 - 0.5 * cos(theta));
    let s = clamp((phi - 0.05) / sweep, 0.0, 1.0);
    let t1 = acos(1.0 - 2.0 * s);
    let d1 = theta - t1 - TAU * floor((theta - t1) / TAU);
    let d2 = theta - (TAU - t1) - TAU * floor((theta - (TAU - t1)) / TAU);
    let since = min(d1, d2) * period / TAU;
    let blade = 1.0 - smoothstep(0.008, 0.018, abs(phi - a) * r);
    return vec2f(since, blade);
}

// The highway beyond the windshield, at `uv` on the pane (v down).
fn highway_window(uv: vec2f) -> vec3f {
    let q = fr.env[0].z;
    let t = fr.env[0].w;
    let night = fr.env[24].y;
    let rain = fr.env[24].z;
    let k = fr.env[24].w;
    let heading = fr.env[25].x;
    let dist = fr.env[25].z;
    let p = vec2f((uv.x - 0.5) * HW_ASPECT, uv.y);
    let below = uv.y - HW_HORIZON;
    let ground = hw_expose(fr.env[5].xyz);
    let horizon = hw_expose(fr.env[4].xyz) + vec3f(0.010, 0.008, 0.012) * night;

    // The sky, a night's faint glow over the horizon, and the sun when the road heads into it.
    let up = clamp(-below / HW_HORIZON, 0.0, 1.0);
    var c = mix(horizon, hw_expose(fr.env[3].xyz) + vec3f(0.002, 0.003, 0.008) * night, up);
    let s = normalize(fr.env[1].xyz);
    if (s.z < -0.05) {
        let at = vec2f(s.x / -s.z * HW_F, HW_HORIZON - s.y / -s.z * HW_F);
        let d2 = dot(p - at, p - at);
        c += fr.env[2].xyz * min(fr.env[1].w / 60000.0, 1.0) * (0.9 * exp(-d2 * 900.0) + 0.25 * exp(-d2 * 12.0));
    }
    // Far hills: they pan as the car turns and never stream past.
    let hx = p.x - heading * HW_F;
    var hill = 0.03 + 0.05 * value_noise(vec2f(hx * 0.9, 3.1));
    if (q >= 2.0) { hill += 0.018 * value_noise(vec2f(hx * 4.5, 7.7)); }
    if (below < 0.0 && -below < hill) { c = mix(ground * vec3f(0.55, 0.75, 0.6), horizon, 0.55); }

    var lights = vec3f(0.0);
    var smear = vec3f(0.0);
    if (below > 0.0) {
        // The ground: each row a distance, each column across it a lateral offset from the road.
        let z = HW_EYE * HW_F / below;
        let wx = p.x * z / HW_F - hw_curve(z, k);
        let soft = max(0.03, z * 0.006);
        var albedo = vec3f(0.6, 1.0, 0.35);
        if ((wx > -5.49 - 0.6 && wx < 1.83 + 3.0) || (wx > -16.4 && wx < -9.0)) {
            albedo = vec3f(0.30);
            // Lines: the left edge yellow, the right edge white, the lanes broken.
            let fade = exp(-z / 250.0);
            let dash = step(fract((z + dist) / HW_DASH), 0.25);
            var white = hw_line(wx, 1.83, 0.075, soft) + dash * hw_line(wx, -1.83, 0.075, soft);
            white += dash * hw_line(wx, -12.7, 0.075, soft) + hw_line(wx, -9.0, 0.075, soft);
            let yellow = hw_line(wx, -5.49, 0.075, soft) + hw_line(wx, -16.4, 0.075, soft);
            albedo = mix(albedo, vec3f(1.6), clamp(white, 0.0, 1.0) * fade);
            albedo = mix(albedo, vec3f(1.5, 1.2, 0.3), clamp(yellow, 0.0, 1.0) * fade);
            // A wet road is darker and mirrors the sky.
            albedo *= 1.0 - 0.45 * rain;
        }
        // Daylight, and at night the car's own low beams pooling ahead (lines shine back in them).
        let beams = night * 0.5 * exp(-z / 40.0) * (1.0 - smoothstep(4.0, 9.0, abs(wx + 0.5)));
        var g = albedo * (ground * 1.6 + vec3f(0.55, 0.52, 0.45) * beams);
        g += rain * 0.35 * horizon;
        c = mix(g, horizon, 1.0 - exp(-z / mix(700.0, 160.0, rain)));
    }

    if (q >= 1.0) {
        // The tree line past the right shoulder, streaming out of the vanishing point.
        if (p.x > 0.02) {
            let z0 = 16.0 * HW_F / p.x;
            let x2 = p.x - hw_curve(z0, k) * HW_F / z0;
            if (x2 > 0.02) {
                let z = 16.0 * HW_F / x2;
                let crown = 5.0 + 5.0 * value_noise(vec2f((z + dist) * 0.15, 1.3));
                let top = HW_HORIZON - (crown - HW_EYE) * HW_F / z;
                if (uv.y > top && uv.y < HW_HORIZON + HW_EYE * HW_F / z) {
                    let leaf = 0.7 + 0.5 * value_noise(p * vec2f(60.0, 90.0));
                    c = mix(ground * vec3f(0.25, 0.42, 0.18) * leaf, horizon, 1.0 - exp(-z / 500.0));
                }
            }
        }
        // Light poles down the median, every 60 m, their lamps lit at night.
        if (p.x < -0.02) {
            let z0 = 7.3 * HW_F / -p.x;
            let x2 = p.x - hw_curve(z0, k) * HW_F / z0;
            if (x2 < -0.02) {
                let z = 7.3 * HW_F / -x2;
                let zk = round((z + dist) / 60.0) * 60.0 - dist;
                if (zk > 2.0 && abs(z - zk) < 0.18 * z / 7.3 && uv.y > HW_HORIZON - 8.8 * HW_F / zk && uv.y < HW_HORIZON + HW_EYE * HW_F / zk) {
                    c = mix(ground * 0.35, horizon, 1.0 - exp(-zk / 500.0));
                }
                if (zk > 2.0) {
                    let head = vec2f((-7.3 + 1.2 + hw_curve(zk, k)) * HW_F / zk, HW_HORIZON - 8.8 * HW_F / zk);
                    let gl = hw_glow(p, head, 0.004 + 0.4 / zk, rain) * night;
                    lights += vec3f(1.0, 0.86, 0.62) * gl;
                    smear += vec3f(1.0, 0.86, 0.62) * night * hw_glow(p, head, 0.05 + 2.0 / zk, rain) * 0.3;
                }
            }
        }
        // The car ahead in the lane, near and far as traffic goes, its taillights brighter at night.
        let zl = 55.0 + 12.0 * sin(0.13 * t);
        let xl = hw_curve(zl, k) * HW_F / zl;
        let body = vec2f(0.9, 1.4) * HW_F / zl;
        let bottom = HW_HORIZON + HW_EYE * HW_F / zl;
        if (abs(p.x - xl) < body.x && uv.y < bottom && uv.y > bottom - body.y) {
            c = mix(vec3f(0.02, 0.022, 0.025) + 0.15 * horizon * step(uv.y, bottom - 0.6 * body.y), horizon, 1.0 - exp(-zl / 700.0));
        }
        for (var side = -1.0; side < 2.0; side += 2.0) {
            let at = vec2f(xl + side * 0.72 * HW_F / zl, bottom - 0.8 * HW_F / zl);
            let i = (0.25 + 0.9 * night) * hw_glow(p, at, 0.002 + 0.25 / zl, rain);
            lights += vec3f(1.0, 0.08, 0.04) * i;
            smear += vec3f(1.0, 0.08, 0.04) * (0.25 + 0.9 * night) * hw_glow(p, at, 0.04 + 1.5 / zl, rain) * 0.3;
        }
    }

    // Oncoming cars over the median: their headlights grow and flare as they close.
    var cars = 1.0;
    if (q >= 1.0) { cars = 2.0; }
    if (q >= 2.0) { cars = 3.0; }
    let lit = 0.08 + 0.92 * night;
    for (var j = 0.0; j < cars; j += 1.0) {
        let z = hw_oncoming(j, t);
        let lane = -10.83 - HW_LANE * (j - 2.0 * floor(j / 2.0));
        let x = (lane + hw_curve(z, k)) * HW_F / z;
        let y = HW_HORIZON + (HW_EYE - 0.65) * HW_F / z;
        let i = lit * min(30.0 / z, 3.0);
        for (var side = -1.0; side < 2.0; side += 2.0) {
            let at = vec2f(x + side * 0.8 * HW_F / z, y);
            lights += vec3f(0.95, 0.97, 1.0) * i * hw_glow(p, at, 0.002 + 0.3 / z, rain);
            smear += vec3f(0.95, 0.97, 1.0) * i * hw_glow(p, at, 0.04 + 2.0 / z, rain) * 0.25;
            if (q >= 2.0) {
                // The flare a bright source draws across the glass.
                let d = abs(p - at);
                lights += vec3f(0.8, 0.88, 1.0) * i * night * 0.3 * exp(-d.y / (0.004 + 0.01 * rain)) * exp(-d.x / 0.5);
            }
        }
    }
    c += lights;

    // What the windshield itself reflects: the dash by day, the head unit's glow at night.
    let low = smoothstep(0.55, 1.0, uv.y);
    c += vec3f(0.30, 0.27, 0.24) * 0.25 * ground * low;
    c += vec3f(0.35, 0.5, 0.8) * 0.04 * night * low * exp(-p.x * p.x * 0.5);

    if (rain > 0.0) {
        // Rain: a gray veil, water building up between the wipers' passes, the blades.
        c = mix(c, horizon * 0.8 + smear * 0.5, 0.25 * rain);
        let w1 = hw_wiper(p, vec2f(-1.3, 1.12), t);
        let w2 = hw_wiper(p, vec2f(1.1, 1.12), t);
        let since = min(w1.x, w2.x);
        if (q >= 1.0) {
            let water = rain * (1.0 - exp(-since * 1.3));
            let cell = p * vec2f(9.0, 9.0);
            let id = floor(cell);
            let h = hash21(id + 31.7);
            if (h < 0.55 * water) {
                var ctr = vec2f(0.2 + 0.6 * hash21(id + 5.1), 0.2 + 0.6 * hash21(id + 9.3));
                if (q >= 2.0) { ctr.y = 0.15 + 0.7 * fract(ctr.y - since * (0.3 + 0.6 * h)); }
                let off = (fract(cell) - ctr) / (0.12 + 0.12 * hash21(id + 2.9));
                let m = dot(off, off);
                if (m < 1.0) {
                    // A drop is a lens: it shows a blurred, brighter sky and the lights spread wide.
                    c = mix(c, horizon * 0.9 + smear * 2.5 + vec3f(0.04) * (1.0 - m), 0.75);
                }
            }
        }
        c = mix(c, vec3f(0.012), max(w1.y, w2.y));
    }
    return c;
}

// What the windshield shows: the highway while the drive is on, else the scene's soft environment.
fn windshield_view(uv: vec2f) -> vec3f {
    if (fr.env[0].x > 0.5 && fr.env[24].x > 0.5) { return highway_window(uv); }
    return environment(uv);
}

// The light the device's glass mirrors in direction d from inside the car: the world through the
// windows, flickering as roadside trees pass between them and the sun, and the dark cabin elsewhere,
// swept by oncoming headlights at night.
fn highway_cabin(light: vec3f, d: vec3f, q: f32) -> vec3f {
    let night = fr.env[24].y;
    let dist = fr.env[25].z;
    let interior = HW_CABIN_FILL * 0.5 * (fr.env[3].xyz + fr.env[4].xyz);
    var open = hw_cabin_open(d);
    if (q >= 1.0) {
        let flick = smoothstep(0.3, 0.7, value_noise(vec2f(dist * 0.08 + d.x * 3.0, 2.0)));
        open *= 1.0 - 0.6 * (1.0 - night) * (1.0 - flick);
    }
    if (q >= 2.0) {
        // The median's poles: a sharp blink each 60 m.
        open *= 1.0 - 0.5 * (1.0 - night) * step(fract(dist / 60.0 + d.x * 0.05), 0.02);
    }
    var c = mix(interior, light, open);
    if (q >= 1.0 && night > 0.0) {
        var pulse = 0.0;
        for (var j = 0.0; j < 2.0; j += 1.0) { pulse += smoothstep(40.0, 4.0, hw_oncoming(j, fr.env[0].w)); }
        c += vec3f(0.9, 0.93, 1.0) * 4.0 * pulse * night;
    }
    return c;
}
