//! Where a prototype request may go (#3646): the destination of a backend or `request` action is
//! classified at request time. Ported from AutoMobile's prototype egress policy, which classifies
//! a literal address as public, private or blocked and refuses `localhost` names. Unlike
//! [`super::classify`], loopback and NAT64 are answered here. Pure logic: the caller resolves
//! names and passes simee's daemon ports.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

/// What an address is, for egress.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddressClass {
    Public,
    /// Private, shared, documentation and benchmarking space: allowed off the daemon ports.
    Private,
    /// Never allowed: this host, link-local, the emulator's aliases, non-unicast, scoped or
    /// unparsable addresses.
    Blocked,
}

/// The refusal text for every denied destination.
pub const REFUSED: &str = "The destination is not permitted.";

const BLOCKED_V4: [(u32, u32); 6] = [
    (0x0000_0000, 0x00ff_ffff), // 0.0.0.0/8
    (0x7f00_0000, 0x7fff_ffff), // 127.0.0.0/8
    (0xa9fe_0000, 0xa9fe_ffff), // 169.254.0.0/16
    (0x0a00_0201, 0x0a00_0206), // the emulator's router, host and DNS aliases
    (0x0a00_0302, 0x0a00_0302), // Genymotion's host alias
    (0xe000_0000, 0xffff_ffff), // multicast and reserved
];

const PRIVATE_V4: [(u32, u32); 9] = [
    (0x0a00_0000, 0x0aff_ffff), // 10.0.0.0/8
    (0xac10_0000, 0xac1f_ffff), // 172.16.0.0/12
    (0xc0a8_0000, 0xc0a8_ffff), // 192.168.0.0/16
    (0x6440_0000, 0x647f_ffff), // 100.64.0.0/10
    (0xc000_0000, 0xc000_00ff), // 192.0.0.0/24
    (0xc000_0200, 0xc000_02ff), // 192.0.2.0/24
    (0xc633_6400, 0xc633_64ff), // 198.51.100.0/24
    (0xcb00_7100, 0xcb00_71ff), // 203.0.113.0/24
    (0xc612_0000, 0xc613_ffff), // 198.18.0.0/15
];

/// Local-use NAT64 `64:ff9b:1::/48` carries IPv4 at an unknown translator length: the byte
/// positions of each RFC 6052 layout (/48, /56, /64, /96).
const LOCAL_NAT64_LAYOUTS: [[usize; 4]; 4] = [[6, 7, 9, 10], [7, 9, 10, 11], [9, 10, 11, 12], [12, 13, 14, 15]];

fn in_ranges(value: u32, ranges: &[(u32, u32)]) -> bool {
    ranges.iter().any(|&(a, b)| (a..=b).contains(&value))
}

fn classify_v4(a: Ipv4Addr) -> AddressClass {
    let v = u32::from(a);
    if in_ranges(v, &BLOCKED_V4) {
        AddressClass::Blocked
    } else if in_ranges(v, &PRIVATE_V4) {
        AddressClass::Private
    } else {
        AddressClass::Public
    }
}

/// The IPv4 address an IPv6 one carries, as that address's class.
fn embedded_v4(w: &[u16; 8], bytes: &[u8; 16]) -> Option<AddressClass> {
    if w[0] == 0x64 && w[1] == 0xff9b && w[2] == 1 {
        let classes: Vec<AddressClass> =
            LOCAL_NAT64_LAYOUTS.iter().map(|l| classify_v4(Ipv4Addr::new(bytes[l[0]], bytes[l[1]], bytes[l[2]], bytes[l[3]]))).collect();
        // The prefix length is unknown: fail closed across every layout.
        return Some(if classes.contains(&AddressClass::Blocked) {
            AddressClass::Blocked
        } else if classes.contains(&AddressClass::Private) {
            AddressClass::Private
        } else {
            AddressClass::Public
        });
    }
    let low = w[..6] == [0; 6] // IPv4-compatible
        || w[..6] == [0, 0, 0, 0, 0, 0xffff] // IPv4-mapped
        || w[..6] == [0, 0, 0, 0, 0xffff, 0] // SIIT IPv4-translated
        || w[..6] == [0x64, 0xff9b, 0, 0, 0, 0]; // well-known NAT64
    let pair = if w[0] == 0x2002 {
        &bytes[2..6] // 6to4
    } else if low {
        &bytes[12..16]
    } else {
        return None;
    };
    Some(classify_v4(Ipv4Addr::new(pair[0], pair[1], pair[2], pair[3])))
}

fn is_private_v6(w: &[u16; 8]) -> bool {
    (w[0] & 0xfe00) == 0xfc00 // fc00::/7
        || (w[0] == 0x3fff && (w[1] & 0xf000) == 0) // 3fff::/20
        || (w[0] == 0x100 && w[1..4] == [0, 0, 0]) // 100::/64
        || (w[0] == 0x2001 && w[1] == 2 && w[2] == 0) // 2001:2::/48
        || (w[0] == 0x2001 && w[1] == 0xdb8) // 2001:db8::/32
        || w[0] == 0x5f00 // 5f00::/16
}

/// The class of `ip`. Syntax that isn't a plain address (a scope id, a name, an IPv4 with
/// fewer than four parts) and non-unicast space are blocked.
pub fn classify(ip: &str) -> AddressClass {
    match ip.parse::<IpAddr>() {
        Ok(IpAddr::V4(a)) => classify_v4(a),
        Ok(IpAddr::V6(a)) => classify_v6(a),
        Err(_) => AddressClass::Blocked,
    }
}

fn classify_v6(a: Ipv6Addr) -> AddressClass {
    let w = a.segments();
    if let Some(class) = embedded_v4(&w, &a.octets()) {
        return class;
    }
    if (w[0] == 0x2001 && w[1] == 0) // Teredo
        || (w[0] & 0xffc0) == 0xfec0 // site-local
        || (w[0] & 0xffc0) == 0xfe80 // link-local
        || (w[0] & 0xff00) == 0xff00
    // multicast
    {
        AddressClass::Blocked
    } else if is_private_v6(&w) {
        AddressClass::Private
    } else {
        AddressClass::Public
    }
}

/// The strict policy: public addresses on any port, private ones off `daemon_ports`.
#[derive(Clone, Debug, Default)]
pub struct Strict {
    pub daemon_ports: Vec<u16>,
}

impl Strict {
    /// A name other than `localhost` and `*.localhost` (case and a trailing dot ignored).
    pub fn permits_hostname(&self, hostname: &str) -> bool {
        let host = hostname.to_ascii_lowercase();
        let host = host.strip_suffix('.').unwrap_or(&host);
        host != "localhost" && !host.ends_with(".localhost")
    }

    pub fn permits_address(&self, addr: &str, port: u16) -> bool {
        match classify(addr) {
            AddressClass::Public => true,
            AddressClass::Private => !self.daemon_ports.contains(&port),
            AddressClass::Blocked => false,
        }
    }
}

/// Checks a normalized URL's host (brackets allowed) and port before any resolver runs: a
/// literal address is classified, a name is checked by [`Strict::permits_hostname`].
pub fn check_url(host: &str, port: u16, policy: &Strict) -> Result<(), &'static str> {
    let host = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).unwrap_or(host);
    if !policy.permits_hostname(host) {
        return Err(REFUSED);
    }
    if host.parse::<IpAddr>().is_ok() && !policy.permits_address(host, port) {
        return Err(REFUSED);
    }
    Ok(())
}

/// The port a URL connects to: its own, else 443 for `https` and `wss`, else 80.
pub fn destination_port(scheme: &str, port: Option<u16>) -> u16 {
    port.unwrap_or(if matches!(scheme, "https" | "wss") { 443 } else { 80 })
}

#[cfg(test)]
mod tests;
