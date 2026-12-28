//! The network's DHCP server: one lease, for the one guest interface behind each NAT.
//!
//! eth0's is 10.0.2.15. Images from API 31 on have the radio HAL give `eth0` that address and
//! never ask; API 30's and older run `dhcpclient` on it (`init.ranchu-net.sh`) and have no
//! network until it is answered.
//!
//! Stock runs a second slirp for Wi-Fi (`user,id=virtio-wifi,dhcpstart=10.0.2.16`) and its DHCP
//! answers as captured on the guest's `wlan0` (emulator 37.2.13, API 36, 2026-11-29): from
//! 10.0.2.2 (`52:55:0a:00:02:02`) to 255.255.255.255, server identifier and router 10.0.2.2,
//! mask 255.255.255.0, a day's lease. Stock's slirp also offers its second resolver, 10.0.2.4;
//! the NAT here has one, 10.0.2.3.
use std::net::{Ipv4Addr, SocketAddrV4};

use crate::net::packet::{self, ETH_HDR, IP_HDR, Link, PROTO_UDP, UDP_HDR};

const SERVER_PORT: u16 = 67;
const CLIENT_PORT: u16 = 68;
/// op, htype, hlen, hops, xid, secs, flags, ciaddr, yiaddr, siaddr, giaddr, chaddr, sname, file.
const BOOTP_FIXED: usize = 236;
const MAGIC: [u8; 4] = [99, 130, 83, 99];
/// RFC 951's smallest BOOTP message; some clients drop shorter ones.
const BOOTP_MIN: usize = 300;

const OPT_PAD: u8 = 0;
const OPT_MASK: u8 = 1;
const OPT_ROUTER: u8 = 3;
const OPT_DNS: u8 = 6;
const OPT_REQUESTED_IP: u8 = 50;
const OPT_LEASE: u8 = 51;
const OPT_TYPE: u8 = 53;
const OPT_SERVER_ID: u8 = 54;
const OPT_END: u8 = 255;

const DISCOVER: u8 = 1;
const OFFER: u8 = 2;
const REQUEST: u8 = 3;
const ACK: u8 = 5;
const NAK: u8 = 6;

/// What the server hands out.
#[derive(Clone, Debug)]
pub struct Lease {
    pub client: Ipv4Addr,
    pub server: Ipv4Addr,
    pub server_mac: [u8; 6],
    pub prefix_len: u8,
    pub dns: Ipv4Addr,
    pub seconds: u32,
}

impl Lease {
    /// `eth0`'s: the address the redirections and the radio HAL know the guest by.
    pub fn eth0() -> Lease {
        Lease { client: crate::net::redirect::GUEST, ..Lease::default() }
    }

    /// The reply to a frame for the DHCP server: `None` when the frame isn't one, `Some(None)`
    /// when it is and gets no answer.
    pub fn serve(&self, frame: &[u8]) -> Option<Option<Vec<u8>>> {
        request(frame, self).map(|msg| answer(msg, self))
    }
}

/// Wi-Fi's.
impl Default for Lease {
    fn default() -> Lease {
        Lease {
            client: Ipv4Addr::new(10, 0, 2, 16),
            server: Ipv4Addr::new(10, 0, 2, 2),
            server_mac: crate::net::GATEWAY_MAC,
            prefix_len: 24,
            dns: Ipv4Addr::new(10, 0, 2, 3),
            seconds: 86_400,
        }
    }
}

/// An unfragmented IPv4 UDP frame's destination and datagram. [`packet::parse`] takes no broadcasts.
fn datagram(frame: &[u8]) -> Option<(Ipv4Addr, &[u8])> {
    let ip = frame.get(ETH_HDR..)?;
    if frame.get(12..14)? != [0x08, 0x00] || ip.first()? >> 4 != 4 || *ip.get(9)? != PROTO_UDP {
        return None;
    }
    let ihl = usize::from(ip[0] & 0x0f) * 4;
    let frag = u16::from_be_bytes([*ip.get(6)?, *ip.get(7)?]);
    let dst: [u8; 4] = ip.get(16..20)?.try_into().ok()?;
    if ihl < IP_HDR || frag & 0x3fff != 0 {
        return None;
    }
    Some((dst.into(), ip.get(ihl..).filter(|udp| udp.len() >= UDP_HDR)?))
}

/// The BOOTP message in a frame to the server's port, if it is one: sent to the broadcast
/// address (a client without an address) or to the server (a renewal).
pub fn request<'a>(frame: &'a [u8], lease: &Lease) -> Option<&'a [u8]> {
    let (_, udp) = datagram(frame).filter(|(dst, _)| dst.is_broadcast() || *dst == lease.server)?;
    (u16::from_be_bytes([udp[2], udp[3]]) == SERVER_PORT).then_some(&udp[UDP_HDR..])
}

/// Whether a frame for the guest is a DHCP server's answer: UDP from its port to the client's.
pub fn is_answer(frame: &[u8]) -> bool {
    let from_to = (SERVER_PORT.to_be_bytes(), CLIENT_PORT.to_be_bytes());
    datagram(frame).is_some_and(|(_, udp)| udp[..2] == from_to.0 && udp[2..4] == from_to.1)
}

/// The options after the magic cookie, as (code, payload).
fn options(msg: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    let mut rest = msg.get(BOOTP_FIXED + 4..).unwrap_or(&[]);
    std::iter::from_fn(move || {
        loop {
            let (&code, tail) = rest.split_first()?;
            match code {
                OPT_PAD => rest = tail,
                OPT_END => return None,
                _ => {
                    let (&len, tail) = tail.split_first()?;
                    let body = tail.get(..usize::from(len))?;
                    rest = &tail[usize::from(len)..];
                    return Some((code, body));
                }
            }
        }
    })
}

fn ip_at(b: &[u8], at: usize) -> Ipv4Addr {
    Ipv4Addr::new(b[at], b[at + 1], b[at + 2], b[at + 3])
}

/// The server's answer to a client's BOOTP message: an offer for a discover, an ack for a
/// request for the lease's address (or for none: a renewal names it in `ciaddr`), a nak for a
/// request for any other. Nothing for anything else (decline, release, inform, replies).
pub fn answer(msg: &[u8], lease: &Lease) -> Option<Vec<u8>> {
    if msg.len() < BOOTP_FIXED + 4 || msg[0] != 1 || msg[1] != 1 || msg[2] != 6 || msg[BOOTP_FIXED..BOOTP_FIXED + 4] != MAGIC {
        return None;
    }
    let kind = options(msg).find(|(c, _)| *c == OPT_TYPE).and_then(|(_, b)| b.first().copied())?;
    let reply = match kind {
        DISCOVER => OFFER,
        REQUEST => {
            let asked = options(msg).find(|(c, b)| *c == OPT_REQUESTED_IP && b.len() == 4).map(|(_, b)| ip_at(b, 0));
            let asked = asked.or_else(|| Some(ip_at(msg, 12)).filter(|a| !a.is_unspecified()));
            let server = options(msg).find(|(c, b)| *c == OPT_SERVER_ID && b.len() == 4).map(|(_, b)| ip_at(b, 0));
            if server.is_some_and(|s| s != lease.server) {
                // The client chose another server's offer.
                return None;
            }
            if asked.is_none_or(|a| a == lease.client) { ACK } else { NAK }
        }
        _ => return None,
    };
    let chaddr: [u8; 6] = msg[28..34].try_into().ok()?;
    let mut b = Vec::with_capacity(BOOTP_MIN);
    b.extend_from_slice(&[2, 1, 6, 0]);
    b.extend_from_slice(&msg[4..8]); // xid
    b.extend_from_slice(&[0, 0]); // secs
    b.extend_from_slice(&msg[10..12]); // flags
    b.extend_from_slice(&msg[12..16]); // ciaddr
    let yiaddr = if reply == NAK { Ipv4Addr::UNSPECIFIED } else { lease.client };
    b.extend_from_slice(&yiaddr.octets());
    b.extend_from_slice(&lease.server.octets()); // siaddr
    b.extend_from_slice(&[0; 4]); // giaddr
    b.extend_from_slice(&msg[28..44]); // chaddr
    b.resize(BOOTP_FIXED, 0); // sname, file
    b.extend_from_slice(&MAGIC);
    let mut opt = |code: u8, body: &[u8]| {
        b.push(code);
        b.push(body.len() as u8);
        b.extend_from_slice(body);
    };
    opt(OPT_TYPE, &[reply]);
    opt(OPT_SERVER_ID, &lease.server.octets());
    if reply != NAK {
        let mask = u32::MAX.checked_shl(32 - u32::from(lease.prefix_len)).unwrap_or(0);
        opt(OPT_MASK, &mask.to_be_bytes());
        opt(OPT_ROUTER, &lease.server.octets());
        opt(OPT_DNS, &lease.dns.octets());
        opt(OPT_LEASE, &lease.seconds.to_be_bytes());
    }
    b.push(OPT_END);
    b.resize(b.len().max(BOOTP_MIN), 0);

    let mut udp = vec![0u8; UDP_HDR + b.len()];
    udp[UDP_HDR..].copy_from_slice(&b);
    let (src, dst) = (SocketAddrV4::new(lease.server, SERVER_PORT), SocketAddrV4::new(Ipv4Addr::BROADCAST, CLIENT_PORT));
    packet::udp_header(&mut udp, src, dst);
    let mut frames = Vec::with_capacity(1);
    let link = Link { gateway_mac: lease.server_mac, guest_mac: chaddr };
    packet::ipv4_frames(&mut frames, link, lease.server, Ipv4Addr::BROADCAST, PROTO_UDP, 0, &udp);
    debug_assert!(frames.len() == 1 && frames[0].len() == ETH_HDR + IP_HDR + udp.len());
    frames.pop()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const CLIENT_MAC: [u8; 6] = [0x02, 0x16, 0x44, 0x00, 0x00, 0x00];

    /// A client's message in a frame, as Android's DhcpClient sends it: from 0.0.0.0 to the
    /// broadcast address (or `ciaddr` to the server), with its options.
    pub fn client_frame(kind: u8, ciaddr: Ipv4Addr, to: Ipv4Addr, extra: &[(u8, &[u8])]) -> Vec<u8> {
        let mut b = vec![1, 1, 6, 0, 0x3b, 0xc4, 0x1a, 0x13, 0, 0, 0, 0];
        b.extend_from_slice(&ciaddr.octets());
        b.extend_from_slice(&[0; 12]);
        b.extend_from_slice(&CLIENT_MAC);
        b.resize(BOOTP_FIXED, 0);
        b.extend_from_slice(&MAGIC);
        b.extend_from_slice(&[OPT_TYPE, 1, kind, 61, 7, 1]);
        b.extend_from_slice(&CLIENT_MAC);
        for (code, body) in extra {
            b.push(*code);
            b.push(body.len() as u8);
            b.extend_from_slice(body);
        }
        b.extend_from_slice(&[OPT_END, 0, 0]);
        let mut udp = vec![0u8; UDP_HDR + b.len()];
        udp[UDP_HDR..].copy_from_slice(&b);
        packet::udp_header(&mut udp, SocketAddrV4::new(ciaddr, CLIENT_PORT), SocketAddrV4::new(to, SERVER_PORT));
        let mut frames = Vec::new();
        let link = Link { gateway_mac: CLIENT_MAC, guest_mac: [0xff; 6] };
        packet::ipv4_frames(&mut frames, link, ciaddr, to, PROTO_UDP, 1, &udp);
        frames.pop().expect("frame")
    }

    /// The reply's type, `yiaddr` and options, with its framing checked.
    pub fn read(reply: &[u8]) -> (u8, Ipv4Addr, Vec<(u8, Vec<u8>)>) {
        assert_eq!(&reply[..6], &CLIENT_MAC, "to the client's MAC");
        assert_eq!(&reply[6..12], &crate::net::GATEWAY_MAC);
        let ip = &reply[ETH_HDR..];
        assert_eq!(packet::fold(packet::sum(&ip[..IP_HDR], 0)), 0, "IP checksum");
        assert_eq!((ip_at(ip, 12), ip_at(ip, 16)), (Ipv4Addr::new(10, 0, 2, 2), Ipv4Addr::BROADCAST));
        let udp = &ip[IP_HDR..];
        assert_eq!((u16::from_be_bytes([udp[0], udp[1]]), u16::from_be_bytes([udp[2], udp[3]])), (67, 68));
        let msg = &udp[UDP_HDR..];
        assert!(msg.len() >= BOOTP_MIN);
        assert_eq!((msg[0], &msg[4..8]), (2, &[0x3b, 0xc4, 0x1a, 0x13][..]), "a reply to this transaction");
        let opts: Vec<_> = options(msg).map(|(c, b)| (c, b.to_vec())).collect();
        let kind = opts.iter().find(|(c, _)| *c == OPT_TYPE).map(|(_, b)| b[0]).expect("type");
        (kind, ip_at(msg, 16), opts)
    }

    fn get(opts: &[(u8, Vec<u8>)], code: u8) -> Option<Vec<u8>> {
        opts.iter().find(|(c, _)| *c == code).map(|(_, b)| b.clone())
    }

    fn serve(frame: &[u8]) -> Option<Vec<u8>> {
        let lease = Lease::default();
        answer(request(frame, &lease)?, &lease)
    }

    #[test]
    fn a_discover_gets_an_offer_with_stocks_options() {
        let f = client_frame(DISCOVER, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[]);
        let (kind, yiaddr, opts) = read(&serve(&f).expect("offer"));
        assert_eq!((kind, yiaddr), (OFFER, Ipv4Addr::new(10, 0, 2, 16)));
        assert_eq!(get(&opts, OPT_SERVER_ID), Some(vec![10, 0, 2, 2]));
        assert_eq!(get(&opts, OPT_MASK), Some(vec![255, 255, 255, 0]));
        assert_eq!(get(&opts, OPT_ROUTER), Some(vec![10, 0, 2, 2]));
        assert_eq!(get(&opts, OPT_DNS), Some(vec![10, 0, 2, 3]));
        assert_eq!(get(&opts, OPT_LEASE), Some(86_400u32.to_be_bytes().to_vec()));
    }

    #[test]
    fn a_request_for_the_lease_is_acked_and_for_another_address_naked() {
        let ours = Ipv4Addr::new(10, 0, 2, 16).octets();
        let f = client_frame(
            REQUEST,
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::BROADCAST,
            &[(OPT_REQUESTED_IP, &ours), (OPT_SERVER_ID, &[10, 0, 2, 2])],
        );
        assert_eq!(read(&serve(&f).expect("ack")).0, ACK);
        // Android's init-reboot: the address from its last network (stock's slirp gave 10.0.2.28).
        let f = client_frame(REQUEST, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[(OPT_REQUESTED_IP, &[10, 0, 2, 28])]);
        let (kind, yiaddr, opts) = read(&serve(&f).expect("nak"));
        assert_eq!((kind, yiaddr, get(&opts, OPT_ROUTER)), (NAK, Ipv4Addr::UNSPECIFIED, None));
        // A renewal: unicast to the server, the address in ciaddr.
        let f = client_frame(REQUEST, Ipv4Addr::new(10, 0, 2, 16), Ipv4Addr::new(10, 0, 2, 2), &[]);
        assert_eq!(read(&serve(&f).expect("renewed")).0, ACK);
    }

    #[test]
    fn truncated_and_malformed_packets_are_ignored_without_panicking() {
        let lease = Lease::default();
        let f = client_frame(DISCOVER, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[]);
        for n in 0..ETH_HDR + IP_HDR + UDP_HDR + 8 {
            let _ = request(&f[..n], &lease);
            let _ = answer(f[ETH_HDR + IP_HDR + UDP_HDR..].get(..n).unwrap_or(&[]), &lease);
        }
        for n in ETH_HDR + 17..ETH_HDR + 20 {
            assert_eq!(request(&f[..n], &lease), None, "{n} bytes: the destination is cut short");
        }
        let mut short_ihl = f.clone();
        short_ihl[ETH_HDR] = 0x41;
        assert_eq!(request(&short_ihl, &lease), None);
    }

    #[test]
    fn other_messages_and_other_traffic_get_no_answer() {
        let to_other_server = client_frame(REQUEST, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[(OPT_SERVER_ID, &[10, 0, 2, 9])]);
        assert_eq!(serve(&to_other_server), None);
        let release = client_frame(7, Ipv4Addr::new(10, 0, 2, 16), Ipv4Addr::new(10, 0, 2, 2), &[]);
        assert_eq!(serve(&release), None);
        let lease = Lease::default();
        let to_elsewhere = client_frame(DISCOVER, Ipv4Addr::UNSPECIFIED, Ipv4Addr::new(8, 8, 8, 8), &[]);
        assert_eq!(request(&to_elsewhere, &lease), None, "not to this server: the NAT's");
        let mut not_dhcp = client_frame(DISCOVER, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[]);
        not_dhcp[ETH_HDR + IP_HDR + 3] = 53; // to port 53
        assert_eq!(request(&not_dhcp, &lease), None);
        assert_eq!(request(b"short", &lease), None);
    }
}
