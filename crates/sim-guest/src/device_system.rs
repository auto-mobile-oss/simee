//! Android's device-wide state that lives in the settings provider (#2446): do not disturb,
//! the three animation scales, screen brightness and the screen-off timeout, and the guest's
//! wall clock. This is the pure part: the parameters checked, the settings each one writes (put
//! through `settings_provider`'s requests), the reading of the commands' output, and the
//! guest-clock commands.
//!
//! - Do not disturb is `cmd notification set_dnd <on|priority|alarms|none|off>` (`on` is `none`; API 30+); the filter in
//!   force is read from `settings get global zen_mode` (0 off, 1 priority, 2 none, 3 alarms).
//! - The animation scales are the global keys `window_animation_scale`,
//!   `transition_animation_scale` and `animator_duration_scale`, one value for all three.
//! - Brightness is `system screen_brightness` (0-255) with `screen_brightness_mode` 0 (manual),
//!   or the level doesn't apply while the automatic mode is on.
//! - The screen timeout is `system screen_off_timeout` in milliseconds.
//! - The clock is `date +%s` and the zone property; it's set by `cmd alarm set-time <ms>`
//!   (shell uid is enough), or by `date -u MMDDhhmmYYYY.ss` where a root shell has it.

use serde_json::Value;

use crate::settings_provider::{Namespace, Request};

/// The animation scales' keys, in the global table.
pub const ANIMATION_KEYS: [&str; 3] = ["window_animation_scale", "transition_animation_scale", "animator_duration_scale"];
/// The brightness level and its mode, in the system table.
pub const BRIGHTNESS_KEY: &str = "screen_brightness";
pub const BRIGHTNESS_MODE_KEY: &str = "screen_brightness_mode";
/// The screen-off timeout in milliseconds, in the system table.
pub const TIMEOUT_KEY: &str = "screen_off_timeout";
/// The interruption filter's number, in the global table.
pub const ZEN_KEY: &str = "zen_mode";
/// The largest animation scale taken, and the brightness's.
pub const MAX_ANIMATION_SCALE: f64 = 10.0;
pub const MAX_BRIGHTNESS: u32 = 255;
/// The largest screen timeout: what the setting's `int` holds (about 24.8 days).
pub const MAX_TIMEOUT_MS: u64 = 2_147_483_647;

/// An interruption filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dnd {
    /// Everything comes through: do not disturb is off.
    Off,
    /// Only the priority interruptions the user allowed.
    Priority,
    /// Only alarms.
    Alarms,
    /// Nothing, alarms included (total silence).
    None,
}

impl Dnd {
    pub const CHOICES: &'static str = "off|priority|alarms|none";

    /// `dnd` as given: a name, `on` or true (total silence, `none`: what `cmd notification set_dnd on` means) or false (off).
    pub fn parse(v: &Value) -> Result<Dnd, String> {
        let bad = || format!("dnd must be one of {} (or true/false), not {v}", Self::CHOICES);
        match v {
            Value::Bool(true) => Ok(Dnd::None),
            Value::Bool(false) => Ok(Dnd::Off),
            Value::String(s) => match s.as_str() {
                "off" | "all" => Ok(Dnd::Off),
                "priority" => Ok(Dnd::Priority),
                "on" | "none" => Ok(Dnd::None),
                "alarms" => Ok(Dnd::Alarms),
                _ => Err(bad()),
            },
            _ => Err(bad()),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Dnd::Off => "off",
            Dnd::Priority => "priority",
            Dnd::Alarms => "alarms",
            Dnd::None => "none",
        }
    }

    /// The command that sets it.
    pub fn command(self) -> Vec<String> {
        ["cmd", "notification", "set_dnd", self.name()].map(str::to_owned).to_vec()
    }

    /// The filter a `zen_mode` value names.
    pub fn from_zen(zen: &str) -> Option<Dnd> {
        match zen.trim() {
            "0" => Some(Dnd::Off),
            "1" => Some(Dnd::Priority),
            "2" => Some(Dnd::None),
            "3" => Some(Dnd::Alarms),
            _ => None,
        }
    }
}

/// What a `system` call asks: each field is changed only when given; with none given it reads.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemRequest {
    pub dnd: Option<Dnd>,
    pub animation_scale: Option<f64>,
    pub brightness: Option<u32>,
    pub screen_timeout_ms: Option<u64>,
}

impl SystemRequest {
    /// The fields of `p`, each checked against its range. A null is not given.
    pub fn parse(p: &Value) -> Result<SystemRequest, String> {
        let given = |k: &str| p.get(k).filter(|v| !v.is_null());
        let animation_scale = match given("animation_scale") {
            None => None,
            Some(v) => {
                let n = v.as_f64().ok_or_else(|| format!("animation_scale must be a number from 0 to {MAX_ANIMATION_SCALE}, not {v}"))?;
                if !(0.0..=MAX_ANIMATION_SCALE).contains(&n) {
                    return Err(format!("animation_scale must be from 0 (off) to {MAX_ANIMATION_SCALE}, not {n}"));
                }
                Some(n)
            }
        };
        Ok(SystemRequest {
            dnd: given("dnd").map(Dnd::parse).transpose()?,
            animation_scale,
            brightness: given("brightness").map(|v| whole(v, "brightness", 0, u64::from(MAX_BRIGHTNESS))).transpose()?.map(|n| n as u32),
            screen_timeout_ms: given("screen_timeout_ms").map(|v| whole(v, "screen_timeout_ms", 1, MAX_TIMEOUT_MS)).transpose()?,
        })
    }

    /// Whether nothing was asked to change.
    pub fn reads_only(&self) -> bool {
        *self == SystemRequest::default()
    }

    /// The settings puts the request makes, in order: table, key, value.
    pub fn puts(&self) -> Vec<(Namespace, &'static str, String)> {
        let mut puts = Vec::new();
        if let Some(scale) = self.animation_scale {
            puts.extend(ANIMATION_KEYS.iter().map(|k| (Namespace::Global, *k, scale_text(scale))));
        }
        if let Some(level) = self.brightness {
            // Manual first: with the automatic mode on, the level isn't what the screen shows.
            puts.push((Namespace::System, BRIGHTNESS_MODE_KEY, "0".to_owned()));
            puts.push((Namespace::System, BRIGHTNESS_KEY, level.to_string()));
        }
        if let Some(ms) = self.screen_timeout_ms {
            puts.push((Namespace::System, TIMEOUT_KEY, ms.to_string()));
        }
        puts
    }

    /// One put as the provider's request.
    pub fn put_request(ns: Namespace, key: &str, value: &str) -> Result<Request, String> {
        Request::parse("put", ns.as_str(), Some(key), Some(&Value::String(value.to_owned())), None)
    }
}

/// A whole number in `lo..=hi`.
fn whole(v: &Value, name: &str, lo: u64, hi: u64) -> Result<u64, String> {
    let n = v.as_u64().ok_or_else(|| format!("{name} must be a whole number from {lo} to {hi}, not {v}"))?;
    if (lo..=hi).contains(&n) { Ok(n) } else { Err(format!("{name} must be from {lo} to {hi}, not {n}")) }
}

/// A scale as the setting holds it: a decimal point always (`1.0`, `0.5`).
pub fn scale_text(scale: f64) -> String {
    let s = scale.to_string();
    if s.contains('.') { s } else { format!("{s}.0") }
}

/// The number a settings value holds, if it is one.
pub fn parse_scale(v: &str) -> Option<f64> {
    v.trim().parse::<f64>().ok().filter(|n| n.is_finite())
}

// ---- the clock ----

/// What a `clock` call asks.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ClockRequest {
    Read,
    /// Set the wall clock to this Unix time, in milliseconds.
    Set {
        epoch_ms: i64,
    },
    /// Move the wall clock by this many milliseconds from what the guest reads now.
    Offset {
        ms: i64,
    },
    /// Back to the host's time.
    Host,
}

impl ClockRequest {
    /// One of `time_s` (Unix seconds, fractions allowed), `offset_s` (signed seconds) and `host: true`.
    pub fn parse(p: &Value) -> Result<ClockRequest, String> {
        let given = |k: &str| p.get(k).filter(|v| !v.is_null());
        let secs = |k: &str, v: &Value| -> Result<i64, String> {
            let n = v.as_f64().filter(|n| n.is_finite()).ok_or_else(|| format!("{k} must be a number of seconds, not {v}"))?;
            let ms = (n * 1000.0).round();
            if ms.abs() > 4.0e15 {
                return Err(format!("{k} is out of range: {n}"));
            }
            Ok(ms as i64)
        };
        let host = given("host").map(|v| v.as_bool().ok_or_else(|| format!("host must be true or false, not {v}"))).transpose()?;
        if host == Some(true) {
            let alone = given("time_s").is_none() && given("offset_s").is_none();
            return if alone { Ok(ClockRequest::Host) } else { Err("pass host: true alone, not with time_s or offset_s".to_owned()) };
        }
        match (given("time_s"), given("offset_s")) {
            (Some(_), Some(_)) => Err("pass time_s or offset_s, not both".to_owned()),
            (Some(v), None) => {
                let epoch_ms = secs("time_s", v)?;
                if epoch_ms < 0 {
                    return Err(format!("time_s must be Unix seconds from 0, not {v}"));
                }
                Ok(ClockRequest::Set { epoch_ms })
            }
            (None, Some(v)) => Ok(ClockRequest::Offset { ms: secs("offset_s", v)? }),
            (None, None) => Ok(ClockRequest::Read),
        }
    }
}

/// `date +%s`: the guest's Unix seconds.
pub fn read_args() -> Vec<String> {
    ["date", "+%s"].map(str::to_owned).to_vec()
}

/// `date +%z`: the guest's UTC offset as `+hhmm`.
pub fn offset_args() -> Vec<String> {
    ["date", "+%z"].map(str::to_owned).to_vec()
}

/// `cmd alarm set-time <ms>`: the AlarmManager's own way, which the shell user may use.
pub fn set_time_args(epoch_ms: i64) -> Vec<String> {
    ["cmd", "alarm", "set-time"].iter().map(|s| (*s).to_owned()).chain([epoch_ms.to_string()]).collect()
}

/// `date -u MMDDhhmmYYYY.ss`: toybox's set form, for a guest whose `cmd alarm` has no `set-time`
/// and a shell that is root.
pub fn date_set_args(epoch_s: i64) -> Vec<String> {
    let (y, mo, d, h, mi, s) = civil(epoch_s);
    vec!["date".to_owned(), "-u".to_owned(), format!("{mo:02}{d:02}{h:02}{mi:02}{y:04}.{s:02}")]
}

/// Year, month, day, hour, minute, second (UTC) of a Unix time.
fn civil(t: i64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, rem) = (t.div_euclid(86_400), t.rem_euclid(86_400));
    // Howard Hinnant's days-to-civil.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32)
}

/// What `date +%s` printed.
pub fn parse_epoch(out: &str) -> Option<i64> {
    out.lines().map(str::trim).find(|l| !l.is_empty()).and_then(|l| l.parse::<i64>().ok()).filter(|t| *t >= 0)
}

/// What `date +%z` printed (`+0530`), as seconds east of UTC.
pub fn parse_utc_offset(out: &str) -> Option<i64> {
    let s = out.trim();
    let (sign, digits) = match s.as_bytes().first()? {
        b'+' => (1, &s[1..]),
        b'-' => (-1, &s[1..]),
        _ => return None,
    };
    if digits.len() != 4 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let (h, m) = (digits[..2].parse::<i64>().ok()?, digits[2..].parse::<i64>().ok()?);
    (m < 60).then_some(sign * (h * 3600 + m * 60))
}

/// A UTC offset as `+hh:mm`.
pub fn offset_text(secs: i64) -> String {
    let (sign, a) = if secs < 0 { ('-', -secs) } else { ('+', secs) };
    format!("{sign}{:02}:{:02}", a / 3600, a % 3600 / 60)
}

/// How far a read-back clock may differ from the time asked for: the commands' own latency.
pub const READ_BACK_TOLERANCE_S: i64 = 10;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dnd_names_booleans_and_zen_modes() {
        for (v, want) in [
            (json!("off"), Dnd::Off),
            (json!("all"), Dnd::Off),
            (json!("on"), Dnd::None),
            (json!("priority"), Dnd::Priority),
            (json!("alarms"), Dnd::Alarms),
            (json!("none"), Dnd::None),
            (json!(true), Dnd::None),
            (json!(false), Dnd::Off),
        ] {
            assert_eq!(Dnd::parse(&v), Ok(want), "{v}");
        }
        assert!(Dnd::parse(&json!("quiet")).expect_err("name").contains("off|priority|alarms|none"));
        assert!(Dnd::parse(&json!(1)).is_err());
        assert_eq!(Dnd::Alarms.command(), ["cmd", "notification", "set_dnd", "alarms"]);
        let zen: Vec<_> = ["0", "1\n", "2", "3", "4", ""].iter().map(|z| Dnd::from_zen(z)).collect();
        assert_eq!(zen, [Some(Dnd::Off), Some(Dnd::Priority), Some(Dnd::None), Some(Dnd::Alarms), None, None]);
    }

    #[test]
    fn a_system_request_checks_ranges_and_lists_its_puts_in_order() {
        let r = SystemRequest::parse(
            &json!({"device": "x", "animation_scale": 0.5, "brightness": 128, "screen_timeout_ms": 600000, "dnd": null}),
        )
        .expect("ok");
        assert_eq!(r.dnd, None);
        let puts: Vec<_> = r.puts().iter().map(|(ns, k, v)| format!("{}/{k}={v}", ns.as_str())).collect();
        assert_eq!(
            puts,
            [
                "global/window_animation_scale=0.5",
                "global/transition_animation_scale=0.5",
                "global/animator_duration_scale=0.5",
                "system/screen_brightness_mode=0",
                "system/screen_brightness=128",
                "system/screen_off_timeout=600000",
            ]
        );
        assert!(SystemRequest::parse(&json!({})).expect("empty").reads_only());
        assert!(!SystemRequest::parse(&json!({"dnd": "off"})).expect("dnd").reads_only());
        for (p, want) in [
            (json!({"animation_scale": 11}), "from 0 (off) to 10"),
            (json!({"animation_scale": -1}), "from 0 (off) to 10"),
            (json!({"animation_scale": "fast"}), "must be a number"),
            (json!({"brightness": 256}), "from 0 to 255"),
            (json!({"brightness": 1.5}), "whole number"),
            (json!({"screen_timeout_ms": 0}), "from 1 to 2147483647"),
            (json!({"screen_timeout_ms": 2147483648u64}), "from 1 to 2147483647"),
            (json!({"dnd": "later"}), "dnd must be one of"),
        ] {
            let e = SystemRequest::parse(&p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
        assert_eq!(SystemRequest::parse(&json!({"brightness": 0})).expect("0").brightness, Some(0), "0 is a level");
        assert_eq!(SystemRequest::parse(&json!({"animation_scale": 0})).expect("0").animation_scale, Some(0.0), "0 turns animations off");
    }

    #[test]
    fn scales_are_written_with_a_decimal_point_and_read_as_numbers() {
        assert_eq!([0.0, 1.0, 0.5, 1.25, 10.0].map(scale_text), ["0.0", "1.0", "0.5", "1.25", "10.0"]);
        assert_eq!((parse_scale("1.5\n"), parse_scale("null"), parse_scale("")), (Some(1.5), None, None));
        let put = SystemRequest::put_request(Namespace::Global, "window_animation_scale", "0.5").expect("put");
        assert_eq!(put.args(), ["put", "global", "window_animation_scale", "0.5"]);
    }

    #[test]
    fn a_clock_request_is_a_read_a_time_or_an_offset() {
        assert_eq!(ClockRequest::parse(&json!({"device": "x"})), Ok(ClockRequest::Read));
        assert_eq!(ClockRequest::parse(&json!({"time_s": 1_800_000_000})), Ok(ClockRequest::Set { epoch_ms: 1_800_000_000_000 }));
        assert_eq!(ClockRequest::parse(&json!({"time_s": 1.5})), Ok(ClockRequest::Set { epoch_ms: 1500 }));
        assert_eq!(ClockRequest::parse(&json!({"offset_s": -3600})), Ok(ClockRequest::Offset { ms: -3_600_000 }));
        assert_eq!(ClockRequest::parse(&json!({"offset_s": null, "time_s": null})), Ok(ClockRequest::Read));
        assert_eq!(ClockRequest::parse(&json!({"host": true})), Ok(ClockRequest::Host));
        assert_eq!(ClockRequest::parse(&json!({"host": false})), Ok(ClockRequest::Read));
        for (p, want) in [
            (json!({"host": true, "offset_s": 1}), "alone"),
            (json!({"host": "yes"}), "true or false"),
            (json!({"time_s": 1, "offset_s": 1}), "not both"),
            (json!({"time_s": -5}), "from 0"),
            (json!({"time_s": "noon"}), "number of seconds"),
            (json!({"offset_s": 1e300}), "out of range"),
        ] {
            let e = ClockRequest::parse(&p).expect_err("refused");
            assert!(e.contains(want), "{p}: {e}");
        }
    }

    #[test]
    fn the_clock_commands_and_their_output() {
        assert_eq!(set_time_args(1_800_000_000_123), ["cmd", "alarm", "set-time", "1800000000123"]);
        // 2027-01-15 08:00:00 UTC, the epoch, and a leap day.
        assert_eq!(date_set_args(1_800_000_000), ["date", "-u", "011508002027.00"]);
        assert_eq!(date_set_args(0), ["date", "-u", "010100001970.00"]);
        assert_eq!(date_set_args(1_709_210_096), ["date", "-u", "022912342024.56"]);
        assert_eq!(
            (parse_epoch("1800000000\n"), parse_epoch("\n 17 \n"), parse_epoch("date: bad"), parse_epoch("")),
            (Some(1_800_000_000), Some(17), None, None)
        );
        assert_eq!(
            ["+0000", "-0800\n", "+0530", "+05:30", "0530", "+0561", ""].map(parse_utc_offset),
            [Some(0), Some(-28_800), Some(19_800), None, None, None, None]
        );
        assert_eq!([0, -28_800, 19_800].map(offset_text), ["+00:00", "-08:00", "+05:30"]);
    }
}
