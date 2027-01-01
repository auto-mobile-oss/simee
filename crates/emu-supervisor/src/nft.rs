//! The nftables messages that block and count apps' traffic, and the kernel's answers read back (the
//! kernel's `linux/netfilter/nf_tables.h` and `nfnetlink.h`). Made here because Android has no `nft`.
//!
//! One table, [`TABLE`], in the container's own network namespace:
//!
//! - chains `block_out` and `block_in` drop what [`Policies`] says, and are replaced in one step
//! - chains `count_out` and `count_in` count packets by uid and interface in the sets `sent` and `received`
//! - the maps `flows4` and `flows6` hold whose connection an address and port pair is: the kernel
//!   knows a packet's socket only on the way out, so the way in looks it up here
//!
//! The uid stays in a register and never touches the packet's mark, which Android routes by.

use std::collections::BTreeSet;

use crate::rules::{APPS, Policies, Policy, word};
use crate::usage::{Count, Way};

const TABLE: &str = "simee";
/// How long a silent connection keeps its uid. It is found again with the next packet sent.
const FLOW_MS: u64 = 60_000;
/// Apps times interfaces, or connections, at most.
const SET_SIZE: u32 = 65_535;
/// Uids in one message: an attribute's length is 16 bits.
const UIDS_A_MESSAGE: usize = 1000;

const INET: u8 = 1;
const LOOPBACK: u32 = 1;
const TCP: u8 = 6;
const UDP: u8 = 17;

// Message types, each nftables' own number under its subsystem's.
const NFTABLES: u16 = 10;
const NEW_TABLE: u16 = 0;
const NEW_CHAIN: u16 = 3;
const NEW_RULE: u16 = 6;
const DEL_RULE: u16 = 8;
const NEW_SET: u16 = 9;
const DEL_SET: u16 = 11;
const NEW_ELEMENTS: u16 = 12;
const GET_ELEMENTS: u16 = 13;
const BATCH_BEGIN: u16 = 16;
const BATCH_END: u16 = 17;

const REQUEST: u16 = 1;
const ACK: u16 = 4;
const DUMP: u16 = 0x300;
const CREATE: u16 = 0x400;
const APPEND: u16 = 0x800;

const NESTED: u16 = 0x8000;
const HEADER: usize = 16;
const FAMILY: usize = 4;

// Registers of 4 bytes. A connection's key starts at `KEY`; the longest, IPv6's, takes 11.
const KEY: u32 = 8;
const UID: u32 = 19;
const INTERFACE: u32 = 20;

fn padded(n: usize) -> usize {
    n.next_multiple_of(4)
}

#[derive(Default)]
struct Attrs(Vec<u8>);

impl Attrs {
    fn bytes(mut self, kind: u16, value: &[u8]) -> Attrs {
        self.0.extend_from_slice(&((value.len() + 4) as u16).to_ne_bytes());
        self.0.extend_from_slice(&kind.to_ne_bytes());
        self.0.extend_from_slice(value);
        self.0.resize(padded(self.0.len()), 0);
        self
    }

    fn text(self, kind: u16, value: &str) -> Attrs {
        self.bytes(kind, &[value.as_bytes(), &[0]].concat())
    }

    fn number(self, kind: u16, value: u32) -> Attrs {
        self.bytes(kind, &value.to_be_bytes())
    }

    fn nest(self, kind: u16, inner: Attrs) -> Attrs {
        self.bytes(kind | NESTED, &inner.0)
    }
}

/// A rule's expressions.
#[derive(Default)]
struct Rule(Attrs);

/// Which packet field a verdict or key needs (`NFT_META_*`).
const IN_INTERFACE: u32 = 4;
const OUT_INTERFACE: u32 = 5;
const SOCKET_UID: u32 = 10;
const IP_VERSION: u32 = 15;
const PROTOCOL: u32 = 16;

const DROP: u32 = 0;
const ACCEPT: u32 = 1;
const EQUAL: u32 = 0;
const NOT_EQUAL: u32 = 1;
const AT_MOST: u32 = 3;
const AT_LEAST: u32 = 5;
const ADDRESSES: u32 = 1;
const PORTS: u32 = 2;

impl Rule {
    fn expression(self, name: &str, data: Attrs) -> Rule {
        Rule(self.0.nest(1, Attrs::default().text(1, name).nest(2, data)))
    }

    fn meta(self, key: u32, to: u32) -> Rule {
        self.expression("meta", Attrs::default().number(1, to).number(2, key))
    }

    fn payload(self, base: u32, offset: u32, len: u32, to: u32) -> Rule {
        self.expression("payload", Attrs::default().number(1, to).number(2, base).number(3, offset).number(4, len))
    }

    fn compare(self, register: u32, how: u32, value: &[u8]) -> Rule {
        self.expression("cmp", Attrs::default().number(1, register).number(2, how).nest(3, Attrs::default().bytes(1, value)))
    }

    fn verdict(self, code: u32) -> Rule {
        let verdict = Attrs::default().nest(2, Attrs::default().number(1, code));
        self.expression("immediate", Attrs::default().number(1, 0).nest(2, verdict))
    }

    fn lookup(self, set: &str, from: u32, to: Option<u32>, inverted: bool) -> Rule {
        let mut a = Attrs::default().text(1, set).number(2, from);
        if let Some(to) = to {
            a = a.number(3, to);
        }
        if inverted {
            a = a.number(5, 1);
        }
        self.expression("lookup", a)
    }

    fn count(self, set: &str) -> Rule {
        let counter = Attrs::default().text(1, "counter").nest(2, Attrs::default());
        self.expression("dynset", Attrs::default().text(1, set).number(3, 0).number(4, UID).nest(7, counter))
    }

    fn tcp_flags(self, mask: u8) -> Rule {
        let (byte, zero) = (Attrs::default().bytes(1, &[mask]), Attrs::default().bytes(1, &[0]));
        self.meta(PROTOCOL, KEY)
            .compare(KEY, EQUAL, &[TCP])
            .payload(PORTS, 13, 1, KEY)
            .expression("bitwise", Attrs::default().number(1, KEY).number(2, KEY).number(3, 1).nest(4, byte).nest(5, zero))
            .compare(KEY, NOT_EQUAL, &[0])
    }

    /// Loads a connection's key: protocol, far address and port, near address and port.
    fn flow(self, flow: Flow, way: Way) -> Rule {
        let (v6, len) = (flow.v6, if flow.v6 { 16 } else { 4 });
        let words = len / 4;
        let source = (if v6 { 8 } else { 12 }, 0);
        let destination = (source.0 + len, 2);
        let (far, near) = if way == Way::Out { (destination, source) } else { (source, destination) };
        self.meta(IP_VERSION, KEY)
            .compare(KEY, EQUAL, &[if v6 { 10 } else { 2 }])
            .meta(PROTOCOL, KEY)
            .compare(KEY, EQUAL, &[flow.protocol])
            .payload(ADDRESSES, far.0, len, KEY + 1)
            .payload(PORTS, far.1, 2, KEY + 1 + words)
            .payload(ADDRESSES, near.0, len, KEY + 2 + words)
            .payload(PORTS, near.1, 2, KEY + 2 + 2 * words)
    }

    /// Loads the uid behind a packet; a packet without one leaves the rule.
    fn uid(self, way: Way, flow: Option<Flow>) -> Rule {
        match (way, flow) {
            (Way::In, Some(f)) => self.flow(f, way).lookup(f.map(), KEY, Some(UID), false),
            _ => self.meta(SOCKET_UID, UID),
        }
    }
}

#[derive(Clone, Copy)]
struct Flow {
    v6: bool,
    protocol: u8,
}

const FLOWS: [Flow; 4] = [
    Flow { v6: false, protocol: TCP },
    Flow { v6: false, protocol: UDP },
    Flow { v6: true, protocol: TCP },
    Flow { v6: true, protocol: UDP },
];

impl Flow {
    fn map(self) -> &'static str {
        if self.v6 { "flows6" } else { "flows4" }
    }
}

/// How a rule finds a packet's uid: the socket's on the way out, one of the connection maps' on the way in.
fn finders(way: Way) -> Vec<Option<Flow>> {
    if way == Way::Out { vec![None] } else { FLOWS.map(Some).to_vec() }
}

fn interface(way: Way) -> u32 {
    if way == Way::Out { OUT_INTERFACE } else { IN_INTERFACE }
}

/// Messages the kernel takes all of or none of.
struct Batch {
    bytes: Vec<u8>,
    next: u32,
}

fn message(bytes: &mut Vec<u8>, kind: u16, flags: u16, number: u32, family: [u8; FAMILY], attrs: &[u8]) {
    bytes.extend_from_slice(&((HEADER + FAMILY + attrs.len()) as u32).to_ne_bytes());
    bytes.extend_from_slice(&kind.to_ne_bytes());
    bytes.extend_from_slice(&(REQUEST | flags).to_ne_bytes());
    bytes.extend_from_slice(&number.to_ne_bytes());
    bytes.extend_from_slice(&[0; 4]);
    bytes.extend_from_slice(&family);
    bytes.extend_from_slice(attrs);
}

const TO_NFTABLES: [u8; FAMILY] = [0, 0, 0, NFTABLES as u8];

impl Batch {
    fn new() -> Batch {
        let mut bytes = Vec::new();
        message(&mut bytes, BATCH_BEGIN, 0, 0, TO_NFTABLES, &[]);
        Batch { bytes, next: 1 }
    }

    fn add(&mut self, kind: u16, flags: u16, attrs: Attrs) {
        message(&mut self.bytes, NFTABLES << 8 | kind, flags, self.next, [INET, 0, 0, 0], &attrs.0);
        self.next += 1;
    }

    fn chain(&mut self, name: &str, way: Way, priority: i32) {
        let hook = Attrs::default().number(1, if way == Way::In { 1 } else { 3 }).number(2, priority as u32);
        self.add(NEW_CHAIN, CREATE, Attrs::default().text(1, TABLE).text(3, name).nest(4, hook).text(7, "filter"));
    }

    fn set(&mut self, name: &str, flags: u32, key: u32, more: impl FnOnce(Attrs) -> Attrs) {
        let a = Attrs::default().text(1, TABLE).text(2, name).number(3, flags).number(4, 0).number(5, key).number(10, self.next);
        let a = more(a.nest(9, Attrs::default().number(1, SET_SIZE)));
        self.add(NEW_SET, CREATE, a);
    }

    fn rule(&mut self, chain: &str, rule: Rule) {
        self.add(NEW_RULE, CREATE | APPEND, Attrs::default().text(1, TABLE).text(2, chain).nest(4, rule.0));
    }

    /// Ends the batch; the kernel answers its last message once everything before it is in force.
    fn done(mut self) -> Vec<u8> {
        // An acknowledgement of the end itself needs Linux 6.x: every kernel answers the table's.
        self.add(NEW_TABLE, ACK, Attrs::default().text(1, TABLE));
        message(&mut self.bytes, BATCH_END, 0, self.next, TO_NFTABLES, &[]);
        self.bytes
    }
}

const MAP: u32 = 8;
const TIMEOUT: u32 = 0x10;
const WRITTEN_BY_RULES: u32 = 0x20;

/// Makes the table, and counts from then on.
pub fn setup() -> Vec<u8> {
    let mut b = Batch::new();
    b.add(NEW_TABLE, CREATE, Attrs::default().text(1, TABLE));
    for set in ["sent", "received"] {
        b.set(set, WRITTEN_BY_RULES, 8, |a| a);
    }
    for (map, key) in [("flows4", 20), ("flows6", 44)] {
        let data = |a: Attrs| a.number(6, 0).number(7, 4).bytes(11, &FLOW_MS.to_be_bytes());
        b.set(map, MAP | TIMEOUT | WRITTEN_BY_RULES, key, data);
    }
    // What is blocked on the way out isn't counted; on the way in it is, as Android does.
    b.chain("block_out", Way::Out, 0);
    b.chain("block_in", Way::In, 10);
    b.chain("count_out", Way::Out, 10);
    b.chain("count_in", Way::In, 0);
    for flow in FLOWS {
        let remember = Attrs::default().text(1, flow.map()).number(3, 1).number(4, KEY).number(5, UID);
        b.rule("count_out", Rule::default().meta(SOCKET_UID, UID).flow(flow, Way::Out).expression("dynset", remember));
    }
    for (way, chain, set) in [(Way::Out, "count_out", "sent"), (Way::In, "count_in", "received")] {
        for finder in finders(way) {
            b.rule(chain, Rule::default().uid(way, finder).meta(interface(way), INTERFACE).count(set).verdict(ACCEPT));
        }
        // A packet nobody's socket is known for counts as root's, as in Android.
        let root = Attrs::default().number(1, UID).nest(2, Attrs::default().bytes(1, &[0; 4]));
        b.rule(chain, Rule::default().expression("immediate", root).meta(interface(way), INTERFACE).count(set));
    }
    b.done()
}

fn set_name(which: &str, generation: u32) -> String {
    format!("{which}_{generation}")
}

/// The sets a policy needs, under names no other generation uses.
fn sets(p: &Policies) -> Vec<(&'static str, &BTreeSet<u32>)> {
    [("loopback", &p.loopback.uids), ("others", &p.others.uids)].into_iter().filter(|(_, uids)| !uids.is_empty()).collect()
}

/// Replaces `old`, which is in force as `generation - 1`, with `new`.
pub fn replace(old: &Policies, new: &Policies, generation: u32) -> Vec<u8> {
    let mut b = Batch::new();
    for chain in ["block_out", "block_in"] {
        b.add(DEL_RULE, 0, Attrs::default().text(1, TABLE).text(2, chain));
    }
    for (which, _) in sets(old) {
        b.add(DEL_SET, 0, Attrs::default().text(1, TABLE).text(2, &set_name(which, generation.wrapping_sub(1))));
    }
    for (which, uids) in sets(new) {
        let name = set_name(which, generation);
        b.set(&name, 0, 4, |a| a);
        for some in uids.iter().collect::<Vec<_>>().chunks(UIDS_A_MESSAGE) {
            let elements = some
                .iter()
                .fold(Attrs::default(), |a, uid| a.nest(1, Attrs::default().nest(1, Attrs::default().bytes(1, &uid.to_ne_bytes()))));
            b.add(NEW_ELEMENTS, CREATE, Attrs::default().text(1, TABLE).text(2, &name).nest(3, elements));
        }
    }
    if *new != Policies::default() {
        for (way, chain) in [(Way::Out, "block_out"), (Way::In, "block_in")] {
            // Resets always pass, and the other side's end of a connection: both let an app notice.
            b.rule(chain, Rule::default().tcp_flags(if way == Way::Out { 4 } else { 5 }).verdict(ACCEPT));
            for finder in finders(way) {
                for (which, policy, on) in [("loopback", &new.loopback, EQUAL), ("others", &new.others, NOT_EQUAL)] {
                    let found =
                        Rule::default().meta(interface(way), INTERFACE).compare(INTERFACE, on, &LOOPBACK.to_ne_bytes()).uid(way, finder);
                    if let Some(rule) = stop(found, policy, &set_name(which, generation)) {
                        b.rule(chain, rule);
                    }
                }
            }
        }
    }
    b.done()
}

/// Drops what `policy` blocks, given a rule that has loaded the uid.
fn stop(found: Rule, policy: &Policy, set: &str) -> Option<Rule> {
    let rule = match (policy.all_but, policy.uids.is_empty()) {
        (false, true) => return None,
        (false, false) => found.lookup(set, UID, None, false),
        (true, empty) => {
            let found = if empty { found } else { found.lookup(set, UID, None, true) };
            // Compared byte by byte, so the largest byte has to come first.
            let big_end_first = Attrs::default().number(1, UID).number(2, KEY).number(3, 1).number(4, 4).number(5, 4);
            found.expression("byteorder", big_end_first).compare(KEY, AT_LEAST, &APPS.start().to_be_bytes()).compare(
                KEY,
                AT_MOST,
                &APPS.end().to_be_bytes(),
            )
        }
    };
    Some(rule.verdict(DROP))
}

/// Asks for everything counted one way.
pub fn read(way: Way) -> Vec<u8> {
    let set = if way == Way::In { "received" } else { "sent" };
    let mut bytes = Vec::new();
    message(&mut bytes, NFTABLES << 8 | GET_ELEMENTS, DUMP, 1, [INET, 0, 0, 0], &Attrs::default().text(1, TABLE).text(2, set).0);
    bytes
}

/// What the kernel answered in one piece.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Answer {
    pub counts: Vec<Count>,
    /// The end: 0, or the error that stopped it.
    pub end: Option<i32>,
}

/// The attributes in `bytes`, each with its kind and value.
fn attrs(mut bytes: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    std::iter::from_fn(move || {
        let (len, kind) = (half(bytes, 0)?, half(bytes, 2)?);
        let value = bytes.get(4..usize::from(len))?;
        bytes = bytes.get(padded(usize::from(len))..).unwrap_or_default();
        Some((kind & !NESTED, value))
    })
}

fn half(bytes: &[u8], at: usize) -> Option<u16> {
    bytes.get(at..)?.first_chunk().map(|b| u16::from_ne_bytes(*b))
}

fn attr(bytes: &[u8], kind: u16) -> Option<&[u8]> {
    attrs(bytes).find(|(k, _)| *k == kind).map(|(_, v)| v)
}

/// Reads the messages of one answer. `way`: what was asked for.
pub fn answer(mut bytes: &[u8], way: Way) -> Answer {
    const ERROR: u16 = 2;
    const DONE: u16 = 3;
    let mut out = Answer::default();
    while bytes.len() >= HEADER {
        let len = word(bytes, 0) as usize;
        let Some(message) = bytes.get(..len).filter(|m| m.len() >= HEADER) else { break };
        match half(message, 4) {
            Some(ERROR | DONE) => {
                // The first error of a batch is the one that says why.
                let code = word(message, HEADER) as i32;
                out.end = Some(out.end.filter(|e| *e != 0).unwrap_or(-code));
            }
            _ => {
                let elements = message.get(HEADER + FAMILY..).and_then(|b| attr(b, 3)).unwrap_or_default();
                out.counts.extend(attrs(elements).filter_map(|(_, e)| count(e, way)));
            }
        }
        bytes = bytes.get(padded(len)..).unwrap_or_default();
    }
    out
}

fn count(element: &[u8], way: Way) -> Option<Count> {
    let key = attr(attr(element, 1)?, 1).filter(|k| k.len() == 8)?;
    let counter = attr(attr(element, 7)?, 2)?;
    let number = |kind| attr(counter, kind)?.first_chunk().map(|b| u64::from_be_bytes(*b));
    Some(Count { way, uid: word(key, 0), interface: word(key, 4), packets: number(2)?, bytes: number(1)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages(mut bytes: &[u8]) -> Vec<(u16, Vec<u8>)> {
        let mut out = Vec::new();
        while !bytes.is_empty() {
            let len = word(bytes, 0) as usize;
            assert!(len >= HEADER + FAMILY && len.is_multiple_of(4) && len <= bytes.len(), "a whole message of {len} bytes");
            out.push((half(bytes, 4).expect("a type") & 0xff, bytes[HEADER + FAMILY..len].to_vec()));
            bytes = &bytes[len..];
        }
        out
    }

    fn kinds(bytes: &[u8]) -> Vec<u16> {
        messages(bytes).iter().map(|m| m.0).collect()
    }

    fn only(uids: impl IntoIterator<Item = u32>) -> Policy {
        Policy { all_but: false, uids: uids.into_iter().collect() }
    }

    /// The names of a rule's expressions.
    fn expressions(rule: &[u8]) -> Vec<String> {
        let name = |e| String::from_utf8(attr(e, 1).expect("a name").to_vec()).expect("text").trim_end_matches('\0').to_string();
        attrs(attr(rule, 4).expect("expressions")).map(|(_, e)| name(e)).collect()
    }

    #[test]
    fn the_table_comes_in_one_batch() {
        let k = kinds(&setup());
        assert_eq!((k[0], k[1], k[k.len() - 2], k[k.len() - 1]), (BATCH_BEGIN, NEW_TABLE, NEW_TABLE, BATCH_END));
        assert_eq!([NEW_SET, NEW_CHAIN, NEW_RULE].map(|want| k.iter().filter(|x| **x == want).count()), [4, 4, 4 + 2 + 5]);
    }

    #[test]
    fn rules_are_replaced_with_their_sets() {
        let old = Policies { loopback: only([10_001]), others: only([10_001]) };
        let new = Policies { loopback: Policy::default(), others: only([10_002]) };
        let k = kinds(&replace(&old, &new, 7));
        assert_eq!(k[1..7], [DEL_RULE, DEL_RULE, DEL_SET, DEL_SET, NEW_SET, NEW_ELEMENTS]);
        // Resets and one rule on the way out, and one for each kind of connection on the way in.
        assert_eq!(k.iter().filter(|x| **x == NEW_RULE).count(), 2 + 1 + 4);
        let k = kinds(&replace(&new, &Policies::default(), 8));
        assert_eq!(k, [BATCH_BEGIN, DEL_RULE, DEL_RULE, DEL_SET, NEW_TABLE, BATCH_END]);
    }

    #[test]
    fn an_allow_list_spares_what_is_no_app() {
        let policy = Policy { all_but: true, uids: BTreeSet::new() };
        let new = Policies { loopback: Policy::default(), others: policy };
        let all = messages(&replace(&Policies::default(), &new, 1));
        let rules: Vec<_> = all.iter().filter(|m| m.0 == NEW_RULE).map(|m| expressions(&m.1)).collect();
        assert_eq!(rules[1], ["meta", "cmp", "meta", "byteorder", "cmp", "cmp", "immediate"]);
        assert!(!all.iter().any(|m| m.0 == NEW_SET), "an empty list needs no set");
    }

    #[test]
    fn many_apps_take_several_messages() {
        let new = Policies { loopback: Policy::default(), others: only(APPS.take(2500)) };
        let all = messages(&replace(&Policies::default(), &new, 1));
        let elements: Vec<_> = all.iter().filter(|m| m.0 == NEW_ELEMENTS).map(|m| attrs(attr(&m.1, 3).expect("a list")).count()).collect();
        assert_eq!(elements, [1000, 1000, 500]);
    }

    fn element(uid: u32, interface: u32, packets: u64, bytes: u64) -> Attrs {
        let key = Attrs::default().bytes(1, &[uid.to_ne_bytes(), interface.to_ne_bytes()].concat());
        let counter = Attrs::default().bytes(1, &bytes.to_be_bytes()).bytes(2, &packets.to_be_bytes());
        Attrs::default().nest(1, key).nest(7, Attrs::default().text(1, "counter").nest(2, counter))
    }

    #[test]
    fn counts_are_read_back() {
        let list = Attrs::default().nest(1, element(10_100, 2, 3, 4000)).nest(1, element(0, 1, 1, 60));
        let mut bytes = Vec::new();
        message(&mut bytes, NFTABLES << 8 | NEW_ELEMENTS, 0, 1, [INET, 0, 0, 0], &Attrs::default().text(1, TABLE).nest(3, list).0);
        let more = answer(&bytes, Way::In);
        let count = |uid, interface, packets, bytes| Count { way: Way::In, uid, interface, packets, bytes };
        assert_eq!(more, Answer { counts: vec![count(10_100, 2, 3, 4000), count(0, 1, 1, 60)], end: None });
        message(&mut bytes, 3, 0, 1, [0; 4], &[]);
        assert_eq!(answer(&bytes, Way::In).end, Some(0));
    }

    #[test]
    fn the_first_error_is_kept_and_a_broken_answer_ends_nothing() {
        let mut bytes = Vec::new();
        for code in [-2i32, -22, 0] {
            message(&mut bytes, 2, 0, 1, code.to_ne_bytes(), &[0; 16]);
        }
        assert_eq!(answer(&bytes, Way::Out).end, Some(2));
        for cut in 0..bytes.len().min(HEADER) {
            assert_eq!(answer(&bytes[..cut], Way::Out), Answer::default());
        }
        assert_eq!(answer(&[0xff; 40], Way::Out), Answer::default());
    }
}
