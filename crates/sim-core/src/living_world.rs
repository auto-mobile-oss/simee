//! The living device world (#3844): a seeded generator of the activity a used device shows while
//! a demo take records. It is pure: a shape profile of distributions only (events per minute per
//! kind, burst sizes, how many apps, how long a session lasts) and a seed give the same event list
//! on the take's clock, which the caller injects as the window. It never calls the device API and
//! carries no real data; the caller maps each event to the ordinary API call. Goldens never enable it.

use std::fmt;

/// The kinds of activity the world emits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Kind {
    Notification,
    Sms,
    AppOpen,
    Battery,
    Location,
}

impl Kind {
    /// Each kind has its own random stream, so changing one kind's rate never moves another's events.
    const fn stream(self) -> u64 {
        match self {
            Kind::Notification => 0x9E37_79B9_7F4A_7C15,
            Kind::Sms => 0xBF58_476D_1CE4_E5B9,
            Kind::AppOpen => 0x94D0_49BB_1331_11EB,
            Kind::Battery => 0xD6E8_FEB8_6659_FD93,
            Kind::Location => 0xA076_1D64_78BD_642F,
        }
    }
}

/// What happens, with indexes into the profile's apps and contacts (see [`Profile::id_width`]).
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Notification {
        app: u32,
        id: u32,
    },
    Sms {
        contact: u32,
        id: u32,
    },
    /// An app comes to the foreground for `session_ms`, then goes back.
    AppOpen {
        app: u32,
        session_ms: u64,
    },
    /// The battery level, in percent, after a drop of one point.
    Battery {
        level: u8,
    },
    /// A point on the route, in degrees.
    Location {
        lat: f64,
        lon: f64,
    },
}

impl Action {
    pub fn kind(&self) -> Kind {
        match self {
            Action::Notification { .. } => Kind::Notification,
            Action::Sms { .. } => Kind::Sms,
            Action::AppOpen { .. } => Kind::AppOpen,
            Action::Battery { .. } => Kind::Battery,
            Action::Location { .. } => Kind::Location,
        }
    }
}

/// One event, `at_ms` after the take's clock zero.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub at_ms: u64,
    pub action: Action,
}

/// The take's window on the injected clock: events fall in `[start_ms, end_ms)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Window {
    pub start_ms: u64,
    pub end_ms: u64,
}

/// Caps `validate` enforces, so a typo can't ask for an unbounded event list.
pub const MAX_PER_MIN: f64 = 600.0;
pub const MAX_BURST: u32 = 1000;
pub const MAX_IDS: u32 = 1_000_000;

/// The shape of a world: distributions only.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    /// Notification arrivals per minute (each arrival is a burst).
    pub notifications_per_min: f64,
    /// A burst is 1 to this many notifications.
    pub burst_max: u32,
    pub sms_per_min: f64,
    pub app_opens_per_min: f64,
    /// How many distinct apps post and open.
    pub apps: u32,
    /// How many distinct contacts text.
    pub contacts: u32,
    /// A foreground session lasts between these, in seconds.
    pub session_secs: (u32, u32),
    /// Battery points lost per minute.
    pub battery_pct_per_min: f64,
    /// Seconds between points on the location route; 0 turns the route off.
    pub route_step_secs: u32,
    /// Chance an event is repeated (edge worlds).
    pub duplicate_prob: f64,
    /// Chance an event swaps places with the one after it in the list (edge worlds).
    pub swap_prob: f64,
}

/// A profile that can't be generated from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileError(pub String);

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "world profile: {}", self.0)
    }
}

impl std::error::Error for ProfileError {}

impl Profile {
    /// A device someone has used for a few days, a notification every half minute or so.
    pub fn standard() -> Self {
        Profile {
            name: "standard".into(),
            notifications_per_min: 2.0,
            burst_max: 3,
            sms_per_min: 0.2,
            app_opens_per_min: 0.5,
            apps: 24,
            contacts: 12,
            session_secs: (20, 120),
            battery_pct_per_min: 0.3,
            route_step_secs: 5,
            duplicate_prob: 0.0,
            swap_prob: 0.0,
        }
    }

    /// A mostly idle device.
    pub fn quiet() -> Self {
        Profile {
            name: "quiet".into(),
            notifications_per_min: 0.2,
            burst_max: 1,
            sms_per_min: 0.02,
            app_opens_per_min: 0.1,
            apps: 6,
            contacts: 4,
            session_secs: (10, 40),
            battery_pct_per_min: 0.05,
            route_step_secs: 0,
            ..Self::standard()
        }
    }

    /// Bursts, duplicates and out-of-order events, for tear models.
    pub fn edge() -> Self {
        Profile {
            name: "edge".into(),
            notifications_per_min: 6.0,
            burst_max: 20,
            sms_per_min: 1.0,
            app_opens_per_min: 3.0,
            apps: 120,
            contacts: 40,
            session_secs: (1, 300),
            battery_pct_per_min: 1.0,
            route_step_secs: 1,
            duplicate_prob: 0.1,
            swap_prob: 0.1,
        }
    }

    /// A built-in profile by name.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "standard" => Some(Self::standard()),
            "quiet" => Some(Self::quiet()),
            "edge" => Some(Self::edge()),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<(), ProfileError> {
        let err = |m: &str| Err(ProfileError(format!("{}: {m}", self.name)));
        for (n, v) in [
            ("notifications_per_min", self.notifications_per_min),
            ("sms_per_min", self.sms_per_min),
            ("app_opens_per_min", self.app_opens_per_min),
            ("battery_pct_per_min", self.battery_pct_per_min),
        ] {
            if !v.is_finite() || !(0.0..=MAX_PER_MIN).contains(&v) {
                return err(&format!("{n} must be a number from 0 to {MAX_PER_MIN} per minute"));
            }
        }
        for (n, v) in [("duplicate_prob", self.duplicate_prob), ("swap_prob", self.swap_prob)] {
            if !(0.0..=1.0).contains(&v) {
                return err(&format!("{n} must be between 0 and 1"));
            }
        }
        if !(1..=MAX_BURST).contains(&self.burst_max) {
            return err(&format!("burst_max must be from 1 to {MAX_BURST}"));
        }
        for (n, v) in [("apps", self.apps), ("contacts", self.contacts)] {
            if !(1..=MAX_IDS).contains(&v) {
                return err(&format!("{n} must be from 1 to {MAX_IDS}"));
            }
        }
        if self.session_secs.0 > self.session_secs.1 {
            return err("session_secs must be (shortest, longest)");
        }
        Ok(())
    }

    /// Digits an identifier needs, taken from the largest index the profile can emit, so scaling
    /// the world past four digits never truncates or collides.
    pub fn id_width(&self) -> usize {
        digits(u64::from(self.apps.max(self.contacts).saturating_sub(1)))
    }

    /// `prefix` and `index` zero-padded to [`Self::id_width`]: `app-007`.
    pub fn label(&self, prefix: &str, index: u32) -> String {
        format!("{prefix}-{index:0w$}", w = self.id_width())
    }
}

fn digits(mut n: u64) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

/// SplitMix64: small, fast and the same on every host.
struct Rng(u64);

impl Rng {
    fn new(seed: u64, kind: Kind) -> Self {
        let mut r = Rng(seed ^ kind.stream());
        r.next();
        r
    }

    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `lo..=hi`.
    fn range(&mut self, lo: u64, hi: u64) -> u64 {
        lo + self.next() % (hi - lo + 1)
    }

    /// Milliseconds to the next arrival of a Poisson process of `per_min`.
    fn gap_ms(&mut self, per_min: f64) -> f64 {
        -libm::log(1.0 - self.unit()) * 60_000.0 / per_min
    }
}

/// The events of one take: the same `seed`, `profile` and `window` give the same list, sorted by
/// time (an edge profile then duplicates and swaps some), every `at_ms` inside the window.
pub fn generate(seed: u64, profile: &Profile, window: Window) -> Result<Vec<Event>, ProfileError> {
    profile.validate()?;
    let mut out = Vec::new();
    arrivals(seed, Kind::Notification, profile.notifications_per_min, window, &mut out, |r, at, out| {
        for i in 0..r.range(1, u64::from(profile.burst_max)) {
            let at_ms = at + i * r.range(200, 2000);
            out.push(Event { at_ms, action: Action::Notification { app: below(r, profile.apps), id: below(r, u32::MAX) } });
        }
    });
    arrivals(seed, Kind::Sms, profile.sms_per_min, window, &mut out, |r, at_ms, out| {
        let action = Action::Sms { contact: below(r, profile.contacts), id: below(r, u32::MAX) };
        out.push(Event { at_ms, action });
    });
    arrivals(seed, Kind::AppOpen, profile.app_opens_per_min, window, &mut out, |r, at_ms, out| {
        let (lo, hi) = profile.session_secs;
        let session_ms = r.range(u64::from(lo), u64::from(hi)) * 1000;
        out.push(Event { at_ms, action: Action::AppOpen { app: below(r, profile.apps), session_ms } });
    });
    battery(seed, profile, window, &mut out);
    route(seed, profile, window, &mut out);
    out.retain(|e| e.at_ms >= window.start_ms && e.at_ms < window.end_ms);
    out.sort_by_key(|e| e.at_ms);
    disorder(seed, profile, &mut out);
    Ok(out)
}

fn below(r: &mut Rng, n: u32) -> u32 {
    (r.next() % u64::from(n)) as u32
}

/// A Poisson process over the window; `emit` pushes what one arrival brings.
fn arrivals(
    seed: u64,
    kind: Kind,
    per_min: f64,
    window: Window,
    out: &mut Vec<Event>,
    mut emit: impl FnMut(&mut Rng, u64, &mut Vec<Event>),
) {
    if per_min <= 0.0 {
        return;
    }
    let mut r = Rng::new(seed, kind);
    let mut t = window.start_ms as f64;
    loop {
        t += r.gap_ms(per_min);
        if t >= window.end_ms as f64 {
            return;
        }
        emit(&mut r, t as u64, out);
    }
}

fn battery(seed: u64, p: &Profile, w: Window, out: &mut Vec<Event>) {
    if p.battery_pct_per_min <= 0.0 {
        return;
    }
    let mut r = Rng::new(seed, Kind::Battery);
    let mut level = r.range(60, 95) as u8;
    let mut t = w.start_ms as f64;
    // One point every 1/rate minutes, give or take a quarter.
    let step = 60_000.0 / p.battery_pct_per_min;
    while level > 1 {
        t += step * (0.75 + 0.5 * r.unit());
        if t >= w.end_ms as f64 {
            return;
        }
        level -= 1;
        out.push(Event { at_ms: t as u64, action: Action::Battery { level } });
    }
}

fn route(seed: u64, p: &Profile, w: Window, out: &mut Vec<Event>) {
    if p.route_step_secs == 0 {
        return;
    }
    let mut r = Rng::new(seed, Kind::Location);
    let (mut lat, mut lon) = (-60.0 + 120.0 * r.unit(), -170.0 + 340.0 * r.unit());
    let mut heading = std::f64::consts::TAU * r.unit();
    let step_ms = u64::from(p.route_step_secs) * 1000;
    let mut t = w.start_ms;
    while t < w.end_ms {
        out.push(Event { at_ms: t, action: Action::Location { lat, lon } });
        // About 1.4 m/s on foot, with the heading drifting by up to ~0.3 rad per point.
        let meters = 1.4 * p.route_step_secs as f64;
        heading += (r.unit() - 0.5) * 0.6;
        lat = (lat + meters * libm::cos(heading) / 111_320.0).clamp(-85.0, 85.0);
        lon += meters * libm::sin(heading) / (111_320.0 * libm::cos(lat.to_radians()));
        t += step_ms;
    }
}

/// Edge worlds repeat some events and swap neighbors, so consumers see duplicates and
/// out-of-order arrivals. Times stay inside the window.
fn disorder(seed: u64, p: &Profile, out: &mut Vec<Event>) {
    if p.duplicate_prob <= 0.0 && p.swap_prob <= 0.0 {
        return;
    }
    let mut r = Rng::new(seed, Kind::Sms);
    r.0 ^= 0x5851_F42D_4C95_7F2D;
    let mut mixed = Vec::with_capacity(out.len());
    for e in out.drain(..) {
        if r.unit() < p.duplicate_prob {
            mixed.push(e.clone());
        }
        mixed.push(e);
    }
    let mut i = 0;
    while i + 1 < mixed.len() {
        if r.unit() < p.swap_prob {
            mixed.swap(i, i + 1);
            i += 1;
        }
        i += 1;
    }
    *out = mixed;
}

#[cfg(test)]
mod tests;
