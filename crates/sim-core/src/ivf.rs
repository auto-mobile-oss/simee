//! IVF, the simplest video container: a 32-byte file header, then each frame behind a 12-byte
//! header giving its size and time. The player's decoder (#1054) writes a recording's frames to
//! the host's ffmpeg this way, one frame at a time: each arrives whole and framed, so ffmpeg
//! decodes it at once instead of waiting for the next frame's start code, as it does for a raw
//! Annex B stream. Layout: <https://wiki.multimedia.cx/index.php/Duck_IVF>.

/// A codec's IVF four-character code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fourcc {
    H264,
    Vp8,
    Vp9,
    Av1,
}

impl Fourcc {
    pub fn bytes(self) -> [u8; 4] {
        *match self {
            Fourcc::H264 => b"H264",
            Fourcc::Vp8 => b"VP80",
            Fourcc::Vp9 => b"VP90",
            Fourcc::Av1 => b"AV01",
        }
    }

    /// The four-character code of a WebM track's codec (`V_VP9`), `None` for one IVF can't carry
    /// as it is (an H.264 track keeps its parameter sets out of band).
    pub fn of_webm(codec: &str) -> Option<Fourcc> {
        match codec {
            "V_VP8" => Some(Fourcc::Vp8),
            "V_VP9" => Some(Fourcc::Vp9),
            "V_AV1" => Some(Fourcc::Av1),
            _ => None,
        }
    }
}

/// The file header: `width` x `height` (each clamped to 16 bits, which ffmpeg only reads as a
/// hint), a time base of 1/1000, and no frame count (a stream).
pub fn header(fourcc: Fourcc, width: u32, height: u32) -> [u8; 32] {
    let mut h = [0u8; 32];
    h[0..4].copy_from_slice(b"DKIF");
    h[4..6].copy_from_slice(&0u16.to_le_bytes());
    h[6..8].copy_from_slice(&32u16.to_le_bytes());
    h[8..12].copy_from_slice(&fourcc.bytes());
    h[12..14].copy_from_slice(&(width.min(u32::from(u16::MAX)) as u16).to_le_bytes());
    h[14..16].copy_from_slice(&(height.min(u32::from(u16::MAX)) as u16).to_le_bytes());
    h[16..20].copy_from_slice(&1000u32.to_le_bytes());
    h[20..24].copy_from_slice(&1u32.to_le_bytes());
    h
}

/// A frame's header: its size in bytes and its time in the header's time base. `None` for a frame
/// over 4 GiB.
pub fn frame_header(len: usize, pts: u64) -> Option<[u8; 12]> {
    let mut h = [0u8; 12];
    h[0..4].copy_from_slice(&u32::try_from(len).ok()?.to_le_bytes());
    h[4..12].copy_from_slice(&pts.to_le_bytes());
    Some(h)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn the_file_header_is_dkif_with_the_codec_and_size() {
        let h = header(Fourcc::Vp9, 1080, 2400);
        assert_eq!(&h[0..4], b"DKIF");
        assert_eq!(u16::from_le_bytes([h[6], h[7]]), 32, "the header's length");
        assert_eq!(&h[8..12], b"VP90");
        assert_eq!((u16::from_le_bytes([h[12], h[13]]), u16::from_le_bytes([h[14], h[15]])), (1080, 2400));
        assert_eq!((u32::from_le_bytes(h[16..20].try_into().unwrap()), u32::from_le_bytes(h[20..24].try_into().unwrap())), (1000, 1));
        assert_eq!(&header(Fourcc::H264, 1, 1)[8..12], b"H264");
        assert_eq!(
            u16::from_le_bytes(header(Fourcc::Av1, 70_000, 1)[12..14].try_into().unwrap()),
            u16::MAX,
            "a size past 16 bits is clamped"
        );
    }

    #[test]
    fn a_frame_header_is_its_size_then_its_time() {
        let h = frame_header(0x0102_0304, 0x0a0b).unwrap();
        assert_eq!(h, [4, 3, 2, 1, 0x0b, 0x0a, 0, 0, 0, 0, 0, 0]);
        assert_eq!(frame_header(usize::MAX, 0), None);
    }

    #[test]
    fn webm_codecs_map_to_fourccs() {
        assert_eq!(Fourcc::of_webm("V_VP9"), Some(Fourcc::Vp9));
        assert_eq!(Fourcc::of_webm("V_VP8"), Some(Fourcc::Vp8));
        assert_eq!(Fourcc::of_webm("V_AV1"), Some(Fourcc::Av1));
        assert_eq!(Fourcc::of_webm("V_MPEG4/ISO/AVC"), None);
    }
}
