//! The names of a run that was given its own `dns`: those its `hosts` answer before anyone is asked, and the servers
//! to ask in place of the host's resolver. One for the libraries' `getaddrinfo` on both hosts and, through
//! `Natives.dnsAddresses` and `Natives.dnsAnswer`, for the app's Java.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::sync::OnceLock;
use std::time::Duration;

const A: u16 = 1;
const AAAA: u16 = 28;
/// How long one server has to answer.
const WAIT: Duration = Duration::from_secs(2);

#[derive(Debug, Default, PartialEq)]
pub struct Config {
    /// Each name in lower case, without a final dot.
    hosts: Vec<(String, IpAddr)>,
    servers: Vec<SocketAddr>,
}

static CONFIG: OnceLock<Config> = OnceLock::new();

/// What is asked about a name that the run's `dns` answers: false when the lookup fails.
pub type Gate = fn(&str, &[IpAddr]) -> bool;
static GATE: OnceLock<Gate> = OnceLock::new();

/// The lines `host NAME ADDRESS` and `server ADDRESS:PORT`; any other is left out.
pub fn parse(text: &str) -> Config {
    let mut config = Config::default();
    for line in text.lines() {
        match line.split(' ').collect::<Vec<_>>()[..] {
            ["host", name, address] => config.hosts.extend(address.parse().ok().map(|a| (plain(name), a))),
            ["server", at] => config.servers.extend(at.parse::<SocketAddr>().ok()),
            _ => {}
        }
    }
    config
}

pub fn set(config: Config, gate: Gate) {
    let _ = CONFIG.set(config);
    let _ = GATE.set(gate);
}

fn plain(name: &str) -> String {
    name.strip_suffix('.').unwrap_or(name).to_ascii_lowercase()
}

/// The addresses of a name by the run's `dns`, none when it has none; `None` when the host is to be asked, as for an
/// address in numbers and for this machine's own name.
pub fn lookup(name: &str) -> Option<Vec<IpAddr>> {
    gated(looked_up(CONFIG.get()?, name)?, GATE.get(), &plain(name)).into()
}

/// `found`, or nothing when the gate fails the lookup.
fn gated(found: Vec<IpAddr>, gate: Option<&Gate>, name: &str) -> Vec<IpAddr> {
    if gate.is_some_and(|g| !g(name, &found)) { Vec::new() } else { found }
}

fn looked_up(config: &Config, name: &str) -> Option<Vec<IpAddr>> {
    let name = plain(name);
    if name.is_empty() || name == "localhost" || name == "ip6-localhost" || name.parse::<IpAddr>().is_ok() {
        return None;
    }
    let listed: Vec<IpAddr> = config.hosts.iter().filter(|h| h.0 == name).map(|h| h.1).collect();
    if !listed.is_empty() || config.servers.is_empty() {
        return (!listed.is_empty()).then_some(listed);
    }
    let of = |kind| question(&name, kind).and_then(|q| asked(&config.servers, &q)).map(|a| addresses(&a)).unwrap_or_default();
    let mut all = of(AAAA);
    all.extend(of(A));
    Some(all)
}

/// The DNS message that answers a question for `name`, of records of `kind`: by the run's `dns`, else by the host's
/// resolver. A server's own answer is passed on as it is. Empty when nobody answers.
pub fn answer(name: &str, kind: u16) -> Vec<u8> {
    let none = Config::default();
    answered(CONFIG.get().unwrap_or(&none), name, kind)
}

fn answered(config: &Config, name: &str, kind: u16) -> Vec<u8> {
    let Some(mut message) = question(&plain(name), kind) else { return Vec::new() };
    let mut listed: Vec<IpAddr> = config.hosts.iter().filter(|h| h.0 == plain(name)).map(|h| h.1).collect();
    let failed = (!listed.is_empty() || !config.servers.is_empty()) && GATE.get().is_some_and(|g| !g(&plain(name), &listed));
    if failed {
        listed.clear();
    }
    let found = if failed || !listed.is_empty() {
        listed
    } else if !config.servers.is_empty() {
        return asked(&config.servers, &message).unwrap_or_default();
    } else {
        (name, 0).to_socket_addrs().map(|all| all.map(|a| a.ip()).collect()).unwrap_or_default()
    };
    // A response, with recursion; "no such name" when there is no address at all.
    message[2] = 0x81;
    message[3] = if found.is_empty() { 0x83 } else { 0x80 };
    let mut records = 0u16;
    for address in found {
        let data = match address {
            IpAddr::V4(a) if kind == A => a.octets().to_vec(),
            IpAddr::V6(a) if kind == AAAA => a.octets().to_vec(),
            _ => continue,
        };
        // The question's name, this kind, the internet, for a minute.
        message.extend([0xc0, 12]);
        message.extend(kind.to_be_bytes());
        message.extend([0, 1, 0, 0, 0, 60]);
        message.extend((data.len() as u16).to_be_bytes());
        message.extend(data);
        records += 1;
    }
    message[6..8].copy_from_slice(&records.to_be_bytes());
    message
}

/// A question for one name; `None` for one DNS can't carry.
fn question(name: &str, kind: u16) -> Option<Vec<u8>> {
    // Its number, "recursion desired", one question.
    let id = (std::process::id() as u16) ^ kind;
    let mut message = id.to_be_bytes().to_vec();
    message.extend([1, 0, 0, 1, 0, 0, 0, 0, 0, 0]);
    for label in name.split('.') {
        let length = u8::try_from(label.len()).ok().filter(|n| (1..64).contains(n))?;
        message.push(length);
        message.extend(label.as_bytes());
    }
    message.push(0);
    message.extend(kind.to_be_bytes());
    message.extend([0, 1]);
    (message.len() <= 12 + 255 + 4).then_some(message)
}

/// The first server's answer to the question, over UDP, or over TCP when it says it was cut off.
fn asked(servers: &[SocketAddr], question: &[u8]) -> Option<Vec<u8>> {
    let answers = |m: &[u8]| m.len() >= 12 && m[..2] == question[..2] && m[2] & 0x80 != 0;
    for &server in servers {
        let udp = || -> std::io::Result<Vec<u8>> {
            let any: IpAddr = if server.is_ipv4() { Ipv4Addr::UNSPECIFIED.into() } else { Ipv6Addr::UNSPECIFIED.into() };
            let socket = UdpSocket::bind((any, 0))?;
            socket.set_read_timeout(Some(WAIT))?;
            socket.connect(server)?;
            socket.send(question)?;
            let mut to = vec![0; 4096];
            let n = socket.recv(&mut to)?;
            to.truncate(n);
            Ok(to)
        };
        let tcp = || -> std::io::Result<Vec<u8>> {
            let mut stream = TcpStream::connect_timeout(&server, WAIT)?;
            stream.set_read_timeout(Some(WAIT))?;
            stream.write_all(&[&(question.len() as u16).to_be_bytes(), question].concat())?;
            let mut length = [0; 2];
            stream.read_exact(&mut length)?;
            let mut to = vec![0; usize::from(u16::from_be_bytes(length))];
            stream.read_exact(&mut to)?;
            Ok(to)
        };
        let Some(mut got) = udp().ok().filter(|m| answers(m)) else { continue };
        if got[2] & 2 != 0 {
            let Some(whole) = tcp().ok().filter(|m| answers(m)) else { continue };
            got = whole;
        }
        return Some(got);
    }
    None
}

/// Where the name that starts at `at` ends. A pointer to an earlier name ends it.
fn after_name(message: &[u8], mut at: usize) -> Option<usize> {
    loop {
        let length = *message.get(at)?;
        match length & 0xc0 {
            0 if length == 0 => return Some(at + 1),
            0 => at += 1 + usize::from(length),
            0xc0 => return Some(at + 2),
            _ => return None,
        }
    }
}

/// The addresses of an answer's A and AAAA records, as far as it can be read.
fn addresses(message: &[u8]) -> Vec<IpAddr> {
    let number = |at: usize| message.get(at..at + 2).map(|b| u16::from_be_bytes([b[0], b[1]]));
    let mut found = Vec::new();
    let mut read = || -> Option<()> {
        let mut at = 12;
        for _ in 0..number(4)? {
            at = after_name(message, at)? + 4;
        }
        for _ in 0..number(6)? {
            at = after_name(message, at)?;
            let (kind, length) = (number(at)?, usize::from(number(at + 8)?));
            let data = message.get(at + 10..at + 10 + length)?;
            match (kind, <[u8; 4]>::try_from(data), <[u8; 16]>::try_from(data)) {
                (A, Ok(a), _) => found.push(Ipv4Addr::from(a).into()),
                (AAAA, _, Ok(a)) => found.push(Ipv6Addr::from(a).into()),
                _ => {}
            }
            at += 10 + length;
        }
        Some(())
    };
    let _ = read();
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().expect("an address")
    }

    #[test]
    fn a_listed_name_is_answered_before_any_server() {
        let config = parse("host Api.Example.com. 127.0.0.1\nserver 192.0.2.1:53\nnonsense\nhost bad x\n");
        assert_eq!(
            config,
            Config { hosts: vec![("api.example.com".into(), ip("127.0.0.1"))], servers: vec!["192.0.2.1:53".parse().expect("one")] }
        );
        assert_eq!(looked_up(&config, "API.example.com"), Some(vec![ip("127.0.0.1")]));
        for here in ["localhost", "10.0.0.1", "::1", ""] {
            assert_eq!(looked_up(&config, here), None, "{here}");
        }
        assert_eq!(addresses(&answered(&config, "api.example.com", A)), [ip("127.0.0.1")]);
        // A name with an IPv4 address alone exists, and has no IPv6 one.
        let six = answered(&config, "api.example.com", AAAA);
        assert_eq!((addresses(&six), six[3] & 0xf), (Vec::new(), 0));
        // Without servers, any other name is the host's to answer.
        assert_eq!(looked_up(&parse("host a.test ::1"), "b.test"), None);
    }

    #[test]
    fn a_server_is_asked_for_both_kinds() {
        let server = UdpSocket::bind("127.0.0.1:0").expect("a port");
        let at = server.local_addr().expect("bound");
        let answering = std::thread::spawn(move || {
            let mut q = [0; 512];
            for _ in 0..2 {
                let (n, from) = server.recv_from(&mut q).expect("asked");
                let kind = u16::from_be_bytes([q[n - 4], q[n - 3]]);
                let listed =
                    Config { hosts: vec![("x.test".into(), ip("10.1.2.3")), ("x.test".into(), ip("fd00::1"))], servers: Vec::new() };
                let mut a = answered(&listed, "x.test", kind);
                a[..2].copy_from_slice(&q[..2]);
                server.send_to(&a, from).expect("answered");
            }
        });
        let config = Config { hosts: Vec::new(), servers: vec![at] };
        assert_eq!(looked_up(&config, "x.test"), Some(vec![ip("fd00::1"), ip("10.1.2.3")]));
        answering.join().expect("both were asked");
    }

    #[test]
    fn what_is_cut_off_or_wrong_gives_no_address_and_no_panic() {
        let listed = parse("host a.test 10.0.0.1");
        let whole = answered(&listed, "a.test", A);
        for end in 0..whole.len() {
            assert!(addresses(&whole[..end]).is_empty(), "{end}");
        }
        let mut counts = whole.clone();
        counts[6] = 0xff;
        assert_eq!(addresses(&counts), [ip("10.0.0.1")]);
        assert!(question("a..b", A).is_none() && question(&"a".repeat(64), A).is_none() && question(&["a"; 200].join("."), A).is_none());
    }
}
