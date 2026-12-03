//! The browser stream (#1175): a device's H.264 as length-prefixed envelopes a page decodes with
//! WebCodecs, over one HTTP response with no media server between (`simee mcp --http`'s
//! `/stream.avcc`, docs/streaming.md "In a browser without a media server"). Pure: bytes in, bytes
//! out.
//!
//! An envelope is a 4-byte big-endian payload length, a 1-byte [`Tag`], then the payload:
//! - [`Tag::Config`]: an `avcC` record ([`crate::fmp4::avcc_record`]), the `description` of the
//!   page's `VideoDecoderConfig`. WebCodecs then reads chunks in the "avc" format: 4-byte
//!   length-prefixed NAL units with the SPS and PPS out of band. It comes before the first IDR and
//!   again before any IDR whose SPS or PPS changed (a rotation, a new size).
//! - [`Tag::Key`] and [`Tag::Delta`]: an 8-byte big-endian presentation time in microseconds,
//!   then one access unit as a length-prefixed sample (no SPS, PPS or delimiters).
//! - [`Tag::End`]: why the stream ended, as UTF-8 text; nothing follows it.
//!
//! [`Framer`] turns the encoder's Annex B units into envelopes: nothing until an IDR, the config
//! before it, and after [`Framer::lost`] (the viewer's queue overflowed) nothing until the next
//! IDR, since a delta whose reference is gone can't be decoded. [`Reader`] parses envelopes back,
//! bounded, for tests and clients.

use std::fmt;

use crate::fmp4::{annex_b_units, avcc_record};

/// The response's content type.
pub const CONTENT_TYPE: &str = "application/vnd.simee.avcc-stream";
/// The envelope header: the payload length and the tag.
pub const HEADER: usize = 5;
/// The largest payload a [`Reader`] takes (an IDR of a large screen is a few hundred KB).
pub const MAX_PAYLOAD: usize = 16 << 20;

const NAL_IDR: u8 = 5;
const NAL_SPS: u8 = 7;
const NAL_PPS: u8 = 8;
const NAL_AUD: u8 = 9;

/// What an envelope carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Tag {
    /// An `avcC` record.
    Config = 1,
    /// An IDR access unit.
    Key = 2,
    /// Any other access unit.
    Delta = 3,
    /// The reason the stream ended.
    End = 4,
}

impl Tag {
    pub fn from_byte(b: u8) -> Option<Tag> {
        match b {
            1 => Some(Tag::Config),
            2 => Some(Tag::Key),
            3 => Some(Tag::Delta),
            4 => Some(Tag::End),
            _ => None,
        }
    }
}

/// Appends one envelope to `out`.
pub fn write(out: &mut Vec<u8>, tag: Tag, payload: &[u8]) {
    out.reserve(HEADER + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.push(tag as u8);
    out.extend_from_slice(payload);
}

/// An [`Tag::End`] envelope.
pub fn end(reason: &str) -> Vec<u8> {
    let mut out = Vec::new();
    write(&mut out, Tag::End, reason.as_bytes());
    out
}

/// Why a unit or an envelope was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// An IDR with no SPS or PPS of its own and none seen before.
    NoParameterSets,
    /// An SPS this can't make an `avcC` of.
    BadParameterSet,
    /// A unit with no picture (only parameter sets or delimiters).
    NoPicture,
    /// A tag this doesn't know.
    UnknownTag(u8),
    /// A payload over [`MAX_PAYLOAD`].
    TooLarge(usize),
    /// A frame payload shorter than its timestamp.
    Truncated,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::NoParameterSets => write!(f, "an IDR before any SPS and PPS"),
            Error::BadParameterSet => write!(f, "an SPS or PPS that makes no avcC record"),
            Error::NoPicture => write!(f, "an access unit with no picture"),
            Error::UnknownTag(t) => write!(f, "unknown envelope tag {t}"),
            Error::TooLarge(n) => write!(f, "an envelope of {n} bytes, over the {MAX_PAYLOAD} limit"),
            Error::Truncated => write!(f, "a frame envelope shorter than its timestamp"),
        }
    }
}

impl std::error::Error for Error {}

/// What [`Framer::push`] did with a unit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Framed {
    /// Envelopes for it were appended: a config first when `config`.
    Sent { config: bool },
    /// A delta while waiting for an IDR: dropped.
    Skipped,
}

/// Annex B access units in, envelopes out, for one viewer.
#[derive(Clone, Debug, Default)]
pub struct Framer {
    /// The SPS and PPS of the last config sent.
    sent: Option<(Vec<u8>, Vec<u8>)>,
    /// Waiting for an IDR: before the first, and after a loss.
    waiting: bool,
    started: bool,
}

impl Framer {
    pub fn new() -> Framer {
        Framer::default()
    }

    /// Units were lost before reaching this viewer: deltas are dropped until the next IDR.
    pub fn lost(&mut self) {
        self.waiting = true;
    }

    /// Whether the next unit it can send is an IDR.
    pub fn awaiting_key(&self) -> bool {
        self.waiting || !self.started
    }

    /// Appends the envelopes for one access unit (Annex B; an IDR carries or follows its SPS and
    /// PPS) to `out`. An `Err` appends nothing and leaves the framer waiting for an IDR.
    pub fn push(&mut self, annex_b: &[u8], pts_us: u64, keyframe: bool, out: &mut Vec<u8>) -> Result<Framed, Error> {
        let units = annex_b_units(annex_b);
        let kind = |n: &[u8]| n.first().map_or(0, |b| b & 0x1f);
        let keyframe = keyframe || units.iter().any(|n| kind(n) == NAL_IDR);
        if !keyframe && self.awaiting_key() {
            return Ok(Framed::Skipped);
        }
        let picture: Vec<&[u8]> = units.iter().copied().filter(|n| !matches!(kind(n), NAL_SPS | NAL_PPS | NAL_AUD)).collect();
        let fail = |framer: &mut Framer, e| {
            framer.waiting = true;
            Err(e)
        };
        if picture.is_empty() {
            return fail(self, Error::NoPicture);
        }
        let mut config = false;
        if keyframe {
            let find = |t| units.iter().copied().find(|n| kind(n) == t);
            let sets = match (find(NAL_SPS), find(NAL_PPS), &self.sent) {
                (Some(sps), Some(pps), _) => (sps.to_vec(), pps.to_vec()),
                (None, None, Some(sent)) => sent.clone(),
                (sps, pps, Some((s, p))) => (sps.unwrap_or(s).to_vec(), pps.unwrap_or(p).to_vec()),
                _ => return fail(self, Error::NoParameterSets),
            };
            if self.sent.as_ref() != Some(&sets) {
                let Some(record) = avcc_record(&sets.0, &sets.1) else { return fail(self, Error::BadParameterSet) };
                write(out, Tag::Config, &record);
                self.sent = Some(sets);
                config = true;
            }
        }
        let size = 8 + picture.iter().map(|n| 4 + n.len()).sum::<usize>();
        out.reserve(HEADER + size);
        out.extend_from_slice(&(size as u32).to_be_bytes());
        out.push(if keyframe { Tag::Key } else { Tag::Delta } as u8);
        out.extend_from_slice(&pts_us.to_be_bytes());
        for nal in picture {
            out.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            out.extend_from_slice(nal);
        }
        self.started = true;
        self.waiting = false;
        Ok(Framed::Sent { config })
    }
}

/// One parsed envelope.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Envelope {
    Config(Vec<u8>),
    /// A frame: its presentation time (µs), whether it is an IDR, and its sample.
    Frame {
        pts_us: u64,
        key: bool,
        sample: Vec<u8>,
    },
    End(String),
}

/// Envelopes from a byte stream that arrives in pieces.
#[derive(Clone, Debug, Default)]
pub struct Reader {
    buf: Vec<u8>,
}

impl Reader {
    pub fn new() -> Reader {
        Reader::default()
    }

    /// Takes bytes as they arrive.
    pub fn feed(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// Bytes fed that no envelope has taken yet.
    pub fn pending(&self) -> usize {
        self.buf.len()
    }

    /// The next whole envelope, `Ok(None)` until one has arrived. An `Err` is a broken stream.
    pub fn envelope(&mut self) -> Result<Option<Envelope>, Error> {
        if self.buf.len() < HEADER {
            return Ok(None);
        }
        let len = u32::from_be_bytes([self.buf[0], self.buf[1], self.buf[2], self.buf[3]]) as usize;
        if len > MAX_PAYLOAD {
            return Err(Error::TooLarge(len));
        }
        let tag = Tag::from_byte(self.buf[4]).ok_or(Error::UnknownTag(self.buf[4]))?;
        if self.buf.len() < HEADER + len {
            return Ok(None);
        }
        let payload: Vec<u8> = self.buf.drain(..HEADER + len).skip(HEADER).collect();
        Ok(Some(match tag {
            Tag::Config => Envelope::Config(payload),
            Tag::End => Envelope::End(String::from_utf8_lossy(&payload).into_owned()),
            Tag::Key | Tag::Delta => {
                let Some((pts, sample)) = payload.split_first_chunk::<8>() else { return Err(Error::Truncated) };
                Envelope::Frame { pts_us: u64::from_be_bytes(*pts), key: tag == Tag::Key, sample: sample.to_vec() }
            }
        }))
    }
}

/// The WebCodecs `codec` string for an `avcC` record: `avc1.PPCCLL`, its profile, compatibility
/// flags and level in hex (RFC 6381 3.3). The page builds the same string from the same bytes.
pub fn codec_string(avcc: &[u8]) -> Option<String> {
    let [_, profile, compat, level, ..] = avcc else { return None };
    Some(format!("avc1.{profile:02x}{compat:02x}{level:02x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPS: &[u8] = &[0x67, 0x42, 0xc0, 0x1f, 0xab, 0xcd];
    const PPS: &[u8] = &[0x68, 0xce, 0x3c, 0x80];
    const AUD: &[u8] = &[0x09, 0xf0];
    const IDR: &[u8] = &[0x65, 0x88, 0x84, 0x00, 0x01];
    const P: &[u8] = &[0x41, 0x9a, 0x02];

    fn annex_b(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|u| [&[0, 0, 0, 1][..], u].concat()).collect()
    }

    fn sample(units: &[&[u8]]) -> Vec<u8> {
        units.iter().flat_map(|u| [&(u.len() as u32).to_be_bytes()[..], u].concat()).collect()
    }

    fn read_all(bytes: &[u8]) -> Vec<Envelope> {
        let mut r = Reader::new();
        r.feed(bytes);
        let mut out = Vec::new();
        while let Some(e) = r.envelope().expect("envelope") {
            out.push(e);
        }
        assert_eq!(r.pending(), 0);
        out
    }

    #[test]
    fn nothing_is_sent_before_the_first_idr_then_the_config_comes_first() {
        let mut f = Framer::new();
        let mut out = Vec::new();
        assert_eq!(f.push(&annex_b(&[P]), 1, false, &mut out), Ok(Framed::Skipped));
        assert!(out.is_empty());
        assert_eq!(f.push(&annex_b(&[AUD, SPS, PPS, IDR]), 2_000, true, &mut out), Ok(Framed::Sent { config: true }));
        assert_eq!(f.push(&annex_b(&[P]), 35_000, false, &mut out), Ok(Framed::Sent { config: false }));
        assert_eq!(
            read_all(&out),
            vec![
                Envelope::Config(avcc_record(SPS, PPS).expect("avcC")),
                Envelope::Frame { pts_us: 2_000, key: true, sample: sample(&[IDR]) },
                Envelope::Frame { pts_us: 35_000, key: false, sample: sample(&[P]) },
            ]
        );
    }

    #[test]
    fn the_config_is_sent_again_only_when_the_parameter_sets_change() {
        let mut f = Framer::new();
        let mut out = Vec::new();
        f.push(&annex_b(&[SPS, PPS, IDR]), 0, true, &mut out).expect("first");
        // The same sets, and an IDR that relies on them: no config.
        assert_eq!(f.push(&annex_b(&[SPS, PPS, IDR]), 1, true, &mut out), Ok(Framed::Sent { config: false }));
        assert_eq!(f.push(&annex_b(&[IDR]), 2, true, &mut out), Ok(Framed::Sent { config: false }));
        // A rotation: a new SPS.
        let turned: &[u8] = &[0x67, 0x42, 0xc0, 0x28, 0x01];
        assert_eq!(f.push(&annex_b(&[turned, PPS, IDR]), 3, true, &mut out), Ok(Framed::Sent { config: true }));
        let configs: Vec<_> = read_all(&out).into_iter().filter(|e| matches!(e, Envelope::Config(_))).collect();
        assert_eq!(
            configs,
            vec![Envelope::Config(avcc_record(SPS, PPS).expect("a")), Envelope::Config(avcc_record(turned, PPS).expect("b"))]
        );
    }

    #[test]
    fn after_a_loss_deltas_wait_for_the_next_idr() {
        let mut f = Framer::new();
        let mut out = Vec::new();
        f.push(&annex_b(&[SPS, PPS, IDR]), 0, true, &mut out).expect("idr");
        f.lost();
        assert!(f.awaiting_key());
        out.clear();
        assert_eq!(f.push(&annex_b(&[P]), 1, false, &mut out), Ok(Framed::Skipped));
        assert!(out.is_empty());
        // The encoder's flag alone is enough, and the NAL type alone too.
        assert_eq!(f.push(&annex_b(&[IDR]), 2, false, &mut out), Ok(Framed::Sent { config: false }));
        assert!(!f.awaiting_key());
        assert_eq!(read_all(&out), vec![Envelope::Frame { pts_us: 2, key: true, sample: sample(&[IDR]) }]);
    }

    #[test]
    fn a_unit_that_cannot_be_decoded_is_refused_and_appends_nothing() {
        let mut f = Framer::new();
        let mut out = Vec::new();
        assert_eq!(f.push(&annex_b(&[IDR]), 0, true, &mut out), Err(Error::NoParameterSets));
        assert_eq!(f.push(&annex_b(&[SPS, PPS]), 0, true, &mut out), Err(Error::NoPicture));
        assert_eq!(f.push(&annex_b(&[&[0x67, 0x42], PPS, IDR]), 0, true, &mut out), Err(Error::BadParameterSet));
        assert!(out.is_empty());
        assert!(f.awaiting_key());
        // A later good IDR starts it.
        assert_eq!(f.push(&annex_b(&[SPS, PPS, IDR]), 1, true, &mut out), Ok(Framed::Sent { config: true }));
    }

    #[test]
    fn the_reader_takes_envelopes_split_anywhere_and_refuses_broken_ones() {
        let mut bytes = Vec::new();
        Framer::new().push(&annex_b(&[SPS, PPS, IDR]), 7, true, &mut bytes).expect("idr");
        bytes.extend(end("device shut down"));
        let mut r = Reader::new();
        let mut got = Vec::new();
        for b in &bytes {
            r.feed(&[*b]);
            while let Some(e) = r.envelope().expect("ok") {
                got.push(e);
            }
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got[2], Envelope::End("device shut down".into()));

        let mut r = Reader::new();
        r.feed(&[0, 0, 0, 1, 9, 0]);
        assert_eq!(r.envelope(), Err(Error::UnknownTag(9)));
        let mut r = Reader::new();
        r.feed(&(MAX_PAYLOAD as u32 + 1).to_be_bytes());
        r.feed(&[Tag::Key as u8]);
        assert_eq!(r.envelope(), Err(Error::TooLarge(MAX_PAYLOAD + 1)));
        let mut r = Reader::new();
        r.feed(&[0, 0, 0, 3, Tag::Delta as u8, 1, 2, 3]);
        assert_eq!(r.envelope(), Err(Error::Truncated));
    }

    #[test]
    fn the_codec_string_names_profile_compatibility_and_level() {
        let record = avcc_record(SPS, PPS).expect("avcC");
        assert_eq!(codec_string(&record).as_deref(), Some("avc1.42c01f"));
        assert_eq!(codec_string(&[1, 0x64, 0, 0x28]).as_deref(), Some("avc1.640028"));
        assert_eq!(codec_string(&[1, 2]), None);
    }
}
