//! Google Play services' push service as `dumpsys activity service` prints it.

use serde_json::{Value, json};

use super::Check;

/// What Play services says of its connection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Connection {
    pub connected: bool,
}

/// The parts of the dump `push_readiness` reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Gcm {
    /// `None`: the dump doesn't say.
    pub connection: Option<Connection>,
    /// The apps it lists as registered; `None` when it has no such list.
    pub apps: Option<Vec<String>>,
}

pub fn parse(dump: &str) -> Result<Gcm, String> {
    let _ = dump;
    Err("Play services' push service printed nothing simee can read".to_owned())
}

pub(super) fn connection_check(g: &Gcm) -> Check {
    match &g.connection {
        None => Check::unknown("push_connection", "Play services doesn't say whether it is connected to Google's push service"),
        Some(c) => Check::of("push_connection", c.connected, json!({"connected": c.connected}), "Play services isn't connected"),
    }
}

pub(super) fn registration_check(g: &Gcm, package: &str) -> Check {
    match &g.apps {
        None => Check::unknown("fcm_registration", "Play services lists no registrations"),
        Some(apps) => Check::of("fcm_registration", apps.iter().any(|a| a == package), Value::Null, "register"),
    }
}
