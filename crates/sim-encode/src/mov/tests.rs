#![allow(clippy::unwrap_used)]

use std::io::Cursor;

use super::*;

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}

#[test]
fn the_index_covers_every_frame_at_the_exact_rate() {
    let mut w = MovWriter::new(Cursor::new(Vec::new()), (64, 32), (24000, 1001), Profile::P4444).unwrap();
    for n in 0..3u8 {
        w.push(&vec![n; 10 + n as usize]).unwrap();
    }
    assert_eq!(w.frames(), 3);
    let (file, end) = w.finish().unwrap();
    let b = file.into_inner();
    assert_eq!(end as usize, b.len());
    assert_eq!(&b[4..8], b"ftyp");
    // The mdat's 64-bit size spans its header and the three frames.
    let mdat = 20;
    assert_eq!(&b[mdat + 4..mdat + 8], b"mdat");
    assert_eq!(u64::from_be_bytes(b[mdat + 8..mdat + 16].try_into().unwrap()), 16 + 10 + 11 + 12);
    let find = |kind: &[u8]| b.windows(4).position(|w| w == kind).unwrap_or_else(|| panic!("no {}", String::from_utf8_lossy(kind)));
    let mdhd = find(b"mdhd");
    // version/flags, creation, modification, then the timescale and duration.
    assert_eq!(be32(&b, mdhd + 16), 24000);
    assert_eq!(be32(&b, mdhd + 20), 3 * 1001);
    let stts = find(b"stts");
    assert_eq!((be32(&b, stts + 8), be32(&b, stts + 12), be32(&b, stts + 16)), (1, 3, 1001));
    let stsz = find(b"stsz");
    assert_eq!((be32(&b, stsz + 12), be32(&b, stsz + 16), be32(&b, stsz + 24)), (3, 10, 12));
    assert!(b.windows(4).any(|w| w == b"ap4h"));
}

#[test]
fn a_zero_rate_and_an_oversized_picture_are_refused() {
    assert!(MovWriter::new(Cursor::new(Vec::new()), (64, 32), (0, 1), Profile::P4444).is_err());
    assert!(MovWriter::new(Cursor::new(Vec::new()), (70_000, 32), (24, 1), Profile::Xq).is_err());
}
