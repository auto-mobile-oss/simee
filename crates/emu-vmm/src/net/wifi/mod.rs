//! Wi-Fi: an access point the guest's `wlan0` associates with, as on stock (#836).
//!
//! Stock gives the guest a virtio mac80211_hwsim device (virtio id 29) on PCI. The guest's
//! `init.ranchu-net.sh` creates one radio on it (`mac80211_create_radios 1 <port>`, when
//! `ro.boot.qemu.virtiowifi=1` and `vendor.net.wifi_mac_prefix` is set), so `wlan0` is
//! `02:<port>:00:00:00`, and the radio's frames travel the virtio queues as hwsim's netlink
//! messages ([`hwsim`]). On the host an embedded hostapd serves an open network, "AndroidWifi"
//! ([`ap`]), and its data frames go to a second slirp with its own DHCP ([`dhcp`]). Android's
//! setup app (`com.google.android.googlesdksetup`) saves the network, and the guest connects.
//!
//! Here the radio's device is on a virtio-mmio slot (the guest driver binds on either transport),
//! the AP is this module, and the second slirp is a second [`crate::net::Nat`]: frames to the
//! DHCP server are answered here, the rest go to the NAT.
pub mod ap;
pub mod dhcp;
pub mod hwsim;

/// The signal the guest sees, as stock reports it.
pub const SIGNAL_DBM: i32 = -50;
/// Receive rates, as indexes into the 2.4 GHz band's bitrates (1, 2, 5.5, 11, 6, 9, 12, 18, 24,
/// 36, 48, 54 Mbps): management frames at 1 Mbps, data at 54.
const MGMT_RATE: u32 = 0;
const DATA_RATE: u32 = 11;

/// The AP and its DHCP server, between the guest radio's messages and Ethernet frames.
#[derive(Default)]
pub struct Wifi {
    ap: ap::Ap,
    lease: dhcp::Lease,
    /// The guest radio's address, learned from its first frame: frames for it carry it.
    radio: Option<[u8; 6]>,
}

impl Wifi {
    /// The guest's device was reset: its radio and association are gone.
    pub fn reset(&mut self) {
        self.ap.reset();
        self.radio = None;
    }

    /// Whether there is a radio to beacon to.
    pub fn has_radio(&self) -> bool {
        self.radio.is_some()
    }

    /// One message from the guest's tx queue: messages for its rx queue go in `to_guest`
    /// (first the frame's transmit status), Ethernet frames for the NAT in `to_lan`.
    pub fn from_guest(&mut self, msg: &[u8], tsf_us: u64, to_guest: &mut Vec<Vec<u8>>, to_lan: &mut Vec<Vec<u8>>) {
        let Some(tx) = hwsim::parse(msg) else { return };
        self.radio = Some(tx.transmitter);
        let mut out = Vec::new();
        let acked = self.ap.receive(tx.frame, tx.freq, tsf_us, &mut out);
        to_guest.push(hwsim::tx_status(&tx, acked, SIGNAL_DBM));
        for o in out {
            match o {
                ap::Out::Air(f) => to_guest.push(hwsim::frame(tx.transmitter, &f, MGMT_RATE, SIGNAL_DBM, ap::FREQ)),
                ap::Out::Lan(eth) => match dhcp::request(&eth, &self.lease) {
                    Some(req) => {
                        if let Some(reply) = dhcp::answer(req, &self.lease) {
                            to_guest.extend(self.from_lan(&reply));
                        }
                    }
                    None => to_lan.push(eth),
                },
            }
        }
    }

    /// An Ethernet frame from the NAT, as a message for the guest's rx queue; `None` while no
    /// station is associated.
    pub fn from_lan(&mut self, eth: &[u8]) -> Option<Vec<u8>> {
        let radio = self.radio?;
        let f = self.ap.to_station(eth)?;
        Some(hwsim::frame(radio, &f, DATA_RATE, SIGNAL_DBM, ap::FREQ))
    }

    /// A beacon for the guest's rx queue, once it has a radio.
    pub fn beacon(&mut self, tsf_us: u64) -> Option<Vec<u8>> {
        let radio = self.radio?;
        let f = self.ap.beacon(tsf_us);
        Some(hwsim::frame(radio, &f, MGMT_RATE, SIGNAL_DBM, ap::FREQ))
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::ap::tests::{STA, assoc, auth, data_from_sta, probe};
    use super::hwsim::tests::{attr, guest_frame, read};
    use super::*;

    const RADIO: [u8; 6] = STA;

    /// The guest radio sends `frame`: what comes back for it and what goes to the NAT.
    fn send(w: &mut Wifi, frame: &[u8], flags: u32, cookie: u64) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
        let (mut g, mut l) = (Vec::new(), Vec::new());
        w.from_guest(&guest_frame(RADIO, frame, flags, cookie, ap::FREQ), 0, &mut g, &mut l);
        (g, l)
    }

    /// The 802.11 frame in a message for the guest, checked to be addressed to its radio.
    fn air(msg: &[u8]) -> Vec<u8> {
        let (cmd, a) = read(msg);
        assert_eq!(cmd, hwsim::CMD_FRAME);
        assert_eq!(attr(&a, 1), Some(&RADIO[..]), "to the guest's radio");
        attr(&a, 3).expect("frame").to_vec()
    }

    fn acked(msg: &[u8], cookie: u64) -> bool {
        let (cmd, a) = read(msg);
        assert_eq!((cmd, attr(&a, 8)), (hwsim::CMD_TX_INFO_FRAME, Some(&cookie.to_ne_bytes()[..])));
        u32::from_ne_bytes(attr(&a, 4).expect("flags").try_into().expect("u32")) & hwsim::TX_STAT_ACK != 0
    }

    #[test]
    fn nothing_beacons_until_the_guest_has_a_radio() {
        let mut w = Wifi::default();
        assert!(w.beacon(0).is_none() && !w.has_radio());
        send(&mut w, &probe(b""), hwsim::TX_CTL_NO_ACK, 1);
        assert!(w.has_radio());
        assert_eq!(air(&w.beacon(0).expect("beacon"))[0], 0x80);
        w.reset();
        assert!(w.beacon(0).is_none(), "a reset device has no radio until it sends again");
    }

    #[test]
    fn the_guest_scans_associates_and_gets_its_address() {
        let mut w = Wifi::default();
        // Scan: the probe's status, unacknowledged (broadcast), then the response.
        let (g, l) = send(&mut w, &probe(ap::SSID), hwsim::TX_CTL_REQ_TX_STATUS | hwsim::TX_CTL_NO_ACK, 1);
        assert!(l.is_empty());
        assert!(!acked(&g[0], 1));
        assert_eq!(air(&g[1])[0], 0x50, "probe response");
        // Connect: each frame acknowledged before its answer.
        for (cookie, (frame, answer)) in [(auth(0), 0xb0), (assoc(ap::SSID), 0x10)].into_iter().enumerate() {
            let (g, _) = send(&mut w, &frame, hwsim::TX_CTL_REQ_TX_STATUS, cookie as u64 + 2);
            assert!(acked(&g[0], cookie as u64 + 2));
            assert_eq!(air(&g[1])[0], answer);
        }
        // DHCP never reaches the NAT: the server here answers, through the AP.
        let discover = dhcp::tests::client_frame(1, Ipv4Addr::UNSPECIFIED, Ipv4Addr::BROADCAST, &[]);
        let (g, l) = send(&mut w, &data_from_sta([0xff; 6], 0x0800, &discover[14..]), hwsim::TX_CTL_NO_ACK, 9);
        assert!(l.is_empty(), "{l:?}");
        let data = air(&g[1]);
        assert_eq!((data[0], data[1]), (0x08, 0x02), "data from the DS");
        let mut eth = data[4..10].to_vec(); // DA
        eth.extend_from_slice(&data[16..22]); // SA
        eth.extend_from_slice(&data[30..]); // after the SNAP header: ethertype, packet
        let (kind, yiaddr, _) = dhcp::tests::read(&eth);
        assert_eq!((kind, yiaddr), (2, Ipv4Addr::new(10, 0, 2, 16)));
    }

    #[test]
    fn traffic_flows_both_ways_through_the_nat_side() {
        let mut w = Wifi::default();
        send(&mut w, &auth(0), 0, 1);
        send(&mut w, &assoc(ap::SSID), 0, 2);
        let gw = crate::net::GATEWAY_MAC;
        let (_, l) = send(&mut w, &data_from_sta(gw, 0x0806, b"who-has 10.0.2.2"), 0, 3);
        assert_eq!(l.len(), 1);
        assert_eq!((&l[0][..6], &l[0][6..12], &l[0][14..]), (&gw[..], &STA[..], &b"who-has 10.0.2.2"[..]));
        let mut reply = STA.to_vec();
        reply.extend_from_slice(&gw);
        reply.extend_from_slice(b"\x08\x06is-at");
        let f = air(&w.from_lan(&reply).expect("for the station"));
        assert_eq!(&f[f.len() - 5..], b"is-at");
    }

    #[test]
    fn nothing_reaches_the_guest_before_it_associates() {
        let mut w = Wifi::default();
        assert!(w.from_lan(b"\xff\xff\xff\xff\xff\xff\x52\x55\x0a\x00\x02\x02\x08\x06....").is_none(), "no radio");
        send(&mut w, &probe(b""), hwsim::TX_CTL_NO_ACK, 1);
        assert!(w.from_lan(b"\xff\xff\xff\xff\xff\xff\x52\x55\x0a\x00\x02\x02\x08\x06....").is_none(), "not associated");
    }

    #[test]
    fn a_message_that_isnt_a_frame_gets_nothing() {
        let mut w = Wifi::default();
        let (mut g, mut l) = (Vec::new(), Vec::new());
        w.from_guest(&[0u8; 40], 0, &mut g, &mut l);
        assert!(g.is_empty() && l.is_empty() && !w.has_radio());
    }
}
