//! What an H.264 sequence parameter set (SPS) says of its picture: the size and the colors, and a set with other
//! colors written into it (#6476). The encoders label their streams with it, the readers the recordings of before.

use crate::color::{Color, Range};

/// The picture size (after cropping) an SPS NAL unit says, or `None` for one this can't read
/// (truncated, or a feature it doesn't know). The recorder needs it before the first segment:
/// `Fmp4Muxer::new` takes the track's size.
pub fn sps_size(sps: &[u8]) -> Option<(u32, u32)> {
    sps_before_vui(&mut Bits::new(sps.get(1..)?))
}

/// The colors an SPS NAL unit says; `None` for one with no color description, or that can't be read.
pub fn sps_color(sps: &[u8]) -> Option<Color> {
    let mut r = Bits::new(sps.get(1..)?);
    sps_before_vui(&mut r)?;
    let signal = SpsSignal::read(&mut r)?;
    signal.codes.filter(|codes| codes[2] != UNSPECIFIED).map(|codes| Color::from_codes(codes, signal.full))
}

/// `matrix_coefficients` of a stream that leaves the matrix open.
const UNSPECIFIED: u8 = 2;

/// An SPS NAL unit with `color` written into its VUI; `None` for one that says its colors already, or that can't
/// be read. Everything else it says stays.
pub fn labeled_sps(sps: &[u8], color: Color) -> Option<Vec<u8>> {
    if sps_color(sps).is_some() { None } else { relabeled_sps(sps, color) }
}

/// An SPS NAL unit with `color` written into its VUI, whatever it said before; `None` for one that can't be read.
pub fn relabeled_sps(sps: &[u8], color: Color) -> Option<Vec<u8>> {
    let mut r = Bits::new(sps.get(1..)?);
    sps_before_vui(&mut r)?;
    let vui_at = r.at;
    let signal = SpsSignal::read(&mut r)?;
    let all: Vec<bool> = r.data.iter().flat_map(|b| (0..8).rev().map(move |i| b >> i & 1 == 1)).collect();
    // The last 1 is `rbsp_stop_one_bit`.
    let stop = all.iter().rposition(|&b| b)?;
    let mut out = all[..vui_at].to_vec();
    let put = |out: &mut Vec<bool>, v: u8, n: u32| out.extend((0..n).rev().map(|i| v >> i & 1 == 1));
    let description = |out: &mut Vec<bool>| {
        put(out, 1, 1); // video_signal_type_present_flag
        put(out, 5, 3); // video_format: unspecified
        put(out, u8::from(color.range == Range::Full), 1);
        put(out, 1, 1); // colour_description_present_flag
        color.codes().into_iter().for_each(|c| put(out, c, 8));
    };
    match signal.at {
        // No VUI: one with the colors alone.
        None => {
            put(&mut out, 1, 1); // vui_parameters_present_flag
            put(&mut out, 0, 2); // aspect_ratio_info_present_flag, overscan_info_present_flag
            description(&mut out);
            // chroma_loc_info, timing_info, nal_hrd, vcl_hrd, pic_struct, bitstream_restriction
            put(&mut out, 0, 6);
        }
        Some((from, to)) => {
            out.extend_from_slice(all.get(vui_at..from)?);
            description(&mut out);
            out.extend_from_slice(all.get(to..stop)?);
        }
    }
    out.push(true);
    let mut nal = vec![sps[0]];
    let mut zeros = 0;
    for bits in out.chunks(8) {
        let b = bits.iter().enumerate().fold(0u8, |b, (i, &bit)| b | u8::from(bit) << (7 - i));
        if zeros >= 2 && b <= 3 {
            nal.push(3);
            zeros = 0;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        nal.push(b);
    }
    Some(nal)
}

/// What an SPS's VUI says of colors.
struct SpsSignal {
    /// Where `video_signal_type_present_flag` and what belongs to it lie, in bits; `None` without a VUI.
    at: Option<(usize, usize)>,
    /// Primaries, transfer and matrix.
    codes: Option<[u8; 3]>,
    full: bool,
}

impl SpsSignal {
    /// Reads from `vui_parameters_present_flag`.
    fn read(r: &mut Bits) -> Option<SpsSignal> {
        let mut signal = SpsSignal { at: None, codes: None, full: false };
        if r.bits(1)? == 0 {
            return Some(signal);
        }
        if r.bits(1)? == 1 && r.bits(8)? == 255 {
            r.bits(32)?; // sar_width, sar_height
        }
        if r.bits(1)? == 1 {
            r.bits(1)?; // overscan_appropriate_flag
        }
        let from = r.at;
        if r.bits(1)? == 1 {
            r.bits(3)?; // video_format
            signal.full = r.bits(1)? == 1;
            if r.bits(1)? == 1 {
                signal.codes = Some([r.bits(8)? as u8, r.bits(8)? as u8, r.bits(8)? as u8]);
            }
        }
        signal.at = Some((from, r.at));
        Some(signal)
    }
}

/// Reads an SPS up to its `vui_parameters_present_flag`: the picture's size after cropping.
fn sps_before_vui(r: &mut Bits) -> Option<(u32, u32)> {
    let profile = r.bits(8)?;
    r.bits(16)?; // constraint flags, level_idc
    r.golomb()?; // seq_parameter_set_id
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = r.golomb()?;
        if chroma == 3 {
            r.bits(1)?; // separate_colour_plane_flag
        }
        r.golomb()?; // bit_depth_luma_minus8
        r.golomb()?; // bit_depth_chroma_minus8
        r.bits(1)?; // qpprime_y_zero_transform_bypass_flag
        if r.bits(1)? == 1 {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if r.bits(1)? == 1 {
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + r.signed_golomb()? + 256).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    r.golomb()?; // log2_max_frame_num_minus4
    match r.golomb()? {
        0 => {
            r.golomb()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.bits(1)?; // delta_pic_order_always_zero_flag
            r.signed_golomb()?;
            r.signed_golomb()?;
            for _ in 0..r.golomb()? {
                r.signed_golomb()?;
            }
        }
        _ => {}
    }
    r.golomb()?; // max_num_ref_frames
    r.bits(1)?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.golomb()?.checked_add(1)?;
    let height_units = r.golomb()?.checked_add(1)?;
    let frame_mbs_only = r.bits(1)?;
    if frame_mbs_only == 0 {
        r.bits(1)?; // mb_adaptive_frame_field_flag
    }
    r.bits(1)?; // direct_8x8_inference_flag
    let (mut left, mut right, mut top, mut bottom) = (0, 0, 0, 0);
    if r.bits(1)? == 1 {
        (left, right, top, bottom) = (r.golomb()?, r.golomb()?, r.golomb()?, r.golomb()?);
    }
    let (unit_x, unit_y) = match chroma {
        0 => (1, 2 - frame_mbs_only),
        1 => (2, 2 * (2 - frame_mbs_only)),
        2 => (2, 2 - frame_mbs_only),
        _ => (1, 2 - frame_mbs_only),
    };
    let less = |whole: u32, unit: u32, a: u32, b: u32| whole.checked_sub(a.checked_add(b)?.checked_mul(unit)?);
    let width = less(width_mbs.checked_mul(16)?, unit_x, left, right)?;
    let height = less(height_units.checked_mul(16 * (2 - frame_mbs_only))?, unit_y, top, bottom)?;
    (width > 0 && height > 0).then_some((width, height))
}

/// A bit reader over an RBSP: emulation prevention bytes (`00 00 03`) are dropped as it is built.
struct Bits {
    data: Vec<u8>,
    at: usize,
}

impl Bits {
    fn new(nal_payload: &[u8]) -> Bits {
        let mut data = Vec::with_capacity(nal_payload.len());
        let mut zeros = 0;
        for &b in nal_payload {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            data.push(b);
        }
        Bits { data, at: 0 }
    }

    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let bit = u32::from(byte >> (7 - self.at % 8) & 1);
        self.at += 1;
        Some(bit)
    }

    fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |acc, _| Some(acc << 1 | self.bit()?))
    }

    /// An unsigned Exp-Golomb code.
    fn golomb(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let rest = if zeros == 0 { 0 } else { self.bits(zeros)? };
        ((1u64 << zeros) - 1 + u64::from(rest)).try_into().ok()
    }

    /// A signed Exp-Golomb code.
    fn signed_golomb(&mut self) -> Option<i64> {
        let k = i64::from(self.golomb()?);
        Some(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// x264's 1080p High profile SPS: 1088 coded rows cropped to 1080.
    #[test]
    fn an_sps_says_its_size_with_cropping() {
        let high = [
            0x67, 0x64, 0x00, 0x28, 0xac, 0xd9, 0x40, 0x78, 0x02, 0x27, 0xe5, 0xc0, 0x44, 0x00, 0x00, 0x03, 0x00, 0x04, 0x00, 0x00, 0x03,
            0x00, 0xf0, 0x3c, 0x60, 0xc6, 0x58,
        ];
        assert_eq!(sps_size(&high), Some((1920, 1080)));
        // Constrained baseline, 96x160 (6 by 10 macroblocks), no cropping: what the tests' display encodes.
        let mut w = BitWriter::default();
        w.bits(0x42, 8);
        w.bits(0xc0, 8);
        w.bits(0x1e, 8);
        w.golomb(0); // sps id
        w.golomb(0); // log2_max_frame_num_minus4
        w.golomb(2); // poc type 2
        w.golomb(1); // max_num_ref_frames
        w.bits(0, 1);
        w.golomb(5);
        w.golomb(9);
        w.bits(1, 1); // frame_mbs_only
        w.bits(1, 1); // direct_8x8
        w.bits(0, 1); // no cropping
        let mut sps = vec![0x67];
        sps.extend(w.finish());
        assert_eq!(sps_size(&sps), Some((96, 160)));
        assert_eq!(sps_size(&sps[..4]), None, "truncated");
        assert_eq!(sps_size(&[]), None);
        // 268,435,536 macroblocks wide, which is 1280 pixels in 32 bits.
        let wide = [0x67, 0x42, 0xc0, 0x1e, 0xf4, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x28, 0x02, 0xdd];
        assert_eq!(sps_size(&wide), None, "a size past 32 bits");
    }

    /// VideoToolbox's SPSes from before #6476: 256 and 768 pixels square, with no word of colors.
    const MACS: [(&[u8], u32); 2] =
        [(&[0x27, 0x42, 0xc0, 0x29, 0xab, 0x40, 0x80, 0x43, 0x20], 256), (&[0x27, 0x42, 0xc0, 0x29, 0xab, 0x40, 0x60, 0x0c, 0x32], 768)];

    #[test]
    fn an_sps_is_given_its_colors_once_and_keeps_the_rest() {
        use crate::color::{Matrix, Transfer};
        let other = Color { matrix: Matrix::Bt601, transfer: Transfer::Srgb, range: Range::Full, ..Color::SCREEN };
        for (sps, side) in MACS {
            assert_eq!((sps_size(sps), sps_color(sps)), (Some((side, side)), None));
            for color in [Color::SCREEN, other] {
                let labeled = labeled_sps(sps, color).unwrap();
                assert_eq!((sps_size(&labeled), sps_color(&labeled)), (Some((side, side)), Some(color)), "{labeled:02x?}");
                assert_eq!(labeled[..4], sps[..4], "the profile and level");
                assert_eq!(labeled_sps(&labeled, other), None, "it says its colors already");
                assert_eq!(relabeled_sps(&labeled, other), labeled_sps(sps, other), "one label instead of the other");
            }
        }
    }

    /// An SPS whose VUI has an aspect ratio, `signal` and a few fields after it.
    fn sps_with_vui(signal: impl Fn(&mut BitWriter)) -> Vec<u8> {
        let mut w = BitWriter::default();
        w.bits(0x42_c0_1e, 24);
        for v in [0, 0, 2, 1] {
            w.golomb(v); // the set's id, log2_max_frame_num_minus4, pic_order_cnt_type, max_num_ref_frames
        }
        w.bits(0, 1);
        w.golomb(5);
        w.golomb(9);
        w.bits(0b110, 3); // frame_mbs_only, direct_8x8, no cropping
        w.bits(1, 1); // vui_parameters_present_flag
        w.bits(1, 1);
        w.bits(255, 8); // an aspect ratio of its own, 1:1
        w.bits(0x0001_0001, 32);
        w.bits(0, 1); // overscan_info_present_flag
        signal(&mut w);
        w.bits(0, 1); // chroma_loc_info_present_flag
        w.bits(1, 1); // timing_info_present_flag
        w.bits(1, 32);
        w.bits(0, 32); // zeros that need emulation prevention
        w.bits(0b1_0000, 5);
        let mut sps = vec![0x67];
        let mut zeros = 0;
        for b in w.finish() {
            if zeros >= 2 && b <= 3 {
                sps.push(3);
                zeros = 0;
            }
            zeros = if b == 0 { zeros + 1 } else { 0 };
            sps.push(b);
        }
        sps
    }

    #[test]
    fn colors_go_into_a_vui_that_is_there() {
        let signals: [fn(&mut BitWriter); 3] = [
            |w| w.bits(0, 1),
            |w| w.bits(0b11_0100, 6),                     // a signal type without a description
            |w| w.bits(0b11_0101 << 24 | 0x02_02_02, 30), // all of it unspecified
        ];
        let labeled = sps_with_vui(|w| w.bits(0b11_0101 << 24 | 0x01_0d_01, 30));
        assert_eq!(sps_color(&labeled), Some(Color::SCREEN));
        for signal in signals {
            let sps = sps_with_vui(signal);
            assert_eq!((sps_size(&sps), sps_color(&sps)), (Some((96, 160)), None));
            assert_eq!(labeled_sps(&sps, Color::SCREEN).unwrap(), labeled, "as if it had been written with them");
        }
        for n in 0..labeled.len() {
            let _ = (sps_color(&labeled[..n]), labeled_sps(&labeled[..n], Color::SCREEN));
        }
    }

    #[derive(Default)]
    struct BitWriter {
        bits: Vec<bool>,
    }

    impl BitWriter {
        fn bits(&mut self, v: u32, n: u32) {
            self.bits.extend((0..n).rev().map(|i| v >> i & 1 == 1));
        }

        fn golomb(&mut self, v: u32) {
            let x = v + 1;
            let len = 32 - x.leading_zeros();
            self.bits(0, len - 1);
            self.bits(x, len);
        }

        fn finish(mut self) -> Vec<u8> {
            self.bits.push(true);
            self.bits.chunks(8).map(|c| c.iter().enumerate().fold(0u8, |b, (i, &x)| b | u8::from(x) << (7 - i))).collect()
        }
    }
}
