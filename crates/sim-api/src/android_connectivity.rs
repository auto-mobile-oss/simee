//! `connectivity` on Android (#2445): Wi-Fi, mobile data, Bluetooth, NFC, airplane mode and
//! location services, any subset set and all six read back. The commands and the reading of what
//! they print are `sim_core::connectivity`'. Two backends (#2428) run the same commands: native
//! over simee's own adb client (no `adb` binary, no adb server; only for a device simee's emu
//! runs), stock through the `adb` binary. A radio that was asked for and doesn't read back as
//! asked, after the guest had a moment to switch, is an error; one that wasn't asked for and has
//! no reading (no NFC chip on the AVD) is `null`.

use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_core::android_settings::Argv;
use sim_core::connectivity::{self, Radio};
use sim_core::fault::refusal;
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::params::opt_bool;

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["connectivity"];

/// How long a radio asked for gets to read back as asked: `svc` returns before the radio does.
const SETTLE: Duration = Duration::from_secs(5);
const NO_WIFI: &str = "Wi-Fi was turned on, but the device says it is off: it has no Wi-Fi radio (simee's emulator has one only with EMU_VIRTIO_WIFI=1); its network goes over another interface";
const POLL: Duration = Duration::from_millis(200);

/// The radios a call sets, its parameters checked.
pub(crate) fn parse(p: &Value) -> Result<Vec<(Radio, bool)>, String> {
    let mut want = Vec::new();
    for radio in connectivity::ALL {
        if let Some(on) = opt_bool(p, radio.name())? {
            want.push((radio, on));
        }
    }
    Ok(want)
}

pub(crate) fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let want = parse(p)?;
    let api = d.avd.as_ref().and_then(|a| a.api_level());
    crate::backend::run(
        "connectivity",
        Platform::Android,
        p,
        &mut (),
        |_| d.api_level(android),
        (|_: &mut ()| d.adb_native(), |_: &mut (), adb| apply(&adb, api, &want, SETTLE)),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| apply(&adb, api, &want, SETTLE)),
    )
}

/// Runs one command that changes something; output that exited non-zero or reads as a refusal is
/// an error naming it.
fn run(sh: &impl Shell, argv: &Argv, ran: &mut Vec<String>) -> Result<(), String> {
    let line = argv.join(" ");
    let (out, code) = sh.run(argv)?;
    ran.push(line.clone());
    if let Some(why) = refusal(&out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    match code {
        Some(0) => Ok(()),
        Some(n) => Err(format!("`{line}` failed (exit {n}): {}", out.trim())),
        None => Err(format!("`{line}` printed too much and was stopped")),
    }
}

/// What the guest says `radio` is: the first of its read commands that gives an answer.
fn read(sh: &impl Shell, radio: Radio) -> Result<Option<bool>, String> {
    for (n, argv) in radio.reads().iter().enumerate() {
        let (out, _) = sh.run(argv)?;
        if let Some(on) = radio.parse(n, &out) {
            return Ok(Some(on));
        }
    }
    Ok(None)
}

fn api_level(sh: &impl Shell, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let (out, _) = sh.run(&["getprop".to_owned(), "ro.build.version.sdk".to_owned()])?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// Sets `want` (airplane mode first), then reads all six, waiting up to `settle` for each radio
/// asked for to read as asked.
pub(crate) fn apply(sh: &impl Shell, api: Option<u32>, want: &[(Radio, bool)], settle: Duration) -> Result<Value, String> {
    let mut ran = Vec::new();
    if !want.is_empty() {
        let api = api_level(sh, api)?;
        for (radio, on) in connectivity::order(want) {
            for argv in radio.set(on, api) {
                let before = ran.len();
                run(sh, &argv, &mut ran).map_err(|e| match before {
                    0 => e,
                    n => format!("{e}. Already changed: `{}`", ran[..n].join("`, `")),
                })?;
            }
        }
    }
    let deadline = Instant::now() + settle;
    let mut out = serde_json::Map::new();
    let mut warning = None;
    for radio in connectivity::ALL {
        let wanted = want.iter().find(|(r, _)| *r == radio).map(|(_, on)| *on);
        let mut now = read(sh, radio)?;
        while wanted.is_some_and(|w| now != Some(w)) && Instant::now() < deadline {
            std::thread::sleep(POLL);
            now = read(sh, radio)?;
        }
        if wanted == Some(true) && radio == Radio::Wifi && now == Some(false) {
            // An emulator reaches the network over another interface, so a test that turns Wi-Fi on goes on.
            warning = Some(NO_WIFI);
        } else if let Some(w) = wanted
            && now != Some(w)
        {
            let (name, set) = (radio.name(), if w { "on" } else { "off" });
            // Nothing to read back is a device without the radio (an AVD profile without NFC), not a radio that stayed put (#4205).
            let Some(state) = now.map(|n| if n { "on" } else { "off" }) else {
                return Err(format!(
                    "{name} can't be turned {set}: this device has no {name} radio (its state reads nothing after setting it)"
                ));
            };
            return Err(format!("{name} reads {state} after setting it {set}"));
        }
        out.insert(radio.name().to_owned(), json!(now));
    }
    out.insert("commands".to_owned(), json!(ran));
    if let Some(w) = warning {
        out.insert("warning".to_owned(), json!(w));
    }
    Ok(Value::Object(out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    /// A guest that keeps what each `svc` / `cmd` sets and answers reads from it, the way the real
    /// tools print.
    #[derive(Default)]
    struct Guest {
        log: RefCell<Vec<String>>,
        state: RefCell<BTreeMap<String, bool>>,
        /// Radios the guest has no hardware for: setting them does nothing, reading says nothing.
        absent: Vec<&'static str>,
        /// A command that fails as `cmd` does for an unknown service.
        refuse: Option<&'static str>,
    }

    impl Guest {
        fn on(&self, radio: &str) -> bool {
            self.state.borrow().get(radio).copied().unwrap_or(radio == "wifi")
        }
        fn set(&self, radio: &str, on: bool) {
            if !self.absent.contains(&radio) {
                self.state.borrow_mut().insert(radio.to_owned(), on);
            }
        }
        fn flag(&self, radio: &str) -> String {
            if self.absent.contains(&radio) {
                "null\n".into()
            } else if radio == "bluetooth" && self.on("bluetooth_restore") {
                "2\n".into()
            } else {
                format!("{}\n", u8::from(self.on(radio)))
            }
        }
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            if !line.starts_with("settings get")
                && !line.starts_with("dumpsys")
                && line != "cmd wifi status"
                && !line.starts_with("cmd location is")
            {
                self.log.borrow_mut().push(line.clone());
            }
            if self.refuse.is_some_and(|r| line.starts_with(r)) {
                return Ok(("cmd: Can't find service: nfc\n".into(), Some(0)));
            }
            let w: Vec<&str> = argv.iter().map(String::as_str).collect();
            let enabled = |v: &str| v == "enable" || v == "true";
            let out = match w.as_slice() {
                ["getprop", "ro.build.version.sdk"] => "34\n".into(),
                ["svc", radio @ ("wifi" | "data" | "bluetooth" | "nfc"), v] => {
                    self.set(radio, enabled(v));
                    String::new()
                }
                ["cmd", "connectivity", "airplane-mode", v] => {
                    self.set("airplane", enabled(v));
                    // The framework turns Bluetooth off, and persists 2 to restore it.
                    if enabled(v) && self.on("bluetooth") {
                        self.set("bluetooth", false);
                        self.state.borrow_mut().insert("bluetooth_restore".into(), true);
                    }
                    String::new()
                }
                ["cmd", "location", "set-location-enabled", v] => {
                    self.set("location", enabled(v));
                    String::new()
                }
                ["settings", "get", "global", "wifi_on"] => self.flag("wifi"),
                ["settings", "get", "global", "mobile_data"] => self.flag("data"),
                ["settings", "get", "global", "bluetooth_on"] => self.flag("bluetooth"),
                ["dumpsys", "bluetooth_manager"] if self.absent.contains(&"bluetooth") => "Can't find service: bluetooth_manager\n".into(),
                ["dumpsys", "bluetooth_manager"] => format!("Bluetooth Status\n  enabled: {}\n", self.on("bluetooth")),
                ["settings", "get", "global", "airplane_mode_on"] => self.flag("airplane"),
                ["cmd", "location", "is-location-enabled"] => format!("{}\n", self.on("location")),
                ["dumpsys", "nfc"] if self.absent.contains(&"nfc") => "Can't find service: nfc\n".into(),
                ["dumpsys", "nfc"] => format!("NFC Service:\n  mState={}\n", if self.on("nfc") { "on" } else { "off" }),
                _ => return Ok((format!("fake guest: {line}\n"), Some(1))),
            };
            Ok((out, Some(0)))
        }
    }

    fn go(g: &Guest, p: Value) -> Result<Value, String> {
        apply(g, Some(34), &parse(&p)?, Duration::ZERO)
    }

    #[test]
    fn with_nothing_asked_it_reads_all_six_and_runs_nothing() {
        let g = Guest::default();
        let r = go(&g, json!({})).expect("read");
        assert_eq!(
            r,
            json!({"wifi": true, "data": false, "bluetooth": false, "nfc": false, "airplane": false, "location": false, "commands": []})
        );
        assert!(g.log.borrow().is_empty());
    }

    #[test]
    fn each_radio_asked_for_is_set_and_read_back() {
        let g = Guest::default();
        let r = go(&g, json!({"wifi": false, "data": true, "bluetooth": true, "nfc": true, "location": true})).expect("set");
        assert_eq!(
            r,
            json!({
                "wifi": false, "data": true, "bluetooth": true, "nfc": true, "airplane": false, "location": true,
                "commands": [
                    "svc wifi disable", "svc data enable", "svc bluetooth enable", "svc nfc enable",
                    "cmd location set-location-enabled true"
                ]
            })
        );
    }

    #[test]
    fn airplane_mode_is_set_first_and_a_radio_asked_beside_it_wins() {
        let g = Guest::default();
        let r = go(&g, json!({"wifi": true, "airplane": true})).expect("set");
        assert_eq!(r["commands"], json!(["cmd connectivity airplane-mode enable", "svc wifi enable"]));
        assert_eq!(r["airplane"], true, "the setting network_state reads as offline");
    }

    #[test]
    fn bluetooth_turned_off_by_airplane_mode_reads_off() {
        let g = Guest::default();
        go(&g, json!({"bluetooth": true})).expect("on");
        let r = go(&g, json!({"airplane": true})).expect("airplane");
        assert_eq!(r["bluetooth"], false, "the live state says off, though the setting says 2: {r}");
        let g = Guest { absent: vec![], ..Guest::default() };
        g.set("bluetooth", true);
        g.state.borrow_mut().insert("bluetooth_restore".into(), true);
        g.set("bluetooth", false);
        assert_eq!(read(&g, Radio::Bluetooth), Ok(Some(false)));
    }

    #[test]
    fn a_radio_that_does_not_read_back_as_asked_is_an_error() {
        let g = Guest { absent: vec!["nfc"], ..Guest::default() };
        let e = go(&g, json!({"nfc": true})).expect_err("no nfc");
        assert_eq!(e, "nfc can't be turned on: this device has no nfc radio (its state reads nothing after setting it)");
        // Reading it without asking is not an error.
        assert_eq!(go(&g, json!({})).expect("read")["nfc"], Value::Null);
        let g = Guest { refuse: Some("svc nfc"), ..Guest::default() };
        assert_eq!(go(&g, json!({"nfc": false})), Err("`svc nfc disable` failed: cmd: Can't find service: nfc".into()));
    }

    /// #4867: simee's emulator has no Wi-Fi radio by default, and the setting says on all the same.
    #[test]
    fn wifi_reads_what_its_service_says_and_no_radio_is_a_warning() {
        struct NoRadio;
        impl Shell for NoRadio {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                let out = match argv.join(" ").as_str() {
                    "cmd wifi status" => "Wifi is disabled\nWifi scanning is only available when wifi is enabled\n",
                    "settings get global wifi_on" => "1\n",
                    _ => "",
                };
                Ok((out.into(), Some(0)))
            }
        }
        let read = apply(&NoRadio, Some(36), &[], Duration::ZERO).expect("read");
        assert_eq!((&read["wifi"], read.get("warning")), (&json!(false), None));
        let on = apply(&NoRadio, Some(36), &[(Radio::Wifi, true)], Duration::ZERO).expect("asked");
        assert!(on["wifi"] == false && on["warning"].as_str().is_some_and(|w| w.contains("no Wi-Fi radio")), "{on}");
    }

    #[test]
    fn a_non_boolean_is_refused_before_the_device() {
        assert_eq!(parse(&json!({"wifi": "on"})), Err("`wifi` must be true or false, not \"on\"".into()));
        assert_eq!(parse(&json!({"wifi": null, "nfc": false})), Ok(vec![(Radio::Nfc, false)]));
    }

    #[test]
    fn airplane_mode_leaves_wifi_and_bluetooth_reading_off_not_missing() {
        /// The framework under airplane mode: Wi-Fi 3, and Bluetooth 2 (turned off by it, to restore).
        struct Plane(bool);
        impl Shell for Plane {
            fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
                let w: Vec<&str> = argv.iter().map(String::as_str).collect();
                let out = match w.as_slice() {
                    ["settings", "get", "global", "wifi_on"] => "3\n",
                    ["dumpsys", "bluetooth_manager"] if self.0 => "  enabled: false\n",
                    ["settings", "get", "global", "bluetooth_on"] => "2\n",
                    ["settings", "get", "global", "airplane_mode_on"] => "1\n",
                    _ => "null\n",
                };
                Ok((out.into(), Some(0)))
            }
        }
        for live in [true, false] {
            let r = apply(&Plane(live), Some(34), &[], Duration::ZERO).expect("read");
            assert_eq!((&r["wifi"], &r["bluetooth"], &r["airplane"]), (&json!(false), &json!(false), &json!(true)), "live {live}");
        }
    }

    #[test]
    fn an_older_guest_gets_the_older_commands() {
        let g = Guest::default();
        let e = apply(&g, Some(29), &[(Radio::Airplane, true)], Duration::ZERO).expect_err("the fake guest has no setting put");
        assert!(e.starts_with("`settings put global airplane_mode_on 1` failed (exit 1)"), "{e}");
    }

    #[test]
    fn the_api_level_comes_from_the_guest_when_the_avd_does_not_say() {
        let g = Guest::default();
        apply(&g, None, &[(Radio::Data, true)], Duration::ZERO).expect("set");
        assert_eq!(g.log.borrow().first().map(String::as_str), Some("getprop ro.build.version.sdk"));
    }
}
