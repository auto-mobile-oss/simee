//! The device's network activity: open sockets per process and bytes transferred. Sockets come
//! from what the host's kernel reports of each process's file descriptors (`sim_coresim::procs`,
//! read by the caller and passed in) and are shown as `lsof -nP -i -F pcPnT` printed them.

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};

use serde::{Deserialize, Serialize};

/// One open socket.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connection {
    pub pid: i32,
    pub process: String,
    pub protocol: String,
    pub local: String,
    pub remote: String,
    pub state: String,
    /// Bytes the socket has received and sent (TCP only, and only where the platform counts them
    /// per socket); absent otherwise, so a caller that doesn't fill them still parses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_in: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_out: Option<u64>,
    /// Unix milliseconds when the socket was opened, where the platform reports it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opened: Option<u64>,
    /// The name a lookup returned for the remote address (#651), where the platform saw one;
    /// never a reverse lookup. Absent otherwise: `remote` is always the address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
}

/// Bytes a process has sent and received.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Traffic {
    pub pid: i32,
    pub process: String,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// One internet socket of a process, as the kernel reports it, before it is shown as a
/// [`Connection`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Socket {
    pub pid: i32,
    /// The process's name (`pbi_name`, up to 32 bytes: what `lsof` prints).
    pub process: String,
    pub fd: i32,
    /// The IP protocol number.
    pub protocol: i32,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    /// A TCP socket's state (`TSI_S_*`).
    pub tcp_state: Option<i32>,
    /// What the platform counted for this socket, when it did.
    pub bytes_in: Option<u64>,
    pub bytes_out: Option<u64>,
    pub opened: Option<u64>,
}

impl Connection {
    /// `socket` as `lsof` shows it: numeric addresses, `*` for an unspecified address or port, the
    /// remote end only when there is one, IPv6 addresses in brackets.
    pub fn from_socket(socket: &Socket) -> Connection {
        let remote = if socket.remote.ip().is_unspecified() && socket.remote.port() == 0 { String::new() } else { endpoint(socket.remote) };
        Connection {
            pid: socket.pid,
            process: socket.process.clone(),
            protocol: protocol(socket.protocol),
            local: endpoint(socket.local),
            remote,
            state: socket.tcp_state.map(tcp_state).unwrap_or_default(),
            bytes_in: socket.bytes_in,
            bytes_out: socket.bytes_out,
            opened: socket.opened,
            host: None,
        }
    }
}

/// The connections of `sockets`, by pid then fd (`lsof`'s order).
pub fn connections(sockets: &[Socket]) -> Vec<Connection> {
    let mut sorted: Vec<&Socket> = sockets.iter().collect();
    sorted.sort_by_key(|s| (s.pid, s.fd));
    sorted.into_iter().map(Connection::from_socket).collect()
}

fn endpoint(addr: SocketAddr) -> String {
    let host = match addr {
        _ if addr.ip().is_unspecified() => "*".to_owned(),
        SocketAddr::V4(a) => a.ip().to_string(),
        SocketAddr::V6(a) => format!("[{}]", a.ip()),
    };
    if addr.port() == 0 { format!("{host}:*") } else { format!("{host}:{}", addr.port()) }
}

/// `lsof`'s protocol names.
fn protocol(n: i32) -> String {
    match n {
        6 => "TCP".into(),
        17 => "UDP".into(),
        1 => "ICMP".into(),
        58 => "ICMPV6".into(),
        n => n.to_string(),
    }
}

/// `lsof`'s names for the TCP states (`TSI_S_*`).
fn tcp_state(state: i32) -> String {
    const NAMES: [&str; 11] = [
        "CLOSED",
        "LISTEN",
        "SYN_SENT",
        "SYN_RCVD",
        "ESTABLISHED",
        "CLOSE_WAIT",
        "FIN_WAIT_1",
        "CLOSING",
        "LAST_ACK",
        "FIN_WAIT_2",
        "TIME_WAIT",
    ];
    usize::try_from(state).ok().and_then(|i| NAMES.get(i)).map_or_else(|| format!("UNKNOWN_TCP_STATE_{state}"), |n| (*n).to_owned())
}

/// The outermost `.app` directory `executable` is in: an extension's is the app it came with.
pub fn app_dir(executable: &str) -> Option<&str> {
    executable.find(".app/").map(|i| &executable[..i + 4])
}

/// The app whose web views' file `path` is, as WebKit's networking process has it open (#5209): the
/// app's website data is in its own data container, under `Library/WebKit/<id>/WebsiteData` and
/// `Library/Caches/<id>/WebKit`.
pub fn web_view_app(path: &str) -> Option<&str> {
    let (_, library) = path.split_once("/Containers/Data/")?.1.split_once("/Library/")?;
    let (id, rest) = match library.strip_prefix("WebKit/") {
        Some(l) => l.split_once('/')?,
        None => library.strip_prefix("Caches/")?.split_once('/').filter(|(_, r)| r.starts_with("WebKit/"))?,
    };
    (id.contains('.') && !rest.is_empty()).then_some(id)
}

/// The process that owns a flow's connection to the proxy (#650).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub pid: i32,
    pub process: String,
}

/// The port of an endpoint as [`Connection`] prints it (`127.0.0.1:51000`, `[::1]:80`); `None`
/// for `*` or no endpoint.
fn port_of(endpoint: &str) -> Option<u16> {
    endpoint.rsplit_once(':').and_then(|(_, p)| p.parse().ok())
}

/// Names the process behind each proxied flow, given the flow's client port (its end of the
/// connection to the proxy) and the device's `connections`: the open TCP socket whose local port
/// is that port and whose remote port is the proxy's (`proxy_port`). A socket that is closed or
/// waiting out its close (`CLOSED`, `TIME_WAIT`) no longer owns its port, which the kernel may
/// have handed to a later connection, so it never matches. Several live sockets with that
/// port (an IPv4 and an IPv6 one) name the process only when they all belong to one. The result
/// has one entry per port, in order: `None` where no live socket (or no single process) matched.
pub fn owners(client_ports: &[u16], proxy_port: u16, connections: &[Connection]) -> Vec<Option<Owner>> {
    let live = |c: &&Connection| {
        c.protocol == "TCP" && !matches!(c.state.as_str(), "" | "CLOSED" | "TIME_WAIT" | "LISTEN") && port_of(&c.remote) == Some(proxy_port)
    };
    client_ports
        .iter()
        .map(|&port| {
            let mut found = connections.iter().filter(live).filter(|c| port_of(&c.local) == Some(port));
            let first = found.next()?;
            found.all(|c| c.pid == first.pid).then(|| Owner { pid: first.pid, process: first.process.clone() })
        })
        .collect()
}

/// Parses `lsof -nP -a -i -p <pids> -F pcPnT` field output (what [`connections`] is checked
/// against).
#[cfg(test)]
pub(crate) fn parse_lsof(text: &str) -> Vec<Connection> {
    let mut out = Vec::new();
    let (mut pid, mut process) = (0, String::new());
    let mut current: Option<Connection> = None;
    for line in text.lines() {
        let (tag, value) = line.split_at(line.len().min(1));
        match tag {
            "p" => pid = value.parse().unwrap_or(0),
            "c" => process = value.to_owned(),
            "f" => out.extend(current.take()),
            "P" => {
                out.extend(current.take());
                current = Some(Connection {
                    pid,
                    process: process.clone(),
                    protocol: value.to_owned(),
                    local: String::new(),
                    remote: String::new(),
                    state: String::new(),
                    bytes_in: None,
                    bytes_out: None,
                    opened: None,
                    host: None,
                });
            }
            "n" => {
                if let Some(c) = current.as_mut() {
                    let (local, remote) = value.split_once("->").unwrap_or((value, ""));
                    c.local = local.to_owned();
                    c.remote = remote.to_owned();
                }
            }
            "T" => {
                if let (Some(c), Some(state)) = (current.as_mut(), value.strip_prefix("ST=")) {
                    c.state = state.to_owned();
                }
            }
            _ => {}
        }
    }
    out.extend(current);
    out
}

/// Parses `nettop -P -L 1 -x -J bytes_in,bytes_out` CSV (`name.pid,in,out,`).
pub fn parse_nettop(text: &str) -> HashMap<i32, (String, u64, u64)> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let mut cols = line.split(',');
            let id = cols.next()?;
            let (name, pid) = id.rsplit_once('.')?;
            let bytes_in = cols.next()?.trim().parse().ok()?;
            let bytes_out = cols.next()?.trim().parse().ok()?;
            Some((pid.parse().ok()?, (name.to_owned(), bytes_in, bytes_out)))
        })
        .collect()
}

/// Bytes one flow of a process has moved, as `nettop` lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    pub pid: i32,
    /// The IP protocol number: 6 (TCP) or 17 (UDP).
    pub protocol: i32,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub bytes_in: u64,
    pub bytes_out: u64,
}

/// Parses `nettop -n -x -L 1 -J bytes_in,bytes_out` CSV without `-P`: a `name.pid` row per
/// process, each followed by its flows (`tcp4 <local><-><remote>,in,out,`). A flow row belongs to
/// the process row above it; a row that isn't a connected flow (a listener, a process total) is
/// skipped.
pub fn parse_nettop_flows(text: &str) -> Vec<Flow> {
    let mut pid = None;
    let mut out = Vec::new();
    for line in text.lines().skip(1) {
        let mut cols = line.split(',');
        let Some(id) = cols.next().map(str::trim) else { continue };
        let Some((head, ends)) = id.split_once(' ').filter(|(_, e)| e.contains("<->")) else {
            pid = id.rsplit_once('.').and_then(|(_, p)| p.parse().ok());
            continue;
        };
        let protocol = match head {
            "tcp4" | "tcp6" | "tcp" => 6,
            "udp4" | "udp6" | "udp" => 17,
            _ => continue,
        };
        let (Some(pid), Some((local, remote))) = (pid, ends.split_once("<->")) else { continue };
        let (Some(local), Some(remote)) = (flow_addr(local), flow_addr(remote)) else { continue };
        let (Some(bytes_in), Some(bytes_out)) =
            (cols.next().and_then(|c| c.trim().parse().ok()), cols.next().and_then(|c| c.trim().parse().ok()))
        else {
            continue;
        };
        out.push(Flow { pid, protocol, local, remote, bytes_in, bytes_out });
    }
    out
}

/// One end of a flow: `10.0.0.2:5000` or `10.0.0.2.5000`, `fe80::1%en0.5000` or `[fe80::1]:5000`;
/// `*` addresses and ports (an unconnected end) don't parse.
fn flow_addr(text: &str) -> Option<SocketAddr> {
    let text = text.trim();
    if let Ok(addr) = text.parse() {
        return Some(addr);
    }
    // The port follows the last `:` or `.`; the scope of a link-local address (`%en0`) isn't part of it.
    [':', '.'].into_iter().find_map(|sep| {
        let (host, port) = text.rsplit_once(sep)?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let host = host.split_once('%').map_or(host, |(h, _)| h);
        Some(SocketAddr::new(host.parse::<IpAddr>().ok()?, port.parse().ok()?))
    })
}

/// Reads the flows of `pids` through `nettop`: one process spawn, which lists every flow the
/// kernel keeps for those processes, so it costs what the kernel's statistics query does and is
/// run once per `connections` call.
pub fn flows(pids: &[i32]) -> Result<Vec<Flow>, String> {
    let mut args: Vec<String> = ["-n", "-x", "-L", "1", "-J", "bytes_in,bytes_out"].map(String::from).to_vec();
    for pid in pids {
        args.push("-p".into());
        args.push(pid.to_string());
    }
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    Ok(parse_nettop_flows(&crate::run("/usr/bin/nettop", &args)?))
}

/// Gives each connected socket the bytes of the flow `nettop` listed for the same process and
/// pair of ends; a socket with no such flow keeps none (the flow closed before the read, or it
/// isn't one nettop lists).
pub fn attach_flows(sockets: &mut [Socket], flows: &[Flow]) {
    let by_ends: HashMap<(i32, i32, SocketAddr, SocketAddr), &Flow> =
        flows.iter().map(|f| ((f.pid, f.protocol, f.local, f.remote), f)).collect();
    for s in sockets.iter_mut().filter(|s| !s.remote.ip().is_unspecified()) {
        if let Some(f) = by_ends.get(&(s.pid, s.protocol, s.local, s.remote)) {
            s.bytes_in = Some(f.bytes_in);
            s.bytes_out = Some(f.bytes_out);
        }
    }
}

/// When the kernel says one flow of a process was opened: a TCP source of the network statistics
/// `nettop` reads (`sim_coresim::nstat`), with its ends as the raw `sockaddr` bytes it reports.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowStart {
    pub pid: i32,
    /// The IP protocol number: 6 (TCP).
    pub protocol: i32,
    pub local: Vec<u8>,
    pub remote: Vec<u8>,
    /// `startAbsoluteTime`: when the kernel created the flow, in `mach_continuous_time` ticks
    /// (which keep counting while the host sleeps).
    pub start: u64,
}

/// The host's clocks read together, to turn a [`FlowStart::start`] into a wall-clock time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HostClock {
    /// Unix nanoseconds at `mach_continuous_time` zero. Fixed for the process by the caller, so
    /// a start converts to the same millisecond on every poll.
    pub epoch_ns: i128,
    /// `mach_timebase_info`: nanoseconds are ticks × numer / denom (125/3 on Apple silicon).
    pub numer: u64,
    pub denom: u64,
}

impl HostClock {
    /// The unix milliseconds of `ticks` on the continuous clock; none for a zero timebase or a
    /// time before the epoch.
    pub fn unix_ms_of(&self, ticks: u64) -> Option<u64> {
        if self.numer == 0 || self.denom == 0 {
            return None;
        }
        let ns = u128::from(ticks) * u128::from(self.numer) / u128::from(self.denom);
        let unix_ns = self.epoch_ns.checked_add(i128::try_from(ns).ok()?)?;
        u64::try_from(unix_ns.checked_div(1_000_000)?).ok()
    }
}

/// A BSD `sockaddr_in` or `sockaddr_in6` (`sin_len`, `sin_family`, the port in network order,
/// then the address; an IPv6 address after its 4-byte flow label), as the network statistics
/// report a flow's ends.
pub fn sockaddr(bytes: &[u8]) -> Option<SocketAddr> {
    const AF_INET: u8 = 2;
    const AF_INET6: u8 = 30;
    let port = u16::from_be_bytes([*bytes.get(2)?, *bytes.get(3)?]);
    match *bytes.get(1)? {
        AF_INET => {
            let ip: [u8; 4] = bytes.get(4..8)?.try_into().ok()?;
            Some(SocketAddr::new(IpAddr::from(ip), port))
        }
        AF_INET6 => {
            let ip: [u8; 16] = bytes.get(8..24)?.try_into().ok()?;
            Some(SocketAddr::new(IpAddr::from(ip), port))
        }
        _ => None,
    }
}

/// What names an end: an IPv4-mapped IPv6 address as IPv4, without an IPv6 scope or flow label
/// (libproc and the network statistics may spell a dual-stack socket's ends differently).
fn end_key(addr: SocketAddr) -> (IpAddr, u16) {
    (addr.ip().to_canonical(), addr.port())
}

/// Gives each socket the time the kernel says its flow was opened, from the source with the same
/// process, protocol and ends (a listener's remote end is the unspecified address on both sides);
/// a socket with no such source keeps none.
pub fn attach_opened(sockets: &mut [Socket], starts: &[FlowStart], clock: &HostClock) {
    type Key = (i32, i32, (IpAddr, u16), (IpAddr, u16));
    // The same ends can appear twice (a dual-stack socket spelled both ways, a reused port):
    // keep the earliest, the flow that has been open the longest.
    let mut by_ends: HashMap<Key, u64> = HashMap::new();
    for f in starts {
        let (Some(local), Some(remote)) = (sockaddr(&f.local), sockaddr(&f.remote)) else { continue };
        let Some(ms) = clock.unix_ms_of(f.start) else { continue };
        by_ends.entry((f.pid, f.protocol, end_key(local), end_key(remote))).and_modify(|e| *e = (*e).min(ms)).or_insert(ms);
    }
    for s in sockets.iter_mut() {
        if let Some(&opened) = by_ends.get(&(s.pid, s.protocol, end_key(s.local), end_key(s.remote))) {
            s.opened = Some(opened);
        }
    }
}

/// Traffic of the given processes, busiest first.
pub fn traffic(pids: &[i32]) -> Result<Vec<Traffic>, String> {
    let all = parse_nettop(&crate::run("/usr/bin/nettop", &["-P", "-L", "1", "-x", "-J", "bytes_in,bytes_out"])?);
    let mut out: Vec<Traffic> = pids
        .iter()
        .filter_map(|pid| all.get(pid).map(|(name, i, o)| Traffic { pid: *pid, process: name.clone(), bytes_in: *i, bytes_out: *o }))
        .collect();
    out.sort_by_key(|t| std::cmp::Reverse(t.bytes_in + t.bytes_out));
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conn(pid: i32, process: &str, local: &str, remote: &str, state: &str) -> Connection {
        Connection {
            pid,
            process: process.into(),
            protocol: "TCP".into(),
            local: local.into(),
            remote: remote.into(),
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn an_executables_app_is_the_outermost_one() {
        let app = "/d/Containers/Bundle/Application/0A/Demo.app";
        assert_eq!(app_dir(&format!("{app}/Demo")), Some(app));
        assert_eq!(app_dir(&format!("{app}/PlugIns/Share.appex/Share")), Some(app));
        assert_eq!(app_dir(&format!("{app}/Watch/W.app/W")), Some(app));
        assert_eq!(app_dir("/r/usr/libexec/nsurlsessiond"), None);
        assert_eq!(app_dir("/r/x.appex/x"), None);
    }

    #[test]
    fn a_web_view_file_names_its_app() {
        let lib = "/d/data/Containers/Data/Application/0A/Library";
        let of = |rest: &str| web_view_app(&format!("{lib}/{rest}")).map(str::to_owned);
        assert_eq!(of("WebKit/com.example.app/WebsiteData/observations.db").as_deref(), Some("com.example.app"));
        assert_eq!(of("Caches/com.example.app/WebKit/NetworkCache/x").as_deref(), Some("com.example.app"));
        assert_eq!(of("Caches/com.example.app/Cache.db"), None, "the app's own cache");
        assert_eq!(of("WebKit/WebsiteData/LocalStorage/x"), None, "names no app");
        assert_eq!(web_view_app("/Library/WebKit/com.example.app/WebsiteData/x"), None, "in no container");
    }

    #[test]
    fn owners_match_a_flow_to_the_socket_with_its_client_port() {
        let sockets = [
            conn(7, "Playground", "127.0.0.1:51000", "127.0.0.1:8888", "ESTABLISHED"),
            conn(9, "nsurlsessiond", "127.0.0.1:51001", "127.0.0.1:8888", "ESTABLISHED"),
        ];
        let got = owners(&[51001, 51000], 8888, &sockets);
        assert_eq!(got[0], Some(Owner { pid: 9, process: "nsurlsessiond".into() }));
        assert_eq!(got[1], Some(Owner { pid: 7, process: "Playground".into() }));
    }

    #[test]
    fn owners_leave_a_flow_without_a_socket_unnamed() {
        let sockets = [
            conn(7, "Playground", "127.0.0.1:51000", "127.0.0.1:8888", "ESTABLISHED"),
            // Same local port, another peer: not a connection to the proxy.
            conn(8, "other", "127.0.0.1:52000", "17.1.2.3:443", "ESTABLISHED"),
            conn(1, "launchd", "*:8888", "", "LISTEN"),
        ];
        assert_eq!(owners(&[52000, 40000], 8888, &sockets), vec![None, None]);
        assert!(owners(&[], 8888, &sockets).is_empty());
    }

    #[test]
    fn owners_ignore_a_closed_socket_that_had_the_port() {
        let closed = conn(5, "old", "127.0.0.1:51000", "127.0.0.1:8888", "TIME_WAIT");
        let reused = conn(7, "Playground", "127.0.0.1:51000", "127.0.0.1:8888", "ESTABLISHED");
        assert_eq!(owners(&[51000], 8888, std::slice::from_ref(&closed)), vec![None], "only a closed socket: no owner");
        assert_eq!(owners(&[51000], 8888, &[closed, reused]), vec![Some(Owner { pid: 7, process: "Playground".into() })]);
    }

    #[test]
    fn owners_need_one_process_when_several_sockets_share_a_port() {
        let one = |pid, local: &str| conn(pid, "p", local, "[::1]:8888", "ESTABLISHED");
        let same = [one(3, "127.0.0.1:51000"), one(3, "[::1]:51000")];
        assert_eq!(owners(&[51000], 8888, &same), vec![Some(Owner { pid: 3, process: "p".into() })]);
        let split = [one(3, "127.0.0.1:51000"), one(4, "[::1]:51000")];
        assert_eq!(owners(&[51000], 8888, &split), vec![None], "two processes: not guessed");
    }

    #[test]
    fn parses_lsof_fields() {
        let text = "p42\ncMobileSafari\nf7\nPTCP\nn10.0.0.2:5000->17.1.2.3:443\nTST=ESTABLISHED\nf8\nPUDP\nn*:5353\np43\ncnsurlsessiond\nf3\nPTCP\nn127.0.0.1:80\nTST=LISTEN\n";
        let c = parse_lsof(text);
        assert_eq!(c.len(), 3);
        assert_eq!(
            c[0],
            Connection {
                pid: 42,
                process: "MobileSafari".into(),
                protocol: "TCP".into(),
                local: "10.0.0.2:5000".into(),
                remote: "17.1.2.3:443".into(),
                state: "ESTABLISHED".into(),
                bytes_in: None,
                bytes_out: None,
                opened: None,
                host: None,
            }
        );
        assert_eq!((c[1].protocol.as_str(), c[1].local.as_str(), c[1].remote.as_str()), ("UDP", "*:5353", ""));
        assert_eq!((c[2].pid, c[2].state.as_str()), (43, "LISTEN"));
    }

    #[test]
    fn parses_nettop_csv() {
        let t = parse_nettop(",bytes_in,bytes_out,\nMobileSafari.42,1000,200,\nweird.name.7,5,6,\nbad,\n");
        assert_eq!(t.get(&42), Some(&("MobileSafari".into(), 1000, 200)));
        assert_eq!(t.get(&7), Some(&("weird.name".into(), 5, 6)));
        assert_eq!(t.len(), 2);
    }

    fn sock(pid: i32, fd: i32, protocol: i32, local: &str, remote: &str, tcp_state: Option<i32>) -> Socket {
        Socket {
            pid,
            process: format!("p{pid}"),
            fd,
            protocol,
            local: local.parse().expect("local"),
            remote: remote.parse().expect("remote"),
            tcp_state,
            bytes_in: None,
            bytes_out: None,
            opened: None,
        }
    }

    #[test]
    fn sockets_are_shown_as_lsof_shows_them_by_pid_then_fd() {
        let c = connections(&[
            sock(9, 4, 6, "[2600::bd0b]:52592", "[2620:149:a28:f000::1]:443", Some(4)),
            sock(7, 12, 17, "0.0.0.0:0", "0.0.0.0:0", None),
            sock(7, 3, 6, "127.0.0.1:80", "0.0.0.0:0", Some(1)),
            sock(9, 2, 17, "[::]:5353", "[::]:0", None),
            sock(9, 5, 6, "10.0.0.2:5000", "17.1.2.3:443", Some(3)),
            sock(9, 6, 6, "10.0.0.2:5001", "17.1.2.3:443", Some(42)),
        ]);
        let row = |c: &Connection| (c.pid, c.protocol.clone(), c.local.clone(), c.remote.clone(), c.state.clone());
        let rows: Vec<_> = c.iter().map(row).collect();
        let want = |pid, p: &str, l: &str, r: &str, s: &str| (pid, p.to_owned(), l.to_owned(), r.to_owned(), s.to_owned());
        assert_eq!(
            rows,
            vec![
                want(7, "TCP", "127.0.0.1:80", "", "LISTEN"),
                want(7, "UDP", "*:*", "", ""),
                want(9, "UDP", "*:5353", "", ""),
                want(9, "TCP", "[2600::bd0b]:52592", "[2620:149:a28:f000::1]:443", "ESTABLISHED"),
                want(9, "TCP", "10.0.0.2:5000", "17.1.2.3:443", "SYN_RCVD"),
                want(9, "TCP", "10.0.0.2:5001", "17.1.2.3:443", "UNKNOWN_TCP_STATE_42"),
            ]
        );
        assert_eq!(c[0].process, "p7");
    }

    /// Recorded on an iPhone 17 Pro (iOS 27.2) on macOS 26.6: the internet sockets of the device's
    /// processes read through libproc and, between two such reads that agreed, `lsof` over the same
    /// processes. Global addresses are rewritten into documentation ranges.
    const SOCKETS: &str = include_str!("../fixtures/ios27.2-connections.libproc.tsv");
    const LSOF_RECORDED: &str = include_str!("../fixtures/ios27.2-connections.lsof.txt");

    fn parse_sockets(text: &str) -> Vec<Socket> {
        text.lines()
            .map(|l| {
                let f: Vec<&str> = l.split('\t').collect();
                let state: i32 = f[6].parse().expect("state");
                Socket {
                    pid: f[0].parse().expect("pid"),
                    process: f[1].to_owned(),
                    fd: f[2].parse().expect("fd"),
                    protocol: f[3].parse().expect("protocol"),
                    local: f[4].parse().expect("local"),
                    remote: f[5].parse().expect("remote"),
                    tcp_state: (state >= 0).then_some(state),
                    bytes_in: None,
                    bytes_out: None,
                    opened: None,
                }
            })
            .collect()
    }

    /// `nettop -n -x -L 1 -J bytes_in,bytes_out -p <pid>...`'s layout (nettop(1); the review of #688
    /// checked it against a real `nettop` on macOS: a CSV row per process, its connections under
    /// it, a trailing comma on each row, a listener's counters empty, IPv4 ends as `a.b.c.d:port`,
    /// IPv6 ends as `addr.port`, a process name with spaces as is). The rows here are written to
    /// that layout, not recorded.
    const NETTOP_FLOWS: &str = ",bytes_in,bytes_out,
MobileSafari.42,6000,1300,
tcp4 10.0.0.2:5000<->17.1.2.3:443,5120,1034,
tcp6 [2600::bd0b]:52592<->[2620:149:a28:f000::1]:443,880,266,
tcp4 *:8080<->*:*,,,
udp4 10.0.0.2:5353<->224.0.0.251:5353,10,20,
Google Chrome H.96918,3,4,
tcp6 2620:149:a28:f000::5.52600<->2620:149:a28:f000::1.443,30,40,
nsurlsessiond.43,7,8,
tcp4 10.0.0.2:5000<->17.1.2.3:443,7,8,
";

    #[test]
    fn nettop_flows_belong_to_the_process_row_above_them() {
        let flows = parse_nettop_flows(NETTOP_FLOWS);
        let got: Vec<(i32, i32, String, String, u64, u64)> =
            flows.iter().map(|f| (f.pid, f.protocol, f.local.to_string(), f.remote.to_string(), f.bytes_in, f.bytes_out)).collect();
        let want = |pid, p, l: &str, r: &str, i, o| (pid, p, l.to_owned(), r.to_owned(), i, o);
        assert_eq!(
            got,
            vec![
                want(42, 6, "10.0.0.2:5000", "17.1.2.3:443", 5120, 1034),
                want(42, 6, "[2600::bd0b]:52592", "[2620:149:a28:f000::1]:443", 880, 266),
                want(42, 17, "10.0.0.2:5353", "224.0.0.251:5353", 10, 20),
                want(96918, 6, "[2620:149:a28:f000::5]:52600", "[2620:149:a28:f000::1]:443", 30, 40),
                want(43, 6, "10.0.0.2:5000", "17.1.2.3:443", 7, 8),
            ],
            "the process totals and the listener are not flows"
        );
    }

    #[test]
    fn a_flows_ends_are_read_in_each_spelling_nettop_and_netstat_use() {
        let addr = |t: &str| flow_addr(t).map(|a| a.to_string());
        assert_eq!(addr("10.0.0.2:5000").as_deref(), Some("10.0.0.2:5000"));
        assert_eq!(addr("10.0.0.2.5000").as_deref(), Some("10.0.0.2:5000"));
        assert_eq!(addr("fe80::1%en0.5000").as_deref(), Some("[fe80::1]:5000"));
        assert_eq!(addr("2620:149:a28:f000::1.443").as_deref(), Some("[2620:149:a28:f000::1]:443"));
        assert_eq!(addr("[::1]:80").as_deref(), Some("[::1]:80"));
        assert_eq!(addr("*:*"), None);
        assert_eq!(addr("*.8080"), None);
        assert_eq!(parse_nettop_flows(",bytes_in,bytes_out,\n"), []);
        assert_eq!(
            parse_nettop_flows("tcp4 1.2.3.4:5<->6.7.8.9:10,1,2,\n"),
            [],
            "no process row above the flow, and the header is line one"
        );
    }

    #[test]
    fn sockets_take_the_bytes_of_their_own_flow() {
        let mut sockets = vec![
            sock(42, 7, 6, "10.0.0.2:5000", "17.1.2.3:443", Some(4)),
            sock(43, 7, 6, "10.0.0.2:5000", "17.1.2.3:443", Some(4)),
            sock(42, 8, 6, "10.0.0.2:5001", "17.1.2.3:443", Some(4)),
            sock(42, 9, 17, "10.0.0.2:5353", "224.0.0.251:5353", None),
            sock(42, 3, 6, "0.0.0.0:8080", "0.0.0.0:0", Some(1)),
        ];
        attach_flows(&mut sockets, &parse_nettop_flows(NETTOP_FLOWS));
        let rows = connections(&sockets);
        let counted: Vec<(i32, &str, Option<u64>, Option<u64>)> =
            rows.iter().map(|c| (c.pid, c.local.as_str(), c.bytes_in, c.bytes_out)).collect();
        assert_eq!(
            counted,
            [
                (42, "*:8080", None, None),
                (42, "10.0.0.2:5000", Some(5120), Some(1034)),
                (42, "10.0.0.2:5001", None, None),
                (42, "10.0.0.2:5353", Some(10), Some(20)),
                (43, "10.0.0.2:5000", Some(7), Some(8)),
            ],
            "the pid is part of the key (two processes may share ends), a socket with no flow keeps none, a listener has none"
        );
    }

    /// Hex as NetworkStatistics prints a `localAddress` or `remoteAddress` (`0x1002…`).
    fn hex(text: &str) -> Vec<u8> {
        let text = text.trim_start_matches("0x");
        (0..text.len()).step_by(2).map(|i| u8::from_str_radix(&text[i..i + 2], 16).expect("hex")).collect()
    }

    /// `[::1]:port` as a 28-byte `sockaddr_in6`.
    fn v6_loopback(port: u16) -> Vec<u8> {
        let mut b = vec![28, 30];
        b.extend(port.to_be_bytes());
        b.extend([0; 4]);
        b.extend(std::net::Ipv6Addr::LOCALHOST.octets());
        b.extend([0; 4]);
        b
    }

    /// Captured on an M3 Max (evidence/649-nstat-host-sockets.txt): a host process that took the
    /// wall clock (1796078870579), then connected 127.0.0.1:58516 to 127.0.0.1:8787 and
    /// [::1]:58517 to its own listener [::1]:58515; the probe read the sources 1.55 s later.
    const READ_TICKS: u64 = 22_018_030_218_545;
    const READ_UNIX_MS: i128 = 1_796_078_872_131;
    const CLOCK: HostClock = HostClock { epoch_ns: READ_UNIX_MS * 1_000_000 - READ_TICKS as i128 * 125 / 3, numer: 125, denom: 3 };

    fn captured() -> Vec<FlowStart> {
        let start = |local, remote, start| FlowStart { pid: 52118, protocol: 6, local, remote, start };
        vec![
            start(hex("0x1002e4947f0000010000000000000000"), hex("0x100222537f0000010000000000000000"), 22_017_993_090_360),
            start(v6_loopback(58517), v6_loopback(58515), 22_017_993_093_672),
            start(v6_loopback(58515), v6_loopback(58517), 22_017_993_094_800),
            start(v6_loopback(58515), hex("0x1c1e0000000000000000000000000000000000000000000000000000"), 22_017_992_983_885),
        ]
    }

    #[test]
    fn a_flows_ends_are_read_from_the_sockaddrs_the_network_statistics_report() {
        let addr = |b: &[u8]| sockaddr(b).map(|a| a.to_string());
        assert_eq!(addr(&hex("0x1002e4947f0000010000000000000000")).as_deref(), Some("127.0.0.1:58516"));
        assert_eq!(addr(&hex("0x1002c746c0a8017f0000000000000000")).as_deref(), Some("192.168.1.127:51014"), "apsd's, from a simulator");
        assert_eq!(addr(&v6_loopback(58517)).as_deref(), Some("[::1]:58517"));
        assert_eq!(addr(&hex("0x1c1e0000000000000000000000000000000000000000000000000000")).as_deref(), Some("[::]:0"));
        assert_eq!(addr(&[]), None);
        assert_eq!(addr(&hex("0x1002e494")), None, "cut short");
        assert_eq!(addr(&hex("0x1001e4947f0000010000000000000000")), None, "AF_UNIX");
    }

    #[test]
    fn two_flows_with_the_same_ends_give_the_earliest_open_time() {
        let mut starts = captured();
        let mut early = starts[0].clone();
        early.start -= 10_000_000;
        starts.insert(0, early);
        starts.push(starts[1].clone());
        let mut sockets = vec![sock(52118, 4, 6, "127.0.0.1:58516", "127.0.0.1:8787", None)];
        attach_opened(&mut sockets, &starts, &CLOCK);
        assert_eq!(sockets[0].opened, CLOCK.unix_ms_of(starts[0].start));
    }

    #[test]
    fn a_start_reads_as_the_wall_clock_time_it_was_on_the_continuous_clock() {
        // The connect came 5 ms after the process read the wall clock.
        assert_eq!(CLOCK.unix_ms_of(22_017_993_090_360), Some(1_796_078_870_583));
        assert_eq!(CLOCK.unix_ms_of(READ_TICKS), Some(READ_UNIX_MS as u64));
        assert_eq!(HostClock { numer: 0, ..CLOCK }.unix_ms_of(1), None);
        assert_eq!(HostClock { epoch_ns: -5_000_000, ..CLOCK }.unix_ms_of(0), None, "before the epoch");
        // The same ticks give the same time however often they are converted.
        let a = CLOCK.unix_ms_of(22_017_993_090_360);
        assert!((0..100).all(|_| CLOCK.unix_ms_of(22_017_993_090_360) == a));
    }

    #[test]
    fn sockets_take_the_open_time_of_their_own_flow() {
        let mut sockets = vec![
            sock(52118, 3, 6, "[::1]:58515", "[::]:0", Some(1)),
            sock(52118, 4, 6, "127.0.0.1:58516", "127.0.0.1:8787", Some(4)),
            sock(52118, 5, 6, "[::1]:58517", "[::1]:58515", Some(4)),
            sock(52118, 6, 17, "127.0.0.1:58516", "127.0.0.1:8787", None),
            sock(52119, 7, 6, "127.0.0.1:58516", "127.0.0.1:8787", Some(4)),
            sock(52118, 8, 6, "127.0.0.1:58520", "127.0.0.1:8787", Some(4)),
        ];
        attach_opened(&mut sockets, &captured(), &CLOCK);
        let opened: Vec<(i32, i32, Option<u64>)> = sockets.iter().map(|s| (s.pid, s.fd, s.opened)).collect();
        assert_eq!(
            opened,
            [
                (52118, 3, Some(1_796_078_870_579)),
                (52118, 4, Some(1_796_078_870_583)),
                (52118, 5, Some(1_796_078_870_584)),
                (52118, 6, None),
                (52119, 7, None),
                (52118, 8, None),
            ],
            "the listener has its own; protocol and pid are part of the key; a socket with no source keeps none"
        );
        assert_eq!(connections(&sockets)[1].opened, Some(1_796_078_870_583), "the row carries it");
    }

    #[test]
    fn a_dual_stack_socket_matches_its_flow_whichever_way_its_ends_are_spelled() {
        let mut mapped = vec![sock(52118, 4, 6, "[::ffff:127.0.0.1]:58516", "[::ffff:127.0.0.1]:8787", Some(4))];
        attach_opened(&mut mapped, &captured(), &CLOCK);
        assert_eq!(mapped[0].opened, Some(1_796_078_870_583));
    }

    #[test]
    fn counters_are_left_out_of_the_json_when_unknown_and_older_rows_still_parse() {
        let none = &connections(&[sock(1, 1, 6, "1.2.3.4:5", "6.7.8.9:10", Some(4))])[0];
        let json = serde_json::to_value(none).expect("json");
        assert!(json.get("bytes_in").is_none() && json.get("bytes_out").is_none() && json.get("opened").is_none(), "{json}");
        let old = r#"{"pid":1,"process":"p","protocol":"TCP","local":"a","remote":"b","state":"ESTABLISHED"}"#;
        assert_eq!(serde_json::from_str::<Connection>(old).expect("old row").bytes_in, None);
        let mut full = none.clone();
        (full.bytes_in, full.bytes_out, full.opened) = (Some(5), Some(6), Some(1_700_000_000_000));
        let json = serde_json::to_value(&full).expect("json");
        assert_eq!((&json["bytes_in"], &json["bytes_out"], &json["opened"]), (&5.into(), &6.into(), &1_700_000_000_000u64.into()));
        assert_eq!(serde_json::from_value::<Connection>(json).expect("round trip"), full);
    }

    #[test]
    fn the_recorded_sockets_match_what_lsof_printed() {
        let ours = connections(&parse_sockets(SOCKETS));
        let theirs = parse_lsof(LSOF_RECORDED);
        assert!(ours.len() >= 10, "{} sockets", ours.len());
        assert_eq!(ours, theirs);
    }
}
