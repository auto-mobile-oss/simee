//! The console redirect `car` projects through (#2336): `redir add tcp:<host>:<guest>` on the
//! phone's own console instead of an `adb forward`, so the host port belongs to one phone (the
//! console that created it) and forwards of several phones never collide in adb's one table.
//! Pure: the console port a serial names, the command lines, how a refusal is read and whether
//! `redir list` shows a redirect. The console I/O is `sim-android`'s.

/// The console port of an emulator's adb serial (`emulator-5554` is the console on 5554); `None`
/// for a serial that isn't an emulator's (a physical phone has no console).
pub fn console_port(serial: &str) -> Option<u16> {
    let digits = serial.strip_prefix("emulator-")?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|p| *p != 0)
}

/// `redir add`'s command line for a TCP redirect of a host port to a guest port.
pub fn add_command(host_port: u16, guest_port: u16) -> String {
    format!("redir add tcp:{host_port}:{guest_port}")
}

/// `redir del`'s command line for the TCP redirect of a host port.
pub fn del_command(host_port: u16) -> String {
    format!("redir del tcp:{host_port}")
}

/// `redir list`'s command line.
pub const LIST_COMMAND: &str = "redir list";

/// What a `redir add` came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddOutcome {
    Added,
    /// The console has `redir` but this host port is taken (by a redirect or another program):
    /// try another port.
    PortTaken,
    /// The console doesn't do `redir` (or couldn't be asked): use `adb forward`. The reason.
    Unavailable(String),
}

/// Reads the result of sending [`add_command`] (`Err` is the reply's reason after `KO:`, or
/// the I/O error).
pub fn read_add(result: &Result<Vec<String>, String>) -> AddOutcome {
    match result {
        Ok(_) => AddOutcome::Added,
        // Stock's replies for a taken port (`ACTIVE`, `CANT_SETUP`); emu's are the same.
        Err(reason) if reason.contains("already active") || reason.contains("can't setup redirection") => AddOutcome::PortTaken,
        Err(reason) => AddOutcome::Unavailable(reason.clone()),
    }
}

/// Whether `redir list`'s lines show the TCP redirect of `host_port` to `guest_port`.
pub fn lists(lines: &[String], host_port: u16, guest_port: u16) -> bool {
    let want = format!("tcp:{host_port}");
    lines.iter().any(|l| {
        let mut words = l.split_whitespace().skip_while(|w| w.starts_with("ipv"));
        let (Some(from), Some("=>"), Some(to)) = (words.next(), words.next(), words.next()) else { return false };
        from == want && to.parse() == Ok(guest_port)
    })
}

/// The host ports of the TCP redirects `redir list`'s lines show to `guest_port`, in list order.
pub fn host_ports(lines: &[String], guest_port: u16) -> Vec<u16> {
    lines
        .iter()
        .filter_map(|l| {
            let mut words = l.split_whitespace().skip_while(|w| w.starts_with("ipv"));
            let (Some(from), Some("=>"), Some(to)) = (words.next(), words.next(), words.next()) else { return None };
            (to.parse() == Ok(guest_port)).then(|| from.strip_prefix("tcp:")?.parse().ok()).flatten()
        })
        .collect()
}

/// A console's refusal as the reason a redirect wasn't made: names the console unless the reason
/// already does (an I/O error from the console client starts `console <port>`, after its error code).
pub fn unavailable_reason(console: u16, reason: &str) -> String {
    let text = crate::error_detail::prefix(reason).map_or(reason, |(_, text)| text);
    if text.starts_with("console ") { reason.to_owned() } else { format!("console {console}: {reason}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn the_console_port_is_the_emulator_serials_number() {
        assert_eq!(console_port("emulator-5554"), Some(5554));
        assert_eq!(console_port("emulator-5584"), Some(5584));
        for other in ["R58M123ABC", "192.168.1.5:5555", "emulator-", "emulator-abc", "emulator-0", "emulator-70000", "emulator-5554x"] {
            assert_eq!(console_port(other), None, "{other}");
        }
    }

    #[test]
    fn the_commands_are_stocks() {
        assert_eq!(add_command(41000, 5277), "redir add tcp:41000:5277");
        assert_eq!(del_command(41000), "redir del tcp:41000");
        assert_eq!(LIST_COMMAND, "redir list");
        // What the console parses back (`redir::parse_add` is its parser).
        let r = crate::redir::parse_add(add_command(41000, 5277).strip_prefix("redir add ").expect("prefix")).expect("parses");
        assert_eq!((r.host_port, r.guest_port), (41000, 5277));
    }

    #[test]
    fn an_added_redirect_is_added_and_a_taken_port_is_retried() {
        assert_eq!(read_add(&Ok(vec![])), AddOutcome::Added);
        for taken in [crate::redir::ACTIVE.trim_start_matches("KO: "), crate::redir::CANT_SETUP.trim_start_matches("KO: ")] {
            assert_eq!(read_add(&Err(taken.to_owned())), AddOutcome::PortTaken, "{taken}");
        }
    }

    #[test]
    fn a_device_with_no_network_is_unavailable_not_a_taken_port() {
        let reason = crate::redir::NO_NAT.trim_start_matches("KO: ");
        assert_eq!(read_add(&Err(reason.to_owned())), AddOutcome::Unavailable(reason.to_owned()));
    }

    #[test]
    fn a_console_without_redir_or_out_of_reach_falls_back() {
        for reason in
            ["unknown command, try 'help'", "Connection refused (os error 61)", "bad redirection format, try (tcp|udp):hostport:guestport"]
        {
            assert_eq!(read_add(&Err(reason.to_owned())), AddOutcome::Unavailable(reason.to_owned()), "{reason}");
        }
    }

    #[test]
    fn the_list_shows_a_redirect_by_both_ports() {
        let list = lines("ipv4 tcp:41000 => 5277 \nipv4 udp:5353  => 53   ");
        assert!(lists(&list, 41000, 5277));
        assert!(!lists(&list, 41000, 5278), "another guest port");
        assert!(!lists(&list, 5353, 53), "UDP isn't it");
        assert!(!lists(&lines("no active redirections"), 41000, 5277));
        // Stock's older spelling, with no address family.
        assert!(lists(&lines("tcp:41000  => 5277"), 41000, 5277));
        // A port that merely starts with the same digits.
        assert!(!lists(&lines("ipv4 tcp:410001 => 5277"), 41000, 5277));
        assert!(!lists(&lines("ipv4 tcp:41000 => 52770"), 41000, 5277));
    }

    #[test]
    fn the_head_unit_redirects_are_the_tcp_ones_to_its_port() {
        let list =
            lines("ipv4 tcp:41000 => 5277 \nipv4 udp:5353  => 53   \nipv4 tcp:41002 => 5278\ntcp:41003  => 5277\nipv4 udp:41004 => 5277");
        assert_eq!(host_ports(&list, 5277), [41000, 41003]);
        assert!(host_ports(&lines("no active redirections"), 5277).is_empty());
    }

    #[test]
    fn a_reason_names_the_console_once() {
        assert_eq!(unavailable_reason(5554, "unknown command, try 'help'"), "console 5554: unknown command, try 'help'");
        assert_eq!(unavailable_reason(5554, "console 5554: Connection refused"), "console 5554: Connection refused");
    }
}
