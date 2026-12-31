// Night city lights (#1380): the street's lights mirrored by the glass. The viewer's eyes are
// focused on the screen, so every distant light the glass mirrors is out of focus: a disc, the
// eye's bokeh, all of one size. Appended after environment.wgsl (gpu.rs `SCENE_WGSL`); every name
// here starts with `city_`/`CITY_` so it never meets one of the other files'.
//
// fr.env_extra under CITY_KIND, in vec4s (scene/environment/city.rs `pack`):
//  0: x on (0: no city, or its lights off), y a distant light's disc radius (rad), z the field's
//     median luminance (cd/m²), w the share of the field's cells that hold a light
//  1-4: the field's colors: rgb, w the cumulative share
//  5: x the cars' speed (rad/s), y a headlight's luminance, z a taillight's, w the share of the
//     street's slots that hold a car
//  6: x the near lane's lamps' elevation (rad), y how much higher the far lane's are, z a car's two
//     lamps apart (rad), w which way the user faces (rad): the street turns with them
// The shared block's tag for the city (scene/environment/city.rs `KIND`).
const CITY_KIND: u32 = 1u;

// Whether the city's lights are on: the shared block is the city's and its lights lit.
fn city_on() -> bool {
    return fr.env_kind.x == CITY_KIND && fr.env_extra[0].x > 0.0;
}
// A cell of the field is this many disc radii tall; a disc keeps inside its cell, so the one cell a
// direction falls in is all it needs to look at.
const CITY_CELL: f32 = 3.4;
// Where the field lies, elevation (rad): from the far kerb up the facades; the open sky above
// holds no lights.
const CITY_LOW: f32 = -0.36;
const CITY_HIGH: f32 = 1.15;
// The eye's longitudinal chromatic aberration (about 2 D across the visible): focused on the
// screen for green, it is less out of focus for red and more for blue, so a disc's red is a little
// smaller than its green and its blue larger (the fringe round a defocused light). High only.
const CITY_LCA: vec3f = vec3f(0.84, 1.0, 1.2);
// The angle along the street one car's slot takes (rad).
const CITY_SLOT: f32 = 0.7;
// A headlight's and a taillight's color (linear).
const CITY_HEAD: vec3f = vec3f(1.0, 0.94, 0.86);
const CITY_TAIL: vec3f = vec3f(1.0, 0.04, 0.02);

// Cell `id`'s hash number `salt` (0..1), on environment_forest.wgsl's integer `forest_hash`. Not
// `hash21`: its sine of arguments in the thousands differs between GPUs past the fourth decimal,
// and its x43758 makes that a different hash, so a GitHub macOS VM's paravirtual GPU parked no car
// behind the viewer in the street snapshot where a Mac's GPU and lavapipe do. Every GPU computes
// this one to the bit, so a snapshot's lights and cars are where its test looks.
fn city_hash(id: vec2f, salt: i32) -> f32 {
    return forest_hash(vec2i(id) + vec2i(salt * 65536, 0));
}

// A disc of radius r at `dist` from its center: flat, with a soft edge.
fn city_disc(dist: f32, r: f32) -> f32 {
    return 1.0 - smoothstep(r * 0.8, r, dist);
}

// High's disc: brighter toward its rim (the eye's spherical aberration), each channel at its own
// radius and its light spread over that area.
fn city_disc_high(dist: f32, r: f32) -> vec3f {
    let rr = r * CITY_LCA;
    let edge = vec3f(1.0) - smoothstep(rr * 0.8, rr, vec3f(dist));
    let rim = vec3f(0.85) + 0.35 * smoothstep(rr * 0.5, rr * 0.95, vec3f(dist));
    return edge * rim / (CITY_LCA * CITY_LCA);
}

// The field of distant lights (windows, signs, far streetlights) in direction p = (azimuth,
// elevation), discs of radius r. Low and medium draw a flat disc; medium makes a few of the
// neon signs blink; high draws the rim and the colored fringe.
fn city_field(p: vec2f, r: f32, q: f32, t: f32) -> vec3f {
    let c = fr.env_extra[0];
    if (p.y < CITY_LOW || p.y > CITY_HIGH) { return vec3f(0.0); }
    // Rows of cells by elevation; each row's cells are as wide on the sky as they are tall.
    let size = CITY_CELL * r;
    let row = floor(p.y / size);
    let wide = size / max(cos((row + 0.5) * size), 0.2);
    let id = vec2f(floor(p.x / wide), row);
    // Fewer lights down at the kerb and high up the towers.
    let dens = c.w * smoothstep(CITY_LOW, CITY_LOW + 0.2, p.y) * (1.0 - smoothstep(CITY_HIGH - 0.4, CITY_HIGH, p.y));
    let h = city_hash(id, 1);
    if (h > dens) { return vec3f(0.0); }
    // Room for high's widest (blue) disc too.
    let room = 0.5 - CITY_LCA.z / CITY_CELL;
    let jitter = vec2f(city_hash(id, 2), city_hash(id, 3)) * 2.0 - 1.0;
    let center = (id + vec2f(0.5) + room * jitter) * vec2f(wide, size);
    let dist = length(vec2f((p.x - center.x) * cos(p.y), p.y - center.y));
    if (dist > r * CITY_LCA.z) { return vec3f(0.0); }
    // Its color, from the palette's cumulative shares.
    let k = city_hash(id, 4);
    var rgb = fr.env_extra[1].rgb;
    if (k > fr.env_extra[1].w) { rgb = fr.env_extra[2].rgb; }
    if (k > fr.env_extra[2].w) { rgb = fr.env_extra[3].rgb; }
    if (k > fr.env_extra[3].w) { rgb = fr.env_extra[4].rgb; }
    // Most are dim windows, a few far streetlights blaze: three decades round the median.
    var nits = c.z * exp2(9.0 * (city_hash(id, 5) - 0.62));
    // A quarter of the signs blink on a two-second cycle.
    if (q >= 1.0 && k > fr.env_extra[2].w && city_hash(id, 6) < 0.25) {
        nits *= step(0.35, fract(t * 0.5 + h * 7.0));
    }
    if (q >= 2.0) { return rgb * nits * city_disc_high(dist, r); }
    return rgb * nits * city_disc(dist, r);
}

// Cars passing on the street: the near lane's headlights going right, the far lane's taillights
// going left, each car a pair of discs. Medium and high.
fn city_cars(p: vec2f, r: f32, t: f32) -> vec3f {
    let car = fr.env_extra[5];
    let st = fr.env_extra[6];
    if (car.w <= 0.0 || abs(p.y - st.x - 0.5 * st.y) > st.y + 2.0 * r) { return vec3f(0.0); }
    var sum = vec3f(0.0);
    for (var lane = 0u; lane < 2u; lane++) {
        let fl = f32(lane);
        let el = st.x + fl * st.y;
        let x = p.x - (1.0 - 2.0 * fl) * car.x * t;
        let id = floor(x / CITY_SLOT);
        if (city_hash(vec2f(id, fl), 7) > car.w) { continue; }
        let cx = (id + 0.5 + 0.3 * (city_hash(vec2f(id, fl), 8) - 0.5)) * CITY_SLOT;
        // The far lane's cars are further off: their lamps are closer together.
        let half = 0.5 * st.z * (1.0 - 0.25 * fl);
        let dy = p.y - el;
        let pair = city_disc(length(vec2f((x - cx - half) * cos(el), dy)), r) + city_disc(length(vec2f((x - cx + half) * cos(el), dy)), r);
        sum += select(CITY_TAIL * car.z, CITY_HEAD * car.y, lane == 0u) * pair;
    }
    return sum;
}

// What the city's lights add to the light the glass mirrors in direction d (environment_glass),
// at quality q, through a glass that blurs by `glass_blur`, `t` seconds in.
fn city_light(d: vec3f, q: f32, glass_blur: f32, t: f32) -> vec3f {
    let c = fr.env_extra[0];
    let r = sqrt(c.y * c.y + glass_blur * glass_blur);
    let p = vec2f(atan2(d.x, d.z) - fr.env_extra[6].w, asin(clamp(d.y, -1.0, 1.0)));
    var l = city_field(p, r, q, t);
    if (q >= 1.0) { l += city_cars(p, r, t); }
    return l;
}

// The window a dark-adapted eye is exposed for (cd/m²; scene/environment/city.rs `ADAPTED_NITS`).
const CITY_ADAPTED: f32 = 2.0;

// The fields of lights the backdrop draws at each quality (scene/environment/city.rs
// `BACKDROP_FIELDS`): the street's own, and at high the farther blocks' behind them (#1480).
const CITY_BACKDROP_FIELDS_LOW: u32 = 1u;
const CITY_BACKDROP_FIELDS_MEDIUM: u32 = 1u;
const CITY_BACKDROP_FIELDS_HIGH: u32 = 2u;
// How far along the street a farther field's cells are moved (rad), and how many stops dimmer each
// one is than the field in front of it.
const CITY_FAR_SHIFT: f32 = 0.37;
const CITY_FAR_DIM: f32 = 1.3;
fn city_backdrop_fields(q: f32) -> u32 {
    if (q >= 2.0) { return CITY_BACKDROP_FIELDS_HIGH; }
    if (q >= 1.0) { return CITY_BACKDROP_FIELDS_MEDIUM; }
    return CITY_BACKDROP_FIELDS_LOW;
}

// The backdrop on the street at night (#1530, environment.wgsl's `fs_backdrop`): the night sky's
// glow over the far side's skyline, and the street's lights as the phone camera's bokeh, discs the blur's size
// (`blur`, in stage heights) where that is wider than the eye's. Medium and high add the cars, high
// the farther blocks' lights too.
fn city_backdrop(p: vec2f, blur: f32, q: f32) -> vec3f {
    let d = backdrop_dir(p);
    // The glow over a city is its own lights scattered back: it fades slowly overhead.
    let sky = mix(fr.env[4].xyz, fr.env[3].xyz, smoothstep(0.0, 1.6, p.y));
    // The far side's skyline, a block a column of the stage at its own height, softened by the blur:
    // the facades are darker than the sky's glow, and only they and the street hold lights.
    let col = floor(p.x / 0.14);
    let roof = 0.08 + 0.22 * city_hash(vec2f(col, 0.0), 9);
    let facade = 1.0 - smoothstep(roof - blur, roof + blur, p.y);
    var l = mix(sky, fr.env[4].xyz * 0.6, facade);
    l = mix(fr.env[5].xyz, l, smoothstep(-0.25, -0.2, p.y));
    let r = max(fr.env_extra[0].y, blur * BACKDROP_FOV);
    let a = vec2f(atan2(d.x, d.z) - fr.env_extra[6].w, asin(clamp(d.y, -1.0, 1.0)));
    let t = fr.env[0].w;
    // Flat discs at every level: the eye's rim and colored fringe (high's) aren't the camera's. Each
    // field past the first is the next block back: its cells offset by half a cell in both
    // directions, so its lights fall between the nearer ones', and dimmer with the distance.
    var lights = vec3f(0.0);
    let fields = city_backdrop_fields(q);
    for (var i = 0u; i < fields; i++) {
        let fi = f32(i);
        let at = a + fi * vec2f(CITY_FAR_SHIFT, 0.5 * CITY_CELL * r);
        lights += exp2(-CITY_FAR_DIM * fi) * city_field(at, r, min(q, 1.0), t);
    }
    if (q >= 1.0) { lights += city_cars(a, r, t); }
    // A disc's light spread over the bigger disc the camera draws it as.
    let spread = fr.env_extra[0].y / r;
    return l + 0.5 * lights * spread * spread * facade;
}
