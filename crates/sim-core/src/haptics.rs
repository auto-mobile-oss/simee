//! The vibrations an Android device's vibrator service kept, read from its dump (#2954): what
//! `haptics` answers. An emulator has no motor, but its vibrator HAL accepts effects, so the
//! framework records each vibration an app asks for as it would on a phone.
//!
//! Two dumps, by API level ([`command`]), in three line formats:
//!
//! - API 36 (`dumpsys vibrator_manager`): `Recent vibrations:` grouped by usage, one line per
//!   vibration, fields between `|`: `12-10 16:54:47.132 | effect | finished | duration: 54ms |
//!   start: 16:54:47.133 | end: ... | scale: ... | flags: 0 | usage: COMMUNICATION_REQUEST |
//!   com.android.shell (uid=2000, deviceId=0) | reason: test | played: Step=50ms(amplitude=1.00) |
//!   original: Step=50ms(amplitude=-1.00)`. `played` is the effect the vibrator ran (after
//!   scaling), `original` the one asked for when scaling changed it.
//! - API 34 (`dumpsys vibrator_manager`): `Previous vibrations for usage TOUCH:` and the like, one
//!   line each: `createTime: 12-10 16:57:43.862, startTime: ..., endTime: ..., durationMs: 0,
//!   status: ignored_background, effect: Mono{mEffect=Composed{segments=[Step{amplitude=-1.0,
//!   frequencyHz=0.0, duration=50}], repeat=-1}}, originalEffect: null, scale: 0.00, callerInfo:
//!   CallerInfo{ attrs=VibrationAttributes: Usage=TOUCH ..., uid=2000, displayId=0,
//!   opPkg=com.android.shell, reason=test}`.
//!
//!   Both have milliseconds and no year, and amplitudes from 0 to 1 (-1 the default).
//! - API 30, `dumpsys vibrator`: `Previous vibrations:` (and ring, notification and alarm), one
//!   line each: `startTime: Dec 10, 2026, 10:56:04 PM, effect: OneShot{mDuration=50,
//!   mAmplitude=-1}, originalEffect: null, attrs: VibrationAttributes: Usage=TOUCH Flags=1, uid:
//!   2000, opPkg: com.example.app, reason: ...`. The time is to the second; amplitudes are 1 to 255
//!   (-1 the default).
//!
//! Times are the guest's local clock. A recording starts at a [`Mark`] (the guest's `date`), and
//! each event's `at_ms` is its time since then.

use serde_json::{Value, json};

use crate::cert::days_from_civil;

/// The `date` format a [`Mark`] is read from: the guest's local time to the millisecond.
pub const DATE_FORMAT: &str = "+%Y-%m-%dT%H:%M:%S.%3N";

/// The dump that holds the vibrations at API level `api`: `vibrator_manager` from API 31, the
/// older `vibrator` service before.
pub fn command(api: u32) -> [&'static str; 2] {
    if api >= 31 { ["dumpsys", "vibrator_manager"] } else { ["dumpsys", "vibrator"] }
}

/// What kind of effect a vibration played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// One step at one amplitude (`VibrationEffect.createOneShot`).
    OneShot,
    /// Several timed steps (`createWaveform`).
    Waveform,
    /// A predefined effect the vibrator plays itself (`createPredefined`, `performHapticFeedback`).
    Predefined,
    /// Primitives composed (`VibrationEffect.startComposition`).
    Composed,
    /// An effect this reader doesn't know.
    Other,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::OneShot => "oneshot",
            Kind::Waveform => "waveform",
            Kind::Predefined => "predefined",
            Kind::Composed => "composed",
            Kind::Other => "other",
        }
    }
}

/// One step of a waveform: how long, and how strong (0 to 1; null for the vibrator's default).
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub duration_ms: u64,
    pub amplitude: Option<f64>,
}

/// When a vibration was asked for, as the dump printed it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stamp {
    /// Milliseconds since 1970 of the guest's local time (API 30 prints the year).
    Full(i64),
    /// Month, day and milliseconds into the day (API 31+ prints no year).
    NoYear(u32, u32, i64),
}

/// One vibration.
#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// The time as the dump printed it.
    pub time: String,
    stamp: Stamp,
    pub kind: Kind,
    /// A predefined effect's or primitive's name, lower case (`click`, `tick`), or the effect as
    /// printed when [`Kind::Other`].
    pub effect: Option<String>,
    /// The steps of a one-shot or waveform.
    pub pattern: Vec<Step>,
    /// The index a repeating waveform loops back to.
    pub repeat: Option<i64>,
    /// How long the vibration ran (API 31+), measured by the service.
    pub played_ms: Option<u64>,
    /// `finished`, `cancelled_by_user`, `ignored_background`... (API 31+).
    pub status: Option<String>,
    /// The vibration's usage (`TOUCH`, `ALARM`, `NOTIFICATION`...).
    pub usage: Option<String>,
    /// The calling app's package (API 30: the op package the caller named).
    pub package: Option<String>,
    pub uid: Option<u32>,
    pub reason: Option<String>,
}

impl Event {
    /// The effect's length: its steps summed, once through (a repeating waveform's first pass).
    pub fn duration_ms(&self) -> Option<u64> {
        (!self.pattern.is_empty()).then(|| self.pattern.iter().map(|s| s.duration_ms).sum())
    }

    /// A one-shot's amplitude, or a waveform's strongest step (0 to 1; null for the default).
    pub fn amplitude(&self) -> Option<f64> {
        self.pattern.iter().filter_map(|s| s.amplitude).reduce(f64::max)
    }

    /// The event as `haptics` answers it, `at_ms` after the recording's mark.
    pub fn json(&self, at_ms: i64) -> Value {
        let mut v = json!({
            "at_ms": at_ms,
            "time": self.time,
            "kind": self.kind.name(),
            "source": "vibrator_service",
            "duration_ms": self.duration_ms(),
            "amplitude": self.amplitude(),
        });
        let o = v.as_object_mut().expect("an object");
        if let Some(effect) = &self.effect {
            o.insert("effect".into(), json!(effect));
        }
        if self.kind == Kind::Waveform {
            o.insert(
                "pattern".into(),
                self.pattern.iter().map(|s| json!({"duration_ms": s.duration_ms, "amplitude": s.amplitude})).collect(),
            );
        }
        for (key, value) in [
            ("repeat", self.repeat.map(Value::from)),
            ("played_ms", self.played_ms.map(Value::from)),
            ("status", self.status.clone().map(Value::from)),
            ("usage", self.usage.clone().map(Value::from)),
            ("package", self.package.clone().map(Value::from)),
            ("uid", self.uid.map(Value::from)),
            ("reason", self.reason.clone().map(Value::from)),
        ] {
            if let Some(value) = value {
                o.insert(key.into(), value);
            }
        }
        v
    }
}

/// When a recording started: the guest's local time, read from `date` ([`DATE_FORMAT`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// Milliseconds since 1970 of the guest's local time.
    pub ms: i64,
    year: i64,
}

impl Mark {
    /// Reads `date`'s output (`2026-12-10T16:54:42.145`; the fraction is optional).
    pub fn parse(out: &str) -> Result<Mark, String> {
        let s = out.trim();
        let bad = || format!("the guest's `date` printed `{s}`, not a date and time");
        let (date, time) = s.split_once('T').ok_or_else(bad)?;
        let mut d = date.splitn(3, '-').map(str::parse::<i64>);
        let (Some(Ok(year)), Some(Ok(month)), Some(Ok(day))) = (d.next(), d.next(), d.next()) else { return Err(bad()) };
        let ms = clock(time).ok_or_else(bad)?;
        Ok(Mark { ms: days_from_civil(year, month, day) * DAY_MS + ms, year })
    }

    /// Rebuilds a mark from its [`Mark::ms`] (as kept between calls).
    pub fn from_ms(ms: i64) -> Mark {
        Mark { ms, year: crate::cert::civil(ms.div_euclid(DAY_MS)).0 }
    }

    /// Milliseconds from the mark to `e`: negative when it came before. A time with no year takes
    /// the mark's, or the next year's when that puts it within half a year after the mark.
    pub fn at_ms(&self, e: &Event) -> i64 {
        match e.stamp {
            Stamp::Full(ms) => ms - self.ms,
            Stamp::NoYear(month, day, ms) => {
                let at = |year: i64| days_from_civil(year, i64::from(month), i64::from(day)) * DAY_MS + ms - self.ms;
                let this = at(self.year);
                if this < -HALF_YEAR_MS { at(self.year + 1) } else { this }
            }
        }
    }

    /// The events since the mark (at or after it), oldest first, each with its `at_ms`. An API 30
    /// time is to the second, so one in the mark's own second counts.
    pub fn since<'a>(&self, events: &'a [Event]) -> Vec<(i64, &'a Event)> {
        let mut out: Vec<(i64, &Event)> = events
            .iter()
            .filter_map(|e| {
                let at = self.at_ms(e);
                let slack = if matches!(e.stamp, Stamp::Full(_)) { 999 } else { 0 };
                (at + slack >= 0).then_some((at.max(0), e))
            })
            .collect();
        out.sort_by_key(|(at, _)| *at);
        out
    }
}

const DAY_MS: i64 = 86_400_000;
const HALF_YEAR_MS: i64 = 183 * DAY_MS;

/// Every vibration in a dump of either service, in the order printed. A line it can't read is
/// skipped.
pub fn parse(out: &str) -> Vec<Event> {
    out.lines()
        .filter_map(|line| {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("startTime: ") {
                legacy(rest)
            } else if let Some(rest) = line.strip_prefix("createTime: ") {
                previous(rest)
            } else {
                recent(line)
            }
        })
        .collect()
}

/// An event with only its time read.
fn blank(time: &str, stamp: Stamp) -> Event {
    Event {
        time: time.to_owned(),
        stamp,
        kind: Kind::Other,
        effect: None,
        pattern: Vec::new(),
        repeat: None,
        played_ms: None,
        status: None,
        usage: None,
        package: None,
        uid: None,
        reason: None,
    }
}

/// `MM-dd HH:mm:ss.SSS`.
fn no_year(time: &str) -> Option<Stamp> {
    let (date, clock_part) = time.split_once(' ')?;
    let (month, day) = date.split_once('-')?;
    Some(Stamp::NoYear(month.parse().ok()?, day.parse().ok()?, clock(clock_part)?))
}

/// An API 34 line after `createTime: `.
fn previous(rest: &str) -> Option<Event> {
    let (time, rest) = rest.split_once(", ")?;
    let mut e = blank(time, no_year(time)?);
    let caller = rest.split_once("callerInfo: ").map(|(_, c)| c);
    let head = rest.split_once(", callerInfo: ").map_or(rest, |(h, _)| h);
    for field in split_top(head) {
        if let Some(v) = field.strip_prefix("durationMs: ") {
            e.played_ms = v.trim().parse().ok();
        } else if let Some(v) = field.strip_prefix("status: ") {
            e.status = Some(v.trim().to_owned());
        } else if let Some(v) = field.strip_prefix("effect: ") {
            composed(&mut e, v.trim());
        }
    }
    if let Some(c) = caller {
        let c = c.trim().strip_prefix("CallerInfo{").unwrap_or(c).trim_end_matches('}');
        e.usage = c.split_once("Usage=").and_then(|(_, v)| v.split_whitespace().next()).map(str::to_owned);
        let after = |key: &str| c.split_once(key).map(|(_, v)| v.split(',').next().unwrap_or(v).trim().to_owned());
        e.uid = after(" uid=").and_then(|v| v.parse().ok());
        e.package = after("opPkg=");
        // The reason is the last field and may hold commas.
        e.reason = c.split_once("reason=").map(|(_, v)| v.trim().to_owned());
    }
    Some(e)
}

/// API 34's effect: `Mono{mEffect=Composed{segments=[Step{amplitude=-1.0, frequencyHz=0.0,
/// duration=50}, ...], repeat=-1}}`, a segment also `Prebaked{effect=CLICK, ...}` or
/// `Primitive{primitive=CLICK, ...}`.
fn composed(e: &mut Event, effect: &str) {
    let Some(segments) = effect.split_once("segments=[").map(|(_, s)| s) else {
        e.effect = Some(effect.to_owned());
        return;
    };
    let end = segments.rfind(']').unwrap_or(segments.len());
    e.repeat =
        segments[end..].split_once("repeat=").and_then(|(_, r)| r.split(['}', ',']).next()?.trim().parse().ok()).filter(|r: &i64| *r >= 0);
    let parts = split_top(&segments[..end]);
    let field = |part: &str, key: &str| -> Option<String> {
        let body = part.split_once('{')?.1.trim_end_matches('}');
        split_top(body).into_iter().find_map(|f| f.strip_prefix(key).map(|v| v.trim().to_owned()))
    };
    let steps: Vec<Step> = parts
        .iter()
        .filter(|p| p.starts_with("Step{"))
        .filter_map(|p| {
            let amp: f64 = field(p, "amplitude=")?.parse().ok()?;
            let ms: u64 = field(p, "duration=")?.parse().ok()?;
            Some(Step { duration_ms: ms, amplitude: (amp >= 0.0).then_some((amp * 100.0).round() / 100.0) })
        })
        .collect();
    if !steps.is_empty() && steps.len() == parts.len() {
        e.kind = if steps.len() == 1 && e.repeat.is_none() { Kind::OneShot } else { Kind::Waveform };
        e.pattern = steps;
    } else if parts.len() == 1 && parts[0].starts_with("Prebaked{") {
        e.kind = Kind::Predefined;
        e.effect = field(parts[0], "effect=").map(|n| n.to_ascii_lowercase());
    } else if !parts.is_empty() && parts.iter().all(|p| p.starts_with("Primitive")) {
        e.kind = Kind::Composed;
        let names: Vec<String> = parts.iter().filter_map(|p| field(p, "primitive=")).map(|n| n.to_ascii_lowercase()).collect();
        e.effect = Some(names.join(","));
    } else {
        e.effect = Some(effect.to_owned());
    }
}

/// An API 31+ line: `MM-dd HH:mm:ss.SSS | effect | status | duration: Nms | ...`.
fn recent(line: &str) -> Option<Event> {
    let mut fields = line.split(" | ").map(str::trim);
    let time = fields.next()?;
    let stamp = no_year(time)?;
    if fields.next()? != "effect" {
        return None;
    }
    let mut e = blank(time, stamp);
    e.status = fields.next().map(str::to_owned);
    for field in fields {
        if let Some(v) = field.strip_prefix("duration:") {
            e.played_ms = v.trim().strip_suffix("ms").and_then(|n| n.trim().parse().ok());
        } else if let Some(v) = field.strip_prefix("usage:") {
            e.usage = Some(v.trim().to_owned());
        } else if let Some(v) = field.strip_prefix("reason:") {
            e.reason = Some(v.trim().to_owned());
        } else if let Some(v) = field.strip_prefix("played:") {
            played(&mut e, v.trim());
        } else if let Some((pkg, rest)) = field.split_once(" (uid=") {
            e.package = Some(pkg.to_owned());
            e.uid = rest.split(|c: char| !c.is_ascii_digit()).next().and_then(|n| n.parse().ok());
        }
    }
    Some(e)
}

/// API 31+'s `played:` effect: `Step=50ms(amplitude=1.00)`, `[Step=...,Step=...], repeat=0`,
/// `Prebaked=CLICK(MEDIUM, no fallback)` or `Primitive=CLICK(scale=1.00, delay=0ms)` steps.
fn played(e: &mut Event, v: &str) {
    let (body, repeat) = match v.rsplit_once(", repeat=") {
        Some((body, r)) => (body, r.trim().parse().ok()),
        None => (v, None),
    };
    e.repeat = repeat;
    let body = body.strip_prefix('[').and_then(|b| b.strip_suffix(']')).unwrap_or(body);
    let parts = split_top(body);
    let steps: Vec<Step> = parts.iter().filter_map(|p| step(p)).collect();
    if !steps.is_empty() && steps.len() == parts.len() {
        e.kind = if steps.len() == 1 && repeat.is_none() { Kind::OneShot } else { Kind::Waveform };
        e.pattern = steps;
    } else if let Some(name) = parts.first().and_then(|p| p.strip_prefix("Prebaked=")) {
        e.kind = Kind::Predefined;
        e.effect = Some(effect_name(name));
    } else if parts.first().is_some_and(|p| p.starts_with("Primitive=")) {
        e.kind = Kind::Composed;
        let names: Vec<String> = parts.iter().filter_map(|p| p.strip_prefix("Primitive=")).map(effect_name).collect();
        e.effect = Some(names.join(","));
    } else {
        e.effect = Some(v.to_owned());
    }
}

/// `Step=50ms(amplitude=1.00)` (a frequency may follow the amplitude).
fn step(p: &str) -> Option<Step> {
    let rest = p.strip_prefix("Step=")?;
    let (ms, args) = rest.split_once("ms(")?;
    let amp = args.strip_prefix("amplitude=")?.split([',', ')']).next()?.trim().parse::<f64>().ok()?;
    Some(Step { duration_ms: ms.trim().parse().ok()?, amplitude: (amp >= 0.0).then_some(amp) })
}

/// `CLICK(MEDIUM, no fallback)` → `click`.
fn effect_name(p: &str) -> String {
    p.split('(').next().unwrap_or(p).trim().to_ascii_lowercase()
}

/// Splits `a(x, y),b(z)` at the commas outside parentheses and brackets.
fn split_top(s: &str) -> Vec<&str> {
    let (mut out, mut depth, mut start) = (Vec::new(), 0i32, 0);
    for (i, c) in s.char_indices() {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 0 => {
                out.push(s[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    if !s[start..].trim().is_empty() {
        out.push(s[start..].trim());
    }
    out
}

/// An API 30 line after `startTime: `: `Dec 10, 2026, 10:56:04 PM, effect: OneShot{...}, ...`.
fn legacy(rest: &str) -> Option<Event> {
    let (time, rest) = rest.split_once(", effect: ")?;
    let stamp = Stamp::Full(us_date(time)?);
    let (effect, rest) = match rest.find("}, ") {
        Some(i) => (&rest[..=i], &rest[i + 3..]),
        None => (rest, ""),
    };
    let mut e = blank(time, stamp);
    legacy_effect(&mut e, effect);
    for field in split_top(rest) {
        if let Some(v) = field.split_once("Usage=").map(|(_, v)| v) {
            e.usage = v.split_whitespace().next().map(str::to_owned);
        } else if let Some(v) = field.strip_prefix("uid: ") {
            e.uid = v.trim().parse().ok();
        } else if let Some(v) = field.strip_prefix("opPkg: ") {
            e.package = Some(v.trim().to_owned());
        } else if let Some(v) = field.strip_prefix("reason: ") {
            e.reason = Some(v.trim().to_owned());
        }
    }
    Some(e)
}

/// API 30's effect: `OneShot{mDuration=50, mAmplitude=-1}`, `Waveform{mTimings=[30, 40],
/// mAmplitudes=[100, 0], mRepeat=-1}`, `Prebaked{mEffectId=0, ...}`, `Composed{...}`.
fn legacy_effect(e: &mut Event, effect: &str) {
    let Some((name, body)) = effect.split_once('{') else {
        e.effect = Some(effect.to_owned());
        return;
    };
    let body = body.strip_suffix('}').unwrap_or(body);
    let field = |key: &str| split_top(body).into_iter().find_map(|f| f.strip_prefix(key).map(str::trim));
    let list = |key: &str| -> Vec<i64> {
        field(key).map(|v| v.trim_matches(['[', ']']).split(',').filter_map(|n| n.trim().parse().ok()).collect()).unwrap_or_default()
    };
    // 1-255, or -1 for the vibrator's default; answered as 0-1 as API 31+ prints it.
    let amp = |a: i64| (a >= 0).then(|| (a as f64 / 255.0 * 100.0).round() / 100.0);
    match name {
        "OneShot" => {
            e.kind = Kind::OneShot;
            let ms = field("mDuration=").or_else(|| field("mTiming=")).and_then(|v| v.parse().ok());
            let a = field("mAmplitude=").and_then(|v| v.parse().ok()).unwrap_or(-1);
            e.pattern = ms.map(|duration_ms| Step { duration_ms, amplitude: amp(a) }).into_iter().collect();
        }
        "Waveform" => {
            e.kind = Kind::Waveform;
            let timings = list("mTimings=");
            let amps = list("mAmplitudes=");
            e.pattern = timings
                .iter()
                .enumerate()
                .map(|(i, t)| Step { duration_ms: (*t).max(0) as u64, amplitude: amp(amps.get(i).copied().unwrap_or(-1)) })
                .collect();
            e.repeat = field("mRepeat=").and_then(|v| v.parse().ok()).filter(|r: &i64| *r >= 0);
        }
        "Prebaked" => {
            e.kind = Kind::Predefined;
            e.effect = field("mEffectId=").and_then(|v| v.parse().ok()).map(predefined);
        }
        "Composed" => {
            e.kind = Kind::Composed;
            e.effect = Some(effect.to_owned());
        }
        _ => e.effect = Some(effect.to_owned()),
    }
}

/// `VibrationEffect.EFFECT_*`'s name for an id.
fn predefined(id: i64) -> String {
    match id {
        0 => "click".into(),
        1 => "double_click".into(),
        2 => "tick".into(),
        3 => "thud".into(),
        4 => "pop".into(),
        5 => "heavy_click".into(),
        21 => "texture_tick".into(),
        n => format!("effect_{n}"),
    }
}

/// `HH:MM:SS[.mmm]` as milliseconds into the day.
fn clock(s: &str) -> Option<i64> {
    let (hms, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut it = hms.splitn(3, ':').map(str::parse::<i64>);
    let (Some(Ok(h)), Some(Ok(m)), Some(Ok(sec))) = (it.next(), it.next(), it.next()) else { return None };
    let ms = if frac.is_empty() {
        0
    } else {
        let digits: String = frac.chars().take(3).collect();
        if !digits.chars().all(|c| c.is_ascii_digit()) {
            return None;
        }
        format!("{digits:0<3}").parse::<i64>().ok()?
    };
    ((0..24).contains(&h) && (0..60).contains(&m) && (0..61).contains(&sec)).then_some(((h * 60 + m) * 60 + sec) * 1000 + ms)
}

/// `Dec 10, 2026, 10:56:04 PM` (en-US's medium date and time; the space before PM may be a
/// narrow no-break space) as milliseconds since 1970.
fn us_date(s: &str) -> Option<i64> {
    let s = s.replace(['\u{202f}', '\u{a0}'], " ");
    let mut parts = s.splitn(3, ", ");
    let (month_day, year, time) = (parts.next()?, parts.next()?, parts.next()?);
    let (mon, day) = month_day.split_once(' ')?;
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS.iter().position(|m| *m == mon)? as i64 + 1;
    let (clock_part, half) = time.trim().split_once(' ')?;
    let mut ms = clock(clock_part)?;
    let hour_ms = 3_600_000;
    match half {
        "AM" if ms >= 12 * hour_ms => ms -= 12 * hour_ms,
        "PM" if ms < 12 * hour_ms => ms += 12 * hour_ms,
        "AM" | "PM" => {}
        _ => return None,
    }
    Some(days_from_civil(year.trim().parse().ok()?, month, day.trim().parse().ok()?) * DAY_MS + ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    const API30: &str = include_str!("../testdata/dumpsys-vibrator-api30.txt");
    const API34: &str = include_str!("../testdata/dumpsys-vibrator-manager-api34.txt");
    const API36: &str = include_str!("../testdata/dumpsys-vibrator-manager-api36.txt");

    fn mark(s: &str) -> Mark {
        Mark::parse(s).expect("mark")
    }

    #[test]
    fn the_dump_follows_the_api_level() {
        assert_eq!(command(30), ["dumpsys", "vibrator"]);
        assert_eq!(command(31), ["dumpsys", "vibrator_manager"]);
        assert_eq!(command(36), ["dumpsys", "vibrator_manager"]);
    }

    #[test]
    fn api36_reads_a_50ms_one_shot_as_one_event() {
        let events = parse(API36);
        assert_eq!(events.len(), 7, "{events:#?}");
        let m = mark("2026-12-10T16:54:47.000");
        let since = m.since(&events);
        let (at, first) = since[0];
        assert_eq!(at, 132);
        assert_eq!(first.kind, Kind::OneShot);
        assert_eq!(first.duration_ms(), Some(50));
        assert_eq!(first.amplitude(), Some(1.0));
        assert_eq!(first.played_ms, Some(54));
        assert_eq!(first.status.as_deref(), Some("finished"));
        assert_eq!(first.usage.as_deref(), Some("COMMUNICATION_REQUEST"));
        assert_eq!(first.package.as_deref(), Some("com.android.shell"));
        assert_eq!(first.uid, Some(2000));
        assert_eq!(first.reason.as_deref(), Some("test"));
        let j = first.json(at);
        assert_eq!(j["kind"], "oneshot");
        assert_eq!(j["duration_ms"], 50);
        assert_eq!(j["source"], "vibrator_service");
        assert!(j.get("pattern").is_none(), "a one-shot has no pattern");
    }

    #[test]
    fn api36_reads_waveforms_predefined_effects_and_statuses() {
        let events = parse(API36);
        let wave = events.iter().find(|e| e.pattern.len() == 3).expect("the waveform");
        assert_eq!(wave.kind, Kind::Waveform);
        assert_eq!(wave.duration_ms(), Some(120));
        assert_eq!(wave.pattern[0], Step { duration_ms: 30, amplitude: Some(0.39) });
        let looped = events.iter().find(|e| e.repeat == Some(0)).expect("the repeating waveform");
        assert_eq!(looped.kind, Kind::Waveform);
        assert_eq!(looped.status.as_deref(), Some("cancelled_by_user"));
        let names: Vec<_> = events.iter().filter(|e| e.kind == Kind::Predefined).filter_map(|e| e.effect.as_deref()).collect();
        assert_eq!(names, ["click", "click", "tick"]);
        let ignored = events.iter().find(|e| e.usage.as_deref() == Some("TOUCH")).expect("the feedback");
        assert_eq!(ignored.status.as_deref(), Some("ignored_background"));
        assert_eq!(ignored.played_ms, Some(0));
    }

    #[test]
    fn a_mark_keeps_only_later_events_oldest_first() {
        let events = parse(API36);
        let since = mark("2026-12-10T16:54:48.500").since(&events);
        let times: Vec<_> = since.iter().map(|(at, e)| (*at, e.time.as_str())).collect();
        assert_eq!(
            times,
            [(275, "12-10 16:54:48.775"), (690, "12-10 16:54:49.190"), (9118, "12-10 16:54:57.618"), (10031, "12-10 16:54:58.531")]
        );
        assert!(mark("2026-12-10T17:00:00.000").since(&events).is_empty());
    }

    #[test]
    fn a_time_with_no_year_after_new_year_is_in_the_next_year() {
        let e = recent("01-01 00:00:00.250 | effect | finished | duration: 1ms | played: Step=1ms(amplitude=1.00)").expect("line");
        assert_eq!(mark("2026-12-31T23:59:59.000").at_ms(&e), 1250);
        assert_eq!(Mark::from_ms(mark("2026-12-31T23:59:59.000").ms), mark("2026-12-31T23:59:59.000"));
    }

    #[test]
    fn api34_reads_its_composed_effects_and_caller() {
        let events = parse(API34);
        assert_eq!(events.len(), 5, "{events:#?}");
        let one = &events[0];
        assert_eq!((one.kind, one.duration_ms(), one.amplitude()), (Kind::OneShot, Some(50), None));
        assert_eq!(one.status.as_deref(), Some("ignored_background"));
        assert_eq!(one.played_ms, Some(0));
        assert_eq!(one.usage.as_deref(), Some("TOUCH"));
        assert_eq!((one.package.as_deref(), one.uid, one.reason.as_deref()), (Some("com.android.shell"), Some(2000), Some("test")));
        let wave = &events[1];
        assert_eq!(wave.kind, Kind::Waveform);
        assert_eq!(wave.pattern[0], Step { duration_ms: 30, amplitude: Some(0.39) });
        assert_eq!(wave.duration_ms(), Some(120));
        assert_eq!((events[2].kind, events[2].effect.as_deref()), (Kind::Predefined, Some("click")));
        assert_eq!((events[3].kind, events[3].repeat), (Kind::Waveform, Some(0)));
        assert_eq!(events[4].effect.as_deref(), Some("tick"));
        assert_eq!(events[4].reason.as_deref(), Some("tick"));
        let since = mark("2026-12-10T16:57:44.000").since(&events);
        assert_eq!(since.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [275, 788, 1098, 2021]);
    }

    #[test]
    fn a_composition_of_primitives_is_composed() {
        let line = "createTime: 01-02 03:04:05.006, startTime: 01-02 03:04:05.007, endTime: 01-02 03:04:05.300, durationMs: 293, \
                    status: finished, effect: Mono{mEffect=Composed{segments=[Primitive{primitive=CLICK, scale=1.0, delay=0}, \
                    Primitive{primitive=THUD, scale=0.5, delay=20}], repeat=-1}}, originalEffect: null, scale: 1.00, \
                    callerInfo: CallerInfo{ attrs=VibrationAttributes: Usage=TOUCH Audio Usage= USAGE_UNKNOWN Flags=0, uid=10123, \
                    displayId=0, opPkg=com.example.app, reason=a, b}";
        let e = &parse(line)[0];
        assert_eq!((e.kind, e.effect.as_deref()), (Kind::Composed, Some("click,thud")));
        assert_eq!((e.package.as_deref(), e.uid, e.reason.as_deref()), (Some("com.example.app"), Some(10123), Some("a, b")));
        let e = &parse("01-02 03:04:05.006 | effect | finished | duration: 10ms | played: Primitive=CLICK(scale=1.00, delay=0ms)")[0];
        assert_eq!((e.kind, e.effect.as_deref()), (Kind::Composed, Some("click")));
    }

    #[test]
    fn api30_reads_every_effect_to_the_second() {
        let events = parse(API30);
        assert_eq!(events.len(), 5, "{events:#?}");
        let one = &events[0];
        assert_eq!((one.kind, one.duration_ms(), one.amplitude()), (Kind::OneShot, Some(50), None));
        assert_eq!(one.usage.as_deref(), Some("TOUCH"));
        assert_eq!(one.uid, Some(2000));
        let wave = &events[1];
        assert_eq!(wave.kind, Kind::Waveform);
        assert_eq!(wave.duration_ms(), Some(120));
        assert_eq!(wave.pattern[0], Step { duration_ms: 30, amplitude: Some(0.39) });
        assert_eq!(wave.amplitude(), Some(1.0));
        assert_eq!(wave.repeat, None);
        assert_eq!((events[2].kind, events[2].effect.as_deref()), (Kind::Predefined, Some("click")));
        assert_eq!(events[3].repeat, Some(0));
        assert_eq!(events[4].effect.as_deref(), Some("tick"));
        // 10:56:04 PM is 22:56:04; an event in the mark's own second counts, at 0.
        let since = mark("2026-12-10T22:56:04.500").since(&events);
        assert_eq!(since.len(), 5);
        assert_eq!(since[0].0, 0);
        assert_eq!(since[2].0, 500);
        assert_eq!(mark("2026-12-10T22:56:05.100").since(&events).len(), 3);
    }

    #[test]
    fn a_12_oclock_time_reads_as_noon_or_midnight() {
        assert_eq!(us_date("Jan 1, 1970, 12:00:01 AM"), Some(1000));
        assert_eq!(us_date("Jan 1, 1970, 12:00:01\u{202f}PM"), Some(12 * 3_600_000 + 1000));
        assert_eq!(us_date("1970-01-01 12:00:01"), None);
    }

    #[test]
    fn a_dump_with_no_vibrations_and_a_bad_date_are_handled() {
        assert!(parse("VibratorManagerService:\n  Recent vibrations:\n  \n").is_empty());
        assert!(parse("Can't find service: vibrator_manager\n").is_empty());
        assert!(Mark::parse("date: bad format").is_err());
        assert_eq!(mark("2026-12-10T16:54:42").ms % 1000, 0);
    }
}
