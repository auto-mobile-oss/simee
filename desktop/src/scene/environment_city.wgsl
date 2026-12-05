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
