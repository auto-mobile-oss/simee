// Jogging on a trail (#1383). The view rides with the eye held on the screen, so the device stays
// put (taps and overlays stay exact) and the world behind it moves: `jog_backdrop` draws the trail
// shifted, rolled and streaked by the gait (sim_body::environment::jog), before the body, with no
// depth (environment.wgsl's `fs_backdrop` calls it), and the screen is never blurred. What each
// level costs: low draws one sharp sample of the trail with flat ground and foliage; medium
// averages 4 samples along the frame's streak and adds the foliage's and the ground's texture and
// the shade's dapples; high takes 8 samples and lets the shade's edge sweep across the glass
// (`jog_sun_on_glass`).

// The shared block's tag on a run (scene/environment/jog.rs `KIND`); its block is `fr.env_extra`.
const JOG_KIND: u32 = 4u;
// The horizon's height in the backdrop, in heights from its middle.
const JOG_HORIZON: f32 = 0.06;
// The eye's height over the trail times the backdrop's focal length (heights a radian): a point on
// the ground `JOG_EYE / (horizon - y)` meters ahead.
const JOG_EYE: f32 = 2.3;
// Half the trail's width, meters.
const JOG_TRAIL: f32 = 0.8;
// The samples the trail's streak takes at each quality (scene/environment/jog.rs `TAPS`).
const JOG_TAPS_LOW: u32 = 1u;
const JOG_TAPS_MEDIUM: u32 = 4u;
const JOG_TAPS_HIGH: u32 = 8u;

// Luminance (cd/m²) seen through an exposure that keeps a bright day from blowing out (stage()'s).
fn jog_expose(nits: vec3f) -> vec3f {
    return vec3f(1.0) - exp(-nits / 4000.0);
}

// The share of the sun's disk on the glass at `uv`: the device's (fr.env_extra[0].y); at high, where
// the device is passing a shade's edge, the edge sweeps across the glass as leaves would.
fn jog_sun_on_glass(uv: vec2f, q: f32) -> f32 {
    if (fr.env_kind.x != JOG_KIND || fr.env_extra[0].x < 0.5) { return 1.0; }
    let share = fr.env_extra[0].y;
    if (q < 2.0) { return share; }
    let edge = 4.0 * share * (1.0 - share);
    let leaves = value_noise(uv * vec2f(3.0, 6.0) + vec2f(0.0, fr.env_extra[0].w * 0.8));
    return clamp(share + edge * (leaves - 0.5) * 1.6, 0.0, 1.0);
}

// The trees' shade on the ground at (x, z) meters, 0 shade to 1 sun.
fn jog_dapple(x: f32, z: f32) -> f32 {
    return smoothstep(0.42, 0.62, value_noise(vec2f(x * 0.35, z / 7.0)));
}

// The trail at p (heights from the backdrop's middle, y up): sky, the tree line, the trail and
// the grass beside it, streaming toward the viewer as `fr.env_extra[0].w` meters go by.
fn jog_trail(p: vec2f, q: f32) -> vec3f {
    let zen = jog_expose(fr.env[3].xyz);
    let hor = jog_expose(fr.env[4].xyz);
    let sunk = fr.env_extra[0].y;
    // What lights the leaves and the ground: the sky's share, and the sun's where it reaches.
    let day = clamp(dot(hor, vec3f(0.33)) * 1.4, 0.0, 1.0);
    let sunlit = fr.env[2].xyz * smoothstep(0.0, 8.0, fr.env[1].w / 4000.0);
    let run = fr.env_extra[0].w;
    // The tree line: low ahead where the trail opens, tall at the sides, ragged at the top.
    let ax = abs(p.x);
    var top = JOG_HORIZON + 0.04 + 0.42 * smoothstep(0.08, 0.7, ax);
    if (q >= 1.0) { top += 0.05 * value_noise(vec2f(p.x * 14.0 + sign(p.x) * run * 0.1, 3.0)); }
    if (p.y > JOG_HORIZON) {
        let sky = mix(hor, zen, smoothstep(JOG_HORIZON, 0.5, p.y));
        if (p.y > top) { return sky; }
        // Foliage: dark green in the shade, yellow-green where the sun gets in.
        var leaf = vec3f(0.018, 0.045, 0.014);
        if (q >= 1.0) { leaf *= 0.6 + 0.8 * value_noise(p * vec2f(40.0, 30.0) + vec2f(run * 0.2, 0.0)); }
        let lit = leaf * (0.4 + 2.4 * day) + vec3f(0.05, 0.08, 0.01) * sunlit * sunk * 0.6;
        // Far trees fade into the sky's haze near the horizon.
        return mix(lit, sky, 0.35 * (1.0 - smoothstep(JOG_HORIZON, JOG_HORIZON + 0.12, p.y)));
    }
    // The ground: a point `z` meters ahead and `x` across, scrolled by the distance run.
    let below = max(JOG_HORIZON - p.y, 0.004);
    let z = JOG_EYE / below;
    let x = p.x * z / (JOG_EYE / 1.6);
    let zz = z + run;
    let on_trail = 1.0 - smoothstep(JOG_TRAIL - 0.1, JOG_TRAIL + 0.1, abs(x));
    var dirt = vec3f(0.20, 0.13, 0.07);
    var grass = vec3f(0.05, 0.10, 0.025);
    var light = 0.45 + 0.5 * sunk;
    if (q >= 1.0) {
        let grain = value_noise(vec2f(x * 6.0, zz * 4.0));
        dirt *= 0.75 + 0.5 * grain;
        grass *= 0.7 + 0.6 * value_noise(vec2f(x * 3.0, zz * 9.0));
        light = 0.35 + 1.0 * jog_dapple(x, zz) * sunk + 0.25 * sunk;
    }
    let ground = mix(grass, dirt, on_trail) * (0.4 + 2.4 * day) * light + 0.04 * sunlit * sunk * mix(grass, dirt, on_trail);
    // Haze takes the ground toward the horizon's sky with distance.
    return mix(ground, hor, 1.0 - exp(-z / 45.0));
}

// Whether a runner's trail is behind the device: the shared block is the run's and it is on.
fn jog_on() -> bool {
    return fr.env_kind.x == JOG_KIND && fr.env_extra[0].x > 0.5;
}

// The trail behind the device: the world turned, shifted and streaked by the gait, the samples'
// count by quality. environment.wgsl's `fs_backdrop` draws it in place of the blurred backdrop while
// a runner's environment is on: the gait's streak is its blur. `aspect` is the target's width over
// its height.
fn jog_backdrop(v: BackdropOut, aspect: f32) -> vec3f {
    let q = fr.env[0].z;
    let p0 = vec2f((v.uv.x - 0.5) * aspect, v.uv.y - 0.5);
    let c = cos(fr.env_extra[0].z);
    let s = sin(fr.env_extra[0].z);
    let p = vec2f(c * p0.x - s * p0.y, s * p0.x + c * p0.y) + fr.env_extra[1].xy;
    let streak = fr.env_extra[1].zw;
    var n = JOG_TAPS_LOW;
    if (q >= 2.0) { n = JOG_TAPS_HIGH; } else if (q >= 1.0) { n = JOG_TAPS_MEDIUM; }
    // Each pixel starts its samples at its own offset along the streak, so a few samples smear
    // into fine noise rather than stepping into copies of an edge.
    var jitter = 0.5;
    if (n > 1u) { jitter = hash21(floor(v.pos.xy)); }
    var sum = vec3f(0.0);
    for (var i = 0u; i < n; i++) {
        let k = (f32(i) + jitter) / f32(n) - 0.5;
        sum += jog_trail(p + streak * k, q);
    }
    return sum / f32(n);
}
