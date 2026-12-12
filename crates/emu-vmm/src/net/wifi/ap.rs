//! The access point: an open 802.11g network, "AndroidWifi", as stock's hostapd serves it.
//!
//! It beacons, answers probe requests on its channel, authenticates (open system) and
//! associates one station at a time, and bridges that station's data frames to Ethernet and
//! back. No security, no HT, no QoS (no WMM element, so the station sends plain data frames),
//! no power-save buffering (mac80211_hwsim delivers every frame whatever the station's power
//! state).
//!
//! The values match a running stock emulator (37.2.13, API 36, `iw dev wlan0 link`,
//! `cmd wifi status`, 2026-11-29): BSSID 02:15:b2:00:00:01, 2437 MHz (channel 6), legacy rates to
//! 54 Mbps, DTIM period 2, short slot time, signal -50 dBm, open (`[ESS]`).

/// The network's name.
pub const SSID: &[u8] = b"AndroidWifi";
/// Stock's BSSID.
pub const BSSID: [u8; 6] = [0x02, 0x15, 0xb2, 0x00, 0x00, 0x01];
/// Channel 6.
pub const FREQ: u32 = 2437;
const CHANNEL: u8 = 6;
/// The beacon interval in TU (1024 µs).
pub const BEACON_TU: u16 = 100;
const DTIM_PERIOD: u8 = 2;
/// ESS, short slot time.
const CAPABILITY: u16 = 0x0401;
/// 1, 2, 5.5 and 11 Mbps (basic), 6, 9, 12, 18.
const RATES: [u8; 8] = [0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24];
/// 24, 36, 48, 54 Mbps.
const EXT_RATES: [u8; 4] = [0x30, 0x48, 0x60, 0x6c];

const HDR: usize = 24;
const BROADCAST: [u8; 6] = [0xff; 6];

// Frame control, first byte: subtype << 4 | type << 2.
const ASSOC_REQ: u8 = 0x00;
const ASSOC_RESP: u8 = 0x10;
const REASSOC_REQ: u8 = 0x20;
const REASSOC_RESP: u8 = 0x30;
const PROBE_REQ: u8 = 0x40;
const PROBE_RESP: u8 = 0x50;
const BEACON: u8 = 0x80;
const DISASSOC: u8 = 0xa0;
const AUTH: u8 = 0xb0;
const DEAUTH: u8 = 0xc0;
const DATA: u8 = 0x08;
// Frame control, second byte.
const TO_DS: u8 = 0x01;
const FROM_DS: u8 = 0x02;
const PROTECTED: u8 = 0x40;
const ORDER: u8 = 0x80;

const IE_SSID: u8 = 0;
const IE_RATES: u8 = 1;
const IE_DS: u8 = 3;
const IE_TIM: u8 = 5;
const IE_ERP: u8 = 42;
const IE_EXT_RATES: u8 = 50;

/// Status codes.
const SUCCESS: u16 = 0;
const UNSPECIFIED: u16 = 1;
const UNSUPPORTED_AUTH_ALG: u16 = 13;
/// Deauthentication reason: a class 3 frame from a station that isn't associated.
const NOT_ASSOCIATED: u16 = 7;

/// RFC 1042 SNAP header; 802.1H's bridge-tunnel header (IPX, AppleTalk ARP) differs in its
/// last byte.
const SNAP: [u8; 6] = [0xaa, 0xaa, 0x03, 0x00, 0x00, 0x00];
const BRIDGE_TUNNEL: [u8; 6] = [0xaa, 0xaa, 0x03, 0x00, 0x00, 0xf8];

/// What a frame from the station leads to.
#[derive(Debug, PartialEq, Eq)]
pub enum Out {
    /// An 802.11 management frame for the station's radio.
    Air(Vec<u8>),
    /// An Ethernet frame for the network behind the AP.
    Lan(Vec<u8>),
}

#[derive(Default)]
pub struct Ap {
    /// The associated station's address.
    station: Option<[u8; 6]>,
    seq: u16,
    beacons: u64,
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn mac(b: &[u8], at: usize) -> Option<[u8; 6]> {
    b.get(at..at + 6)?.try_into().ok()
}

fn is_group(a: &[u8; 6]) -> bool {
    a[0] & 1 != 0
}

/// The information elements in `ies`, as (id, payload).
fn elements(mut ies: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    std::iter::from_fn(move || {
        let (&id, rest) = ies.split_first()?;
        let (&len, rest) = rest.split_first()?;
        let body = rest.get(..usize::from(len))?;
        ies = &rest[usize::from(len)..];
        Some((id, body))
    })
}

fn ssid(ies: &[u8]) -> Option<&[u8]> {
    elements(ies).find(|(id, _)| *id == IE_SSID).map(|(_, s)| s)
}

fn ie(out: &mut Vec<u8>, id: u8, body: &[u8]) {
    out.push(id);
    out.push(body.len() as u8);
    out.extend_from_slice(body);
}

impl Ap {
    /// Forgets the station: the guest's device was reset.
    pub fn reset(&mut self) {
        self.station = None;
    }

    pub fn station(&self) -> Option<[u8; 6]> {
        self.station
    }

    fn header(&mut self, fc0: u8, fc1: u8, a1: [u8; 6], a2: [u8; 6], a3: [u8; 6], body: usize) -> Vec<u8> {
        let mut f = Vec::with_capacity(HDR + body);
        f.extend_from_slice(&[fc0, fc1, 0, 0]);
        f.extend_from_slice(&a1);
        f.extend_from_slice(&a2);
        f.extend_from_slice(&a3);
        f.extend_from_slice(&(self.seq << 4).to_le_bytes());
        self.seq = (self.seq + 1) & 0x0fff;
        f
    }

    fn mgmt(&mut self, subtype: u8, to: [u8; 6], body: usize) -> Vec<u8> {
        self.header(subtype, 0, to, BSSID, BSSID, body)
    }

    /// A beacon's or probe response's body: the BSS's parameters, with a TIM in a beacon.
    fn bss_body(&self, f: &mut Vec<u8>, tsf_us: u64, tim: Option<u8>) {
        f.extend_from_slice(&tsf_us.to_le_bytes());
        f.extend_from_slice(&BEACON_TU.to_le_bytes());
        f.extend_from_slice(&CAPABILITY.to_le_bytes());
        ie(f, IE_SSID, SSID);
        ie(f, IE_RATES, &RATES);
        ie(f, IE_DS, &[CHANNEL]);
        if let Some(count) = tim {
            // Nothing is ever buffered: an empty virtual bitmap.
            ie(f, IE_TIM, &[count, DTIM_PERIOD, 0, 0]);
        }
        ie(f, IE_ERP, &[0]);
        ie(f, IE_EXT_RATES, &EXT_RATES);
    }

    /// The next beacon, stamped `tsf_us` (the AP's clock).
    pub fn beacon(&mut self, tsf_us: u64) -> Vec<u8> {
        let count = (DTIM_PERIOD - 1) - (self.beacons % u64::from(DTIM_PERIOD)) as u8;
        self.beacons += 1;
        let mut f = self.mgmt(BEACON, BROADCAST, 64);
        self.bss_body(&mut f, tsf_us, Some(count));
        f
    }

    /// A frame the station's radio sent on `freq` (MHz). Returns whether the AP acknowledges it
    /// (a unicast frame to the BSSID); what it leads to goes in `out`.
    pub fn receive(&mut self, frame: &[u8], freq: Option<u32>, tsf_us: u64, out: &mut Vec<Out>) -> bool {
        let (Some(a1), Some(a2)) = (mac(frame, 4), mac(frame, 10)) else { return false };
        if frame.len() < HDR || freq.is_some_and(|f| f != FREQ) && a1 == BSSID {
            // Not on this channel: nobody here hears it.
            return false;
        }
        let (fc0, fc1) = (frame[0], frame[1]);
        match fc0 & 0x0c {
            0x00 => self.management(fc0 & 0xf0, a1, a2, frame, freq, tsf_us, out),
            0x08 if a1 == BSSID => self.data(fc0, fc1, a2, frame, out),
            _ => {}
        }
        a1 == BSSID
    }

    #[allow(clippy::too_many_arguments)]
    fn management(&mut self, subtype: u8, a1: [u8; 6], sta: [u8; 6], frame: &[u8], freq: Option<u32>, tsf_us: u64, out: &mut Vec<Out>) {
        let body = &frame[HDR..];
        match subtype {
            PROBE_REQ => {
                let bssid_ok = mac(frame, 16).is_some_and(|b| b == BROADCAST || b == BSSID);
                let ssid_ok = ssid(body).is_some_and(|s| s.is_empty() || s == SSID);
                if (a1 == BROADCAST || a1 == BSSID) && bssid_ok && ssid_ok && freq.is_none_or(|f| f == FREQ) {
                    let mut f = self.mgmt(PROBE_RESP, sta, 64);
                    self.bss_body(&mut f, tsf_us, None);
                    out.push(Out::Air(f));
                }
            }
            AUTH if a1 == BSSID => {
                let (Some(alg), Some(seq)) = (le16(body, 0), le16(body, 2)) else { return };
                if seq != 1 {
                    return;
                }
                let status = if alg == 0 { SUCCESS } else { UNSUPPORTED_AUTH_ALG };
                let mut f = self.mgmt(AUTH, sta, 6);
                for v in [alg, 2, status] {
                    f.extend_from_slice(&v.to_le_bytes());
                }
                out.push(Out::Air(f));
            }
            ASSOC_REQ | REASSOC_REQ if a1 == BSSID => {
                // Capability and listen interval, then (reassociation) the current AP.
                let ies = body.get(if subtype == ASSOC_REQ { 4 } else { 10 }..).unwrap_or(&[]);
                let status = if ssid(ies) == Some(SSID) { SUCCESS } else { UNSPECIFIED };
                let resp = if subtype == ASSOC_REQ { ASSOC_RESP } else { REASSOC_RESP };
                let mut f = self.mgmt(resp, sta, 24);
                f.extend_from_slice(&CAPABILITY.to_le_bytes());
                f.extend_from_slice(&status.to_le_bytes());
                f.extend_from_slice(&0xc001u16.to_le_bytes()); // AID 1
                ie(&mut f, IE_RATES, &RATES);
                ie(&mut f, IE_EXT_RATES, &EXT_RATES);
                out.push(Out::Air(f));
                if status == SUCCESS {
                    self.station = Some(sta);
                }
            }
            DEAUTH | DISASSOC if a1 == BSSID && self.station == Some(sta) => self.station = None,
            _ => {}
        }
    }

    /// A data frame to the BSSID: from the associated station, its payload as an Ethernet frame;
    /// from any other, a deauthentication (it thinks it is associated and isn't).
    fn data(&mut self, fc0: u8, fc1: u8, sta: [u8; 6], frame: &[u8], out: &mut Vec<Out>) {
        if self.station != Some(sta) {
            let mut f = self.mgmt(DEAUTH, sta, 2);
            f.extend_from_slice(&NOT_ASSOCIATED.to_le_bytes());
            out.push(Out::Air(f));
            return;
        }
        let subtype = fc0 >> 4;
        // Null functions carry nothing; protected frames, frames not to the DS and A-MSDUs
        // (QoS control bit 7) don't happen on this network.
        if subtype & 0x4 != 0 || fc1 & (TO_DS | FROM_DS | PROTECTED) != TO_DS {
            return;
        }
        let qos = subtype & 0x8 != 0;
        let mut at = HDR;
        if qos {
            if frame.get(HDR).is_none_or(|q| q & 0x80 != 0) {
                return;
            }
            at += 2;
            if fc1 & ORDER != 0 {
                at += 4;
            }
        }
        let (Some(llc), Some(da)) = (frame.get(at..at + 8), mac(frame, 16)) else { return };
        if llc[..6] != SNAP && llc[..6] != BRIDGE_TUNNEL {
            return;
        }
        let mut e = Vec::with_capacity(14 + frame.len() - at - 8);
        e.extend_from_slice(&da);
        e.extend_from_slice(&sta);
        e.extend_from_slice(&llc[6..8]);
        e.extend_from_slice(&frame[at + 8..]);
        out.push(Out::Lan(e));
    }

    /// An Ethernet frame from the network for the station, as a data frame from the DS; `None`
    /// while no station is associated or it is for someone else.
    pub fn to_station(&mut self, eth: &[u8]) -> Option<Vec<u8>> {
        let sta = self.station?;
        let (da, sa) = (mac(eth, 0)?, mac(eth, 6)?);
        let ethertype = eth.get(12..14)?;
        if da != sta && !is_group(&da) {
            return None;
        }
        let mut f = self.header(DATA, FROM_DS, da, BSSID, sa, 8 + eth.len() - 14);
        f.extend_from_slice(&SNAP);
        f.extend_from_slice(ethertype);
        f.extend_from_slice(&eth[14..]);
        Some(f)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub const STA: [u8; 6] = [0x02, 0x16, 0x44, 0x00, 0x00, 0x00];

    fn mgmt_from_sta(subtype: u8, to: [u8; 6], bssid: [u8; 6], body: &[u8]) -> Vec<u8> {
        let mut f = vec![subtype, 0, 0, 0];
        f.extend_from_slice(&to);
        f.extend_from_slice(&STA);
        f.extend_from_slice(&bssid);
        f.extend_from_slice(&[0x10, 0]);
        f.extend_from_slice(body);
        f
    }

    pub fn probe(ssid: &[u8]) -> Vec<u8> {
        let mut body = vec![IE_SSID, ssid.len() as u8];
        body.extend_from_slice(ssid);
        ie(&mut body, IE_RATES, &RATES);
        mgmt_from_sta(PROBE_REQ, BROADCAST, BROADCAST, &body)
    }

    pub fn auth(alg: u16) -> Vec<u8> {
        mgmt_from_sta(AUTH, BSSID, BSSID, &[alg.to_le_bytes(), 1u16.to_le_bytes(), 0u16.to_le_bytes()].concat())
    }

    pub fn assoc(ssid: &[u8]) -> Vec<u8> {
        let mut body = vec![0x01, 0x04, 0x0a, 0x00]; // capability, listen interval
        ie(&mut body, IE_SSID, ssid);
        ie(&mut body, IE_RATES, &RATES);
        mgmt_from_sta(ASSOC_REQ, BSSID, BSSID, &body)
    }

    /// A data frame the station sends, as mac80211 builds it for a non-QoS AP.
    pub fn data_from_sta(da: [u8; 6], ethertype: u16, payload: &[u8]) -> Vec<u8> {
        let mut f = vec![DATA, TO_DS, 0, 0];
        f.extend_from_slice(&BSSID);
        f.extend_from_slice(&STA);
        f.extend_from_slice(&da);
        f.extend_from_slice(&[0x20, 0]);
        f.extend_from_slice(&SNAP);
        f.extend_from_slice(&ethertype.to_be_bytes());
        f.extend_from_slice(payload);
        f
    }

    fn air(out: Vec<Out>) -> Vec<Vec<u8>> {
        out.into_iter().map(|o| if let Out::Air(f) = o { f } else { panic!("not an air frame: {o:?}") }).collect()
    }

    fn associated() -> Ap {
        let mut ap = Ap::default();
        let mut out = Vec::new();
        assert!(ap.receive(&auth(0), Some(FREQ), 0, &mut out));
        assert!(ap.receive(&assoc(SSID), Some(FREQ), 0, &mut out));
        assert_eq!(ap.station(), Some(STA));
        ap
    }

    /// The fixed fields and elements of a beacon or probe response.
    fn bss(f: &[u8]) -> (u64, u16, u16, Vec<(u8, Vec<u8>)>) {
        let b = &f[HDR..];
        let tsf = u64::from_le_bytes(b[..8].try_into().expect("tsf"));
        (tsf, le16(b, 8).expect("interval"), le16(b, 10).expect("cap"), elements(&b[12..]).map(|(i, p)| (i, p.to_vec())).collect())
    }

    #[test]
    fn beacons_advertise_stocks_open_network_with_a_dtim_every_second() {
        let mut ap = Ap::default();
        let b = ap.beacon(1_024_000);
        assert_eq!((b[0], b[1]), (BEACON, 0));
        assert_eq!((&b[4..10], &b[10..16], &b[16..22]), (&BROADCAST[..], &BSSID[..], &BSSID[..]));
        let (tsf, interval, cap, ies) = bss(&b);
        assert_eq!((tsf, interval, cap), (1_024_000, 100, 0x0401), "ESS and short slot, no privacy bit: open");
        let get = |id: u8| ies.iter().find(|(i, _)| *i == id).map(|(_, p)| p.clone());
        assert_eq!(get(IE_SSID).as_deref(), Some(&b"AndroidWifi"[..]));
        assert_eq!(get(IE_DS), Some(vec![6]), "channel 6, 2437 MHz");
        assert_eq!(get(IE_TIM), Some(vec![1, 2, 0, 0]));
        assert_eq!(get(IE_RATES).map(|r| r.len()), Some(8));
        assert_eq!(get(IE_EXT_RATES), Some(vec![0x30, 0x48, 0x60, 0x6c]), "to 54 Mbps");
        assert!(get(48).is_none() && get(221).is_none(), "no RSN, no WMM");
        let next = ap.beacon(1_126_400);
        assert_eq!(bss(&next).3.iter().find(|(i, _)| *i == IE_TIM).map(|(_, p)| p[0]), Some(0), "DTIM count counts down");
        assert_ne!(b[22..24], next[22..24], "sequence numbers advance");
    }

    #[test]
    fn probes_on_the_channel_for_any_or_this_network_get_a_response() {
        let mut ap = Ap::default();
        for ssid in [&b""[..], SSID] {
            let mut out = Vec::new();
            assert!(!ap.receive(&probe(ssid), Some(FREQ), 5, &mut out), "a broadcast probe isn't acknowledged");
            let f = air(out).pop().expect("probe response");
            assert_eq!((f[0], &f[4..10], &f[10..16]), (PROBE_RESP, &STA[..], &BSSID[..]));
            let (tsf, _, cap, ies) = bss(&f);
            assert_eq!((tsf, cap), (5, CAPABILITY));
            assert!(ies.iter().all(|(i, _)| *i != IE_TIM), "no TIM outside a beacon");
        }
        for (ssid, freq) in [(&b"OtherNet"[..], Some(FREQ)), (SSID, Some(2412)), (&b""[..], Some(5180))] {
            let mut out = Vec::new();
            ap.receive(&probe(ssid), freq, 5, &mut out);
            assert!(out.is_empty(), "{ssid:?} on {freq:?}");
        }
    }

    #[test]
    fn open_authentication_and_association_make_the_station_associated() {
        let mut ap = Ap::default();
        let mut out = Vec::new();
        assert!(ap.receive(&auth(0), Some(FREQ), 0, &mut out), "acknowledged");
        let f = air(std::mem::take(&mut out)).pop().expect("auth");
        assert_eq!((f[0], &f[4..10], &f[HDR..]), (AUTH, &STA[..], &[0, 0, 2, 0, 0, 0][..]), "open, transaction 2, success");
        assert!(ap.receive(&assoc(SSID), Some(FREQ), 0, &mut out));
        let f = air(out).pop().expect("assoc resp");
        assert_eq!((f[0], le16(&f, HDR + 2), le16(&f, HDR + 4)), (ASSOC_RESP, Some(SUCCESS), Some(0xc001)), "AID 1");
        assert_eq!(ap.station(), Some(STA));
    }

    #[test]
    fn a_frame_cut_short_anywhere_never_panics() {
        let gw = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let frames = [probe(SSID), auth(0), assoc(SSID), data_from_sta(gw, 0x0800, b"an ip packet")];
        for f in &frames {
            for n in 0..=f.len() {
                let mut ap = associated();
                let mut out = Vec::new();
                ap.receive(&f[..n], Some(FREQ), 0, &mut out);
                ap.to_station(&f[..n]);
            }
        }
    }

    #[test]
    fn shared_key_and_other_networks_are_refused() {
        let mut ap = Ap::default();
        let mut out = Vec::new();
        ap.receive(&auth(1), Some(FREQ), 0, &mut out);
        assert_eq!(le16(&air(std::mem::take(&mut out))[0], HDR + 4), Some(UNSUPPORTED_AUTH_ALG));
        ap.receive(&assoc(b"Elsewhere"), Some(FREQ), 0, &mut out);
        assert_eq!(le16(&air(out)[0], HDR + 2), Some(UNSPECIFIED));
        assert_eq!(ap.station(), None);
    }

    #[test]
    fn the_stations_data_becomes_ethernet_and_ethernet_for_it_becomes_data() {
        let mut ap = associated();
        let gw = [0x52, 0x55, 0x0a, 0x00, 0x02, 0x02];
        let mut out = Vec::new();
        assert!(ap.receive(&data_from_sta(gw, 0x0800, b"an ip packet"), Some(FREQ), 0, &mut out));
        let mut want = gw.to_vec();
        want.extend_from_slice(&STA);
        want.extend_from_slice(&[0x08, 0x00]);
        want.extend_from_slice(b"an ip packet");
        assert_eq!(out, [Out::Lan(want.clone())]);

        // And back: the reply, from the gateway to the station.
        let mut reply = STA.to_vec();
        reply.extend_from_slice(&gw);
        reply.extend_from_slice(&[0x08, 0x06]);
        reply.extend_from_slice(b"an arp reply");
        let f = ap.to_station(&reply).expect("for the station");
        assert_eq!((f[0], f[1]), (DATA, FROM_DS));
        assert_eq!((&f[4..10], &f[10..16], &f[16..22]), (&STA[..], &BSSID[..], &gw[..]), "DA, BSSID, SA");
        assert_eq!(&f[HDR..HDR + 8], &[0xaa, 0xaa, 3, 0, 0, 0, 0x08, 0x06]);
        assert_eq!(&f[HDR + 8..], b"an arp reply");
        let mut other = reply.clone();
        other[..6].copy_from_slice(&[0x02, 0, 0, 0, 0, 9]);
        assert_eq!(ap.to_station(&other), None, "for someone else");
        let mut bcast = reply;
        bcast[..6].copy_from_slice(&BROADCAST);
        assert!(ap.to_station(&bcast).is_some(), "broadcast reaches the station");
    }

    #[test]
    fn a_qos_frame_loses_its_qos_control_and_null_frames_carry_nothing() {
        let mut ap = associated();
        let mut qos = data_from_sta(BROADCAST, 0x0806, b"who-has");
        qos[0] = 0x88;
        qos.splice(HDR..HDR, [0, 0]);
        let mut out = Vec::new();
        ap.receive(&qos, Some(FREQ), 0, &mut out);
        assert!(matches!(&out[..], [Out::Lan(e)] if e[12..] == *b"\x08\x06who-has"), "{out:?}");
        let mut null = data_from_sta(BSSID, 0, b"");
        null[0] = 0x48;
        null.truncate(HDR);
        let mut out = Vec::new();
        assert!(ap.receive(&null, Some(FREQ), 0, &mut out), "acknowledged: mac80211's connection monitor counts on it");
        assert!(out.is_empty());
    }

    #[test]
    fn data_from_a_station_that_isnt_associated_gets_it_deauthenticated() {
        let mut ap = Ap::default();
        let mut out = Vec::new();
        ap.receive(&data_from_sta(BROADCAST, 0x0800, b"x"), Some(FREQ), 0, &mut out);
        let f = air(out).pop().expect("deauth");
        assert_eq!((f[0], &f[4..10], le16(&f, HDR)), (DEAUTH, &STA[..], Some(NOT_ASSOCIATED)));
        assert_eq!(ap.to_station(b"\xff\xff\xff\xff\xff\xff\x52\x55\x0a\x00\x02\x02\x08\x00"), None, "nothing goes out unassociated");
    }

    #[test]
    fn deauthentication_and_reset_forget_the_station() {
        let mut ap = associated();
        let mut out = Vec::new();
        ap.receive(&mgmt_from_sta(DEAUTH, BSSID, BSSID, &3u16.to_le_bytes()), Some(FREQ), 0, &mut out);
        assert_eq!(ap.station(), None);
        let mut ap = associated();
        ap.reset();
        assert_eq!(ap.station(), None);
    }

    #[test]
    fn frames_to_others_are_neither_acknowledged_nor_answered() {
        let mut ap = associated();
        let mut f = data_from_sta(BROADCAST, 0x0800, b"x");
        f[4..10].copy_from_slice(&[0x02, 0, 0, 0, 0, 7]);
        let mut out = Vec::new();
        assert!(!ap.receive(&f, Some(FREQ), 0, &mut out));
        assert!(!ap.receive(&f[..10], Some(FREQ), 0, &mut out), "too short to be anything");
        assert!(out.is_empty());
    }
}
