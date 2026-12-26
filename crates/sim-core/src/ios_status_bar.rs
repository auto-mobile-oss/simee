//! A simulator's status bar overrides: the values, and `simctl status_bar`'s spelling of them
//! (#2451): the arguments of `override`, and what `list` prints.

use crate::debug::{IOS_BATTERY_STATES, IOS_DATA_NETWORKS, IOS_RADIO_MODES};

/// Status bar overrides, by the numbers of [`IOS_DATA_NETWORKS`], [`IOS_RADIO_MODES`] and
/// [`IOS_BATTERY_STATES`]; an item `None` isn't overridden (in a call that sets, is left as it is).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StatusBar {
    pub time: Option<String>,
    pub data_network: Option<u64>,
    /// Mode and bars.
    pub wifi: Option<(u64, u64)>,
    /// Mode and bars.
    pub cellular: Option<(u64, u64)>,
    pub operator: Option<String>,
    /// State and level.
    pub battery: Option<(u64, u64)>,
}

/// The name `table` has for `n`, as `simctl` writes it.
fn name(what: &str, table: &[(&'static str, u64)], n: u64) -> Result<String, String> {
    let (name, _) = table.iter().find(|(_, i)| *i == n).ok_or_else(|| format!("no {what} has the number {n}"))?;
    Ok(if *name == "not-supported" { "notSupported" } else { name }.to_owned())
}

/// `simctl status_bar <udid> override`'s arguments that set what `bar` has; none for an empty one.
/// `simctl` sets no Wi-Fi mode `not-supported`, which is an error here.
pub fn override_args(bar: &StatusBar) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut set = |flag: &str, value: String| args.extend([flag.to_owned(), value]);
    if let Some(time) = &bar.time {
        set("--time", time.clone());
    }
    if let Some(n) = bar.data_network {
        set("--dataNetwork", name("data network", IOS_DATA_NETWORKS, n)?);
    }
    if let Some((mode, bars)) = bar.wifi {
        if mode == 0 {
            return Err("simctl status_bar has no Wi-Fi mode `not-supported`".into());
        }
        set("--wifiMode", name("Wi-Fi mode", IOS_RADIO_MODES, mode)?);
        set("--wifiBars", bars.to_string());
    }
    if let Some((mode, bars)) = bar.cellular {
        set("--cellularMode", name("cellular mode", IOS_RADIO_MODES, mode)?);
        set("--cellularBars", bars.to_string());
    }
    if let Some(operator) = &bar.operator {
        set("--operatorName", operator.clone());
    }
    if let Some((state, level)) = bar.battery {
        set("--batteryState", name("battery state", IOS_BATTERY_STATES, state)?);
        set("--batteryLevel", level.to_string());
    }
    Ok(args)
}

/// The overrides `simctl status_bar <udid> list` printed (Xcode 27.2). A line it doesn't know is an
/// error: an override this left out would read as one not in place.
pub fn parse_list(out: &str) -> Result<StatusBar, String> {
    let mut bar = StatusBar::default();
    for line in out.lines() {
        if line.is_empty() || line.starts_with("Current Status Bar Overrides") || line.starts_with("====") {
            continue;
        }
        let unknown = || format!("simctl status_bar list: a line simee doesn't know: `{line}`");
        // `<a>: 1, <b>: 2`, and more after it (the battery's `Not Charging`).
        let pair = |a: &str, b: &str| -> Option<(u64, u64)> {
            let (first, rest) = line.strip_prefix(a)?.split_once(", ")?;
            let second = rest.strip_prefix(b)?.split(", ").next()?;
            Some((first.trim().parse().ok()?, second.trim().parse().ok()?))
        };
        if let Some(time) = line.strip_prefix("Time: ") {
            // Where clocks have 12 hours, the service keeps "9:41" with the space that comes before AM.
            bar.time = Some(time.trim_end_matches('\u{202f}').to_owned());
        } else if let Some(operator) = line.strip_prefix("Operator Name:") {
            bar.operator = Some(operator.strip_prefix(' ').unwrap_or(operator).to_owned());
        } else if let Some(n) = line.strip_prefix("DataNetworkType: ") {
            bar.data_network = Some(n.trim().parse().map_err(|_| unknown())?);
        } else if line.starts_with("WiFi Mode: ") {
            bar.wifi = Some(pair("WiFi Mode: ", "WiFi Bars: ").ok_or_else(unknown)?);
        } else if line.starts_with("Cell Mode: ") {
            bar.cellular = Some(pair("Cell Mode: ", "Cell Bars: ").ok_or_else(unknown)?);
        } else if line.starts_with("Battery State: ") {
            bar.battery = Some(pair("Battery State: ", "Battery Level: ").ok_or_else(unknown)?);
        } else {
            return Err(unknown());
        }
    }
    Ok(bar)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full() -> StatusBar {
        StatusBar {
            time: Some("9:41".into()),
            data_network: Some(13),
            wifi: Some((1, 2)),
            cellular: Some((0, 3)),
            operator: Some("A, B: c".into()),
            battery: Some((0, 55)),
        }
    }

    #[test]
    fn every_value_is_an_argument_simctl_takes() {
        assert_eq!(
            override_args(&full()).expect("args").join("|"),
            "--time|9:41|--dataNetwork|5g-uwb|--wifiMode|searching|--wifiBars|2|--cellularMode|notSupported|--cellularBars|3\
             |--operatorName|A, B: c|--batteryState|discharging|--batteryLevel|55"
        );
        assert_eq!(override_args(&StatusBar::default()), Ok(vec![]));
        let off = StatusBar { wifi: Some((0, 0)), ..StatusBar::default() };
        assert!(override_args(&off).expect_err("no such mode").contains("not-supported"));
        assert!(override_args(&StatusBar { data_network: Some(3), ..StatusBar::default() }).is_err(), "a number with no name");
    }

    /// What Xcode 27.2's `simctl status_bar <udid> list` prints.
    #[test]
    fn simctls_list_reads_back_as_what_was_set() {
        let head = "Current Status Bar Overrides:\n=============================\n";
        assert_eq!(parse_list(head), Ok(StatusBar::default()));
        let rest = "Time: 9:41\u{202f}\nDataNetworkType: 13\nWiFi Mode: 1, WiFi Bars: 2\nCell Mode: 0, Cell Bars: 3\n\
                    Operator Name: A, B: c\nBattery State: 0, Battery Level: 55, Not Charging: 0\n";
        assert_eq!(parse_list(&format!("{head}{rest}")), Ok(full()));
        assert_eq!(parse_list("Operator Name: \n").expect("empty").operator.as_deref(), Some(""));
        for line in ["Satellite: 1", "WiFi Mode: 1", "Battery State: x, Battery Level: 5", "DataNetworkType: ?"] {
            assert!(parse_list(line).expect_err(line).contains(line), "{line}");
        }
    }
}
