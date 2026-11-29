//! The messages on mac80211_hwsim's virtio queues: generic netlink, as its netlink medium has
//! them (`drivers/net/wireless/virtual/mac80211_hwsim.h`).
//!
//! Each buffer holds one message: a `nlmsghdr`, a `genlmsghdr` and attributes. The guest sends
//! `HWSIM_CMD_FRAME` (an 802.11 frame its radio transmits, with a cookie) on the tx queue and
//! takes `HWSIM_CMD_FRAME` (a frame its radio receives) and `HWSIM_CMD_TX_INFO_FRAME` (the
//! transmit status of a cookie: acknowledged or not) on the rx queue. Every frame it sends waits
//! in the radio's pending queue for its status, and past 64 waiting the driver drops the oldest,
//! so each one gets an answer.
//!
//! The guest's tx buffers are the whole socket buffer (`skb_end_offset`), longer than the
//! message: `nlmsg_len` says where it ends.

const NLMSG_HDR: usize = 16;
const GENL_HDR: usize = 4;
/// `nlmsg_type`: the family id. The guest's parser (`genlmsg_parse` on the buffer) doesn't look
/// at it; this is the first id the kernel hands out (`GENL_START_ALLOC`).
const FAMILY: u16 = 0x13;

pub const CMD_FRAME: u8 = 2;
pub const CMD_TX_INFO_FRAME: u8 = 3;

const ATTR_ADDR_RECEIVER: u16 = 1;
const ATTR_ADDR_TRANSMITTER: u16 = 2;
const ATTR_FRAME: u16 = 3;
const ATTR_FLAGS: u16 = 4;
const ATTR_RX_RATE: u16 = 5;
const ATTR_SIGNAL: u16 = 6;
const ATTR_TX_INFO: u16 = 7;
const ATTR_COOKIE: u16 = 8;
const ATTR_FREQ: u16 = 19;
/// `NLA_F_NESTED | NLA_F_NET_BYTEORDER`: flags on an attribute's type, not part of it.
const NLA_TYPE_MASK: u16 = 0x3fff;

/// The sender asked for a transmit status (mac80211's `IEEE80211_TX_CTL_REQ_TX_STATUS`).
pub const TX_CTL_REQ_TX_STATUS: u32 = 1;
/// A group-addressed frame: nothing acknowledges it.
pub const TX_CTL_NO_ACK: u32 = 2;
/// In a status: the receiver acknowledged the frame.
pub const TX_STAT_ACK: u32 = 4;

/// `IEEE80211_TX_MAX_RATES` entries of `struct hwsim_tx_rate { s8 idx; u8 count; }`.
const TX_RATES: usize = 4;

/// A frame the guest's radio transmits.
#[derive(Debug, PartialEq, Eq)]
pub struct TxFrame<'a> {
    /// The radio's address, which the frames for it are addressed to.
    pub transmitter: [u8; 6],
    pub frame: &'a [u8],
    pub flags: u32,
    /// The rates mac80211 asked for, echoed in the status.
    pub tx_info: &'a [u8],
    pub cookie: u64,
    /// The channel the radio was on (MHz).
    pub freq: Option<u32>,
}

fn le16(b: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([b[at], b[at + 1]])
}

fn u32_of(b: &[u8]) -> Option<u32> {
    Some(u32::from_ne_bytes(b.get(..4)?.try_into().ok()?))
}

/// The attributes after the headers, as (type, payload); stops at the first malformed one.
fn attrs(msg: &[u8]) -> impl Iterator<Item = (u16, &[u8])> {
    let mut at = NLMSG_HDR + GENL_HDR;
    std::iter::from_fn(move || {
        let hdr = msg.get(at..at + 4)?;
        let len = usize::from(le16(hdr, 0));
        let payload = msg.get(at + 4..at + len.max(4))?;
        at += len.max(4).next_multiple_of(4);
        Some((le16(hdr, 2) & NLA_TYPE_MASK, payload))
    })
}

/// A `HWSIM_CMD_FRAME` from the guest; `None` for any other message or one missing what a
/// status needs. Netlink is the host's byte order, and the guest's and this host's agree (both
/// little-endian).
pub fn parse(buf: &[u8]) -> Option<TxFrame<'_>> {
    let len = u32_of(buf)? as usize;
    let msg = buf.get(..len)?;
    if msg.len() < NLMSG_HDR + GENL_HDR || msg[NLMSG_HDR] != CMD_FRAME {
        return None;
    }
    let (mut transmitter, mut frame, mut flags, mut tx_info, mut cookie, mut freq) = (None, None, None, None, None, None);
    for (ty, p) in attrs(msg) {
        match ty {
            ATTR_ADDR_TRANSMITTER => transmitter = p.get(..6).and_then(|a| <[u8; 6]>::try_from(a).ok()),
            ATTR_FRAME => frame = Some(p),
            ATTR_FLAGS => flags = u32_of(p),
            ATTR_TX_INFO => tx_info = Some(p),
            ATTR_COOKIE => cookie = p.get(..8).map(|c| u64::from_ne_bytes(c.try_into().unwrap_or_default())),
            ATTR_FREQ => freq = u32_of(p),
            _ => {}
        }
    }
    Some(TxFrame {
        transmitter: transmitter?,
        frame: frame?,
        flags: flags.unwrap_or(0),
        tx_info: tx_info.unwrap_or(&[]),
        cookie: cookie?,
        freq,
    })
}

/// A message under construction.
struct Msg(Vec<u8>);

impl Msg {
    fn new(cmd: u8, capacity: usize) -> Msg {
        let mut b = Vec::with_capacity(NLMSG_HDR + GENL_HDR + capacity);
        b.extend_from_slice(&[0; 4]); // nlmsg_len, filled in by `done`
        b.extend_from_slice(&FAMILY.to_ne_bytes());
        b.extend_from_slice(&[0; 10]); // flags, seq, pid
        b.extend_from_slice(&[cmd, 1, 0, 0]); // cmd, version, reserved
        Msg(b)
    }

    fn put(mut self, ty: u16, payload: &[u8]) -> Msg {
        self.0.extend_from_slice(&((4 + payload.len()) as u16).to_ne_bytes());
        self.0.extend_from_slice(&ty.to_ne_bytes());
        self.0.extend_from_slice(payload);
        self.0.resize(self.0.len().next_multiple_of(4), 0);
        self
    }

    fn done(mut self) -> Vec<u8> {
        let len = self.0.len() as u32;
        self.0[..4].copy_from_slice(&len.to_ne_bytes());
        self.0
    }
}

/// A frame for the guest's radio at `receiver`: received at `rate` (an index into the band's
/// bitrates), `signal` dBm, on `freq` MHz. The guest drops a frame on another channel than the
/// one its radio is on or scanning.
pub fn frame(receiver: [u8; 6], frame: &[u8], rate: u32, signal: i32, freq: u32) -> Vec<u8> {
    Msg::new(CMD_FRAME, frame.len() + 48)
        .put(ATTR_ADDR_RECEIVER, &receiver)
        .put(ATTR_FRAME, frame)
        .put(ATTR_RX_RATE, &rate.to_ne_bytes())
        .put(ATTR_SIGNAL, &signal.to_ne_bytes())
        .put(ATTR_FREQ, &freq.to_ne_bytes())
        .done()
}

/// The transmit status of `tx`: acknowledged (`acked`, for a unicast frame the receiver took)
/// or not, sent at its first rate on the first try.
pub fn tx_status(tx: &TxFrame<'_>, acked: bool, signal: i32) -> Vec<u8> {
    let mut rates = [0u8; TX_RATES * 2];
    for (i, r) in rates.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        r[0] = if i == 0 { tx.tx_info.first().copied().unwrap_or(0) } else { 0xff }; // idx -1: unused
        r[1] = u8::from(i == 0);
    }
    let flags = if acked && tx.flags & TX_CTL_NO_ACK == 0 { tx.flags | TX_STAT_ACK } else { tx.flags & !TX_STAT_ACK };
    let mut m = Msg::new(CMD_TX_INFO_FRAME, 64)
        .put(ATTR_ADDR_TRANSMITTER, &tx.transmitter)
        .put(ATTR_FLAGS, &flags.to_ne_bytes())
        .put(ATTR_SIGNAL, &signal.to_ne_bytes())
        .put(ATTR_TX_INFO, &rates)
        .put(ATTR_COOKIE, &tx.cookie.to_ne_bytes());
    if let Some(f) = tx.freq {
        m = m.put(ATTR_FREQ, &f.to_ne_bytes());
    }
    m.done()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const RADIO: [u8; 6] = [0x02, 0x16, 0x44, 0, 0, 0];

    /// A `HWSIM_CMD_FRAME` as the guest's driver builds it (`mac80211_hwsim_tx_frame_nl`): the
    /// cookie behind a pad attribute, so its payload is 8-aligned, and the buffer longer than the
    /// message.
    pub fn guest_frame(radio: [u8; 6], frame: &[u8], flags: u32, cookie: u64, freq: u32) -> Vec<u8> {
        let mut m = Msg::new(CMD_FRAME, frame.len() + 64)
            .put(ATTR_ADDR_TRANSMITTER, &radio)
            .put(ATTR_FRAME, frame)
            .put(ATTR_FLAGS, &flags.to_ne_bytes())
            .put(ATTR_TX_INFO, &[3, 2, 0xff, 0, 0xff, 0, 0xff, 0])
            .put(21, &[0; 8]) // HWSIM_ATTR_TX_INFO_FLAGS
            .put(ATTR_FREQ, &freq.to_ne_bytes());
        if !(m.0.len() + 4).is_multiple_of(8) {
            m = m.put(20, &[]); // HWSIM_ATTR_PAD
        }
        let mut b = m.put(ATTR_COOKIE, &cookie.to_ne_bytes()).done();
        b.resize(b.len() + 300, 0xee);
        b
    }

    /// The attributes of a message the guest receives, as its policy reads them.
    pub fn read(msg: &[u8]) -> (u8, Vec<(u16, Vec<u8>)>) {
        assert_eq!(u32_of(msg).expect("len") as usize, msg.len(), "nlmsg_len is the message");
        assert_eq!(msg.len() % 4, 0, "attributes padded to 4");
        (msg[NLMSG_HDR], attrs(msg).map(|(t, p)| (t, p.to_vec())).collect())
    }

    pub fn attr(attrs: &[(u16, Vec<u8>)], ty: u16) -> Option<&[u8]> {
        attrs.iter().find(|(t, _)| *t == ty).map(|(_, p)| p.as_slice())
    }

    #[test]
    fn a_guest_frame_parses_past_its_pad_and_the_rest_of_the_buffer() {
        let f = b"\x40\x00 a probe request";
        let msg = guest_frame(RADIO, f, TX_CTL_REQ_TX_STATUS | TX_CTL_NO_ACK, 0x1122_3344_5566_7788, 2412);
        let tx = parse(&msg).expect("frame");
        assert_eq!(
            tx,
            TxFrame {
                transmitter: RADIO,
                frame: f,
                flags: 3,
                tx_info: &[3, 2, 0xff, 0, 0xff, 0, 0xff, 0],
                cookie: 0x1122_3344_5566_7788,
                freq: Some(2412)
            }
        );
    }

    #[test]
    fn other_commands_and_short_or_incomplete_messages_are_not_frames() {
        let mut msg = guest_frame(RADIO, b"x", 0, 1, 2437);
        assert!(parse(&msg[..10]).is_none(), "shorter than its length");
        msg[NLMSG_HDR] = CMD_TX_INFO_FRAME;
        assert!(parse(&msg).is_none());
        let no_cookie = Msg::new(CMD_FRAME, 16).put(ATTR_ADDR_TRANSMITTER, &RADIO).put(ATTR_FRAME, b"x").done();
        assert!(parse(&no_cookie).is_none(), "nothing to answer with");
        let truncated_attr = {
            let mut m = Msg::new(CMD_FRAME, 16).put(ATTR_ADDR_TRANSMITTER, &RADIO).done();
            m[NLMSG_HDR + GENL_HDR..][..2].copy_from_slice(&200u16.to_ne_bytes());
            m
        };
        assert!(parse(&truncated_attr).is_none());
    }

    #[test]
    fn a_received_frame_carries_what_the_guest_requires() {
        let msg = frame(RADIO, b"beacon bytes", 11, -50, 2437);
        let (cmd, a) = read(&msg);
        assert_eq!(cmd, CMD_FRAME);
        // hwsim_cloned_frame_received_nl drops a frame missing any of these four.
        assert_eq!(attr(&a, ATTR_ADDR_RECEIVER), Some(&RADIO[..]));
        assert_eq!(attr(&a, ATTR_FRAME), Some(&b"beacon bytes"[..]));
        assert_eq!(attr(&a, ATTR_RX_RATE), Some(&11u32.to_ne_bytes()[..]));
        assert_eq!(attr(&a, ATTR_SIGNAL), Some(&(-50i32).to_ne_bytes()[..]));
        assert_eq!(attr(&a, ATTR_FREQ), Some(&2437u32.to_ne_bytes()[..]));
    }

    #[test]
    fn a_status_acknowledges_unicast_and_never_a_no_ack_frame() {
        let msg = guest_frame(RADIO, b"x", TX_CTL_REQ_TX_STATUS, 7, 2437);
        let tx = parse(&msg).expect("frame");
        let (cmd, a) = read(&tx_status(&tx, true, -50));
        assert_eq!(cmd, CMD_TX_INFO_FRAME);
        assert_eq!(attr(&a, ATTR_ADDR_TRANSMITTER), Some(&RADIO[..]));
        assert_eq!(attr(&a, ATTR_FLAGS), Some(&(TX_CTL_REQ_TX_STATUS | TX_STAT_ACK).to_ne_bytes()[..]));
        assert_eq!(attr(&a, ATTR_COOKIE), Some(&7u64.to_ne_bytes()[..]));
        assert_eq!(attr(&a, ATTR_TX_INFO), Some(&[3, 1, 0xff, 0, 0xff, 0, 0xff, 0][..]), "the first rate, once");
        assert!(attr(&a, ATTR_SIGNAL).is_some(), "required with the others");

        let unacked = parse(&msg).map(|tx| read(&tx_status(&tx, false, -50)).1).expect("status");
        assert_eq!(attr(&unacked, ATTR_FLAGS), Some(&TX_CTL_REQ_TX_STATUS.to_ne_bytes()[..]));
        let group = guest_frame(RADIO, b"x", TX_CTL_NO_ACK, 8, 2437);
        let group = parse(&group).map(|tx| read(&tx_status(&tx, true, -50)).1).expect("status");
        assert_eq!(attr(&group, ATTR_FLAGS), Some(&TX_CTL_NO_ACK.to_ne_bytes()[..]), "nothing acknowledges a group frame");
    }
}
