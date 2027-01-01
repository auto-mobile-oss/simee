//! Uncompressed RGBA frames, each with its own time, as a Matroska stream: what hands frames made here
//! to the host's ffmpeg on its standard input (`-f matroska -i pipe:0`). ffmpeg's raw video input has a
//! frame rate and no times, and a recording's frames come when the screen changes.
//!
//! The stream is [`header`], then for each frame [`frame_header`] and the frame's pixels. Times are
//! whole milliseconds and may not go back. Layout: RFC 9559 (Matroska), `V_UNCOMPRESSED`.

/// A size that isn't known yet: the segment goes on until the stream ends.
const UNKNOWN: [u8; 8] = [0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff];

/// An element's size, in 8 bytes: sizes here are far below the format's 2^56.
fn size(n: u64) -> [u8; 8] {
    ((n & ((1 << 56) - 1)) | 1 << 56).to_be_bytes()
}

fn element(id: &[u8], body: &[u8]) -> Vec<u8> {
    [id, &size(body.len() as u64), body].concat()
}

fn number(id: &[u8], n: u32) -> Vec<u8> {
    element(id, &n.to_be_bytes())
}

/// What the stream begins with: one video track of `width` x `height` RGBA frames.
pub fn header(width: u32, height: u32) -> Vec<u8> {
    let kind = [element(&[0x42, 0x82], b"matroska"), number(&[0x42, 0x87], 4), number(&[0x42, 0x85], 2)].concat();
    let picture = [number(&[0xb0], width), number(&[0xba], height), element(&[0x2e, 0xb5, 0x24], b"RGBA")].concat();
    let track =
        [number(&[0xd7], 1), number(&[0x73, 0xc5], 1), number(&[0x83], 1), element(&[0x86], b"V_UNCOMPRESSED"), element(&[0xe0], &picture)]
            .concat();
    [
        element(&[0x1a, 0x45, 0xdf, 0xa3], &kind),
        [&[0x18, 0x53, 0x80, 0x67], &UNKNOWN[..]].concat(),
        // Times in milliseconds.
        element(&[0x15, 0x49, 0xa9, 0x66], &number(&[0x2a, 0xd7, 0xb1], 1_000_000)),
        element(&[0x16, 0x54, 0xae, 0x6b], &element(&[0xae], &track)),
    ]
    .concat()
}

/// What goes before the `len` bytes of the frame shown from `t_ms`: a cluster of its own, with the time and
/// a keyframe's block of track 1.
pub fn frame_header(len: usize, t_ms: u32) -> Vec<u8> {
    let block = [&[0xa3][..], &size(len as u64 + 4), &[0x81, 0, 0, 0x80]].concat();
    let time = number(&[0xe7], t_ms);
    let cluster = time.len() as u64 + block.len() as u64 + len as u64;
    [&[0x1f, 0x43, 0xb6, 0x75][..], &size(cluster), &time, &block].concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The elements of `bytes`, as `(id, body)`; the segment's unknown size takes the rest.
    fn elements(mut bytes: &[u8]) -> Vec<(u32, &[u8])> {
        let mut out = Vec::new();
        while let Some(&first) = bytes.first() {
            let n = first.leading_zeros() as usize + 1;
            let id = bytes[..n].iter().fold(0, |id, b| id << 8 | u32::from(*b));
            let size: [u8; 8] = bytes[n..n + 8].try_into().expect("a size");
            let rest = &bytes[n + 8..];
            let len = if size == UNKNOWN { rest.len() } else { (u64::from_be_bytes(size) & ((1 << 56) - 1)) as usize };
            out.push((id, &rest[..len]));
            bytes = &rest[len..];
        }
        out
    }

    #[test]
    fn a_stream_is_a_track_and_a_cluster_for_each_frame() {
        let mut stream = header(2, 1);
        for (t, fill) in [(0, 1u8), (70_000, 2)] {
            stream.extend(frame_header(8, t));
            stream.extend([fill; 8]);
        }
        let top = elements(&stream);
        assert_eq!(top.iter().map(|e| e.0).collect::<Vec<_>>(), [0x1a45_dfa3, 0x1853_8067]);
        let segment = elements(top[1].1);
        assert_eq!(segment.iter().map(|e| e.0).collect::<Vec<_>>(), [0x1549_a966, 0x1654_ae6b, 0x1f43_b675, 0x1f43_b675]);
        let track = elements(elements(segment[1].1)[0].1);
        assert!(track.contains(&(0x86, b"V_UNCOMPRESSED")));
        let picture = elements(track.last().expect("the picture").1);
        assert_eq!(picture, [(0xb0, &[0, 0, 0, 2][..]), (0xba, &[0, 0, 0, 1]), (0x2e_b524, b"RGBA")]);
        // A time past a block's 16 bits is the cluster's.
        let last = elements(segment[3].1);
        assert_eq!(last[0], (0xe7, &70_000u32.to_be_bytes()[..]));
        assert_eq!(last[1], (0xa3, &[0x81, 0, 0, 0x80, 2, 2, 2, 2, 2, 2, 2, 2][..]));
    }
}
