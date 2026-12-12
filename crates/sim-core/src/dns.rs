//! DNS as the Network requests stream shows it (#651): which name an app resolved to the address
//! a socket connects to, and each lookup as a row of its own.
//!
//! - [`parse`] reads one DNS message (RFC 1035 §4): its question, and its A, AAAA and CNAME
//!   answers. Compression pointers must point backward, so a name always ends; truncated or
//!   malformed input is an [`Error`], never a panic.
//! - [`DnsLog`] is what emu's NAT keeps: the raw queries and answers that crossed it, a bounded ring
//!   of reused buffers (no allocation per packet once the ring is full), parsed only when asked
//!   for. Its [`DnsLog::report`] is simee's `network dns` console reply: one [`Lookup`] a line.
//! - [`NameMap`] maps an address back to the names resolved to it, with each answer's TTL, the
//!   most recent first, and a cap on its entries.
//! - [`mdns_responder`] reads the lines Apple's `mDNSResponder` logs for a lookup, for iOS devices,
//!   whose processes resolve through the host's `mDNSResponder`.
//!
//! A name here is only ever one a lookup asked for: nothing is reverse-resolved.
use std::collections::HashMap;
use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddrV4};

/// Why a message couldn't be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// It ends before a field it says is there.
    Truncated,
    /// A field is impossible: a forward or looping pointer, a name over 255 bytes, a reserved
    /// label type, an A record that isn't 4 bytes.
    Malformed(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Truncated => f.write_str("truncated DNS message"),
            Error::Malformed(why) => write!(f, "malformed DNS message: {why}"),
        }
    }
}

impl std::error::Error for Error {}

pub const TYPE_A: u16 = 1;
pub const TYPE_CNAME: u16 = 5;
pub const TYPE_AAAA: u16 = 28;

/// Record types by name, as reports print them (others print as `TYPE<n>`, RFC 3597).
const TYPES: &[(u16, &str)] = &[
    (1, "A"),
    (2, "NS"),
    (5, "CNAME"),
    (6, "SOA"),
    (12, "PTR"),
    (15, "MX"),
    (16, "TXT"),
    (28, "AAAA"),
    (33, "SRV"),
    (64, "SVCB"),
    (65, "HTTPS"),
    (255, "ANY"),
];

/// Response codes by name (RFC 1035, 2136); others print as `RCODE<n>`.
const RCODES: &[(u8, &str)] = &[(0, "NOERROR"), (1, "FORMERR"), (2, "SERVFAIL"), (3, "NXDOMAIN"), (4, "NOTIMP"), (5, "REFUSED")];

/// A record type's name: `A`, `AAAA`, `HTTPS`, or `TYPE<n>`.
pub fn type_name(t: u16) -> String {
    TYPES.iter().find(|(n, _)| *n == t).map_or_else(|| format!("TYPE{t}"), |(_, s)| (*s).to_owned())
}

/// [`type_name`] read back.
pub fn type_from_name(s: &str) -> Option<u16> {
    TYPES.iter().find(|(_, n)| *n == s).map(|(t, _)| *t).or_else(|| s.strip_prefix("TYPE")?.parse().ok())
}

/// A response code's name: `NOERROR`, `NXDOMAIN`, or `RCODE<n>`.
pub fn rcode_name(r: u8) -> String {
    RCODES.iter().find(|(n, _)| *n == r).map_or_else(|| format!("RCODE{r}"), |(_, s)| (*s).to_owned())
}

/// [`rcode_name`] read back.
pub fn rcode_from_name(s: &str) -> Option<u8> {
    RCODES.iter().find(|(_, n)| *n == s).map(|(r, _)| *r).or_else(|| s.strip_prefix("RCODE")?.parse().ok())
}

/// An answer's data: the kinds that say where a name points.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Data {
    A(Ipv4Addr),
    Aaaa(Ipv6Addr),
    Cname(String),
}

impl Data {
    /// The address, for an A or AAAA answer.
    pub fn addr(&self) -> Option<IpAddr> {
        match self {
            Data::A(a) => Some(IpAddr::V4(*a)),
            Data::Aaaa(a) => Some(IpAddr::V6(*a)),
            Data::Cname(_) => None,
        }
    }
}

/// One answer record of a kind [`Data`] holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub name: String,
    pub ttl: u32,
    pub data: Data,
}

/// One DNS message: its header's id, whether it is a response and its code, its first question,
/// and the answers of the kinds [`Data`] holds (others are skipped, bounds-checked all the same).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub id: u16,
    pub response: bool,
    pub rcode: u8,
    /// The first question's name and type (a message has one in practice).
    pub question: Option<(String, u16)>,
    pub answers: Vec<Answer>,
}

const HEADER: usize = 12;
/// The longest name on the wire (RFC 1035 §2.3.4).
const MAX_NAME: usize = 255;

fn u16_at(msg: &[u8], at: usize) -> Result<u16, Error> {
    let b = msg.get(at..at + 2).ok_or(Error::Truncated)?;
    Ok(u16::from_be_bytes([b[0], b[1]]))
}

fn u32_at(msg: &[u8], at: usize) -> Result<u32, Error> {
    let b = msg.get(at..at + 4).ok_or(Error::Truncated)?;
    Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
}

/// The name at `at`, in presentation form without the final dot (the root is `.`), and where the
/// field after it starts. A label's dot, backslash, space and unprintable bytes are escaped
/// (`\.`, `\\`, `\032`), so a name is one whitespace-free word.
fn read_name(msg: &[u8], at: usize) -> Result<(String, usize), Error> {
    let mut name = String::new();
    let mut pos = at;
    let mut end = None;
    let mut wire_len = 1;
    loop {
        let len = *msg.get(pos).ok_or(Error::Truncated)?;
        match len & 0xc0 {
            0x00 if len == 0 => {
                let end = end.unwrap_or(pos + 1);
                if name.is_empty() {
                    name.push('.');
                } else {
                    name.pop();
                }
                return Ok((name, end));
            }
            0x00 => {
                let label = msg.get(pos + 1..pos + 1 + usize::from(len)).ok_or(Error::Truncated)?;
                wire_len += 1 + label.len();
                if wire_len > MAX_NAME {
                    return Err(Error::Malformed("name longer than 255 bytes"));
                }
                for &b in label {
                    match b {
                        b'.' | b'\\' => {
                            name.push('\\');
                            name.push(char::from(b));
                        }
                        0x21..=0x7e => name.push(char::from(b)),
                        _ => {
                            let _ = write!(name, "\\{b:03}");
                        }
                    }
                }
                name.push('.');
                pos += 1 + label.len();
            }
            0xc0 => {
                let lo = *msg.get(pos + 1).ok_or(Error::Truncated)?;
                let target = usize::from(len & 0x3f) << 8 | usize::from(lo);
                // Strictly backward: every jump lowers `pos`, so the walk ends.
                if target >= pos {
                    return Err(Error::Malformed("compression pointer that doesn't point backward"));
                }
                end.get_or_insert(pos + 2);
                pos = target;
            }
            _ => return Err(Error::Malformed("reserved label type")),
        }
    }
}

/// Reads one DNS message.
pub fn parse(msg: &[u8]) -> Result<Message, Error> {
    if msg.len() < HEADER {
        return Err(Error::Truncated);
    }
    let id = u16_at(msg, 0)?;
    let flags = u16_at(msg, 2)?;
    let qdcount = u16_at(msg, 4)?;
    let ancount = u16_at(msg, 6)?;
    let mut pos = HEADER;
    let mut question = None;
    for _ in 0..qdcount {
        let (name, next) = read_name(msg, pos)?;
        let qtype = u16_at(msg, next)?;
        u16_at(msg, next + 2)?;
        pos = next + 4;
        question.get_or_insert((name, qtype));
    }
    let mut answers = Vec::new();
    for _ in 0..ancount {
        let (name, next) = read_name(msg, pos)?;
        let rtype = u16_at(msg, next)?;
        let ttl = u32_at(msg, next + 4)?;
        let rdlen = usize::from(u16_at(msg, next + 8)?);
        let rdata_at = next + 10;
        let rdata = msg.get(rdata_at..rdata_at + rdlen).ok_or(Error::Truncated)?;
        pos = rdata_at + rdlen;
        let data = match rtype {
            TYPE_A => Data::A(<[u8; 4]>::try_from(rdata).map_err(|_| Error::Malformed("A record not 4 bytes"))?.into()),
            TYPE_AAAA => Data::Aaaa(<[u8; 16]>::try_from(rdata).map_err(|_| Error::Malformed("AAAA record not 16 bytes"))?.into()),
            TYPE_CNAME => {
                let (target, after) = read_name(msg, rdata_at)?;
                if after > pos {
                    return Err(Error::Malformed("CNAME runs past its record"));
                }
                Data::Cname(target)
            }
            _ => continue,
        };
        answers.push(Answer { name, ttl, data });
    }
    Ok(Message { id, response: flags & 0x8000 != 0, rcode: (flags & 0x000f) as u8, question, answers })
}

/// One lookup: the name and type asked for, when it was asked and answered (unix ms on the
/// host's clock; either can be missing when the log lost the other half), the answer's code and
/// its A, AAAA and CNAME records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lookup {
    /// The message id the query and its answer share.
    pub id: u16,
    pub asked_ms: Option<u64>,
    pub answered_ms: Option<u64>,
    pub name: String,
    pub qtype: u16,
    pub rcode: Option<u8>,
    pub answers: Vec<Answer>,
}

impl Lookup {
    /// When it happened: asked, or else answered.
    pub fn at_ms(&self) -> u64 {
        self.asked_ms.or(self.answered_ms).unwrap_or_default()
    }

    /// The addresses returned.
    pub fn addrs(&self) -> impl Iterator<Item = IpAddr> + '_ {
        self.answers.iter().filter_map(|a| a.data.addr())
    }

    /// The report line: `dns <id> <asked|-> <answered|-> <type> <rcode|-> <name> [<TYPE>=<value>/<ttl>]...`.
    pub fn line(&self) -> String {
        let ms = |t: Option<u64>| t.map_or_else(|| "-".to_owned(), |t| t.to_string());
        let mut s = format!(
            "dns {} {} {} {} {} {}",
            self.id,
            ms(self.asked_ms),
            ms(self.answered_ms),
            type_name(self.qtype),
            self.rcode.map_or_else(|| "-".to_owned(), rcode_name),
            self.name
        );
        for a in &self.answers {
            let _ = match &a.data {
                Data::A(ip) => write!(s, " A={ip}/{}", a.ttl),
                Data::Aaaa(ip) => write!(s, " AAAA={ip}/{}", a.ttl),
                Data::Cname(n) => write!(s, " CNAME={n}/{}", a.ttl),
            };
        }
        s
    }

    /// The lookups in a report; lines that aren't one (the console's `OK`) are skipped.
    pub fn parse_report(report: &str) -> Vec<Lookup> {
        report.lines().filter_map(Lookup::parse_line).collect()
    }

    fn parse_line(line: &str) -> Option<Lookup> {
        let mut w = line.split_whitespace();
        if w.next()? != "dns" {
            return None;
        }
        let ms = |s: &str| if s == "-" { Some(None) } else { s.parse().ok().map(Some) };
        let id = w.next()?.parse().ok()?;
        let asked_ms = ms(w.next()?)?;
        let answered_ms = ms(w.next()?)?;
        let qtype = type_from_name(w.next()?)?;
        let rcode = match w.next()? {
            "-" => None,
            r => Some(rcode_from_name(r)?),
        };
        let name = w.next()?.to_owned();
        let mut answers = Vec::new();
        // A line doesn't carry each answer's owner: it's the name asked for, then each CNAME's
        // target in turn, as a resolver orders a chain.
        let mut owner = name.clone();
        for a in w {
            let (kind, rest) = a.split_once('=')?;
            let (value, ttl) = rest.rsplit_once('/')?;
            let data = match kind {
                "A" => Data::A(value.parse().ok()?),
                "AAAA" => Data::Aaaa(value.parse().ok()?),
                "CNAME" => Data::Cname(value.to_owned()),
                _ => return None,
            };
            let next = match &data {
                Data::Cname(target) => target.clone(),
                _ => owner.clone(),
            };
            answers.push(Answer { name: std::mem::replace(&mut owner, next), ttl: ttl.parse().ok()?, data });
        }
        Some(Lookup { id, asked_ms, answered_ms, name, qtype, rcode, answers })
    }
}

/// One message in a [`DnsLog`]: when, the guest's end, which way, and its bytes (up to
/// [`DnsLog::SLOT_BYTES`]; its buffer is reused once the ring wraps).
#[derive(Clone, Debug, PartialEq, Eq)]
struct Slot {
    at_ms: u64,
    guest: SocketAddrV4,
    response: bool,
    bytes: Vec<u8>,
}

/// The DNS messages that crossed emu's NAT, raw, newest last: [`DnsLog::SLOTS`] of them, each
/// buffer reused once the ring is full, so recording one is a copy and never an allocation
/// after the first [`DnsLog::SLOTS`]. Parsed only when [`DnsLog::lookups`] is asked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DnsLog {
    slots: Vec<Slot>,
    /// The slot the next message replaces once `slots` is full.
    next: usize,
}

impl DnsLog {
    /// Messages kept: the last 512 (256 lookups of a query and an answer).
    pub const SLOTS: usize = 512;
    /// Bytes kept of each: EDNS's recommended UDP size (DNS flag day 2020). A longer answer is cut
    /// and doesn't parse; a resolver gets the rest over TCP anyway.
    pub const SLOT_BYTES: usize = 1232;

    /// A query (`response: false`) the guest at `guest` sent, or an answer it was sent, at `at_ms`.
    pub fn record(&mut self, at_ms: u64, guest: SocketAddrV4, response: bool, msg: &[u8]) {
        let msg = &msg[..msg.len().min(Self::SLOT_BYTES)];
        if self.slots.len() < Self::SLOTS {
            self.slots.push(Slot { at_ms, guest, response, bytes: msg.to_vec() });
            return;
        }
        let s = &mut self.slots[self.next];
        self.next = (self.next + 1) % Self::SLOTS;
        (s.at_ms, s.guest, s.response) = (at_ms, guest, response);
        s.bytes.clear();
        s.bytes.extend_from_slice(msg);
    }

    /// How many messages it holds.
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// The lookups, oldest first: each answer joined to its query (the same guest end and id),
    /// a query with no answer yet on its own, an answer whose query the ring lost on its own.
    /// Messages that don't parse are left out.
    pub fn lookups(&self) -> Vec<Lookup> {
        let (newer, older) = self.slots.split_at(self.next.min(self.slots.len()));
        let mut out: Vec<Lookup> = Vec::new();
        let mut waiting: HashMap<(SocketAddrV4, u16), usize> = HashMap::new();
        for s in older.iter().chain(newer) {
            let Ok(m) = parse(&s.bytes) else { continue };
            let Some((name, qtype)) = m.question else { continue };
            if !s.response {
                waiting.insert((s.guest, m.id), out.len());
                out.push(Lookup { id: m.id, asked_ms: Some(s.at_ms), answered_ms: None, name, qtype, rcode: None, answers: Vec::new() });
                continue;
            }
            let fill = |l: &mut Lookup| {
                l.answered_ms = Some(s.at_ms);
                l.rcode = Some(m.rcode);
                l.answers = m.answers.clone();
            };
            let joined = waiting.remove(&(s.guest, m.id)).filter(|&i| out[i].name.eq_ignore_ascii_case(&name) && out[i].qtype == qtype);
            match joined {
                Some(i) => fill(&mut out[i]),
                None => {
                    let mut l = Lookup { id: m.id, asked_ms: None, answered_ms: None, name, qtype, rcode: None, answers: Vec::new() };
                    fill(&mut l);
                    out.push(l);
                }
            }
        }
        out
    }

    /// simee's `network dns` reply: [`DnsLog::lookups`], a [`Lookup::line`] each.
    pub fn report(&self) -> String {
        self.lookups().iter().map(Lookup::line).collect::<Vec<_>>().join("\n")
    }
}

/// A [`DnsLog`] behind its own lock, shared by emu's NAT threads and its console (#651): the NAT
/// records with [`SharedDnsLog::try_record`], which never waits, and the console takes a
/// [`SharedDnsLog::snapshot`]; neither holds the lock the NAT's TCP path takes ([`crate::network::NatFlows`]'s).
/// A clone shares the log; two are equal when they share it.
#[derive(Clone, Debug, Default)]
pub struct SharedDnsLog(std::sync::Arc<std::sync::Mutex<DnsLog>>);

impl PartialEq for SharedDnsLog {
    fn eq(&self, other: &SharedDnsLog) -> bool {
        std::sync::Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for SharedDnsLog {}

impl SharedDnsLog {
    /// [`DnsLog::record`], unless the log is held (the console copying it): then the message goes
    /// unlogged rather than wait. Whether it was logged.
    pub fn try_record(&self, at_ms: u64, guest: SocketAddrV4, response: bool, msg: &[u8]) -> bool {
        let mut log = match self.0.try_lock() {
            Ok(l) => l,
            Err(std::sync::TryLockError::Poisoned(p)) => p.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return false,
        };
        log.record(at_ms, guest, response, msg);
        true
    }

    /// [`DnsLog::record`], waiting for the lock (tests and seeding).
    pub fn record(&self, at_ms: u64, guest: SocketAddrV4, response: bool, msg: &[u8]) {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).record(at_ms, guest, response, msg);
    }

    /// A copy of the log, to parse outside the lock.
    pub fn snapshot(&self) -> DnsLog {
        self.0.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// [`DnsLog::report`] of a [`SharedDnsLog::snapshot`].
    pub fn report(&self) -> String {
        self.snapshot().report()
    }
}

/// One name resolved to an address: when it was last returned and when that stops counting.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Named {
    name: String,
    seen_ms: u64,
    until_ms: u64,
}

/// Addresses back to the names lookups returned them for, the most recent first: what a socket's
/// Host column shows. A name counts for its answer's TTL, and at least [`NameMap::LINGER_MS`]
/// (an app keeps a connection, and its cached answer, past a short TTL); past that it's gone, so
/// an address a CDN gives another name later isn't named by an old answer. At most
/// [`NameMap::PER_ADDR`] names an address and [`NameMap::CAP`] in all: past the cap the expired go,
/// then the least recently returned.
#[derive(Clone, Debug, Default)]
pub struct NameMap {
    by_addr: HashMap<IpAddr, Vec<Named>>,
    entries: usize,
}

impl NameMap {
    pub const CAP: usize = 4096;
    pub const PER_ADDR: usize = 4;
    pub const LINGER_MS: u64 = 10 * 60 * 1000;

    /// A map of every address `lookups` returned.
    pub fn from_lookups<'a>(lookups: impl IntoIterator<Item = &'a Lookup>) -> NameMap {
        let mut m = NameMap::default();
        for l in lookups {
            m.learn(l);
        }
        m
    }

    /// Every address `l` returned, named by the name it asked for (not the CNAME chain's last
    /// name: the one the app asked for is the one it knows).
    pub fn learn(&mut self, l: &Lookup) {
        let at = l.answered_ms.or(l.asked_ms).unwrap_or_default();
        for a in &l.answers {
            if let Some(addr) = a.data.addr() {
                self.insert(addr, &l.name, at, a.ttl);
            }
        }
    }

    /// `name` was returned for `addr` at `at_ms` with a TTL of `ttl_s`.
    pub fn insert(&mut self, addr: IpAddr, name: &str, at_ms: u64, ttl_s: u32) {
        let until_ms = at_ms.saturating_add((u64::from(ttl_s) * 1000).max(Self::LINGER_MS));
        let names = self.by_addr.entry(addr.to_canonical()).or_default();
        match names.iter_mut().find(|n| n.name.eq_ignore_ascii_case(name)) {
            Some(n) => {
                n.seen_ms = n.seen_ms.max(at_ms);
                n.until_ms = n.until_ms.max(until_ms);
            }
            None => {
                names.push(Named { name: name.to_owned(), seen_ms: at_ms, until_ms });
                self.entries += 1;
            }
        }
        names.sort_by_key(|n| std::cmp::Reverse(n.seen_ms));
        if names.len() > Self::PER_ADDR {
            names.truncate(Self::PER_ADDR);
            self.entries -= 1;
        }
        if self.entries > Self::CAP {
            self.shrink(at_ms);
        }
    }

    /// Down to three quarters of the cap: the expired first, then the least recently returned.
    fn shrink(&mut self, now_ms: u64) {
        for names in self.by_addr.values_mut() {
            names.retain(|n| n.until_ms > now_ms);
        }
        let mut seen: Vec<u64> = self.by_addr.values().flatten().map(|n| n.seen_ms).collect();
        let keep = Self::CAP * 3 / 4;
        if seen.len() > keep {
            seen.sort_unstable();
            let cut = seen[seen.len() - keep];
            for names in self.by_addr.values_mut() {
                names.retain(|n| n.seen_ms >= cut);
            }
        }
        self.by_addr.retain(|_, names| !names.is_empty());
        self.entries = self.by_addr.values().map(Vec::len).sum();
    }

    /// How long after a socket opened a lookup can still name it (the log and the socket table
    /// are stamped by different readers).
    pub const LATE_MS: u64 = 2_000;

    /// The names that count for `addr` as of `at_ms` (when a socket opened): those returned by
    /// then and not yet expired, the most recent first; then those returned at most
    /// [`NameMap::LATE_MS`] after it, the soonest first (a lookup timed a little late), so a name learned
    /// later never wins over one the app had when it connected, and a long-lived socket whose own
    /// lookup has left the log never takes a name another app resolved since.
    pub fn names(&self, addr: IpAddr, at_ms: u64) -> Vec<&str> {
        let Some(names) = self.by_addr.get(&addr.to_canonical()) else { return Vec::new() };
        // `names` is newest first.
        let before = names.iter().filter(|n| n.seen_ms <= at_ms && n.until_ms > at_ms);
        let after = names.iter().rev().filter(|n| n.seen_ms > at_ms && n.seen_ms <= at_ms.saturating_add(Self::LATE_MS));
        before.chain(after).map(|n| n.name.as_str()).collect()
    }

    /// The first of [`NameMap::names`]: the name the app had for `addr` as of `at_ms`.
    pub fn name(&self, addr: IpAddr, at_ms: u64) -> Option<&str> {
        self.names(addr, at_ms).into_iter().next()
    }

    /// How many (address, name) pairs it holds.
    pub fn len(&self) -> usize {
        self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries == 0
    }
}

/// What `mDNSResponder` logs for a lookup (Apple's open-source `uds_daemon.c`), as `log stream
/// --style compact --predicate 'process == "mDNSResponder"'` prints it. iOS simulator processes
/// resolve through the host's `mDNSResponder`, so its log says which name a device's process asked
/// for and the addresses it got:
///
/// ```text
/// [R1234] DNSServiceGetAddrInfo(15000, 0, 0, www.apple.com.) START PID[4321](Safari)
/// [R1234->Q5678] DNSServiceGetAddrInfo(15000, 0, 0, www.apple.com.) RESULT ADD interface 0: (MORTAL)www.apple.com. A 17.253.144.10
/// ```
///
/// `DNSServiceQueryRecord(<flags>, <if>, <name>, <type>)` lines read the same way. The format
/// isn't documented beyond that source and changes across macOS releases, so the reader is
/// tolerant: a line it doesn't recognize is skipped. A name the log redacts (`<private>`, or a
/// `<mask.hash: …>`) is skipped too: a name is never guessed.
pub mod mdns_responder {
    use std::collections::HashMap;
    use std::net::IpAddr;

    /// What one line says.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Line {
        /// Request `request` started for process `pid` (named `process`), asking for `name`.
        Start { request: u32, name: String, pid: i32, process: String },
        /// Request `request` got `addr` for `name` (added, or removed with `added: false`).
        Result { request: u32, name: String, addr: IpAddr, added: bool },
    }

    /// The request number in `[R<n>]` or `[R<n>->Q<m>]`.
    fn request(line: &str) -> Option<u32> {
        let at = line.find("[R")? + 2;
        let digits: String = line[at..].chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    }

    /// The name argument of `DNSServiceGetAddrInfo(...)` (its last) or `DNSServiceQueryRecord(...)`
    /// (its third), without its final dot; `None` when the log redacted it.
    fn name(line: &str) -> Option<String> {
        let (call, at) = ["DNSServiceGetAddrInfo(", "DNSServiceQueryRecord("].iter().find_map(|c| Some((*c, line.find(c)?)))?;
        let args = &line[at + call.len()..];
        let args: Vec<&str> = args[..args.find(')')?].split(',').map(str::trim).collect();
        let name = if call.starts_with("DNSServiceGetAddrInfo") { *args.last()? } else { *args.get(2)? };
        let name = name.strip_suffix('.').unwrap_or(name);
        let redacted = name.is_empty() || name.contains('<') || name.contains(' ');
        (!redacted).then(|| name.to_owned())
    }

    /// Reads one log line.
    pub fn parse_line(line: &str) -> Option<Line> {
        let request = request(line)?;
        let name = name(line)?;
        if let Some(at) = line.find(" START PID[") {
            let rest = &line[at + " START PID[".len()..];
            let close = rest.find(']')?;
            let pid = rest[..close].parse().ok()?;
            let process = rest[close + 1..].strip_prefix('(').and_then(|p| p.split_once(')')).map_or("", |(p, _)| p).to_owned();
            return Some(Line::Start { request, name, pid, process });
        }
        let at = line.find(" RESULT ")?;
        let rest = &line[at + " RESULT ".len()..];
        let added = match rest.split_whitespace().next()? {
            "ADD" => true,
            "RMV" => false,
            _ => return None,
        };
        // The address is the last word (`17.253.144.10`, `2001:db8::1`, `fe80::1%en0`).
        let last = rest.split_whitespace().last()?;
        let addr = last.split('%').next()?.parse().ok()?;
        Some(Line::Result { request, name, addr, added })
    }

    /// The name ↔ address pairs `lines` resolved for the processes `pids`, with when each line
    /// was read (`at_ms`) and the TTL to count it for (the log doesn't carry the answer's).
    #[derive(Debug, Default)]
    pub struct Reader {
        /// Request number → the process that asked.
        requests: HashMap<u32, i32>,
    }

    impl Reader {
        /// Feeds one line read at `at_ms`; an added address for a request one of `pids` started
        /// goes into `names`. A request whose START the reader missed is skipped: whose it is
        /// isn't known.
        pub fn feed(&mut self, line: &str, at_ms: u64, pids: &[i32], names: &mut super::NameMap) {
            match parse_line(line) {
                Some(Line::Start { request, pid, .. }) => {
                    if self.requests.len() >= 4096 {
                        self.requests.clear();
                    }
                    self.requests.insert(request, pid);
                }
                Some(Line::Result { request, name, addr, added: true })
                    if self.requests.get(&request).is_some_and(|p| pids.contains(p)) =>
                {
                    names.insert(addr, &name, at_ms, 0);
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query for `name` of `qtype`, id `id`.
    fn query(id: u16, name: &str, qtype: u16) -> Vec<u8> {
        let mut m = Vec::new();
        m.extend_from_slice(&id.to_be_bytes());
        m.extend_from_slice(&[0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0]);
        for label in name.split('.') {
            m.push(label.len() as u8);
            m.extend_from_slice(label.as_bytes());
        }
        m.push(0);
        m.extend_from_slice(&qtype.to_be_bytes());
        m.extend_from_slice(&[0, 1]);
        m
    }

    /// The answer to [`query`]: a CNAME to `cname` (compressed against the question), then A
    /// records owned by the CNAME's target (a pointer to it).
    fn answer(id: u16, name: &str, cname: &str, addrs: &[[u8; 4]]) -> Vec<u8> {
        let mut m = query(id, name, TYPE_A);
        m[2] = 0x81;
        m[3] = 0x80;
        m[7] = 1 + addrs.len() as u8;
        // The CNAME: owner = pointer to the question's name at 12.
        m.extend_from_slice(&[0xc0, 12, 0, 5, 0, 1, 0, 0, 0, 60]);
        let target_at = m.len() + 2;
        let mut target = Vec::new();
        for label in cname.split('.') {
            target.push(label.len() as u8);
            target.extend_from_slice(label.as_bytes());
        }
        target.push(0);
        m.extend_from_slice(&(target.len() as u16).to_be_bytes());
        m.extend_from_slice(&target);
        for a in addrs {
            m.extend_from_slice(&[0xc0, target_at as u8, 0, 1, 0, 1, 0, 0, 1, 44, 0, 4]);
            m.extend_from_slice(a);
        }
        m
    }

    #[test]
    fn a_query_and_its_compressed_answer_parse() {
        let q = parse(&query(7, "www.example.com", TYPE_AAAA)).expect("query");
        assert_eq!((q.id, q.response, q.question), (7, false, Some(("www.example.com".to_owned(), TYPE_AAAA))));
        let a = parse(&answer(7, "www.example.com", "edge.cdn.net", &[[93, 184, 215, 14], [93, 184, 215, 15]])).expect("answer");
        assert!(a.response);
        assert_eq!(a.rcode, 0);
        assert_eq!(
            a.answers,
            [
                Answer { name: "www.example.com".into(), ttl: 60, data: Data::Cname("edge.cdn.net".into()) },
                Answer { name: "edge.cdn.net".into(), ttl: 300, data: Data::A(Ipv4Addr::new(93, 184, 215, 14)) },
                Answer { name: "edge.cdn.net".into(), ttl: 300, data: Data::A(Ipv4Addr::new(93, 184, 215, 15)) },
            ]
        );
    }

    #[test]
    fn aaaa_answers_and_skipped_types_parse() {
        let mut m = query(1, "v6.test", TYPE_AAAA);
        m[2] = 0x81;
        m[7] = 2;
        // A TXT answer, skipped, then an AAAA.
        m.extend_from_slice(&[0xc0, 12, 0, 16, 0, 1, 0, 0, 0, 5, 0, 3, 2, b'h', b'i']);
        m.extend_from_slice(&[0xc0, 12, 0, 28, 0, 1, 0, 0, 0, 9, 0, 16]);
        m.extend_from_slice(&"2001:db8::1".parse::<Ipv6Addr>().expect("v6").octets());
        let a = parse(&m).expect("answer");
        assert_eq!(a.answers, [Answer { name: "v6.test".into(), ttl: 9, data: Data::Aaaa("2001:db8::1".parse().expect("v6")) }]);
    }

    #[test]
    fn odd_label_bytes_are_escaped_into_one_word() {
        let mut m = query(1, "x", TYPE_A);
        // Replace the one-byte label "x" with "a.b c\\".
        let label = b"a.b c\\";
        m.splice(12..14, std::iter::once(label.len() as u8).chain(label.iter().copied()));
        assert_eq!(parse(&m).expect("parse").question.map(|q| q.0), Some("a\\.b\\032c\\\\".to_owned()));
        // The root.
        let mut root = query(1, "x", TYPE_A);
        root.splice(12..15, [0]);
        assert_eq!(parse(&root).expect("root").question.map(|q| q.0), Some(".".to_owned()));
    }

    #[test]
    fn every_truncation_of_a_good_message_is_an_error_never_a_panic() {
        let good = answer(9, "a.example.org", "b.example.net", &[[1, 2, 3, 4]]);
        assert!(parse(&good).is_ok());
        for n in 0..good.len() {
            assert!(parse(&good[..n]).is_err(), "cut at {n}");
        }
    }

    #[test]
    fn malformed_messages_are_errors() {
        // A pointer to itself, and a forward pointer.
        let mut m = query(1, "x", TYPE_A);
        m.truncate(12);
        m.extend_from_slice(&[0xc0, 12, 0, 1, 0, 1]);
        assert_eq!(parse(&m), Err(Error::Malformed("compression pointer that doesn't point backward")));
        m.truncate(12);
        m.extend_from_slice(&[0xc0, 20, 0, 1, 0, 1, 0, 0, 1, b'x', 0]);
        assert!(matches!(parse(&m), Err(Error::Malformed(_))));
        // Two pointers that point at each other: the second points forward.
        let mut loop2 = vec![0u8; 12];
        loop2[5] = 1;
        loop2.extend_from_slice(&[0xc0, 14, 0xc0, 12, 0, 1, 0, 1]);
        assert!(matches!(parse(&loop2), Err(Error::Malformed(_))));
        // A reserved label type.
        let mut r = query(1, "x", TYPE_A);
        r[12] = 0x41;
        assert_eq!(parse(&r), Err(Error::Malformed("reserved label type")));
        // A name longer than 255 bytes.
        let long = vec!["a".repeat(63); 5].join(".");
        assert_eq!(parse(&query(1, &long, TYPE_A)), Err(Error::Malformed("name longer than 255 bytes")));
        // An A record that isn't 4 bytes.
        let mut a = answer(1, "x.test", "y.test", &[[1, 2, 3, 4]]);
        let n = a.len();
        a[n - 5] = 3;
        a.pop();
        assert_eq!(parse(&a), Err(Error::Malformed("A record not 4 bytes")));
        // A header only, claiming a question.
        let mut h = vec![0u8; 12];
        h[5] = 1;
        assert_eq!(parse(&h), Err(Error::Truncated));
    }

    #[test]
    fn arbitrary_bytes_never_panic() {
        let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
        for len in 0..400 {
            let bytes: Vec<u8> = (0..len)
                .map(|_| {
                    x ^= x << 13;
                    x ^= x >> 7;
                    x ^= x << 17;
                    x as u8
                })
                .collect();
            let _ = parse(&bytes);
            // And with a plausible header, so the walk reaches the names.
            let mut h = vec![0, 1, 0x81, 0x80, 0, 1, 0, 3, 0, 0, 0, 0];
            h.extend_from_slice(&bytes);
            let _ = parse(&h);
        }
    }

    fn guest(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(10, 0, 2, 15), port)
    }

    #[test]
    fn the_log_joins_answers_to_queries_and_reports_lines_that_parse_back() {
        let mut log = DnsLog::default();
        log.record(1_000, guest(40000), false, &query(5, "api.example.com", TYPE_A));
        log.record(1_000, guest(40001), false, &query(5, "api.example.com", TYPE_AAAA));
        log.record(1_020, guest(40000), true, &answer(5, "api.example.com", "edge.example.net", &[[93, 184, 215, 14]]));
        log.record(1_030, guest(40002), false, b"not dns");
        let lookups = log.lookups();
        assert_eq!(lookups.len(), 2, "{lookups:?}");
        assert_eq!((lookups[0].asked_ms, lookups[0].answered_ms, lookups[0].rcode), (Some(1_000), Some(1_020), Some(0)));
        assert_eq!(lookups[0].addrs().collect::<Vec<_>>(), [IpAddr::V4(Ipv4Addr::new(93, 184, 215, 14))]);
        assert_eq!((lookups[1].qtype, lookups[1].answered_ms), (TYPE_AAAA, None), "still waiting");
        let report = log.report();
        assert_eq!(
            report,
            "dns 5 1000 1020 A NOERROR api.example.com CNAME=edge.example.net/60 A=93.184.215.14/300\n\
             dns 5 1000 - AAAA - api.example.com"
        );
        assert_eq!(Lookup::parse_report(&format!("{}\r\nOK", report.replace('\n', "\r\n"))), lookups);
        assert_eq!(Lookup::parse_report("KO: bad\ndns 1 x - A - n\ndns 1 1 - BOGUS - n\ndns 1 1 - A - n A=nope/1\ndns 1 - A - n"), []);
    }

    #[test]
    fn the_log_reuses_its_slots_and_keeps_the_newest() {
        let mut log = DnsLog::default();
        for i in 0..DnsLog::SLOTS + 10 {
            log.record(i as u64, guest(1), false, &query(i as u16, &format!("n{i}.test"), TYPE_A));
        }
        assert_eq!(log.len(), DnsLog::SLOTS);
        let lookups = log.lookups();
        assert_eq!(lookups.first().map(|l| l.name.as_str()), Some("n10.test"), "the oldest went");
        assert_eq!(lookups.last().map(|l| l.name.as_str()), Some(format!("n{}.test", DnsLog::SLOTS + 9).as_str()));
        // A message longer than a slot is cut to it.
        log.record(0, guest(1), true, &vec![0; DnsLog::SLOT_BYTES * 2]);
        assert!(log.slots.iter().all(|s| s.bytes.len() <= DnsLog::SLOT_BYTES));
    }

    #[test]
    fn an_answer_whose_query_was_lost_is_its_own_row() {
        let mut log = DnsLog::default();
        log.record(50, guest(9), true, &answer(3, "late.test", "late.cdn", &[[1, 1, 1, 1]]));
        let l = log.lookups();
        assert_eq!((l[0].asked_ms, l[0].answered_ms, l[0].at_ms()), (None, Some(50), 50));
    }

    fn v4(s: &str) -> IpAddr {
        s.parse().expect("an address")
    }

    #[test]
    fn names_map_back_from_addresses_newest_first_for_their_ttl() {
        let mut log = DnsLog::default();
        log.record(1_000, guest(1), false, &query(1, "www.example.com", TYPE_A));
        log.record(1_010, guest(1), true, &answer(1, "www.example.com", "edge.net", &[[93, 184, 215, 14]]));
        let mut names = NameMap::from_lookups(&log.lookups());
        assert_eq!(names.name(v4("93.184.215.14"), 2_000), Some("www.example.com"), "the name asked for, not the CNAME's");
        assert_eq!(names.name(v4("::ffff:93.184.215.14"), 2_000), Some("www.example.com"), "a v4-mapped address is the same");
        assert_eq!(names.name(v4("93.184.215.99"), 2_000), None, "no answer, no name: the address stays");
        // Another name for the same address, later: it comes first for a socket opened after it,
        // and after the older name for one opened just before it (within `LATE_MS`); not at all
        // for one opened long before it.
        names.insert(v4("93.184.215.14"), "img.example.com", 5_000, 30);
        assert_eq!(names.names(v4("93.184.215.14"), 6_000), ["img.example.com", "www.example.com"]);
        assert_eq!(names.names(v4("93.184.215.14"), 4_000), ["www.example.com", "img.example.com"]);
        assert_eq!(names.names(v4("93.184.215.14"), 2_000), ["www.example.com"]);
        // Past the TTL and the linger, nothing.
        assert_eq!(
            names.names(v4("93.184.215.14"), 1_010 + NameMap::LINGER_MS + 1),
            ["img.example.com"],
            "www's answer is past its linger"
        );
        assert_eq!(names.name(v4("93.184.215.14"), 5_000 + NameMap::LINGER_MS + 1), None);
        // A long TTL counts past the linger.
        names.insert(v4("10.9.9.9"), "long.test", 0, 3_600);
        assert_eq!(names.name(v4("10.9.9.9"), 3_599_000), Some("long.test"));
    }

    /// a.com → X at T-1, a socket to X opens at T0, then b.com → X at T+5: the socket is a.com's.
    /// With no name returned by T0, the soonest one after it.
    #[test]
    fn a_name_learned_after_the_socket_opened_doesnt_win() {
        let t0 = 1_000_000;
        let mut names = NameMap::default();
        names.insert(v4("10.0.0.9"), "a.com", t0 - 1, 60);
        names.insert(v4("10.0.0.9"), "b.com", t0 + 5, 60);
        assert_eq!(names.name(v4("10.0.0.9"), t0), Some("a.com"));
        assert_eq!(names.name(v4("10.0.0.9"), t0 + 10), Some("b.com"), "a socket opened after both: the newest");
        names.insert(v4("10.0.0.8"), "late.com", t0 + 9, 60);
        names.insert(v4("10.0.0.8"), "later.com", t0 + 20, 60);
        assert_eq!(names.name(v4("10.0.0.8"), t0), Some("late.com"), "none by then: the soonest after");
        // A socket whose own lookup left the log long ago never takes a name resolved since.
        names.insert(v4("10.0.0.7"), "b.com", t0 + 20 * 60_000, 60);
        assert_eq!(names.name(v4("10.0.0.7"), t0), None, "later than NameMap::LATE_MS: no name");
    }

    #[test]
    fn the_shared_log_skips_rather_than_waits_and_snapshots_outside_its_lock() {
        let shared = SharedDnsLog::default();
        let q = query(1, "a.test", TYPE_A);
        assert!(shared.try_record(1, guest(1), false, &q));
        let held = shared.0.lock().expect("lock");
        assert!(!shared.try_record(2, guest(1), false, &q), "held: skipped, not waited for");
        drop(held);
        assert_eq!(shared.snapshot().len(), 1);
        assert_eq!(shared.clone(), shared, "a clone shares the log");
        assert_ne!(SharedDnsLog::default(), shared);
    }

    #[test]
    fn the_name_map_is_capped() {
        let mut names = NameMap::default();
        for i in 0..NameMap::PER_ADDR + 2 {
            names.insert(v4("1.1.1.1"), &format!("n{i}.test"), i as u64, 60);
        }
        assert_eq!(names.names(v4("1.1.1.1"), 0).len(), NameMap::PER_ADDR);
        assert_eq!(names.len(), NameMap::PER_ADDR);
        for i in 0..=NameMap::CAP as u32 {
            names.insert(IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + i)), "x.test", 100 + u64::from(i), 60);
        }
        assert!(names.len() < NameMap::CAP, "{}", names.len());
        let newest = 100 + NameMap::CAP as u64;
        assert_eq!(names.name(IpAddr::V4(Ipv4Addr::from(0x0a00_0000 + NameMap::CAP as u32)), newest), Some("x.test"), "the newest stays");
        assert_eq!(names.name(v4("10.0.0.0"), 100), None, "the oldest went");
    }

    /// Fixture lines written from `uds_daemon.c`'s format strings; a capture from a device's
    /// lookups should replace them.
    #[test]
    fn mdns_responder_lines_name_a_devices_processes_addresses() {
        use mdns_responder::{Line, Reader, parse_line};
        let start = "2026-12-03 10:00:00.000 Df mDNSResponder[123:4567] [com.apple.mDNSResponder:Default] [R1234] DNSServiceGetAddrInfo(15000, 0, 0, www.apple.com.) START PID[4321](MobileSafari)";
        let result = "2026-12-03 10:00:00.020 Df mDNSResponder[123:4567] [com.apple.mDNSResponder:Default] [R1234->Q5678] DNSServiceGetAddrInfo(15000, 0, 0, www.apple.com.) RESULT ADD interface 0: (MORTAL)www.apple.com. A 17.253.144.10";
        let v6 = "[R1234->Q5679] DNSServiceGetAddrInfo(15000, 0, 0, www.apple.com.) RESULT ADD interface 0: www.apple.com. AAAA 2620:149:af0::10";
        let other = "[R99] DNSServiceQueryRecord(15000, 0, api.other.test., Addr) START PID[9](other)";
        let other_result = "[R99->Q1] DNSServiceQueryRecord(15000, 0, api.other.test., Addr) RESULT ADD interface 0: 10.1.1.1";
        let private = "[R7] DNSServiceGetAddrInfo(15000, 0, 0, <private>) START PID[4321](MobileSafari)";
        assert_eq!(
            parse_line(start),
            Some(Line::Start { request: 1234, name: "www.apple.com".into(), pid: 4321, process: "MobileSafari".into() })
        );
        assert_eq!(
            parse_line(result),
            Some(Line::Result { request: 1234, name: "www.apple.com".into(), addr: v4("17.253.144.10"), added: true })
        );
        assert_eq!(parse_line(private), None, "a redacted name is never guessed");
        assert_eq!(parse_line("[R1] DNSServiceGetAddrInfo(1, 0, 0, a.test.) RESULT ADD interface 0: a.test. A <private>"), None);
        assert_eq!(parse_line("mDNSResponder: something else entirely"), None);
        let mut reader = Reader::default();
        let mut names = NameMap::default();
        for line in [start, result, v6, other, other_result] {
            reader.feed(line, 1_000, &[4321], &mut names);
        }
        assert_eq!(names.name(v4("17.253.144.10"), 1_000), Some("www.apple.com"));
        assert_eq!(names.name(v4("2620:149:af0::10"), 1_000), Some("www.apple.com"));
        assert_eq!(names.name(v4("10.1.1.1"), 1_000), None, "another process's lookup");
        // A result whose START was missed isn't anyone's.
        reader.feed(
            "[R555->Q1] DNSServiceGetAddrInfo(1, 0, 0, b.test.) RESULT ADD interface 0: b.test. A 10.2.2.2",
            1_000,
            &[4321],
            &mut names,
        );
        assert_eq!(names.name(v4("10.2.2.2"), 1_000), None);
    }
}
