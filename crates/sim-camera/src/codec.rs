//! Video and sound decoders for an app on host ART (`host_app`, #5702): Android's `MediaCodec` there asks this, over a pair of pipes,
//! in a process of its own that is confined as the app is. The app's pictures and the bytes it sends are untrusted: a
//! decoder that fails is an answer, and a request that can't be read ends the process.
//!
//! A request is its kind (a byte), which decoder (`u32`), a flag (a byte), a time (`i64`, microseconds) and a length
//! (`u32`) with that many bytes. An answer is how many pictures follow (`u32`), or [`FAILED`] and a text (a `u32` length
//! first); a picture is its width and height (`u32`), its time (`i64`), its colors (`u32`) and its bytes (a `u32` length first).
//! All numbers are little-endian. Colors are BT.601 (2) or BT.709 (4), in the limited (8) or the full range (16): what a
//! decoder is opened with holds, then what a VP9 stream says, then what a video of its size has.
//!
//! Sound goes the same way (`sound.rs`): a "picture" is one unit's samples, its width their rate, its height the number of
//! channels and its colors 0.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap};
use std::io::{ErrorKind, Read, Write};

use crate::decoder::{VideoDecoder, Yuv};
use crate::error::{Error, Result};
use crate::sound::SoundDecoder;
use crate::yuv::{Chroma, Matrix, Range, planar_to_bgra};

/// The formats this build decodes, as Android names them.
pub const FORMATS: &[&str] = &[
    #[cfg(feature = "openh264")]
    "video/avc",
    #[cfg(feature = "vp8")]
    VP8,
    #[cfg(feature = "vp9")]
    "video/x-vnd.on2.vp9",
    #[cfg(feature = "av1")]
    "video/av01",
    #[cfg(feature = "aac")]
    crate::sound::AAC,
    #[cfg(feature = "opus")]
    crate::sound::OPUS,
];

/// In place of a number of pictures: a text follows, what went wrong.
pub const FAILED: u32 = u32::MAX;
const VP8: &str = "video/x-vnd.on2.vp8";
const VP9: &str = "video/x-vnd.on2.vp9";
/// The most one request brings: a coded picture is far under it.
const MOST: u32 = 32 << 20;
/// The most decoders at once, more than a phone has.
const DECODERS: usize = 32;

/// What a request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Ask {
    /// A decoder for the format the bytes name; the flag is 1 for red, green, blue and alpha (a surface's) and 0 for planes of Y, U and V, 4:2:0,
    /// with the colors, when they are known.
    Open = 1,
    /// Decode the bytes, one coded picture shown at the request's time. For sound, the flag is 1 when they are what its container says of it.
    Decode = 2,
    /// The pictures held back, at the stream's end.
    Drain = 3,
    /// Forget everything decoded.
    Reset = 4,
    Close = 5,
}

impl Ask {
    fn of(kind: u8) -> Option<Ask> {
        [Ask::Open, Ask::Decode, Ask::Drain, Ask::Reset, Ask::Close].into_iter().find(|a| *a as u8 == kind)
    }
}

/// The colors of a video, where they are known.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Colors {
    matrix: Option<Matrix>,
    range: Option<Range>,
}

impl Colors {
    fn of(flag: u8) -> Colors {
        let one = |a: bool, b: bool| if a { Some(false) } else { b.then_some(true) };
        Colors {
            matrix: one(flag & 2 != 0, flag & 4 != 0).map(|b| if b { Matrix::Bt709 } else { Matrix::Bt601 }),
            range: one(flag & 8 != 0, flag & 16 != 0).map(|b| if b { Range::Full } else { Range::Limited }),
        }
    }

    fn or(self, other: Colors) -> Colors {
        Colors { matrix: self.matrix.or(other.matrix), range: self.range.or(other.range) }
    }

    /// What a VP9 key frame says (its uncompressed header, profile 0): nothing for any other frame, or colors this doesn't have.
    fn of_vp9(unit: &[u8]) -> Colors {
        match unit {
            // The frame marker, profile 0, not a repeated frame, a key frame; then the sync code.
            [first, 0x49, 0x83, 0x42, colors, ..] if first & 0b1111_1100 == 0b1000_0000 => {
                let matrix = match colors >> 5 {
                    1 | 3 => Some(Matrix::Bt601),
                    2 => Some(Matrix::Bt709),
                    _ => None,
                };
                Colors { matrix, range: Some(if colors & 0b1_0000 == 0 { Range::Limited } else { Range::Full }) }
            }
            _ => Colors::default(),
        }
    }
}

enum Open {
    Video(Video),
    Sound(Box<dyn SoundDecoder>),
}

struct Video {
    decoder: Box<dyn VideoDecoder>,
    /// Red, green, blue and alpha, not planes.
    pixels: bool,
    given: Colors,
    said: Colors,
    vp9: bool,
    /// A picture comes with its unit or not at all, as a VP8 frame that is only a reference: that one's time is no other's.
    at_once: bool,
    /// The times of what was fed and not shown: a decoder gives pictures in the order they are shown in.
    waiting: BinaryHeap<Reverse<i64>>,
}

struct Picture {
    width: u32,
    height: u32,
    time: i64,
    colors: u32,
    bytes: Vec<u8>,
}

impl Video {
    fn timed(&mut self, shown: Vec<Yuv>, now: i64) -> Result<Vec<Picture>> {
        let mut out = Vec::with_capacity(shown.len());
        for y in shown {
            let time = self.waiting.pop().map_or(now, |Reverse(t)| t);
            let known = self.given.or(self.said);
            let (matrix, range) = (known.matrix.unwrap_or(Matrix::for_size(y.width, y.height)), known.range.unwrap_or(Range::Limited));
            let colors = if matrix == Matrix::Bt709 { 4 } else { 2 } | if range == Range::Full { 16 } else { 8 };
            let bytes = if self.pixels { pixels(&y, matrix, range)? } else { y.data };
            out.push(Picture { width: y.width, height: y.height, time, colors, bytes });
        }
        Ok(out)
    }
}

fn pixels(y: &Yuv, matrix: Matrix, range: Range) -> Result<Vec<u8>> {
    let mut out = planar_to_bgra(&y.data, y.width, y.height, y.width as usize, Chroma::Planar, matrix, range)
        .ok_or_else(|| Error::Capture("a picture is shorter than its size".into()))?;
    for p in out.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Ok(out)
}

fn decoder(format: &str) -> Result<Box<dyn VideoDecoder>> {
    match format {
        #[cfg(feature = "openh264")]
        "video/avc" => Ok(Box::new(crate::avc::OpenH264::new()?)),
        #[cfg(feature = "vp8")]
        VP8 => Ok(Box::new(crate::vp8::Vp8::new())),
        #[cfg(feature = "vp9")]
        "video/x-vnd.on2.vp9" => Ok(Box::new(crate::vp9::Vp9::new())),
        #[cfg(feature = "av1")]
        "video/av01" => Ok(Box::new(crate::av1::Av1::new()?)),
        other => Err(Error::Unsupported(format!("this build of simee has no decoder for {other}"))),
    }
}

/// Answers requests until they end. An error is a request that can't be read or an answer nobody takes.
pub fn serve(asked: &mut impl Read, said: &mut impl Write) -> std::io::Result<()> {
    let mut open: HashMap<u32, Open> = HashMap::new();
    let mut bytes = Vec::new();
    loop {
        let mut head = [0u8; 18];
        match asked.read_exact(&mut head) {
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => return Ok(()),
            other => other?,
        }
        let (kind, rest) = (head[0], &head[1..]);
        let id = u32::from_le_bytes([rest[0], rest[1], rest[2], rest[3]]);
        let flag = rest[4];
        let time = i64::from_le_bytes([rest[5], rest[6], rest[7], rest[8], rest[9], rest[10], rest[11], rest[12]]);
        let length = u32::from_le_bytes([rest[13], rest[14], rest[15], rest[16]]);
        let Some(ask) = Ask::of(kind).filter(|_| length <= MOST) else {
            return Err(std::io::Error::new(ErrorKind::InvalidData, "not a request"));
        };
        bytes.clear();
        if asked.by_ref().take(u64::from(length)).read_to_end(&mut bytes)? < length as usize {
            return Ok(());
        }
        match answer(&mut open, ask, id, flag, time, &bytes) {
            Ok(pictures) => {
                said.write_all(&(pictures.len() as u32).to_le_bytes())?;
                for p in pictures {
                    let mut head = [0u8; 24];
                    head[..4].copy_from_slice(&p.width.to_le_bytes());
                    head[4..8].copy_from_slice(&p.height.to_le_bytes());
                    head[8..16].copy_from_slice(&p.time.to_le_bytes());
                    head[16..20].copy_from_slice(&p.colors.to_le_bytes());
                    head[20..].copy_from_slice(&(p.bytes.len() as u32).to_le_bytes());
                    said.write_all(&head)?;
                    said.write_all(&p.bytes)?;
                }
            }
            Err(e) => {
                let why = e.to_string();
                said.write_all(&FAILED.to_le_bytes())?;
                said.write_all(&(why.len() as u32).to_le_bytes())?;
                said.write_all(why.as_bytes())?;
            }
        }
        said.flush()?;
    }
}

fn answer(open: &mut HashMap<u32, Open>, ask: Ask, id: u32, flag: u8, time: i64, bytes: &[u8]) -> Result<Vec<Picture>> {
    if ask == Ask::Open {
        if open.len() >= DECODERS && !open.contains_key(&id) {
            return Err(Error::Unsupported(format!("{DECODERS} decoders are open already")));
        }
        let format = String::from_utf8_lossy(bytes);
        if let Some(sound) = crate::sound::decoder(&format) {
            open.insert(id, Open::Sound(sound));
            return Ok(Vec::new());
        }
        let vp9 = format == VP9;
        let one = Open::Video(Video {
            decoder: decoder(&format)?,
            pixels: flag & 1 != 0,
            given: Colors::of(flag),
            said: Colors::default(),
            vp9,
            at_once: format == VP8,
            waiting: BinaryHeap::new(),
        });
        open.insert(id, one);
        return Ok(Vec::new());
    }
    if ask == Ask::Close {
        open.remove(&id);
        return Ok(Vec::new());
    }
    let one = match open.get_mut(&id) {
        Some(Open::Video(video)) => video,
        Some(Open::Sound(sound)) => return heard(sound.as_mut(), ask, flag, time, bytes),
        None => return Err(Error::Invalid("no such decoder".into())),
    };
    match ask {
        Ask::Decode => {
            if one.vp9 {
                one.said = Colors::of_vp9(bytes).or(one.said);
            }
            if one.at_once {
                one.waiting.clear();
            }
            one.waiting.push(Reverse(time));
            let shown = one.decoder.decode(bytes)?;
            one.timed(shown, time)
        }
        Ask::Drain => {
            let shown = one.decoder.flush()?;
            let pictures = one.timed(shown, time);
            one.waiting.clear();
            pictures
        }
        _ => {
            one.waiting.clear();
            one.decoder.reset()?;
            Ok(Vec::new())
        }
    }
}

fn heard(sound: &mut dyn SoundDecoder, ask: Ask, flag: u8, time: i64, bytes: &[u8]) -> Result<Vec<Picture>> {
    let samples = match ask {
        Ask::Decode if flag & 1 != 0 => sound.configure(bytes).map(|()| None)?,
        Ask::Decode => sound.decode(bytes)?,
        // Each unit's samples came with it.
        Ask::Drain => None,
        _ => sound.reset().map(|()| None)?,
    };
    Ok(samples.map(|s| Picture { width: s.rate, height: s.channels, time, colors: 0, bytes: s.bytes }).into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(ask: u8, id: u32, flag: u8, time: i64, bytes: &[u8]) -> Vec<u8> {
        let mut r = vec![ask];
        r.extend(id.to_le_bytes());
        r.push(flag);
        r.extend(time.to_le_bytes());
        r.extend((bytes.len() as u32).to_le_bytes());
        r.extend(bytes);
        r
    }

    fn said(asked: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        serve(&mut &asked[..], &mut out).expect("served");
        out
    }

    #[test]
    fn a_format_nobody_decodes_and_a_decoder_that_is_not_there_are_answers() {
        let mut asked = request(1, 1, 1, 0, b"video/none");
        asked.extend(request(2, 7, 0, 0, b"x"));
        asked.extend(request(5, 7, 0, 0, b""));
        let out = said(&asked);
        assert_eq!(out[..4], FAILED.to_le_bytes());
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("no decoder for video/none") && text.contains("no such decoder"), "{text}");
        assert_eq!(out[out.len() - 4..], 0u32.to_le_bytes(), "closing one that isn't open is nothing");
    }

    #[test]
    fn a_request_that_is_none_ends_it_and_one_cut_short_does_too() {
        assert!(serve(&mut &request(9, 1, 0, 0, b"")[..], &mut Vec::new()).is_err());
        let mut long = request(2, 1, 0, 0, b"");
        long[14..18].copy_from_slice(&(MOST + 1).to_le_bytes());
        assert!(serve(&mut &long[..], &mut Vec::new()).is_err());
        let whole = request(2, 1, 0, 0, b"abc");
        assert!(said(&whole[..whole.len() - 1]).is_empty());
        assert!(said(&whole[..5]).is_empty());
    }

    struct Late(Vec<u8>);

    impl VideoDecoder for Late {
        fn reset(&mut self) -> Result<()> {
            self.0.clear();
            Ok(())
        }
        fn decode(&mut self, unit: &[u8]) -> Result<Vec<Yuv>> {
            self.0.push(unit[0]);
            if self.0.len() < 2 { Ok(Vec::new()) } else { Ok(vec![one(self.0.remove(0))]) }
        }
        fn flush(&mut self) -> Result<Vec<Yuv>> {
            Ok(self.0.drain(..).map(one).collect())
        }
    }

    fn one(y: u8) -> Yuv {
        Yuv { width: 2, height: 2, data: vec![y, y, y, y, 128, 128] }
    }

    #[test]
    fn pictures_held_back_have_the_times_they_are_shown_at_and_red_comes_first() {
        let mut open = HashMap::from([(
            1,
            Open::Video(Video {
                decoder: Box::new(Late(Vec::new())),
                pixels: true,
                given: Colors::default(),
                said: Colors::default(),
                vp9: false,
                at_once: false,
                waiting: BinaryHeap::new(),
            }),
        )]);
        let mut go = |ask, time, bytes: &[u8]| -> Vec<(i64, Vec<u8>)> {
            answer(&mut open, ask, 1, 0, time, bytes).expect("answered").into_iter().map(|p| (p.time, p.bytes)).collect()
        };
        assert!(go(Ask::Decode, 0, &[235]).is_empty());
        // The third is shown before the second.
        assert_eq!(go(Ask::Decode, 80, &[16]), [(0, vec![255; 16])]);
        assert_eq!(go(Ask::Decode, 40, &[16])[0].0, 40);
        assert_eq!(go(Ask::Drain, 0, &[])[0].0, 80);
        assert!(go(Ask::Decode, 200, &[16]).is_empty());
        go(Ask::Reset, 0, &[]);
        assert!(go(Ask::Drain, 0, &[]).is_empty(), "a reset forgets");
        let red = pixels(&Yuv { width: 2, height: 2, data: vec![81, 81, 81, 81, 90, 240] }, Matrix::Bt601, Range::Limited).expect("pixels");
        assert!(red[0] > 240 && red[2] < 15 && red[3] == 255, "{red:?}");
    }

    #[cfg(feature = "vp8")]
    #[test]
    fn a_vp8_frame_that_is_not_shown_keeps_its_time_and_a_damaged_one_is_an_error() {
        let red = [
            0xd0, 0x03, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x00, 0x40, 0x00, 0x00, 0x47, 0x08, 0x85, 0x85, 0x88, 0x85, 0x84, 0x88, 0x02, 0x02,
            0x02, 0x75, 0xaa, 0x03, 0xf8, 0x03, 0xfa, 0x02, 0x07, 0x1a, 0x46, 0x46, 0x01, 0x70, 0xc7, 0x48, 0x4b, 0xc4, 0x00, 0xfe, 0xfd,
            0x6e, 0xf3, 0xff, 0xe3, 0x99, 0x37, 0x30, 0xc4, 0xff, 0x8e, 0x6d, 0xff, 0xf1, 0x61, 0x3c, 0x0e, 0x28, 0xc8, 0xff, 0xf1, 0x51,
            0x00,
        ];
        let blue = [
            0x90, 0x03, 0x00, 0x9d, 0x01, 0x2a, 0x40, 0x00, 0x40, 0x00, 0x00, 0x47, 0x08, 0x85, 0x85, 0x88, 0x85, 0x84, 0x88, 0x02, 0x02,
            0x02, 0x75, 0xaa, 0x03, 0xf8, 0x02, 0x06, 0xe8, 0x41, 0x5c, 0x31, 0xd2, 0x13, 0x00, 0x55, 0x58, 0x00, 0xfe, 0xff, 0x4d, 0x12,
            0xff, 0xfc, 0x58, 0x57, 0xf1, 0x61, 0x5f, 0xc5, 0x85, 0x7f, 0xf1, 0x61, 0x5f, 0xfc, 0xfc, 0xce, 0xed, 0xc5, 0xfc, 0xe6, 0x00,
        ];
        // Of the frame's tag, the bit that has it shown.
        let hidden = [&[blue[0] & !0x10][..], &blue[1..]].concat();
        let mut open = HashMap::new();
        let mut go = |ask, time, bytes: &[u8]| {
            answer(&mut open, ask, 1, 0, time, bytes).map(|p| p.into_iter().map(|p| (p.time, p.bytes[0])).collect::<Vec<_>>())
        };
        assert!(go(Ask::Open, 0, VP8.as_bytes()).expect("opened").is_empty());
        let first = go(Ask::Decode, 0, &red).expect("red");
        assert!(matches!(first[..], [(0, 60..)]), "{first:?}");
        assert!(go(Ask::Decode, 40, &hidden).expect("hidden").is_empty());
        let third = go(Ask::Decode, 80, &blue).expect("blue");
        assert!(matches!(third[..], [(80, ..60)]), "{third:?}");
        assert!(go(Ask::Decode, 120, &red[..red.len() / 4]).is_err(), "cut short");
        assert!(go(Ask::Decode, 160, &[]).is_err(), "nothing");
        assert_eq!(go(Ask::Decode, 200, &red).expect("a key frame after it").len(), 1);
        assert!(go(Ask::Drain, 0, &[]).expect("drained").is_empty());
    }

    #[test]
    fn colors_are_the_apps_then_the_streams() {
        let key = [0x82, 0x49, 0x83, 0x42, 0b0010_0000, 0];
        assert_eq!(Colors::of_vp9(&key), Colors { matrix: Some(Matrix::Bt601), range: Some(Range::Limited) });
        assert_eq!(
            Colors::of_vp9(&[0x82, 0x49, 0x83, 0x42, 0b0101_0000]),
            Colors { matrix: Some(Matrix::Bt709), range: Some(Range::Full) }
        );
        for none in [&[0x86, 0x49, 0x83, 0x42, 0x20][..], &[0x82, 0x49], &[]] {
            assert_eq!(Colors::of_vp9(none), Colors::default());
        }
        assert_eq!(Colors::of(1), Colors::default());
        let given = Colors::of(1 | 4).or(Colors::of_vp9(&key));
        assert_eq!(given, Colors { matrix: Some(Matrix::Bt709), range: Some(Range::Limited) });
        assert_eq!(Colors::of(2 | 16), Colors { matrix: Some(Matrix::Bt601), range: Some(Range::Full) });
    }
}
