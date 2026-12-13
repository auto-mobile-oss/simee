//! Demo interaction scripting's pure math (#3603): the visible pointer's motion, how long a
//! movement takes, scroll momentum and typing cadence. A script step turns into a timed path or
//! key list here, and each one publishes a [`Target`] (its world position and bounds) so a camera
//! rig's `follow` can name the pointer or the focused element without hand-placed coordinates.
//!
//! Everything is seeded and deterministic, and identical on every OS and on wasm: plain `f64`
//! arithmetic (`+ - * /` and `sqrt` are exactly rounded), integer hashing, and [`log2`], a
//! series over the float's bits, never std's transcendental functions (those differ across libms).
//! Times are milliseconds on the script's clock, lengths are whatever space the caller uses
//! (UI points for the pointer; the [`Target`] is in world units).
//!
//! Not here yet: the script step types and the desktop's window events that play these (#3605).

/// A step's published target: where the action is, for the camera. `bounds` is the element's
/// (or device screen's) axis-aligned box in world units, `position` the point acted on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Target {
    pub position: [f64; 3],
    pub min: [f64; 3],
    pub max: [f64; 3],
}

impl Target {
    /// A target that is a point with no extent (the pointer itself).
    pub fn point(position: [f64; 3]) -> Self {
        Self { position, min: position, max: position }
    }
}

/// A splitmix64 stream: the seed is all the state, so a run replays from it.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub fn uniform(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[-1, 1)`.
    pub fn signed(&mut self) -> f64 {
        self.uniform() * 2.0 - 1.0
    }

    /// Approximately normal (mean 0, deviation 1): twelve uniforms summed (Irwin-Hall), no `ln`
    /// or `cos`. Bounded to `[-6, 6]`.
    pub fn normal(&mut self) -> f64 {
        let mut s = -6.0;
        for _ in 0..12 {
            s += self.uniform();
        }
        s
    }
}

/// Base-2 logarithm of a positive finite `x`, from its bits and an `atanh` series: the same
/// result on every host. Accurate to about 1e-15; `0.0` for anything else.
pub fn log2(x: f64) -> f64 {
    if x.is_nan() || x <= 0.0 || !x.is_finite() {
        return 0.0;
    }
    let mut bits = x.to_bits();
    let mut exp = ((bits >> 52) & 0x7FF) as i64;
    if exp == 0 {
        // Subnormal: scale into the normal range first.
        return log2(x * (1u64 << 54) as f64) - 54.0;
    }
    exp -= 1023;
    bits = (bits & 0x000F_FFFF_FFFF_FFFF) | 0x3FF0_0000_0000_0000;
    let mut m = f64::from_bits(bits); // [1, 2)
    if m > core::f64::consts::SQRT_2 {
        m /= 2.0;
        exp += 1;
    }
    let z = (m - 1.0) / (m + 1.0);
    let z2 = z * z;
    let mut term = z;
    let mut sum = 0.0;
    let mut k = 1.0;
    for _ in 0..12 {
        sum += term / k;
        term *= z2;
        k += 2.0;
    }
    exp as f64 + 2.0 * sum * core::f64::consts::LOG2_E
}

/// The minimum-jerk position profile on `t` in `[0, 1]`: `10t³ - 15t⁴ + 6t⁵`. Zero velocity and
/// acceleration at both ends.
pub fn min_jerk(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    t * t * t * (10.0 + t * (-15.0 + 6.0 * t))
}

/// The minimum-jerk speed profile (derivative of [`min_jerk`] in `t`): `30t²(1-t)²`.
pub fn min_jerk_speed(t: f64) -> f64 {
    let t = t.clamp(0.0, 1.0);
    let u = t * (1.0 - t);
    30.0 * u * u
}

/// Fitts's law constants: `time = intercept_ms + slope_ms * log2(distance / width + 1)`
/// (the Shannon form). The defaults are typical mouse pointing figures.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fitts {
    pub intercept_ms: f64,
    pub slope_ms: f64,
}

impl Default for Fitts {
    fn default() -> Self {
        Self { intercept_ms: 120.0, slope_ms: 150.0 }
    }
}

impl Fitts {
    /// Movement time to a target `width` wide `distance` away (same units). A non-positive width
    /// counts as one unit.
    pub fn duration_ms(&self, distance: f64, width: f64) -> f64 {
        let w = if width > 0.0 { width } else { 1.0 };
        self.intercept_ms + self.slope_ms * log2(distance.abs() / w + 1.0)
    }
}

/// How a pointer movement looks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveOptions {
    /// The target's width along the movement, for Fitts's law.
    pub width: f64,
    /// Overrides the Fitts duration.
    pub duration_ms: Option<f64>,
    /// Sideways bow as a fraction of the distance (the sign is random per seed).
    pub curve: f64,
    /// How far past the target the pointer goes, as a fraction of the distance, before it settles back.
    pub overshoot: f64,
    pub fitts: Fitts,
}

impl Default for MoveOptions {
    fn default() -> Self {
        Self { width: 24.0, duration_ms: None, curve: 0.06, overshoot: 0.02, fitts: Fitts::default() }
    }
}

/// A pointer movement: a curved path from `from` to `to` over `duration_ms`, minimum-jerk along
/// it, with a small overshoot and a settle back. [`at`](Self::at) is the position at a time.
#[derive(Clone, Debug, PartialEq)]
pub struct PointerPath {
    pub from: [f64; 2],
    pub to: [f64; 2],
    pub duration_ms: f64,
    pub target: Target,
    /// The peak of the overshoot (equals `to` without one).
    peak: [f64; 2],
    /// Sideways bow, in the units of the path, at the middle of the main leg.
    bow: f64,
    /// Share of the duration the main leg takes; the settle takes the rest.
    split: f64,
}

impl PointerPath {
    /// Plans a movement. The same `seed` and inputs give the same path everywhere.
    pub fn plan(seed: u64, from: [f64; 2], to: [f64; 2], target: Target, opts: MoveOptions) -> Self {
        let mut rng = Rng::new(seed);
        let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
        let dist = (dx * dx + dy * dy).sqrt();
        let duration_ms = opts.duration_ms.unwrap_or_else(|| opts.fitts.duration_ms(dist, opts.width)).max(0.0);
        let side = if rng.uniform() < 0.5 { -1.0 } else { 1.0 };
        let bow = side * opts.curve * dist * (0.6 + 0.8 * rng.uniform());
        let over = if dist > 0.0 { opts.overshoot.max(0.0) * dist * (0.5 + rng.uniform()) } else { 0.0 };
        let peak = if dist > 0.0 { [to[0] + dx / dist * over, to[1] + dy / dist * over] } else { to };
        let split = if over > 0.0 { 0.82 } else { 1.0 };
        Self { from, to, duration_ms, target, peak, bow, split }
    }

    /// The pointer's position `t_ms` after the movement starts (clamped to its span).
    pub fn at(&self, t_ms: f64) -> [f64; 2] {
        if self.duration_ms <= 0.0 || t_ms >= self.duration_ms {
            return self.to;
        }
        let u = (t_ms.max(0.0)) / self.duration_ms;
        if u <= self.split {
            let s = min_jerk(u / self.split);
            let (a, b) = (self.from, self.peak);
            let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
            let len = (dx * dx + dy * dy).sqrt();
            // The bow is zero at both ends, so a stop is exactly on the line.
            let off = if len > 0.0 { self.bow * 4.0 * s * (1.0 - s) } else { 0.0 };
            let (nx, ny) = if len > 0.0 { (-dy / len, dx / len) } else { (0.0, 0.0) };
            [a[0] + dx * s + nx * off, a[1] + dy * s + ny * off]
        } else {
            let s = min_jerk((u - self.split) / (1.0 - self.split));
            [self.peak[0] + (self.to[0] - self.peak[0]) * s, self.peak[1] + (self.to[1] - self.peak[1]) * s]
        }
    }

    /// The path sampled every `step_ms`, ending exactly at the end time: `(t_ms, position)`.
    pub fn samples(&self, step_ms: f64) -> Vec<(f64, [f64; 2])> {
        let step = step_ms.max(1e-3);
        let n = (self.duration_ms / step).floor() as usize;
        let mut out: Vec<_> = (0..=n).map(|i| (i as f64 * step, self.at(i as f64 * step))).collect();
        if out.last().is_none_or(|l| l.0 < self.duration_ms) {
            out.push((self.duration_ms, self.to));
        }
        out
    }
}

/// A scroll with momentum: a flick of `distance` that decays to rest over `duration_ms`, speed
/// falling as `(1 - t)²` so it starts fast and stops with no jump.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroll {
    pub distance: f64,
    pub duration_ms: f64,
    pub target: Target,
}

impl Scroll {
    /// A flick that starts at `speed` (units per second) and rests after covering `distance`:
    /// the time follows from `distance = speed * duration / 3`.
    pub fn from_speed(distance: f64, speed: f64, target: Target) -> Self {
        let duration_ms = if speed > 0.0 { 3000.0 * distance.abs() / speed } else { 0.0 };
        Self { distance, duration_ms, target }
    }

    /// The offset covered `t_ms` into the scroll.
    pub fn offset_at(&self, t_ms: f64) -> f64 {
        if self.duration_ms <= 0.0 || t_ms >= self.duration_ms {
            return self.distance;
        }
        let r = 1.0 - t_ms.max(0.0) / self.duration_ms;
        self.distance * (1.0 - r * r * r)
    }

    /// The speed (units per second) `t_ms` in; zero at and after the end.
    pub fn speed_at(&self, t_ms: f64) -> f64 {
        if self.duration_ms <= 0.0 || t_ms >= self.duration_ms {
            return 0.0;
        }
        let r = 1.0 - t_ms.max(0.0) / self.duration_ms;
        3.0 * self.distance.abs() * r * r / self.duration_ms * 1000.0
    }
}

/// One keystroke of a typed run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Backspace,
}

/// A keystroke at a time since the run started.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub at_ms: f64,
    pub key: Key,
}

/// How a run is typed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TypeOptions {
    /// Mean speed in characters per second.
    pub cps: f64,
    /// Deviation of each gap as a fraction of the mean gap (`0` is a metronome).
    pub jitter: f64,
    /// Chance per letter of hitting a neighboring key first; the typo is noticed, deleted and retyped. Off by default.
    pub typo_rate: f64,
}

impl Default for TypeOptions {
    fn default() -> Self {
        Self { cps: 6.0, jitter: 0.3, typo_rate: 0.0 }
    }
}

/// Letters near `c` on a QWERTY keyboard, for a typo.
fn neighbors(c: char) -> &'static str {
    match c.to_ascii_lowercase() {
        'q' => "wa",
        'w' => "qes",
        'e' => "wrd",
        'r' => "etf",
        't' => "ryg",
        'y' => "tuh",
        'u' => "yij",
        'i' => "uok",
        'o' => "ipl",
        'p' => "ol",
        'a' => "qsz",
        's' => "awdx",
        'd' => "setc",
        'f' => "drgv",
        'g' => "ftyb",
        'h' => "gyjn",
        'j' => "hukm",
        'k' => "jil",
        'l' => "kop",
        'z' => "ax",
        'x' => "zsc",
        'c' => "xdv",
        'v' => "cfb",
        'b' => "vgn",
        'n' => "bhm",
        'm' => "nj",
        _ => "",
    }
}

/// A typed run: the strokes, in order, and where the text lands.
#[derive(Clone, Debug, PartialEq)]
pub struct TypeRun {
    pub strokes: Vec<Stroke>,
    pub target: Target,
}

impl TypeRun {
    /// When the last stroke lands.
    pub fn duration_ms(&self) -> f64 {
        self.strokes.last().map_or(0.0, |s| s.at_ms)
    }

    /// What the field holds after the strokes: typos are gone, so it equals the typed text.
    pub fn result(&self) -> String {
        let mut out = String::new();
        for s in &self.strokes {
            match s.key {
                Key::Char(c) => out.push(c),
                Key::Backspace => {
                    out.pop();
                }
            }
        }
        out
    }

    /// Plans the strokes for `text`. The first stroke lands at `0`. A gap is the mean gap scaled
    /// by `1 + jitter * normal`, never under a fifth of the mean; a space adds a little pause,
    /// and a noticed typo adds a longer one before the backspace.
    pub fn plan(seed: u64, text: &str, target: Target, opts: TypeOptions) -> Self {
        let mut rng = Rng::new(seed);
        let mean = if opts.cps > 0.0 { 1000.0 / opts.cps } else { 0.0 };
        let mut strokes = Vec::new();
        let mut t = 0.0;
        let mut first = true;
        let gap = |rng: &mut Rng, scale: f64| (mean * scale * (1.0 + opts.jitter * rng.normal())).max(mean * 0.2);
        for c in text.chars() {
            let mut push = |t: &mut f64, key: Key, extra: f64, rng: &mut Rng| {
                if !first {
                    *t += gap(rng, 1.0) + extra;
                }
                first = false;
                strokes.push(Stroke { at_ms: *t, key });
            };
            let near = neighbors(c);
            if opts.typo_rate > 0.0 && !near.is_empty() && rng.uniform() < opts.typo_rate {
                let wrong = near.as_bytes()[(rng.next_u64() % near.len() as u64) as usize] as char;
                let wrong = if c.is_ascii_uppercase() { wrong.to_ascii_uppercase() } else { wrong };
                push(&mut t, Key::Char(wrong), 0.0, &mut rng);
                push(&mut t, Key::Backspace, mean * 1.5, &mut rng);
            }
            push(&mut t, Key::Char(c), if c == ' ' { mean * 0.4 } else { 0.0 }, &mut rng);
        }
        Self { strokes, target }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target { position: [1.0, 2.0, 3.0], min: [0.0, 1.0, 3.0], max: [2.0, 3.0, 3.0] }
    }

    fn dist(a: [f64; 2], b: [f64; 2]) -> f64 {
        ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)).sqrt()
    }

    #[test]
    fn log2_matches_known_values() {
        for (x, want) in [(1.0, 0.0), (2.0, 1.0), (8.0, 3.0), (0.5, -1.0), (10.0, core::f64::consts::LOG2_10), (3.0, 1.584_962_500_721_156)]
        {
            assert!((log2(x) - want).abs() < 1e-12, "{x}");
        }
        assert!((log2(1e-310) + 1029.798).abs() < 0.01);
        assert_eq!(log2(0.0), 0.0);
        assert_eq!(log2(-1.0), 0.0);
        assert_eq!(log2(f64::NAN), 0.0);
    }

    #[test]
    fn min_jerk_endpoints_and_speed() {
        assert_eq!(min_jerk(0.0), 0.0);
        assert_eq!(min_jerk(1.0), 1.0);
        assert!((min_jerk(0.5) - 0.5).abs() < 1e-15);
        assert_eq!(min_jerk_speed(0.0), 0.0);
        assert_eq!(min_jerk_speed(1.0), 0.0);
        assert!((min_jerk_speed(0.5) - 1.875).abs() < 1e-12);
        let mut last = -1.0;
        for i in 0..=100 {
            let s = min_jerk(i as f64 / 100.0);
            assert!(s >= last);
            last = s;
        }
    }

    #[test]
    fn fitts_grows_with_distance_and_shrinks_with_width() {
        let f = Fitts::default();
        assert!((f.duration_ms(0.0, 10.0) - 120.0).abs() < 1e-9);
        assert!((f.duration_ms(10.0, 10.0) - 270.0).abs() < 1e-9);
        assert!(f.duration_ms(800.0, 20.0) > f.duration_ms(100.0, 20.0));
        assert!(f.duration_ms(400.0, 10.0) > f.duration_ms(400.0, 80.0));
        assert_eq!(f.duration_ms(5.0, 0.0), f.duration_ms(5.0, 1.0));
    }

    #[test]
    fn path_starts_and_ends_at_rest_on_its_endpoints() {
        let p = PointerPath::plan(7, [10.0, 20.0], [410.0, 220.0], target(), MoveOptions::default());
        assert_eq!(p.at(0.0), [10.0, 20.0]);
        assert_eq!(p.at(p.duration_ms), [410.0, 220.0]);
        assert_eq!(p.at(p.duration_ms + 50.0), [410.0, 220.0]);
        assert_eq!(p.target, target());
        let eps = 0.01;
        let v0 = dist(p.at(0.0), p.at(eps)) / eps;
        let v1 = dist(p.at(p.duration_ms - eps), p.at(p.duration_ms)) / eps;
        let mid = p.duration_ms * 0.4;
        let vm = dist(p.at(mid), p.at(mid + eps)) / eps;
        assert!(v0 < vm * 1e-3, "{v0} {vm}");
        assert!(v1 < vm * 1e-3, "{v1} {vm}");
    }

    #[test]
    fn path_curves_overshoots_and_settles() {
        let o = MoveOptions { overshoot: 0.05, curve: 0.1, ..MoveOptions::default() };
        let p = PointerPath::plan(3, [0.0, 0.0], [500.0, 0.0], target(), o);
        let samples = p.samples(4.0);
        let max_x = samples.iter().map(|s| s.1[0]).fold(f64::MIN, f64::max);
        let max_off = samples.iter().map(|s| s.1[1].abs()).fold(0.0, f64::max);
        assert!(max_x > 500.0 && max_x < 530.0, "{max_x}");
        assert!(max_off > 5.0, "{max_off}");
        assert_eq!(samples.last().expect("samples").1, [500.0, 0.0]);
        let straight = MoveOptions { overshoot: 0.0, curve: 0.0, ..MoveOptions::default() };
        let q = PointerPath::plan(3, [0.0, 0.0], [500.0, 0.0], target(), straight);
        assert!(q.samples(4.0).iter().all(|s| s.1[1] == 0.0 && s.1[0] <= 500.0));
    }

    #[test]
    fn duration_comes_from_fitts_unless_set() {
        let o = MoveOptions::default();
        let p = PointerPath::plan(1, [0.0, 0.0], [300.0, 400.0], target(), o);
        assert!((p.duration_ms - o.fitts.duration_ms(500.0, o.width)).abs() < 1e-9);
        let q = PointerPath::plan(1, [0.0, 0.0], [300.0, 400.0], target(), MoveOptions { duration_ms: Some(250.0), ..o });
        assert_eq!(q.duration_ms, 250.0);
        let z = PointerPath::plan(1, [5.0, 5.0], [5.0, 5.0], target(), o);
        assert_eq!(z.at(10.0), [5.0, 5.0]);
    }

    #[test]
    fn path_is_deterministic_per_seed() {
        let plan = |s| PointerPath::plan(s, [0.0, 0.0], [300.0, 100.0], target(), MoveOptions::default());
        assert_eq!(plan(5), plan(5));
        assert_ne!(plan(5).at(200.0), plan(6).at(200.0));
    }

    #[test]
    fn path_golden() {
        // Pinned: a change here changes every recorded demo's pointer.
        let p = PointerPath::plan(42, [0.0, 0.0], [300.0, 100.0], target(), MoveOptions::default());
        let at = p.at(p.duration_ms * 0.5);
        let bits = [at[0].to_bits(), at[1].to_bits(), p.duration_ms.to_bits()];
        assert_eq!(bits, GOLDEN_PATH, "{at:?} {} {bits:x?}", p.duration_ms);
    }

    const GOLDEN_PATH: [u64; 3] = [0x406a2c09a096b887, 0x4054826f7f88c22b, 0x4085ae7936824365];

    #[test]
    fn scroll_decays_to_rest() {
        let s = Scroll { distance: 900.0, duration_ms: 600.0, target: target() };
        assert_eq!(s.offset_at(0.0), 0.0);
        assert_eq!(s.offset_at(600.0), 900.0);
        assert_eq!(s.speed_at(600.0), 0.0);
        assert!((s.speed_at(0.0) - 4500.0).abs() < 1e-9);
        assert!(s.speed_at(100.0) > s.speed_at(300.0));
        let f = Scroll::from_speed(900.0, 4500.0, target());
        assert!((f.duration_ms - 600.0).abs() < 1e-9);
        let e = 0.001;
        let num = (s.offset_at(200.0 + e) - s.offset_at(200.0)) / e * 1000.0;
        assert!((num - s.speed_at(200.0)).abs() < 5.0);
    }

    #[test]
    fn typing_cadence_statistics() {
        let text = "the quick brown fox jumps over the lazy dog ".repeat(20);
        let run = TypeRun::plan(9, &text, target(), TypeOptions { cps: 8.0, jitter: 0.3, typo_rate: 0.0 });
        assert_eq!(run.result(), text);
        assert_eq!(run.strokes[0].at_ms, 0.0);
        let n = run.strokes.len();
        let rate = (n - 1) as f64 / (run.duration_ms() / 1000.0);
        assert!(rate > 7.0 && rate < 8.2, "{rate}");
        let gaps: Vec<f64> = run.strokes.windows(2).map(|w| w[1].at_ms - w[0].at_ms).collect();
        assert!(gaps.iter().all(|g| *g >= 125.0 * 0.2));
        let mean = gaps.iter().sum::<f64>() / gaps.len() as f64;
        let var = gaps.iter().map(|g| (g - mean).powi(2)).sum::<f64>() / gaps.len() as f64;
        assert!(var.sqrt() / mean > 0.15 && var.sqrt() / mean < 0.45, "{}", var.sqrt() / mean);
        let flat = TypeRun::plan(9, "abcd", target(), TypeOptions { cps: 10.0, jitter: 0.0, typo_rate: 0.0 });
        let at: Vec<f64> = flat.strokes.iter().map(|s| s.at_ms).collect();
        assert_eq!(at, [0.0, 100.0, 200.0, 300.0]);
    }

    #[test]
    fn typos_are_corrected_and_off_by_default() {
        let text = "network settings";
        let clean = TypeRun::plan(4, text, target(), TypeOptions::default());
        assert!(clean.strokes.iter().all(|s| s.key != Key::Backspace));
        let typo = TypeRun::plan(4, text, target(), TypeOptions { typo_rate: 0.5, ..TypeOptions::default() });
        let backs = typo.strokes.iter().filter(|s| s.key == Key::Backspace).count();
        assert!(backs > 0);
        assert_eq!(typo.result(), text);
        assert!(typo.strokes.windows(2).all(|w| w[1].at_ms > w[0].at_ms));
    }

    #[test]
    fn typing_is_deterministic_per_seed() {
        let o = TypeOptions { typo_rate: 0.2, ..TypeOptions::default() };
        let a = TypeRun::plan(11, "network", target(), o);
        assert_eq!(a, TypeRun::plan(11, "network", target(), o));
        assert_ne!(a, TypeRun::plan(12, "network", target(), o));
    }

    #[test]
    fn typing_golden() {
        let run = TypeRun::plan(42, "network", target(), TypeOptions::default());
        let at: Vec<u64> = run.strokes.iter().map(|s| s.at_ms.to_bits()).collect();
        assert_eq!(at, GOLDEN_TYPE, "{at:x?}");
    }

    const GOLDEN_TYPE: [u64; 7] =
        [0, 0x405e7d708cccf91b, 0x407094cc7a500d0f, 0x407ff97f3ebe4ec7, 0x40824883267d897c, 0x4086b6433a2e4aa1, 0x408e46997dd1133f];
}
