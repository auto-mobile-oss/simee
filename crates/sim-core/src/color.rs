//! How a video's pixels are to be read as colors: [`Color`], the four things a stream or a container says (the
//! primaries, the transfer curve, the matrix, the range), one type for every encoder, container and reader
//! (#6476). The numbers are ITU-T H.273's, which H.264, MP4's `colr` and WebM's color element share.
//!
//! simee's own video is [`Color::SCREEN`]. What is not kept: a wide-color screen (Display P3) is neither labeled nor
//! carried, and 4:2:0 softens thin colored text (docs/recording-format.md "Colors").

/// The RGB primaries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Primaries {
    Bt709,
    Bt601Pal,
    Bt601Ntsc,
    DisplayP3,
}

/// The curve between light and the values stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Transfer {
    Bt709,
    Srgb,
}

/// The matrix between RGB and Y'CbCr.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Matrix {
    Bt601,
    Bt709,
}

impl Matrix {
    /// The matrix a player assumes for a stream that doesn't say: BT.709 for HD, BT.601 below.
    pub fn for_size(width: u32, height: u32) -> Matrix {
        if width >= 1280 || height >= 720 { Matrix::Bt709 } else { Matrix::Bt601 }
    }

    /// ffmpeg's name for it.
    pub fn ffmpeg(self) -> &'static str {
        match self {
            Matrix::Bt601 => "smpte170m",
            Matrix::Bt709 => "bt709",
        }
    }
}

/// The range of a picture's samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Range {
    /// Y 16..=235, chroma 16..=240: what webcams, video and the Android camera HAL use.
    Limited,
    /// Every sample 0..=255 (JPEG's, and some cameras').
    Full,
}

impl Range {
    /// ffmpeg's name for it.
    pub fn ffmpeg(self) -> &'static str {
        match self {
            Range::Limited => "tv",
            Range::Full => "pc",
        }
    }
}

/// A video's colors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Color {
    pub primaries: Primaries,
    pub transfer: Transfer,
    pub matrix: Matrix,
    pub range: Range,
}

impl Default for Color {
    fn default() -> Color {
        Color::SCREEN
    }
}

impl Color {
    /// What simee encodes a screen as, and what a recording of its own that doesn't say is: before #6476 a
    /// Mac's streams had no label, and their samples were these. The curve is sRGB because the pixels are: QuickTime
    /// and Safari show BT.709's label up to 12 levels of 255 too light (docs/recording-format.md "Colors").
    pub const SCREEN: Color = Color { primaries: Primaries::Bt709, transfer: Transfer::Srgb, matrix: Matrix::Bt709, range: Range::Limited };

    /// H.273's code points for the primaries, transfer and matrix.
    pub fn codes(self) -> [u8; 3] {
        let primaries = match self.primaries {
            Primaries::Bt709 => 1,
            Primaries::Bt601Pal => 5,
            Primaries::Bt601Ntsc => 6,
            Primaries::DisplayP3 => 12,
        };
        let transfer = match self.transfer {
            Transfer::Bt709 => 1,
            Transfer::Srgb => 13,
        };
        let matrix = match self.matrix {
            Matrix::Bt709 => 1,
            Matrix::Bt601 => 6,
        };
        [primaries, transfer, matrix]
    }

    /// The colors of these code points. One that is unspecified, or that simee has no reading for, is
    /// [`Color::SCREEN`]'s.
    pub fn from_codes([primaries, transfer, matrix]: [u8; 3], full: bool) -> Color {
        Color {
            primaries: match primaries {
                5 => Primaries::Bt601Pal,
                6 | 7 => Primaries::Bt601Ntsc,
                12 => Primaries::DisplayP3,
                _ => Color::SCREEN.primaries,
            },
            transfer: match transfer {
                // 6, 14 and 15 are the same curve.
                1 | 6 | 14 | 15 => Transfer::Bt709,
                13 => Transfer::Srgb,
                _ => Color::SCREEN.transfer,
            },
            matrix: match matrix {
                5 | 6 => Matrix::Bt601,
                _ => Color::SCREEN.matrix,
            },
            range: if full { Range::Full } else { Range::Limited },
        }
    }

    /// The payload of an MP4's `colr` box: type `nclx`, the code points, the full range flag.
    pub fn colr(self) -> Vec<u8> {
        let [p, t, m] = self.codes();
        let full = if self.range == Range::Full { 0x80 } else { 0 };
        [b"nclx".as_slice(), &[0, p, 0, t, 0, m, full]].concat()
    }

    /// What a `colr` payload says: `nclx`, or QuickTime's `nclc`, which has no range. `None` for a profile, or
    /// a box cut short.
    pub fn from_colr(payload: &[u8]) -> Option<Color> {
        let (kind, rest) = payload.split_at_checked(4)?;
        let &[0, p, 0, t, 0, m, ref tail @ ..] = rest else { return None };
        let full = match kind {
            b"nclx" => tail.first()? & 0x80 != 0,
            b"nclc" => false,
            _ => return None,
        };
        Some(Color::from_codes([p, t, m], full))
    }

    /// ffmpeg's names: primaries, transfer.
    fn ffmpeg_names(self) -> (&'static str, &'static str) {
        let primaries = match self.primaries {
            Primaries::Bt709 => "bt709",
            Primaries::Bt601Pal => "bt470bg",
            Primaries::Bt601Ntsc => "smpte170m",
            Primaries::DisplayP3 => "smpte432",
        };
        let transfer = match self.transfer {
            Transfer::Bt709 => "bt709",
            Transfer::Srgb => "iec61966-2-1",
        };
        (primaries, transfer)
    }

    /// The ffmpeg filter that says the frames are of these colors, whatever their stream says, and changes no
    /// sample: first in a graph whose output is encoded.
    pub fn ffmpeg_label(self) -> String {
        let (primaries, transfer) = self.ffmpeg_names();
        format!(
            "setparams=range={}:color_primaries={primaries}:color_trc={transfer}:colorspace={}",
            self.range.ffmpeg(),
            self.matrix.ffmpeg()
        )
    }

    /// The output options that write these colors into the stream and its container.
    pub fn ffmpeg_output(self) -> [&'static str; 8] {
        let (primaries, transfer) = self.ffmpeg_names();
        ["-color_range", self.range.ffmpeg(), "-color_primaries", primaries, "-color_trc", transfer, "-colorspace", self.matrix.ffmpeg()]
    }

    /// The ffmpeg filter that converts RGBA frames to these colors, their opacity kept.
    pub fn ffmpeg_from_rgba(self) -> String {
        let (matrix, range) = (self.matrix.ffmpeg(), self.range.ffmpeg());
        format!("scale=out_color_matrix={matrix}:out_range={range}:flags=bicubic+accurate_rnd+full_chroma_int,format=yuva420p")
    }

    /// The ffmpeg filter that converts frames of these colors to RGBA, whatever their stream says. `accurate_rnd`
    /// and `full_chroma_int` keep a flat color within a step of what was sent.
    pub fn ffmpeg_to_rgba(self) -> String {
        let (matrix, range) = (self.matrix.ffmpeg(), self.range.ffmpeg());
        format!("scale=in_color_matrix={matrix}:in_range={range}:out_range=pc:flags=bicubic+accurate_rnd+full_chroma_int,format=rgba")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_and_boxes_read_back() {
        for primaries in [Primaries::Bt709, Primaries::Bt601Pal, Primaries::Bt601Ntsc, Primaries::DisplayP3] {
            for transfer in [Transfer::Bt709, Transfer::Srgb] {
                for matrix in [Matrix::Bt601, Matrix::Bt709] {
                    for range in [Range::Limited, Range::Full] {
                        let c = Color { primaries, transfer, matrix, range };
                        assert_eq!(Color::from_codes(c.codes(), range == Range::Full), c);
                        assert_eq!(Color::from_colr(&c.colr()), Some(c));
                    }
                }
            }
        }
        assert_eq!(Color::SCREEN.colr(), b"nclx\0\x01\0\x0d\0\x01\0");
    }

    #[test]
    fn what_a_stream_leaves_open_is_a_screens() {
        assert_eq!(Color::from_codes([2, 2, 2], false), Color::SCREEN);
        assert_eq!(Color::from_codes([9, 16, 9], false), Color::SCREEN);
        assert_eq!(Color::from_codes([2, 2, 5], false).matrix, Matrix::Bt601);
    }

    #[test]
    fn a_colr_box_of_another_kind_or_cut_short_says_nothing() {
        assert_eq!(Color::from_colr(b"nclc\0\x06\0\x01\0\x06").map(|c| (c.matrix, c.range)), Some((Matrix::Bt601, Range::Limited)));
        for bad in [&b"prof\0\x01\0\x01\0\x01\0"[..], b"nclx\0\x01\0\x01\0\x01", b"nclx", b"nc", b""] {
            assert_eq!(Color::from_colr(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn ffmpeg_is_told_each_part() {
        assert_eq!(Color::SCREEN.ffmpeg_label(), "setparams=range=tv:color_primaries=bt709:color_trc=iec61966-2-1:colorspace=bt709");
        assert_eq!(
            Color::SCREEN.ffmpeg_output().join(" "),
            "-color_range tv -color_primaries bt709 -color_trc iec61966-2-1 -colorspace bt709"
        );
        assert!(Color::SCREEN.ffmpeg_to_rgba().starts_with("scale=in_color_matrix=bt709:in_range=tv:"));
    }
}
