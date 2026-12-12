//! The stock console's `redir add|del|list`: inbound port forwarding from a host port to the
//! guest's 10.0.2.15. Parsing, validation and the replies follow stock (`do_redir_*` and
//! `redir_parse_proto_port` in external/qemu `android/android-emu/android/console.cpp`): the
//! protocol, then the ports read as C's `strtol` reads them (leading blanks and a sign taken,
//! the digits up to the first other character), so the same text is accepted and refused,
//! except a port outside 1..=65535 (see `port`).
//! The VMM's NAT opens the listeners; this module only says what was asked for.

/// A redirection's protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Proto {
    Tcp,
    Udp,
}

impl Proto {
    pub fn name(self) -> &'static str {
        match self {
            Proto::Tcp => "tcp",
            Proto::Udp => "udp",
        }
    }
}

/// One `redir add`: connections to `host_port` on the host's loopback reach `guest_port` on
/// the guest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Redir {
    pub proto: Proto,
    pub host_port: u16,
    pub guest_port: u16,
}

/// Stock's reply to a malformed `redir add`.
pub const BAD_ADD: &str = "KO: bad redirection format, try (tcp|udp):hostport:guestport";
/// Stock's reply to a malformed `redir del`.
pub const BAD_DEL: &str = "KO: bad redirection format, try (tcp|udp):hostport";
/// Stock's reply to a `redir add` for a protocol and host port already redirected.
pub const ACTIVE: &str = "KO: host port already active, use 'redir del' to remove first";
/// Stock's reply when the host port can't be opened.
pub const CANT_SETUP: &str = "KO: can't setup redirection, port probably used by another program on host";
/// simee's reply to `redir add` when no NAT serves redirections (a guest with no eth0). Worded
/// so `car_redir::read_add` reads it as unavailable, not as a taken port worth retrying.
pub const NO_NAT: &str = "KO: redirection is unavailable, the device has no network (no eth0)";

/// simee's reply to `redir add-ipv6|del-ipv6`: its NAT has no IPv6.
pub const IPV6_UNSUPPORTED: &str = "KO: IPv6 redirection is not implemented in simee yet (its NAT has no IPv6)";

/// Stock's reply to a `redir del` of a redirection that doesn't exist.
pub fn unknown(proto: Proto, host_port: u16) -> String {
    format!("KO: can't remove unknown redirection ({}:{host_port})", proto.name())
}

/// C's `strtol` in base 10 over the start of `s`: the value and how many bytes it read, or
/// `None` when it read no digits (stock's `end == args`). Blanks and one sign come first.
fn strtol(s: &str) -> Option<(i64, usize)> {
    let b = s.as_bytes();
    let mut i = b.iter().take_while(|c| matches!(c, b' ' | b'\t' | b'\n' | b'\x0b' | b'\x0c' | b'\r')).count();
    let negative = match b.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let digits = b[i..].iter().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let v = b[i..i + digits].iter().fold(0i64, |v, d| v.saturating_mul(10).saturating_add(i64::from(d - b'0')));
    Some((if negative { -v } else { v }, i + digits))
}

/// `tcp:<port>` or `udp:<port>` at the start of `args`: the protocol, the port as read, and
/// how many bytes that was.
fn proto_port(args: &str) -> Option<(Proto, i64, usize)> {
    let proto = if args.starts_with("tcp:") {
        Proto::Tcp
    } else if args.starts_with("udp:") {
        Proto::Udp
    } else {
        return None;
    };
    let (port, n) = strtol(&args[4..])?;
    Some((proto, port, 4 + n))
}

/// A port as a socket takes it. Stock takes any `int` (emulator 37.2.13, 2026-12-10: `redir add
/// tcp:70000:5000`, `tcp:0:5000` and `tcp:15003:0` answer `OK`, list as typed, and port 0 binds a
/// random host port); simee refuses a port outside 1..=65535 with stock's can't-set-up reply
/// instead of forwarding a port nobody asked for.
fn port(v: i64) -> Option<u16> {
    u16::try_from(v).ok().filter(|&p| p != 0)
}

/// Why a `redir add` can't be done before it is tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddError {
    /// Not `(tcp|udp):<host-port>:<guest-port>`: [`BAD_ADD`].
    Format,
    /// Well formed, but a port no socket can have: [`CANT_SETUP`].
    Port,
}

impl AddError {
    pub fn reply(self) -> &'static str {
        match self {
            AddError::Format => BAD_ADD,
            AddError::Port => CANT_SETUP,
        }
    }
}

/// Parses `redir add`'s argument, `(tcp|udp):<host-port>:<guest-port>`.
pub fn parse_add(args: &str) -> Result<Redir, AddError> {
    let (proto, host, n) = proto_port(args).ok_or(AddError::Format)?;
    let rest = args[n..].strip_prefix(':').ok_or(AddError::Format)?;
    let (guest, m) = strtol(rest).ok_or(AddError::Format)?;
    if m != rest.len() {
        return Err(AddError::Format);
    }
    match (port(host), port(guest)) {
        (Some(host_port), Some(guest_port)) => Ok(Redir { proto, host_port, guest_port }),
        _ => Err(AddError::Port),
    }
}

/// Parses `redir del`'s argument, `(tcp|udp):<host-port>`. A port no redirection can have is
/// well formed but names none: its port is `Err` with the value as read (stock answers
/// [`unknown`] with it). `None`: malformed, [`BAD_DEL`].
pub fn parse_del(args: &str) -> Option<(Proto, Result<u16, i64>)> {
    let (proto, host, n) = proto_port(args)?;
    if n != args.len() {
        return None;
    }
    Some((proto, port(host).ok_or(host)))
}

/// `redir del`'s reply for a port no redirection can have: stock's, with the port as it read it
/// (an `int`).
pub fn unknown_raw(proto: Proto, host_port: i64) -> String {
    format!("KO: can't remove unknown redirection ({}:{})", proto.name(), host_port as i32)
}

/// `redir list`'s lines, before the `OK`: one per redirection in the order added
/// (`ipv4 tcp:15000 => 5000 `, stock's `%s %s:%-5d => %-5d`), or stock's line for none.
pub fn list(redirs: &[Redir]) -> String {
    if redirs.is_empty() {
        return "no active redirections".into();
    }
    redirs.iter().map(|r| format!("ipv4 {}:{:<5} => {:<5}", r.proto.name(), r.host_port, r.guest_port)).collect::<Vec<_>>().join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tcp(host_port: u16, guest_port: u16) -> Redir {
        Redir { proto: Proto::Tcp, host_port, guest_port }
    }

    #[test]
    fn add_takes_a_protocol_a_host_port_and_a_guest_port() {
        assert_eq!(parse_add("tcp:15000:5000"), Ok(tcp(15000, 5000)));
        assert_eq!(parse_add("udp:5353:53"), Ok(Redir { proto: Proto::Udp, host_port: 5353, guest_port: 53 }));
        // strtol skips blanks and takes a sign, as stock's parse does.
        assert_eq!(parse_add("tcp: 15000:+5000"), Ok(tcp(15000, 5000)));
    }

    #[test]
    fn a_malformed_add_gets_stocks_format_reply() {
        for bad in [
            "",
            "tcp",
            "tcp:",
            "tcp:15000",
            "tcp:15000:",
            "tcp:x:5000",
            "tcp:15000:5000x",
            "tcp:15000 5000",
            "TCP:1:2",
            "sctp:1:2",
            "tcp:1:2:3",
        ] {
            assert_eq!(parse_add(bad), Err(AddError::Format), "{bad:?}");
        }
        assert_eq!(AddError::Format.reply(), "KO: bad redirection format, try (tcp|udp):hostport:guestport");
    }

    #[test]
    fn a_port_no_socket_can_have_cant_be_set_up() {
        for bad in ["tcp:0:5000", "tcp:15000:0", "tcp:70000:5000", "tcp:15000:65536", "tcp:-1:5000"] {
            assert_eq!(parse_add(bad), Err(AddError::Port), "{bad:?}");
        }
        assert_eq!(parse_add("tcp:65535:1"), Ok(tcp(65535, 1)));
        assert_eq!(AddError::Port.reply(), CANT_SETUP);
    }

    #[test]
    fn del_takes_a_protocol_and_a_host_port_only() {
        assert_eq!(parse_del("tcp:15000"), Some((Proto::Tcp, Ok(15000))));
        assert_eq!(parse_del("udp:5353"), Some((Proto::Udp, Ok(5353))));
        assert_eq!(parse_del("tcp:70000"), Some((Proto::Tcp, Err(70000))));
        for bad in ["", "tcp", "tcp:", "tcp:15000:5000", "tcp:abc", "tcp:15000x"] {
            assert_eq!(parse_del(bad), None, "{bad:?}");
        }
        assert_eq!(unknown(Proto::Tcp, 15000), "KO: can't remove unknown redirection (tcp:15000)");
        assert_eq!(unknown_raw(Proto::Udp, -1), "KO: can't remove unknown redirection (udp:-1)");
    }

    #[test]
    fn list_is_one_line_per_redirection_in_the_order_added() {
        assert_eq!(list(&[]), "no active redirections");
        let both = [tcp(15000, 5000), Redir { proto: Proto::Udp, host_port: 53, guest_port: 5353 }];
        assert_eq!(list(&both), "ipv4 tcp:15000 => 5000 \r\nipv4 udp:53    => 5353 ");
    }
}
