//! Google Play services' push service as `dumpsys activity service` prints it, and the token store
//! of the Firebase SDK in an app. Play services' dump lists no registered apps (25.26.35), so
//! whether an app registered comes from that store, which `run-as` reaches in a debuggable app.

use serde_json::json;

use super::Check;

/// What Play services says of its connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Connection {
    /// `Is client connected:`.
    pub connected: bool,
    /// How long it has been connected, as it prints it (`02:26`).
    pub up: Option<String>,
    /// When its next heartbeat is due, as it prints it (`26:43`); it doesn't print the last one's time.
    pub next_heartbeat: Option<String>,
    /// Whether it sees an active network; `None` when it doesn't say.
    pub network: Option<bool>,
}

/// The connection in the dump of [`super::GCM_SERVICE`]. An error says what is missing: the dump's
/// form isn't documented, so another version of Play services may print something else. Nothing
/// else of the dump is kept (it has the device's id).
pub fn parse(dump: &str) -> Result<Connection, String> {
    if dump.contains("No services match") {
        return Err("Play services' push service isn't running: wait for Android to finish starting, then ask again".to_owned());
    }
    let after = |key: &str| dump.lines().find_map(|l| l.trim().strip_prefix(key)).map(str::trim);
    let connected = match after("Is client connected:") {
        Some("true") => true,
        Some("false") => false,
        _ => return Err("Play services' push service printed no `Is client connected:` line".to_owned()),
    };
    let time = |s: &str| Some(s.to_owned()).filter(|s| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == ':'));
    Ok(Connection {
        connected,
        up: after("connectTime=").and_then(|v| time(v.split('/').next()?)).filter(|_| connected),
        next_heartbeat: after("Heartbeat: alarm(").and_then(|v| time(v.split_whitespace().next()?)).filter(|_| connected),
        network: after("Active:").map(|v| v != "null"),
    })
}

pub(super) fn connection_check(c: &Connection) -> Check {
    let hint = match c.network {
        Some(false) => "Play services sees no active network: turn Wi-Fi or mobile data on, then give it a minute",
        _ => {
            "Play services isn't connected to Google's push service: it connects by itself, so give it a minute after a boot or a network \
             change; if it stays so, look for a firewall or proxy between this host and mtalk.google.com, port 5228"
        }
    };
    let value = json!({"connected": c.connected, "connected_for": c.up, "next_heartbeat_in": c.next_heartbeat, "network": c.network});
    Check::of("push_connection", c.connected, value, hint)
}

/// The line that counts the tokens the Firebase SDK stored in `package`'s own files. The count is
/// made on the device, so no token leaves it. The file and its keys (`<subtype>|T|<sender>|*`) are
/// `Store.java`'s in firebase-android-sdk's `firebase-messaging`.
pub fn token_count_command(package: &str) -> String {
    let script = format!(
        "cd /data/user/0/{package} || exit 1; f=shared_prefs/com.google.android.gms.appid.xml; \
         if [ -f $f ]; then echo \"tokens $(grep -c \"|T|\" $f)\"; else echo \"tokens 0\"; fi"
    );
    format!("run-as {} sh -c {}", sim_core::shell::quote(package), sim_core::shell::quote(&script))
}

pub(super) fn registration_check(printed: &Result<String, String>) -> Check {
    const NAME: &str = "fcm_registration";
    let printed = match printed {
        Ok(p) => p,
        Err(e) => return Check::unknown(NAME, format!("the app's token store couldn't be read: {e}")),
    };
    let count = printed.lines().find_map(|l| l.trim().strip_prefix("tokens ")?.parse::<u32>().ok());
    match count {
        Some(n) => Check::of(
            NAME,
            n > 0,
            json!({"tokens": n}),
            "the Firebase SDK in the app has stored no FCM token: launch the app so that it asks for one (it needs push_connection)",
        ),
        None if printed.contains("not debuggable") => Check::unknown(
            NAME,
            "only the app's own files say whether it registered, and simee reads those without root for a debuggable build alone: \
             install a debug build, or check that your backend got the app's token",
        ),
        None => {
            let said = printed.lines().map(str::trim).find(|l| l.starts_with("run-as:")).unwrap_or("it printed no count");
            Check::unknown(NAME, format!("the app's token store couldn't be read: {said}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    use super::*;

    // Real dumps: Play services 25.26.35 on an API 36 google_apis image, 2026-12-29, with the
    // device's id and the server's address replaced.
    const CONNECTED: &str = include_str!("fixtures/gcm-connected.txt");
    const STARTING: &str = include_str!("fixtures/gcm-starting.txt");
    const OFFLINE: &str = include_str!("fixtures/gcm-offline.txt");
    // API 37.0 `default`, which has no Play services.
    const NO_PLAY_SERVICES: &str = include_str!("fixtures/gcm-no-play-services.txt");

    #[test]
    fn a_connected_client_says_since_when() {
        let c = parse(CONNECTED).expect("a dump");
        assert_eq!(c, Connection { connected: true, up: Some("02:26".into()), next_heartbeat: Some("26:43".into()), network: Some(true) });
        let check = connection_check(&c);
        assert_eq!((check.ok, check.hint), (Some(true), None));
        assert!(!check.value.to_string().contains("1234567890"), "the device's id stays out");
    }

    #[test]
    fn a_client_that_is_not_connected_says_whether_there_is_a_network() {
        let starting = parse(STARTING).expect("a dump");
        assert_eq!(starting, Connection { connected: false, network: Some(true), ..Connection::default() });
        assert!(connection_check(&starting).hint.is_some_and(|h| h.contains("mtalk.google.com")));
        let offline = parse(OFFLINE).expect("a dump");
        assert_eq!(offline, Connection { connected: false, network: Some(false), ..Connection::default() });
        let check = connection_check(&offline);
        assert_eq!(check.ok, Some(false));
        assert!(check.hint.is_some_and(|h| h.contains("no active network")));
    }

    #[test]
    fn no_service_and_a_dump_of_another_form_are_errors() {
        assert!(parse(NO_PLAY_SERVICES).expect_err("no service").contains("isn't running"));
        assert!(parse("SERVICE x\n  Client:\n    nothing\n").expect_err("no line").contains("Is client connected:"));
        assert!(parse("").is_err());
    }

    #[test]
    fn the_token_store_is_counted_on_the_device() {
        let line = token_count_command("com.example.app");
        assert!(line.starts_with("run-as ") && line.contains("grep -c") && line.contains("com.google.android.gms.appid.xml"), "{line}");
        let check = |printed: &str| registration_check(&Ok(printed.to_owned()));
        assert_eq!((check("tokens 2\n").ok, check("tokens 2\n").value), (Some(true), json!({"tokens": 2})));
        assert_eq!(check("tokens 0\n").ok, Some(false));
        let release = check("run-as: package not debuggable: com.example.app\n");
        assert_eq!((release.ok, release.value), (None, Value::Null));
        assert!(release.hint.is_some_and(|h| h.contains("debug build")));
        assert!(check("run-as: unknown package: x\n").hint.is_some_and(|h| h.contains("unknown package")));
        assert_eq!(registration_check(&Err("timed out".into())).ok, None);
    }
}
