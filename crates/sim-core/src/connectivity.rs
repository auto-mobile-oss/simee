//! Android's connectivity toggles (#2445): Wi-Fi, mobile data, Bluetooth, NFC, airplane mode and
//! location services. The commands that set each (`svc`, `cmd connectivity`, `cmd location`), the
//! commands that read each back, and the reading of what they print. Pure: running them is
//! `sim-api`'s `android_connectivity`.

use crate::android_settings::Argv;

/// One toggle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Radio {
    Wifi,
    Data,
    Bluetooth,
    Nfc,
    Airplane,
    Location,
}

/// Every toggle, in the order a result lists them.
pub const ALL: [Radio; 6] = [Radio::Wifi, Radio::Data, Radio::Bluetooth, Radio::Nfc, Radio::Airplane, Radio::Location];

fn words(w: &[&str]) -> Argv {
    w.iter().map(|s| (*s).to_owned()).collect()
}

impl Radio {
    /// The parameter and result field naming it.
    pub fn name(self) -> &'static str {
        match self {
            Radio::Wifi => "wifi",
            Radio::Data => "data",
            Radio::Bluetooth => "bluetooth",
            Radio::Nfc => "nfc",
            Radio::Airplane => "airplane",
            Radio::Location => "location",
        }
    }

    /// The commands that turn it `on` or off on a guest at `api`. Airplane mode is
    /// `cmd connectivity airplane-mode` from Android 11, else the setting and the broadcast that
    /// applies it; location is `cmd location set-location-enabled` from Android 11, else the location mode setting.
    pub fn set(self, on: bool, api: u32) -> Vec<Argv> {
        let verb = if on { "enable" } else { "disable" };
        match self {
            Radio::Wifi => vec![words(&["svc", "wifi", verb])],
            Radio::Data => vec![words(&["svc", "data", verb])],
            Radio::Bluetooth => vec![words(&["svc", "bluetooth", verb])],
            Radio::Nfc => vec![words(&["svc", "nfc", verb])],
            Radio::Airplane if api >= 30 => vec![words(&["cmd", "connectivity", "airplane-mode", verb])],
            Radio::Airplane => vec![
                words(&["settings", "put", "global", "airplane_mode_on", if on { "1" } else { "0" }]),
                words(&[
                    "am",
                    "broadcast",
                    "-a",
                    "android.intent.action.AIRPLANE_MODE",
                    "--ez",
                    "state",
                    if on { "true" } else { "false" },
                ]),
            ],
            Radio::Location if api >= 30 => vec![words(&["cmd", "location", "set-location-enabled", if on { "true" } else { "false" }])],
            Radio::Location => vec![words(&["settings", "put", "secure", "location_mode", if on { "3" } else { "0" }])],
        }
    }

    /// The commands that read it, tried in order until one gives a [`Radio::parse`]able answer.
    pub fn reads(self) -> Vec<Argv> {
        match self {
            // The service's own state first (Android 11 and later): the setting says on where there is no radio (#4867).
            Radio::Wifi => vec![words(&["cmd", "wifi", "status"]), words(&["settings", "get", "global", "wifi_on"])],
            Radio::Data => vec![words(&["settings", "get", "global", "mobile_data"])],
            // The live state first (right on API 33+, where airplane mode can leave Bluetooth on),
            // then the setting.
            Radio::Bluetooth => vec![words(&["dumpsys", "bluetooth_manager"]), words(&["settings", "get", "global", "bluetooth_on"])],
            Radio::Nfc => vec![words(&["dumpsys", "nfc"])],
            // The setting `network_state` reads as offline.
            Radio::Airplane => vec![words(&["settings", "get", "global", "airplane_mode_on"])],
            Radio::Location => {
                vec![words(&["cmd", "location", "is-location-enabled"]), words(&["settings", "get", "secure", "location_mode"])]
            }
        }
    }

    /// Whether `read`'s output (the `n`th of [`Radio::reads`]) says it is on; `None` when it says
    /// nothing, as for a device with no such radio or a service still switching.
    pub fn parse(self, n: usize, out: &str) -> Option<bool> {
        let text = out.trim();
        match (self, n) {
            (Radio::Nfc, _) => {
                let state = out.lines().find_map(|l| l.trim().strip_prefix("mState="))?.trim();
                match state {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                }
            }
            (Radio::Location, 0) => match text {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            // A location mode of 0 is off; any other is on.
            (Radio::Location, _) => text.parse::<u32>().ok().map(|m| m != 0),
            (Radio::Wifi, 0) => out.lines().find_map(|l| match l.trim().to_ascii_lowercase().as_str() {
                "wifi is enabled" => Some(true),
                "wifi is disabled" => Some(false),
                _ => None,
            }),
            // Airplane mode moves Wi-Fi's setting to 3 (off because of it), or 2 (on over it).
            (Radio::Wifi, _) => match text {
                "1" | "2" => Some(true),
                "0" | "3" => Some(false),
                _ => None,
            },
            // `enabled: true|false` in the manager's dump.
            (Radio::Bluetooth, 0) => match out.lines().find_map(|l| l.trim().strip_prefix("enabled:"))?.trim() {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            },
            // The setting's 2 is what airplane mode persists when it turns Bluetooth off, to
            // restore it afterwards: off.
            (Radio::Bluetooth, _) => match text {
                "1" => Some(true),
                "0" | "2" => Some(false),
                _ => None,
            },
            _ => match text {
                "1" => Some(true),
                "0" => Some(false),
                _ => None,
            },
        }
    }
}

/// The toggles to change, airplane mode first so a Wi-Fi or Bluetooth asked for beside it wins
/// over what airplane mode turns off.
pub fn order(want: &[(Radio, bool)]) -> Vec<(Radio, bool)> {
    let mut out: Vec<_> = want.to_vec();
    out.sort_by_key(|(r, _)| *r != Radio::Airplane);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_radio_is_set_by_its_own_command() {
        let line = |r: Radio, on, api| r.set(on, api).iter().map(|c| c.join(" ")).collect::<Vec<_>>();
        assert_eq!(line(Radio::Wifi, true, 34), ["svc wifi enable"]);
        assert_eq!(line(Radio::Data, false, 34), ["svc data disable"]);
        assert_eq!(line(Radio::Bluetooth, true, 34), ["svc bluetooth enable"]);
        assert_eq!(line(Radio::Nfc, false, 34), ["svc nfc disable"]);
        assert_eq!(line(Radio::Airplane, true, 30), ["cmd connectivity airplane-mode enable"]);
        assert_eq!(
            line(Radio::Airplane, false, 29),
            ["settings put global airplane_mode_on 0", "am broadcast -a android.intent.action.AIRPLANE_MODE --ez state false"]
        );
        // `cmd location set-location-enabled` is Android 11's (API 30).
        assert_eq!(line(Radio::Location, true, 30), ["cmd location set-location-enabled true"]);
        assert_eq!(line(Radio::Location, true, 29), ["settings put secure location_mode 3"]);
        assert_eq!(line(Radio::Location, false, 28), ["settings put secure location_mode 0"]);
    }

    #[test]
    fn readings_come_from_the_settings_and_services_the_toggles_change() {
        assert_eq!(Radio::Wifi.parse(1, "1\n"), Some(true));
        assert_eq!(Radio::Wifi.parse(0, "Wifi is disabled\nWifi scanning is only available when wifi is enabled\n"), Some(false));
        assert_eq!(Radio::Wifi.parse(0, "Wifi is enabled\n==== Primary ClientModeManager instance ====\n"), Some(true));
        assert_eq!(Radio::Wifi.parse(0, "cmd: Can't find service: wifi\n"), None);
        assert_eq!(Radio::Wifi.parse(1, "2\n"), Some(true));
        assert_eq!(Radio::Wifi.parse(1, "0\n"), Some(false));
        // Under airplane mode: Wi-Fi 3 is off because of it, 2 on over it; Bluetooth 2 is on over it.
        assert_eq!(Radio::Wifi.parse(1, "3\n"), Some(false));
        assert_eq!(Radio::Bluetooth.parse(1, "2\n"), Some(false), "airplane mode turned it off, to restore later");
        assert_eq!(Radio::Bluetooth.parse(1, "0\n"), Some(false));
        assert_eq!(Radio::Bluetooth.parse(1, "1\n"), Some(true));
        assert_eq!(Radio::Bluetooth.parse(0, "Bluetooth Status\n  enabled: true\n  state: ON\n"), Some(true));
        assert_eq!(Radio::Bluetooth.parse(0, "  enabled: false\n"), Some(false));
        assert_eq!(Radio::Bluetooth.parse(0, "Can't find service: bluetooth_manager\n"), None);
        assert_eq!(Radio::Data.parse(0, "null\n"), None);
        assert_eq!(Radio::Bluetooth.parse(1, "1"), Some(true));
        assert_eq!(Radio::Airplane.parse(0, "0"), Some(false));
        assert_eq!(Radio::Location.parse(0, "true\n"), Some(true));
        assert_eq!(Radio::Location.parse(0, "Unknown command: is-location-enabled"), None);
        assert_eq!(Radio::Location.parse(1, "0\n"), Some(false));
        assert_eq!(Radio::Location.parse(1, "3\n"), Some(true));
        assert_eq!(Radio::Nfc.parse(0, "NFC Service:\n  mState=on\n  mIsZeroClickRequested=false\n"), Some(true));
        assert_eq!(Radio::Nfc.parse(0, "  mState=off\n"), Some(false));
        assert_eq!(Radio::Nfc.parse(0, "  mState=turning_on\n"), None);
        assert_eq!(Radio::Nfc.parse(0, "Can't find service: nfc\n"), None);
    }

    #[test]
    fn airplane_mode_is_set_before_the_radios_asked_for_beside_it() {
        let got = order(&[(Radio::Wifi, true), (Radio::Airplane, true), (Radio::Nfc, false)]);
        assert_eq!(got, [(Radio::Airplane, true), (Radio::Wifi, true), (Radio::Nfc, false)]);
    }

    #[test]
    fn names_are_the_parameters() {
        assert_eq!(ALL.map(Radio::name), ["wifi", "data", "bluetooth", "nfc", "airplane", "location"]);
    }
}
