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
//!   (-1 the default). The date is in the guest's language, so its exact time is read from the
//!   service's binary dump, which lists the same vibrations in the same order ([`exact_times`]).
//!
//! From API 35 the service also collapses a run of the same vibration (one caller, one effect, close
//! together) that has left the recent list: it prints the run's first, `-> Skipping 98 aggregated
//! entries, latest:`, and its last. [`Event::collapsed_before`] carries that count.
//!
//! From API 35 the service also collapses a run of the same vibration (one caller, one effect, close
//! together) that has left the recent list: it prints the run's first, `-> Skipping 98 aggregated
//! entries, latest:`, and its last. [`Event::collapsed_before`] carries that count.
//!
//! Times are the guest's local clock. A recording starts at a [`Mark`] (the guest's `date`), and
//! each event's `at_ms` is its time since then.

use base64::Engine as _;
use serde_json::{Value, json};

use sim_core::cert::days_from_civil;

/// The `date` format a [`Mark`] is read from: the guest's local time to the millisecond, then its UTC offset.
pub const DATE_FORMAT: &str = "+%Y-%m-%dT%H:%M:%S.%3N%z";

/// The dump that holds the vibrations at API level `api`: `vibrator_manager` from API 31, the
/// older `vibrator` service before.
pub fn command(api: u32) -> [&'static str; 2] {
    if api >= 31 { ["dumpsys", "vibrator_manager"] } else { ["dumpsys", "vibrator"] }
}

/// What prints API 30's binary dump as text, for [`exact_times`].
pub const TIMES_SCRIPT: &str = "dumpsys vibrator --proto | base64";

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
    /// The same to the millisecond, from the service's binary dump ([`exact_times`]).
    Exact(i64),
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
    /// How many vibrations like this one the service dropped from its history between the event
    /// printed before it and this one, keeping only their number.
    pub collapsed_before: u64,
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
        if self.collapsed_before > 0 {
            o.insert("collapsed_before".into(), json!(self.collapsed_before));
        }
        v
    }
}

/// When a recording started: the guest's local time, read from `date` ([`DATE_FORMAT`]), and the
/// guest's UTC offset then.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mark {
    /// Milliseconds since 1970 of the guest's local time.
    pub ms: i64,
    /// The guest's offset from UTC in minutes when the mark was taken; `None` for a mark kept
    /// before the offset was recorded (its zone is taken to be unchanged).
    pub offset_min: Option<i32>,
}

impl Mark {
    /// Reads `date`'s output (`2026-12-10T16:54:42.145-0600`; the fraction and the offset are
    /// optional).
    pub fn parse(out: &str) -> Result<Mark, String> {
        let s = out.trim();
        let bad = || format!("the guest's `date` printed `{s}`, not a date and time");
        let (date, time) = s.split_once('T').ok_or_else(bad)?;
        let (time, offset_min) = match time.rfind(['+', '-']) {
            Some(i) => (&time[..i], Some(offset(&time[i..]).ok_or_else(bad)?)),
            None => (time, None),
        };
        let mut d = date.splitn(3, '-').map(str::parse::<i64>);
        let (Some(Ok(year)), Some(Ok(month)), Some(Ok(day))) = (d.next(), d.next(), d.next()) else { return Err(bad()) };
        let ms = clock(time).ok_or_else(bad)?;
        Ok(Mark { ms: days_from_civil(year, month, day) * DAY_MS + ms, offset_min })
    }

    /// Rebuilds a mark from its parts (as kept between calls).
    pub fn new(ms: i64, offset_min: Option<i32>) -> Mark {
        Mark { ms, offset_min }
    }

    /// This mark's time as the guest's clock would show it now, `now` being the guest's time and
    /// offset at the read: a zone or DST change between the two moves the wall clock the dump
    /// prints, not the instant.
    fn in_zone_of(&self, now: &Mark) -> i64 {
        match (self.offset_min, now.offset_min) {
            (Some(then), Some(now)) => self.ms + i64::from(now - then) * 60_000,
            _ => self.ms,
        }
    }

    /// Milliseconds from the mark to `e`, `now` being the guest's clock at the read: negative when
    /// it came before. A time with no year takes the latest year that doesn't put it after `now`
    /// (a dump never holds the future), so a December event read in January is last year's.
    pub fn at_ms(&self, e: &Event, now: &Mark) -> i64 {
        self.resolve(e, now) - self.in_zone_of(now)
    }

    fn resolve(&self, e: &Event, now: &Mark) -> i64 {
        match e.stamp {
            Stamp::Full(ms) | Stamp::Exact(ms) => ms,
            Stamp::NoYear(month, day, ms) => {
                let year = sim_core::cert::civil(now.ms.div_euclid(DAY_MS)).0;
                let at = |year: i64| days_from_civil(year, i64::from(month), i64::from(day)) * DAY_MS + ms;
                if at(year) > now.ms { at(year - 1) } else { at(year) }
            }
        }
    }

    /// The events since the mark (at or after it, and not after `now`), oldest first, each with
    /// its `at_ms`. An API 30 time read from the text is to the second, so one in the mark's own
    /// second counts.
    pub fn since<'a>(&self, events: &'a [Event], now: &Mark) -> Vec<(i64, &'a Event)> {
        let mut out: Vec<(i64, &Event)> = events
            .iter()
            .filter_map(|e| {
                if self.resolve(e, now) > now.ms {
                    return None;
                }
                let at = self.at_ms(e, now);
                let slack = if matches!(e.stamp, Stamp::Full(_)) { 999 } else { 0 };
                (at + slack >= 0).then_some((at.max(0), e))
            })
            .collect();
        out.sort_by_key(|(at, _)| *at);
        out
    }
}

/// `+0530`, `-0600` or `+05:30` as minutes east of UTC.
fn offset(s: &str) -> Option<i32> {
    let sign = match s.as_bytes().first()? {
        b'+' => 1,
        b'-' => -1,
        _ => return None,
    };
    let digits: String = s[1..].chars().filter(|c| *c != ':').collect();
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m): (i32, i32) = (digits[..2].parse().ok()?, digits[2..].parse().ok()?);
    (h < 24 && m < 60).then_some(sign * (h * 60 + m))
}

const DAY_MS: i64 = 86_400_000;

/// What a dump held: the vibrations read, and the lines in its history that looked like
/// vibrations (or sat under a vibrations header) and could not be read.
#[derive(Debug, Default, PartialEq)]
pub struct Parsed {
    pub events: Vec<Event>,
    /// How many history lines were not understood: a format this reader doesn't know.
    pub unparsed: usize,
    /// The first few of them, as printed (cut to 200 characters).
    pub unparsed_lines: Vec<String>,
}

/// How many unread lines [`Parsed::unparsed_lines`] keeps.
const KEEP_UNPARSED: usize = 3;

/// Every vibration in a dump of either service, in the order printed. A line it can't read is
/// skipped (see [`parse_dump`] for counting them).
pub fn parse(out: &str) -> Vec<Event> {
    parse_dump(out).events
}

/// The start times in API 30's binary dump (`VibratorServiceDumpProto`, as [`TIMES_SCRIPT`] prints
/// it), in milliseconds since 1970 UTC and in the order the text lists its vibrations. `None` for
/// anything else.
pub fn exact_times(base64: &str) -> Option<Vec<i64>> {
    let packed: String = base64.split_whitespace().collect();
    let bytes = base64::engine::general_purpose::STANDARD.decode(packed).ok()?;
    let mut lists: [Vec<i64>; 5] = Default::default();
    for (field, value) in fields(&bytes)? {
        // previous_ring_vibrations (9), notification (10), alarm (11), the others (12), external (13).
        if let (9..=13, Wire::Bytes(vibration)) = (field, value) {
            let start = fields(vibration)?.into_iter().find_map(|f| match f {
                (1, Wire::Varint(ms)) => i64::try_from(ms).ok(),
                _ => None,
            })?;
            lists[field as usize - 9].push(start);
        }
    }
    Some(lists.concat())
}

/// A protobuf field's value.
enum Wire<'a> {
    Varint(u64),
    Bytes(&'a [u8]),
    Fixed,
}

/// The fields of a protobuf message, in order; `None` when it is cut short or malformed.
fn fields(mut b: &[u8]) -> Option<Vec<(u64, Wire<'_>)>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        let tag = varint(&mut b)?;
        let value = match tag & 7 {
            0 => Wire::Varint(varint(&mut b)?),
            2 => {
                let len = usize::try_from(varint(&mut b)?).ok()?;
                let (value, rest) = b.split_at_checked(len)?;
                b = rest;
                Wire::Bytes(value)
            }
            1 | 5 => {
                b = b.get(if tag & 7 == 1 { 8 } else { 4 }..)?;
                Wire::Fixed
            }
            _ => return None,
        };
        out.push((tag >> 3, value));
    }
    Some(out)
}

fn varint(b: &mut &[u8]) -> Option<u64> {
    let mut v = 0;
    for shift in (0..64).step_by(7) {
        let (byte, rest) = b.split_first()?;
        *b = rest;
        v |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(v);
        }
    }
    None
}

/// [`parse_dump`] of API 30's text with the [`exact_times`] of the same history: each vibration
/// takes its time from there, so it doesn't matter in which language the text prints its dates.
/// `now` gives the guest's UTC offset. `None` when the two aren't the same history (one vibrated in
/// between), as far as their counts and each time's seconds tell.
pub fn parse_timed(out: &str, times: &[i64], now: &Mark) -> Option<Parsed> {
    let offset_ms = i64::from(now.offset_min?) * 60_000;
    let mut at = times.iter();
    let mut parsed = Parsed::default();
    for line in out.lines() {
        let Some(rest) = line.trim().strip_prefix("startTime: ") else { continue };
        let (time, after) = rest.split_once(", effect: ")?;
        let ms = at.next()? + offset_ms;
        let seconds = ms.div_euclid(1000).rem_euclid(60);
        let mut numbers = time.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse::<i64>().ok()).peekable();
        // A language with digits of its own (Arabic) has none to compare.
        if numbers.peek().is_some() && !numbers.any(|n| n == seconds) {
            return None;
        }
        parsed.events.push(legacy_fields(blank(time, Stamp::Exact(ms)), after));
    }
    at.next().is_none().then_some(parsed)
}

/// Like [`parse`], and counts the history lines it could not read: a line that starts like a
/// record (`startTime: `, `createTime: `, `MM-dd HH:mm:ss`), or any other line under a
/// `... vibrations:` header, that no format reads. An empty history has none.
pub fn parse_dump(out: &str) -> Parsed {
    let mut parsed = Parsed::default();
    // The indent of the `... vibrations:` header whose lines we are under.
    let mut section: Option<usize> = None;
    // The count of a `-> Skipping` line, for the event printed after it.
    let mut collapsed = 0;
    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        let indent = raw.len() - raw.trim_start().len();
        if section.is_some_and(|h| indent <= h) {
            section = None;
        }
        if let Some(n) = skipped(line) {
            collapsed = n;
            continue;
        }
        let event = if let Some(rest) = line.strip_prefix("startTime: ") {
            legacy(rest)
        } else if let Some(rest) = line.strip_prefix("createTime: ") {
            previous(rest)
        } else {
            recent(line)
        };
        let collapsed_before = std::mem::take(&mut collapsed);
        if let Some(mut e) = event {
            e.collapsed_before = collapsed_before;
            parsed.events.push(e);
            continue;
        }
        if line.ends_with(':') {
            let header = line.to_ascii_lowercase();
            if header.ends_with(" vibrations:") || header.contains(" vibrations for ") {
                section = Some(indent);
            }
            continue;
        }
        if section.is_some() || looks_like_record(line) {
            parsed.unparsed += 1;
            if parsed.unparsed_lines.len() < KEEP_UNPARSED {
                parsed.unparsed_lines.push(line.chars().take(200).collect());
            }
        }
    }
    parsed
}

/// The count in `-> Skipping 98 aggregated entries, latest:`.
fn skipped(line: &str) -> Option<u64> {
    line.strip_prefix("-> Skipping ")?.split_once(" aggregated entries")?.0.parse().ok()
}

/// A line that starts the way a vibration record does in some format.
fn looks_like_record(line: &str) -> bool {
    line.starts_with("startTime: ") || line.starts_with("createTime: ") || {
        // `MM-dd HH:mm:ss`
        let b = line.as_bytes();
        b.len() >= 14
            && [0, 1, 3, 4, 6, 7, 9, 10, 12, 13].iter().all(|i| b[*i].is_ascii_digit())
            && b[2] == b'-'
            && b[5] == b' '
            && b[8] == b':'
    }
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
        collapsed_before: 0,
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
    let Some((time, after)) = rest.split_once(", effect: ") else { return startup(rest) };
    let Some(date) = us_date(time) else { return startup(rest) };
    Some(legacy_fields(blank(time, Stamp::Full(date)), after))
}

/// `e` with what an API 30 line says after `, effect: `.
fn legacy_fields(mut e: Event, after: &str) -> Event {
    let (effect, rest) = match after.find("}, ") {
        Some(i) => (&after[..=i], &after[i + 3..]),
        None => (after, ""),
    };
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
    e
}

/// An API 31-32 line after `startTime: `: `MM-dd HH:mm:ss.SSS, endTime: ..., status: ..., effect:
/// OneShot{...}, attrs: ..., uid: ..., opPkg: ..., reason: ...`. From the Android 12 source
/// (`VibratorManagerService`'s `DebugInfo`), not a captured device: no fixture has it.
fn startup(rest: &str) -> Option<Event> {
    let (time, rest) = rest.split_once(", ")?;
    let mut e = blank(time, no_year(time)?);
    for field in split_top(rest) {
        if let Some(v) = field.strip_prefix("status: ") {
            e.status = Some(v.trim().to_owned());
        } else if let Some(v) = field.strip_prefix("effect: ") {
            legacy_effect(&mut e, v.trim());
        } else if let Some(v) = field.split_once("Usage=").map(|(_, v)| v) {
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
    /// An API 30 guest in French: its text dump, then [`TIMES_SCRIPT`]'s output and its `date`.
    const API30_FR: &str = include_str!("../testdata/dumpsys-vibrator-api30-fr.txt");
    const API34: &str = include_str!("../testdata/dumpsys-vibrator-manager-api34.txt");
    const API36: &str = include_str!("../testdata/dumpsys-vibrator-manager-api36.txt");
    /// 25 vibrations of 25 ms, then 22 of 10 ms, on an API 35 emulator (cut to those).
    const API35: &str = include_str!("../testdata/dumpsys-vibrator-manager-api35.txt");

    #[test]
    fn api35_a_collapsed_run_keeps_its_count_on_the_event_that_ends_it() {
        let parsed = parse_dump(API35);
        assert_eq!(parsed.unparsed, 0, "{:?}", parsed.unparsed_lines);
        let run: Vec<&Event> = parsed.events.iter().filter(|e| e.reason.as_deref() == Some("e")).collect();
        assert_eq!(run.iter().map(|e| e.collapsed_before).collect::<Vec<_>>(), [0, 23], "25 were sent");
        assert_eq!(run[1].json(0)["collapsed_before"], 23);
        assert!(run[0].json(0).get("collapsed_before").is_none(), "only where there is one");
        assert!(parsed.events.iter().filter(|e| e.reason.as_deref() != Some("e")).all(|e| e.collapsed_before == 0));
    }

    #[test]
    fn a_count_with_no_event_after_it_is_not_given_to_a_later_one() {
        let row = "12-25 07:27:16.310 | effect | finished | usage: TOUCH | com.example.app (uid=1, deviceId=0) | played: Step=1ms(amplitude=1.00)";
        let dump = format!("-> Skipping 7 aggregated entries, latest:\nTOUCH:\n{row}\n");
        assert_eq!(parse(&dump)[0].collapsed_before, 0);
        assert_eq!(skipped("-> Skipping many aggregated entries, latest:"), None);
    }

    fn mark(s: &str) -> Mark {
        Mark::parse(s).expect("mark")
    }

    /// A read a minute after the dumps' last event.
    const LATER: &str = "2026-12-10T23:59:00.000";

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
        let since = m.since(&events, &mark(LATER));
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
        let since = mark("2026-12-10T16:54:48.500").since(&events, &mark(LATER));
        let times: Vec<_> = since.iter().map(|(at, e)| (*at, e.time.as_str())).collect();
        assert_eq!(
            times,
            [(275, "12-10 16:54:48.775"), (690, "12-10 16:54:49.190"), (9118, "12-10 16:54:57.618"), (10031, "12-10 16:54:58.531")]
        );
        assert!(mark("2026-12-10T17:00:00.000").since(&events, &mark(LATER)).is_empty());
    }

    #[test]
    fn a_time_with_no_year_after_new_year_is_in_the_next_year() {
        let e = recent("01-01 00:00:00.250 | effect | finished | duration: 1ms | played: Step=1ms(amplitude=1.00)").expect("line");
        let (m, now) = (mark("2026-12-31T23:59:59.000"), mark("2027-01-01T00:00:10.000"));
        assert_eq!(m.at_ms(&e, &now), 1250);
        assert_eq!(Mark::new(m.ms, None), Mark { ms: m.ms, offset_min: None });
    }

    fn line(time: &str) -> Event {
        recent(&format!("{time} | effect | finished | duration: 1ms | played: Step=1ms(amplitude=1.00)")).expect("line")
    }

    #[test]
    fn history_from_before_the_mark_is_never_new_across_a_new_year() {
        let events = [
            line("12-31 23:59:55.000"), // after the mark, last year
            line("12-30 10:00:00.000"), // before the mark
            line("06-01 08:00:00.000"), // a snapshot's old history
            line("01-01 00:00:05.000"), // after the mark, this year
            line("01-05 09:00:00.000"), // after `now`: only new if the year were wrong
        ];
        let (m, now) = (mark("2026-12-31T23:59:50.000"), mark("2027-01-01T00:00:10.000"));
        let since: Vec<_> = m.since(&events, &now).iter().map(|(at, e)| (*at, e.time.clone())).collect();
        assert_eq!(since, [(5000, "12-31 23:59:55.000".to_owned()), (15000, "01-01 00:00:05.000".to_owned())]);
        // The guest's clock a snapshot-resume jumped on: May's history is before the mark.
        let (m, now) = (mark("2026-12-10T10:00:00.000"), mark("2026-12-10T10:05:00.000"));
        assert!(m.since(&[line("05-02 12:00:00.000")], &now).is_empty());
    }

    #[test]
    fn a_zone_change_after_the_mark_moves_the_mark_with_it() {
        let m = mark("2026-12-10T16:00:00.000-0600");
        assert_eq!(m.offset_min, Some(-360));
        assert_eq!(mark("2026-12-10T16:00:00.000+05:30").offset_min, Some(330));
        assert_eq!(mark("2026-12-10T16:00:00.000").offset_min, None);
        assert!(Mark::parse("2026-12-10T16:00:00.000-06").is_err());
        // Two minutes later the zone became UTC (+6 h on the wall clock): the dump prints UTC,
        // so an event at 22:01:00 UTC is 1 minute after the mark, and one at 16:01 is not new.
        let now = mark("2026-12-10T22:02:00.000+0000");
        let events = [line("12-10 22:01:00.000"), line("12-10 16:01:00.000")];
        let since = m.since(&events, &now);
        assert_eq!(since.iter().map(|(at, _)| *at).collect::<Vec<_>>(), [60_000]);
        // The same zone: nothing moves, and an unrecorded offset is taken as unchanged.
        let same = mark("2026-12-10T16:02:00.000-0600");
        assert_eq!(m.at_ms(&line("12-10 16:01:00.000"), &same), 60_000);
        assert_eq!(Mark::new(m.ms, None).at_ms(&line("12-10 16:01:00.000"), &now), 60_000);
    }

    #[test]
    fn an_api31_line_reads_and_an_unknown_format_is_counted() {
        let api31 = "  Previous vibrations:\n    startTime: 12-10 16:57:43.862, endTime: 12-10 16:57:43.912, status: FINISHED, \
                     effect: OneShot{mDuration=50, mAmplitude=-1}, originalEffect: null, attrs: VibrationAttributes: Usage=TOUCH Flags=0, \
                     uid: 10123, opPkg: com.example.app, reason: tap\n";
        let parsed = parse_dump(api31);
        assert_eq!((parsed.events.len(), parsed.unparsed), (1, 0), "{parsed:#?}");
        let e = &parsed.events[0];
        assert_eq!((e.kind, e.duration_ms(), e.package.as_deref(), e.uid), (Kind::OneShot, Some(50), Some("com.example.app"), Some(10123)));
        assert_eq!((e.status.as_deref(), e.usage.as_deref(), e.reason.as_deref()), (Some("FINISHED"), Some("TOUCH"), Some("tap")));
        // A format nothing here reads: counted, with its first lines kept; the good ones stay.
        let odd = format!("  Recent vibrations:\n    vib#1 at 16:57 by app\n    vib#2 at 16:58 by app\n{api31}");
        let parsed = parse_dump(&odd);
        assert_eq!((parsed.events.len(), parsed.unparsed), (1, 2));
        assert_eq!(parsed.unparsed_lines, ["vib#1 at 16:57 by app", "vib#2 at 16:58 by app"]);
        let torn = parse_dump("  Previous vibrations:\n    startTime: tomorrow, whatever\n");
        assert_eq!((torn.events.len(), torn.unparsed), (0, 1));
    }

    #[test]
    fn the_captured_dumps_leave_nothing_unparsed() {
        for dump in [API30, API34, API36] {
            let p = parse_dump(dump);
            assert_eq!(p.unparsed, 0, "{:?}", p.unparsed_lines);
        }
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
        let since = mark("2026-12-10T16:57:44.000").since(&events, &mark(LATER));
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

    fn french() -> (&'static str, Vec<i64>, Mark) {
        let (text, rest) = API30_FR.split_once("--proto\n").expect("the binary dump");
        let (proto, date) = rest.trim_end().rsplit_once('\n').expect("the date");
        (text, exact_times(proto).expect("times"), Mark::parse(date).expect("mark"))
    }

    #[test]
    fn api30_in_another_language_takes_its_times_from_the_binary_dump() {
        let (text, times, now) = french();
        assert!(parse_dump(text).events.is_empty(), "the text alone can't be read");
        let p = parse_timed(text, &times, &now).expect("the same history");
        let read: Vec<_> = p.events.iter().map(|e| (e.time.as_str(), e.kind, e.package.as_deref())).collect();
        assert_eq!(
            read,
            [
                ("25 déc. 2026 09 h 27 min 17 s", Kind::Waveform, Some("com.google.android.googlequicksearchbox")),
                ("25 déc. 2026 09 h 27 min 23 s", Kind::Waveform, Some("com.google.android.googlequicksearchbox")),
                ("25 déc. 2026 09 h 27 min 55 s", Kind::OneShot, Some("simee-x")),
            ]
        );
        // To the millisecond: a mark half a second into the first one's second leaves it out.
        let mark = |t: &str| Mark::parse(&format!("2026-12-25T{t}-0600")).expect("mark");
        assert_eq!(mark("09:27:17.000").since(&p.events, &now)[0].0, times[0] % 1000);
        assert_eq!(mark("09:27:17.999").since(&p.events, &now).len(), 2);
    }

    #[test]
    fn a_history_that_moved_between_the_two_dumps_is_refused() {
        let (text, times, now) = french();
        assert!(parse_timed(text, &times[1..], &now).is_none(), "one fewer");
        assert!(parse_timed(text, &[&times[..], &[0]].concat(), &now).is_none(), "one more");
        let moved: Vec<i64> = times.iter().map(|t| t + 5000).collect();
        assert!(parse_timed(text, &moved, &now).is_none(), "other seconds");
        assert!(parse_timed("", &[], &now).is_some_and(|p| p.events.is_empty()), "an empty history");
        for bad in ["not base64!", "Yg==", "YgcI4A=="] {
            assert_eq!(exact_times(bad), None, "{bad}");
        }
        assert_eq!(exact_times(""), Some(vec![]));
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
        let since = mark("2026-12-10T22:56:04.500").since(&events, &mark(LATER));
        assert_eq!(since.len(), 5);
        assert_eq!(since[0].0, 0);
        assert_eq!(since[2].0, 500);
        assert_eq!(mark("2026-12-10T22:56:05.100").since(&events, &mark(LATER)).len(), 3);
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
