//! Whether something on the host answers behind an `adb reverse` (#4785, AutoMobile's TCP probe).
//!
//! The device's end of a reverse always accepts (adbd listens there), so a connection proves
//! nothing: adbd closes it as soon as the host's port refuses. The probe opens one from the guest
//! and holds it for a second. Still open when `timeout` ends it (124), or bytes received, is a
//! server; closed at once with nothing sent is not.

/// What a probe found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Probe {
    /// Something on the host holds the connection or answered.
    Reachable,
    /// Accepted by adbd, then closed: nothing listens on the host's port.
    Closed,
    /// The guest's own port refused: adbd isn't listening there.
    Refused,
    /// The guest couldn't run the probe (no `nc` or `timeout`), and what it said.
    Unknown(String),
}

impl Probe {
    /// `reachable` (`None` when it can't be told) and why not.
    pub fn answer(&self) -> (Option<bool>, Option<String>) {
        match self {
            Probe::Reachable => (Some(true), None),
            Probe::Closed => (Some(false), Some("closed: nothing on the host accepts connections on host_port".into())),
            Probe::Refused => (Some(false), Some("refused: the device isn't listening on device_port".into())),
            Probe::Unknown(why) => (None, Some(format!("unsupported: {why}"))),
        }
    }
}

const MARK: &str = "simee-probe-exit=";

/// The guest shell line that probes its own `port`; about a second when something answers.
pub fn command(port: u16) -> String {
    format!("sleep 1.1 | timeout 1 nc -w 1 127.0.0.1 {port} 2>&1; printf '\\n{MARK}%s\\n' $?")
}

/// Reads [`command`]'s output.
pub fn parse(out: &str) -> Probe {
    let Some((said, code)) = out.rsplit_once(MARK) else {
        return Probe::Unknown(format!("the guest printed no exit code ({:?})", out.trim()));
    };
    let said = said.trim();
    match code.trim() {
        "124" => Probe::Reachable,
        "0" if said.is_empty() => Probe::Closed,
        "0" => Probe::Reachable,
        "1" if said.to_ascii_lowercase().contains("connection refused") => Probe::Refused,
        code => Probe::Unknown(format!("nc exited {code}: {said}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_held_connection_or_an_answer_is_a_server_and_an_immediate_close_is_not() {
        assert_eq!(parse("\nsimee-probe-exit=124\n"), Probe::Reachable);
        assert_eq!(parse("SSH-2.0-x\n\nsimee-probe-exit=0\n"), Probe::Reachable);
        assert_eq!(parse("\nsimee-probe-exit=0\n"), Probe::Closed);
        assert_eq!(parse("nc: connect: Connection refused\n\nsimee-probe-exit=1\n"), Probe::Refused);
        assert!(matches!(parse("sh: nc: inaccessible or not found\n\nsimee-probe-exit=127\n"), Probe::Unknown(w) if w.contains("127")));
        assert!(matches!(parse(""), Probe::Unknown(_)));
    }

    #[test]
    fn the_command_probes_the_guests_port_and_marks_its_exit() {
        assert_eq!(command(8081), "sleep 1.1 | timeout 1 nc -w 1 127.0.0.1 8081 2>&1; printf '\\nsimee-probe-exit=%s\\n' $?");
        assert_eq!(Probe::Reachable.answer(), (Some(true), None));
        assert_eq!(Probe::Closed.answer().0, Some(false));
        assert_eq!(Probe::Unknown("x".into()).answer(), (None, Some("unsupported: x".into())));
    }
}
