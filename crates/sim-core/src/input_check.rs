//! Parameter checks both platforms' methods share (#4191): a location, a log window, a point on a
//! screen, a HID usage, a kill signal, a status bar's numbers, a Darwin notification. Each says
//! what it expected, so an iOS device refuses what an Android device does, in the same words.

use std::time::Duration;

use serde_json::Value;

/// `location`: latitude -90..90 and longitude -180..180, both finite. The words are the emulator
/// console's for `geo fix`.
pub fn location(latitude: f64, longitude: f64) -> Result<(), String> {
    if latitude.is_finite() && longitude.is_finite() && (-90.0..=90.0).contains(&latitude) && (-180.0..=180.0).contains(&longitude) {
        Ok(())
    } else {
        Err(format!("bad geo fix arguments (longitude -180..180, latitude -90..90), not latitude {latitude}, longitude {longitude}"))
    }
}

/// `logs`' `last`: a count and a unit, `<n>s`, `<n>m`, `<n>h` or `<n>d`, the count at least 1.
pub fn last_window(last: &str) -> Result<Duration, String> {
    let bad = || format!("last must be a count and a unit, <n>s, <n>m, <n>h or <n>d (not `{last}`)");
    let unit = match last.chars().last().ok_or_else(bad)? {
        's' => 1,
        'm' => 60,
        'h' => 3_600,
        'd' => 86_400,
        _ => return Err(bad()),
    };
    let digits = &last[..last.len() - 1];
    let n: u64 = digits.bytes().all(|b| b.is_ascii_digit()).then(|| digits.parse().ok()).flatten().filter(|&n| n > 0).ok_or_else(bad)?;
    n.checked_mul(unit).map(Duration::from_secs).ok_or_else(bad)
}

/// A touch point on a screen `width` by `height` pixels: each coordinate from 0 to the size.
pub fn point_on_screen(x: f64, y: f64, width: f64, height: f64) -> Result<(), String> {
    for (name, v, limit) in [("x", x, width), ("y", y, height)] {
        if !(v.is_finite() && (0.0..=limit).contains(&v)) {
            return Err(format!("`{name}` is off the screen: {v} isn't from 0 to {limit}"));
        }
    }
    Ok(())
}

/// A HID usage within its page: 16 bits.
pub fn hid_usage(usage: u64) -> Result<u32, String> {
    u16::try_from(usage)
        .map(u32::from)
        .map_err(|_| format!("`usage` must be a HID usage, from 0 to {} (16 bits within a page), not {usage}", u16::MAX))
}

/// The signal numbers a name stands for on the host that runs the process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    /// macOS, where an iOS simulator's processes run.
    Darwin,
    /// An Android guest.
    Linux,
}

/// `kill`'s `signal`: a number from 0 (a check that the process exists) or a name (`KILL`,
/// `SIGKILL`) of one of the common signals, as `os` numbers them; 15 when absent.
pub fn signal(value: Option<&Value>, os: Os) -> Result<i64, String> {
    let by_name = |name: &str| {
        let upper = name.trim().to_ascii_uppercase();
        let bare = upper.strip_prefix("SIG").unwrap_or(&upper);
        let (darwin, linux) = match bare {
            "HUP" => (1, 1),
            "INT" => (2, 2),
            "QUIT" => (3, 3),
            "ABRT" => (6, 6),
            "KILL" => (9, 9),
            "USR1" => (30, 10),
            "SEGV" => (11, 11),
            "USR2" => (31, 12),
            "PIPE" => (13, 13),
            "ALRM" => (14, 14),
            "TERM" => (15, 15),
            "CONT" => (19, 18),
            "STOP" => (17, 19),
            _ => {
                return Err(format!(
                    "unknown signal `{name}` (a number, or HUP, INT, QUIT, ABRT, KILL, USR1, SEGV, USR2, PIPE, ALRM, TERM, CONT or STOP)"
                ));
            }
        };
        Ok(if os == Os::Darwin { darwin } else { linux })
    };
    let checked = |n: i64| {
        let max = if os == Os::Darwin { 31 } else { 64 };
        if (0..=max).contains(&n) { Ok(n) } else { Err(format!("signal {n} isn't from 0 to {max}")) }
    };
    match value {
        None | Some(Value::Null) => Ok(15),
        Some(Value::String(s)) => match s.trim().parse::<i64>() {
            Ok(n) => checked(n),
            Err(_) => by_name(s),
        },
        Some(v) => match v.as_i64() {
            Some(n) => checked(n),
            None => Err(format!("`signal` must be a signal number or name, not {v}")),
        },
    }
}

/// `status_bar`'s `time`: the hour and minute of `HH:MM` (`9:41`), `HHMM`, or an ISO 8601 date
/// and time. `None` when it holds no time of day (`25:99`).
pub fn time_of_day(time: &str) -> Option<(u8, u8)> {
    let time = time.split_once('T').map_or(time, |(_, t)| t);
    let (h, m) = match time.split_once(':') {
        Some((h, rest)) => (h, rest.get(..2)?),
        None if time.len() == 4 => time.split_at_checked(2)?,
        None => return None,
    };
    let number = |s: &str, below: u8| -> Option<u8> {
        let digits = !s.is_empty() && s.len() <= 2 && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse().ok()).flatten().filter(|n| *n < below)
    };
    Some((number(h, 24)?, number(m, 60)?))
}

/// `status_bar`'s `time` as a time of day, or why it isn't one.
pub fn status_time(time: &str) -> Result<(u8, u8), String> {
    time_of_day(time).ok_or_else(|| format!("`time` must be a time of day (HH:MM, or an ISO 8601 date and time), not `{time}`"))
}

/// A count in `0..=max` as `status_bar` takes one (`wifi_bars`, `cellular_bars`, `battery_level`):
/// `default` when absent. A value that isn't a whole number in range is refused, not clamped.
pub fn bounded(p: &Value, key: &str, max: u64, default: u64) -> Result<u64, String> {
    match p.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_u64().filter(|n| *n <= max).ok_or_else(|| format!("`{key}` must be a whole number from 0 to {max}, not {v}")),
    }
}

/// `notify`'s `name`: not empty.
pub fn notification_name(name: &str) -> Result<&str, String> {
    if name.trim().is_empty() { Err("`name` must be a notification name, not empty".into()) } else { Ok(name) }
}

/// `notify`'s `state`: a Darwin notification's 64-bit state, a non-negative integer, or none.
pub fn notification_state(p: &Value) -> Result<Option<u64>, String> {
    match p.get("state") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            v.as_u64().map(Some).ok_or_else(|| format!("`state` must be a non-negative integer (a 64-bit notification state), not {v}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn location_takes_the_console_ranges() {
        assert!(location(0.0, 0.0).is_ok() && location(-90.0, 180.0).is_ok() && location(90.0, -180.0).is_ok());
        for (lat, lon) in [(95.0, 500.0), (91.0, 0.0), (0.0, 181.0), (f64::NAN, 0.0), (0.0, f64::INFINITY)] {
            let e = location(lat, lon).expect_err("out of range");
            assert!(e.starts_with("bad geo fix arguments (longitude -180..180, latitude -90..90)"), "{e}");
        }
    }

    #[test]
    fn last_is_a_count_and_a_unit() {
        assert_eq!(last_window("30s"), Ok(Duration::from_secs(30)));
        assert_eq!(last_window("2h"), Ok(Duration::from_secs(7_200)));
        assert_eq!(last_window("1d"), Ok(Duration::from_secs(86_400)));
        for bad in ["banana", "", "m", "0m", "-5m", "+5m", "5", "5x", "1.5h", "99999999999999999999d"] {
            let e = last_window(bad).expect_err(bad);
            assert!(e.contains("<n>s, <n>m, <n>h or <n>d"), "{bad}: {e}");
        }
    }

    #[test]
    fn a_point_is_on_the_screen_edges_included() {
        assert!(point_on_screen(0.0, 0.0, 390.0, 844.0).is_ok());
        assert!(point_on_screen(390.0, 844.0, 390.0, 844.0).is_ok());
        for (x, y) in [(99999.0, 5.0), (-5.0, 5.0), (5.0, 845.0), (f64::NAN, 1.0)] {
            assert!(point_on_screen(x, y, 390.0, 844.0).expect_err("off").contains("off the screen"), "{x},{y}");
        }
        assert!(point_on_screen(1.0, 900.0, 390.0, 844.0).expect_err("y").starts_with("`y`"));
    }

    #[test]
    fn a_usage_is_sixteen_bits() {
        assert_eq!(hid_usage(0x28), Ok(0x28));
        assert_eq!(hid_usage(65_535), Ok(65_535));
        assert!(hid_usage(99_999).expect_err("big").contains("16 bits"));
    }

    #[test]
    fn a_signal_is_a_number_or_a_name_as_the_os_numbers_it() {
        assert_eq!(signal(None, Os::Darwin), Ok(15));
        assert_eq!(signal(Some(&json!(9)), Os::Darwin), Ok(9));
        assert_eq!(signal(Some(&json!("SIGKILL")), Os::Darwin), Ok(9));
        assert_eq!(signal(Some(&json!("kill")), Os::Linux), Ok(9));
        assert_eq!(signal(Some(&json!("9")), Os::Linux), Ok(9));
        assert_eq!(signal(Some(&json!("STOP")), Os::Darwin), Ok(17));
        assert_eq!(signal(Some(&json!("STOP")), Os::Linux), Ok(19));
        assert_eq!(signal(Some(&json!(40)), Os::Linux), Ok(40));
        for bad in [json!("banana"), json!(-1), json!(65), json!(1.5), json!(true), json!("")] {
            assert!(signal(Some(&bad), Os::Linux).is_err(), "{bad}");
        }
        assert!(signal(Some(&json!(40)), Os::Darwin).is_err(), "macOS has 31");
        assert!(signal(Some(&json!("banana")), Os::Darwin).expect_err("name").contains("unknown signal `banana`"));
    }

    #[test]
    fn a_time_of_day_has_an_hour_below_24_and_a_minute_below_60() {
        assert_eq!(time_of_day("9:41"), Some((9, 41)));
        assert_eq!(time_of_day("0941"), Some((9, 41)));
        assert_eq!(time_of_day("2007-01-09T21:41:00.000-08:00"), Some((21, 41)));
        for bad in ["25:99", "24:00", "12:60", "Tuesday", "", "9"] {
            assert!(time_of_day(bad).is_none(), "{bad}");
        }
        assert!(status_time("25:99").expect_err("late").contains("`25:99`"));
    }

    #[test]
    fn bars_and_levels_are_whole_numbers_in_range() {
        assert_eq!(bounded(&json!({}), "wifi_bars", 3, 3), Ok(3));
        assert_eq!(bounded(&json!({"wifi_bars": 0}), "wifi_bars", 3, 3), Ok(0));
        assert_eq!(bounded(&json!({"battery_level": 100}), "battery_level", 100, 100), Ok(100));
        for bad in [json!(9), json!(-1), json!("2"), json!(1.5)] {
            let e = bounded(&json!({"wifi_bars": bad}), "wifi_bars", 3, 3).expect_err("bad");
            assert!(e.contains("`wifi_bars` must be a whole number from 0 to 3"), "{e}");
        }
        assert!(bounded(&json!({"battery_level": 150}), "battery_level", 100, 100).is_err());
    }

    #[test]
    fn a_notification_has_a_name_and_a_numeric_state() {
        assert_eq!(notification_name("com.apple.x"), Ok("com.apple.x"));
        assert!(notification_name("").is_err() && notification_name("  ").is_err());
        assert_eq!(notification_state(&json!({})), Ok(None));
        assert_eq!(notification_state(&json!({"state": 7})), Ok(Some(7)));
        let e = notification_state(&json!({"state": "high"})).expect_err("word");
        assert!(e.contains("`state` must be a non-negative integer"), "{e}");
        assert!(notification_state(&json!({"state": -1})).is_err());
    }
}
