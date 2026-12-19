//! Frames on the wire: `[channel u8][flags u8][size u16 BE]`, then, on the first frame of a
//! message that continues in later frames, `[total size u32 BE]`, then the payload. A message is
//! `[id u16 BE][body]` and may span frames. Encrypted frames carry one TLS record each (decrypted
//! per frame, before a message is put back together); `total` counts the decrypted bytes.

use crate::{Error, protocol};
use sim_aapframe::{AapFrame, Reassembly, frame_end, has_total, more, start};

/// First frame of a message.
pub const FIRST: u8 = 1;
/// Last frame of a message. A frame with both is a whole message.
pub const LAST: u8 = 2;
/// Set for channel-control messages on a media channel (open, close, focus), clear for the
/// channel's own messages; the control channel's messages are clear.
pub const CONTROL: u8 = 4;
/// The payload is TLS application data.
pub const ENCRYPTED: u8 = 8;

/// The largest payload one frame carries: the 16-bit size field allows more, peers split at this.
pub const MAX_PAYLOAD: usize = 0x4000;
/// The largest message put back together: refuses a peer that announces more (video frames are
/// well under it).
pub const MAX_MESSAGE: usize = sim_aapframe::MAX_MESSAGE as usize;
/// The most the unfinished messages of all channels may announce together (a peer can open 256
/// channels, each under [`MAX_MESSAGE`]).
pub const MAX_BUFFERED: usize = sim_aapframe::MAX_BUFFERED as usize;

/// One frame: a channel, its flags, and a payload (still encrypted if [`ENCRYPTED`] is set).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub channel: u8,
    pub flags: u8,
    /// The message's total size, present on a first frame whose message continues.
    pub total: Option<u32>,
    pub payload: Vec<u8>,
}

impl Frame {
    pub fn encrypted(&self) -> bool {
        self.flags & ENCRYPTED != 0
    }

    /// The wire bytes. Panics if the payload is over 64 KiB: build frames with [`split`].
    pub fn encode(&self) -> Vec<u8> {
        let size = u16::try_from(self.payload.len()).expect("a frame's payload fits its 16-bit size");
        let mut out = Vec::with_capacity(self.payload.len() + 8);
        out.extend_from_slice(&[self.channel, self.flags]);
        out.extend_from_slice(&size.to_be_bytes());
        if let Some(total) = self.total {
            out.extend_from_slice(&total.to_be_bytes());
        }
        out.extend_from_slice(&self.payload);
        out
    }
}

/// Cuts a stream of bytes into frames, whatever the chunks it is fed in.
#[derive(Default, Debug)]
pub struct FrameReader {
    buf: Vec<u8>,
}

impl FrameReader {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    /// The next whole frame, `None` while more bytes are needed.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, Error> {
        if self.buf.len() < 4 {
            return Ok(None);
        }
        let (channel, flags) = (self.buf[0], self.buf[1]);
        let size = u16::from_be_bytes([self.buf[2], self.buf[3]]);
        // Proved in `verify/Simee/Aapframe`: complete only when header and payload are buffered.
        let AapFrame::Complete { head, end } = frame_end(self.buf.len() as u64, flags, size) else {
            return Ok(None);
        };
        let (head, end) = (head as usize, end as usize);
        let total = has_total(flags).then(|| u32::from_be_bytes([self.buf[4], self.buf[5], self.buf[6], self.buf[7]]));
        let payload = self.buf[head..end].to_vec();
        self.buf.drain(..end);
        Ok(Some(Frame { channel, flags, total, payload }))
    }
}

/// One message: what a channel says, `[id][body]` in `payload`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub channel: u8,
    /// [`CONTROL`] and [`ENCRYPTED`]; the fragment bits are the frames' business.
    pub flags: u8,
    pub payload: Vec<u8>,
}

impl Message {
    /// A message of `id` and `body` on `channel`. `flags` is [`CONTROL`] and/or [`ENCRYPTED`].
    pub fn new(channel: u8, flags: u8, id: u16, body: &[u8]) -> Self {
        let mut payload = Vec::with_capacity(body.len() + 2);
        payload.extend_from_slice(&id.to_be_bytes());
        payload.extend_from_slice(body);
        Self { channel, flags: flags & (CONTROL | ENCRYPTED), payload }
    }

    pub fn encrypted(&self) -> bool {
        self.flags & ENCRYPTED != 0
    }

    pub fn id(&self) -> Result<u16, Error> {
        match self.payload.as_slice() {
            [a, b, ..] => Ok(u16::from_be_bytes([*a, *b])),
            _ => Err(protocol("a message shorter than its id")),
        }
    }

    pub fn body(&self) -> &[u8] {
        self.payload.get(2..).unwrap_or(&[])
    }
}

/// The frames of a message, its payload cut at [`MAX_PAYLOAD`]. The payloads are plaintext: an
/// encrypted message is encrypted frame by frame afterwards.
pub fn split(message: &Message) -> Vec<Frame> {
    let flags = message.flags & (CONTROL | ENCRYPTED);
    if message.payload.len() <= MAX_PAYLOAD {
        return vec![Frame { channel: message.channel, flags: flags | FIRST | LAST, total: None, payload: message.payload.clone() }];
    }
    let chunks: Vec<&[u8]> = message.payload.chunks(MAX_PAYLOAD).collect();
    let last = chunks.len() - 1;
    chunks
        .into_iter()
        .enumerate()
        .map(|(i, chunk)| {
            let position = match i {
                0 => FIRST,
                i if i == last => LAST,
                _ => 0,
            };
            Frame {
                channel: message.channel,
                flags: flags | position,
                total: (i == 0).then_some(message.payload.len() as u32),
                payload: chunk.to_vec(),
            }
        })
        .collect()
}

/// Puts frames (decrypted) back into messages, one partial message per channel.
#[derive(Default, Debug)]
pub struct Assembler {
    partial: Vec<(u8, Message, usize)>,
}

impl Assembler {
    /// Adds a frame; the message it completes, if it does.
    pub fn push(&mut self, frame: Frame) -> Result<Option<Message>, Error> {
        let at = self.partial.iter().position(|(c, ..)| *c == frame.channel);
        let first = frame.flags & FIRST != 0;
        let last = frame.flags & LAST != 0;
        let message_flags = frame.flags & (CONTROL | ENCRYPTED);
        match (first, at) {
            (true, Some(_)) => Err(protocol(format!("channel {} starts a message inside another", frame.channel))),
            (false, None) => Err(protocol(format!("channel {} continues a message it never started", frame.channel))),
            (true, None) => {
                if last {
                    return Ok(Some(Message { channel: frame.channel, flags: message_flags, payload: frame.payload }));
                }
                let total = frame.total.ok_or_else(|| protocol("a first frame without the total size"))?;
                if u64::from(total) > sim_aapframe::MAX_MESSAGE {
                    return Err(protocol(format!("a message of {total} bytes is over the {MAX_MESSAGE} limit")));
                }
                let announced: u64 = self.partial.iter().map(|(_, _, t)| *t as u64).sum();
                // Proved in `verify/Simee/Aapframe`: within both limits, the first frame inside it.
                match start(total, frame.payload.len() as u64, announced) {
                    Reassembly::Partial { .. } => {}
                    _ if announced > sim_aapframe::MAX_BUFFERED - u64::from(total) => {
                        return Err(protocol(format!("unfinished messages would hold over {MAX_BUFFERED} bytes")));
                    }
                    _ => return Err(protocol("a first frame bigger than the message")),
                }
                let total = total as usize;
                let mut payload = Vec::with_capacity(total.min(MAX_PAYLOAD * 4));
                payload.extend_from_slice(&frame.payload);
                self.partial.push((frame.channel, Message { channel: frame.channel, flags: message_flags, payload }, total));
                Ok(None)
            }
            (false, Some(i)) => {
                let (_, message, total) = &mut self.partial[i];
                if message.flags != message_flags {
                    let (channel, ..) = self.partial.swap_remove(i);
                    return Err(protocol(format!("a frame of channel {channel} changes the message's flags mid-message")));
                }
                // Proved in `verify/Simee/Aapframe`: checked before the bytes are kept, so a
                // message never holds more than it announced, and completes exactly at its size.
                match more(message.payload.len() as u64, frame.payload.len() as u64, *total as u64, last) {
                    Reassembly::Refused => {
                        let (channel, ..) = self.partial.swap_remove(i);
                        Err(protocol(format!("channel {channel}'s message doesn't match its announced size")))
                    }
                    Reassembly::Partial { .. } => {
                        message.payload.extend_from_slice(&frame.payload);
                        Ok(None)
                    }
                    Reassembly::Complete => {
                        message.payload.extend_from_slice(&frame.payload);
                        Ok(Some(self.partial.swap_remove(i).1))
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hand-built from the published layout, not captured from a phone: a version request, channel
    /// 0, first and last, 6 payload bytes: id 1, version 1.1.
    const VERSION_REQUEST: [u8; 10] = [0, 3, 0, 6, 0, 1, 0, 1, 0, 1];

    #[test]
    fn encodes_the_documented_version_request() {
        let m = Message::new(0, 0, 1, &[0, 1, 0, 1]);
        let frames = split(&m);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].encode(), VERSION_REQUEST);
    }

    #[test]
    fn reads_frames_from_any_chunking() {
        let mut bytes = VERSION_REQUEST.to_vec();
        bytes.extend_from_slice(&[3, 11, 0, 2, 9, 9]);
        for step in [1, 3, 7, bytes.len()] {
            let mut reader = FrameReader::default();
            let mut got = Vec::new();
            for chunk in bytes.chunks(step) {
                reader.push(chunk);
                while let Some(f) = reader.next_frame().unwrap() {
                    got.push(f);
                }
            }
            assert_eq!(got.len(), 2, "step {step}");
            assert_eq!(got[0].payload, [0, 1, 0, 1, 0, 1]);
            assert_eq!((got[1].channel, got[1].flags, got[1].payload.as_slice()), (3, FIRST | LAST | ENCRYPTED, &[9, 9][..]));
            assert!(got[1].encrypted());
        }
    }

    #[test]
    fn a_big_message_splits_and_comes_back() {
        let body: Vec<u8> = (0..40_000u32).map(|i| i as u8).collect();
        let m = Message::new(3, CONTROL, 0x8000, &body);
        let frames = split(&m);
        assert_eq!(frames.len(), 3);
        assert_eq!(frames[0].flags, CONTROL | FIRST);
        assert_eq!(frames[0].total, Some(m.payload.len() as u32));
        assert_eq!(frames[1].flags, CONTROL);
        assert_eq!(frames[2].flags, CONTROL | LAST);
        // Through the wire and back.
        let mut reader = FrameReader::default();
        let mut asm = Assembler::default();
        let mut out = None;
        for f in &frames {
            reader.push(&f.encode());
        }
        while let Some(f) = reader.next_frame().unwrap() {
            out = asm.push(f).unwrap().or(out);
        }
        let out = out.expect("a message");
        assert_eq!(out, m);
        assert_eq!(out.id().unwrap(), 0x8000);
        assert_eq!(out.body(), body);
    }

    #[test]
    fn channels_interleave() {
        let a = split(&Message::new(3, 0, 1, &vec![1; 20_000]));
        let b = split(&Message::new(4, 0, 2, &vec![2; 20_000]));
        let mut asm = Assembler::default();
        let mut done = Vec::new();
        for f in [a[0].clone(), b[0].clone(), a[1].clone(), b[1].clone()] {
            done.extend(asm.push(f).unwrap());
        }
        assert_eq!(done.iter().map(|m| m.channel).collect::<Vec<_>>(), [3, 4]);
    }

    #[test]
    fn refuses_broken_sequences() {
        let big = split(&Message::new(3, 0, 1, &vec![1; 20_000]));
        let mut asm = Assembler::default();
        assert!(asm.push(big[1].clone()).is_err(), "a continuation with no start");
        asm.push(big[0].clone()).unwrap();
        assert!(asm.push(big[0].clone()).is_err(), "a second start");
        let mut asm = Assembler::default();
        asm.push(big[0].clone()).unwrap();
        let mut short = big[1].clone();
        short.payload.truncate(10);
        assert!(asm.push(short).is_err(), "a last frame short of the announced total");
        let mut huge = big[0].clone();
        huge.total = Some(MAX_MESSAGE as u32 + 1);
        assert!(Assembler::default().push(huge).is_err(), "an announced size over the limit");
        let mut no_total = big[0].clone();
        no_total.total = None;
        assert!(Assembler::default().push(no_total).is_err());
    }

    #[test]
    fn continuation_flags_must_match_the_first_frame() {
        let big = split(&Message::new(3, ENCRYPTED, 1, &vec![1; 20_000]));
        let mut asm = Assembler::default();
        asm.push(big[0].clone()).unwrap();
        let mut plain = big[1].clone();
        plain.flags &= !ENCRYPTED;
        assert!(asm.push(plain).is_err(), "a plain frame spliced into an encrypted message");
        // The partial message is gone: a fresh one starts cleanly.
        assert!(asm.push(big[0].clone()).is_ok());
    }

    #[test]
    fn unfinished_messages_share_one_budget() {
        let mut asm = Assembler::default();
        let first = |channel: u8| Frame { channel, flags: FIRST, total: Some(MAX_MESSAGE as u32), payload: vec![0; 10] };
        let mut accepted = 0;
        let mut refused = false;
        for channel in 0..=255u8 {
            match asm.push(first(channel)) {
                Ok(_) => accepted += 1,
                Err(_) => {
                    refused = true;
                    break;
                }
            }
        }
        assert!(refused, "256 channels must not each get a full message");
        assert_eq!(accepted, MAX_BUFFERED / MAX_MESSAGE);
    }

    #[test]
    fn a_short_message_has_no_id() {
        let m = Message { channel: 0, flags: 0, payload: vec![1] };
        assert!(m.id().is_err());
        assert!(m.body().is_empty());
    }
}
