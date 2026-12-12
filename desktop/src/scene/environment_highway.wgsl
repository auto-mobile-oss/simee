// ---- Highway drive (#1382) ----------------------------------------------------------------------
// fr.env_extra under HIGHWAY_KIND (scene/environment/highway.rs `pack`):
// 0: x on, y night (0..1), z rain on the windshield (0..1), w the road's curvature (1/m)
// 1: x the car's heading (radians from where it started), y speed (m/s), z distance (m)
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

// The shared block's tag on the road (scene/environment/highway.rs `KIND`).
const HIGHWAY_KIND: u32 = 3u;

// Whether the drive is on: the shared block is the highway's and it says so.
fn highway_on() -> bool {
    return fr.env_kind.x == HIGHWAY_KIND && fr.env_extra[0].x > 0.5;
}

// The windshield's width over its height in its UVs (about the cabin's pane), the horizon's row
// (v grows down), the eye's height over the road (m) and the focal length in pane heights.
const HW_ASPECT: f32 = 6.0;
const HW_HORIZON: f32 = 0.55;
const HW_EYE: f32 = 1.2;
const HW_F: f32 = 1.5;
// The share of the sky's light the cabin returns (sim_body::environment::CABIN_FILL).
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
// d (sim_body::environment::cabin_open; HW_WINDOW is its WINDOW_TRANSMISSION).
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
    let night = fr.env_extra[0].y;
    let rain = fr.env_extra[0].z;
    let k = fr.env_extra[0].w;
    let heading = fr.env_extra[1].x;
    let dist = fr.env_extra[1].z;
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
    if (fr.env[0].x > 0.5 && highway_on()) { return highway_window(uv); }
    return environment(uv);
}

// The light the device's glass mirrors in direction d from inside the car: the world through the
// windows, flickering as roadside trees pass between them and the sun, and the dark cabin elsewhere,
// swept by oncoming headlights at night.
fn highway_cabin(light: vec3f, d: vec3f, q: f32) -> vec3f {
    let night = fr.env_extra[0].y;
    let dist = fr.env_extra[1].z;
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

// The backdrop on the road (#1530, environment.wgsl's `fs_backdrop`): the sky, hazy hills and the
// highway running away behind the cabin, lanes and lines as the pseudo-3D road above draws them
// (a row's distance from its height under the horizon). Medium and high add the lines.
const HW_BACKDROP_HORIZON: f32 = -0.08;
fn highway_backdrop(p: vec2f, soft: f32, q: f32) -> vec3f {
    let zen = fr.env[3].xyz;
    let hor = fr.env[4].xyz;
    let gnd = fr.env[5].xyz;
    let s = max(soft, 0.004);
    var sky = mix(hor, zen, smoothstep(HW_BACKDROP_HORIZON, 0.6, p.y));
    let top = HW_BACKDROP_HORIZON + 0.03 + 0.05 * forest_noise(vec2f(p.x * 2.0 + 41.0, 2.0));
    sky = mix(mix(gnd, hor, 0.6), sky, smoothstep(top - s, top + s, p.y));
    // A row below the horizon is a distance; the road is two lanes each way of the median.
    let below = max(HW_BACKDROP_HORIZON - p.y, 0.002);
    let z = HW_EYE / (below * BACKDROP_FOV);
    let x = p.x * BACKDROP_FOV * z;
    // The blur in meters across at that distance.
    let sm = s * BACKDROP_FOV * z;
    let road = 1.0 - smoothstep(2.0 * HW_LANE - sm, 2.0 * HW_LANE + sm, abs(x));
    let asphalt = vec3f(dot(gnd, vec3f(0.3, 0.55, 0.15)) * 0.55);
    var ground = mix(gnd, asphalt, road);
    if (q >= 1.0) {
        let line = 1.0 - smoothstep(0.08 + sm, 0.2 + sm, abs(abs(x) - HW_LANE));
        ground = mix(ground, hor * 0.5, line * road * 0.6);
    }
    ground = mix(ground, hor, 1.0 - exp(-z / 400.0));
    return mix(ground, sky, smoothstep(HW_BACKDROP_HORIZON - s, HW_BACKDROP_HORIZON + s, p.y));
}
