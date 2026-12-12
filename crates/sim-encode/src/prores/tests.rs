#![allow(clippy::unwrap_used)]

use std::process::{Command, Stdio};

use super::*;
use crate::mov::{MovWriter, Profile};

fn ffmpeg() -> bool {
    Command::new("ffmpeg").arg("-version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_ok_and(|s| s.success())
}

/// A picture with a gradient, hard edges and a little noise, as 16-bit RGBA.
fn picture((w, h): (usize, usize)) -> Vec<u16> {
    let mut seed = 12345u32;
    let mut rgba = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let noise = (seed >> 24) as i32 - 128;
            let edge = if (x / 20 + y / 20) % 2 == 0 { 20000 } else { 0 };
            let r = (x * 65535 / w) as i32 + noise * 8;
            let g = (y * 65535 / h) as i32 + edge;
            let b = 32768 + noise * 4 - edge / 2;
            rgba.extend([r, g, b].map(|v| v.clamp(0, 65535) as u16));
            rgba.push(65535);
        }
    }
    rgba
}

#[test]
fn the_scan_visits_each_position_once() {
    let mut seen = [false; 64];
    for p in SCAN {
        assert!(!std::mem::replace(&mut seen[p], true));
    }
}

#[test]
fn a_codeword_takes_its_rice_then_exp_golomb_form() {
    let bits = |cb: u8, v: u32| {
        let mut b = Bits::default();
        put_codeword(&mut b, cb, v);
        let n = b.n + 8 * b.bytes.len() as u32;
        let bytes = b.finish();
        (n, bytes)
    };
    // Codebook 0x04: Rice order 0, exp-Golomb order 1, switching after one prefix bit.
    assert_eq!(bits(0x04, 0), (1, vec![0x80]));
    // Past the switch (1 and up) the prefix grows with the exponent.
    assert_eq!(bits(0x04, 1), (3, vec![0b0100_0000]));
    assert_eq!(bits(0x04, 2), (3, vec![0b0110_0000]));
}

#[test]
fn signed_numbers_fold_to_unsigned() {
    assert_eq!([0, -1, 1, -2, 2].map(fold), [0, 1, 2, 3, 4]);
}

#[test]
fn a_frame_names_its_size_and_container() {
    let f = encode_frame(&picture((40, 24)), (40, 24), Quality::P4444).unwrap();
    assert_eq!(u32::from_be_bytes(f[..4].try_into().unwrap()) as usize, f.len());
    assert_eq!(&f[4..8], b"icpf");
    assert_eq!(u16::from_be_bytes([f[8], f[9]]), 20);
    assert_eq!(u16::from_be_bytes([f[16], f[17]]), 40);
    assert_eq!(u16::from_be_bytes([f[18], f[19]]), 24);
}

#[test]
fn bad_pictures_and_quantizers_are_refused() {
    assert!(encode_frame(&[0; 8], (4, 4), Quality::P4444).is_err());
    assert!(encode_frame(&[], (0, 0), Quality::P4444).is_err());
    assert!(encode_frame(&picture((16, 16)), (16, 16), Quality(0)).is_err());
}

#[test]
fn a_finer_quantizer_codes_more_bytes() {
    let p = picture((64, 48));
    let coarse = encode_frame(&p, (64, 48), Quality(8)).unwrap().len();
    let xq = encode_frame(&p, (64, 48), Quality::XQ).unwrap().len();
    assert!(xq > coarse, "{xq} <= {coarse}");
}

/// Writes `frames` copies of the test picture to a `.mov`, has ffmpeg decode it to 12-bit
/// Y'CbCr and returns the mean absolute error per plane (12-bit levels) against the planes the
/// encoder meant to code, with ffprobe's view of the file.
fn roundtrip(size: (usize, usize), quality: Quality, frames: usize) -> ([f64; 3], String) {
    let dir = std::env::temp_dir().join(format!("simee-prores-{}-{}x{}-{}", std::process::id(), size.0, size.1, quality.0));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("take.mov");
    let pic = picture(size);
    let side = (size.0 as u32, size.1 as u32);
    let mut mov = MovWriter::new(std::fs::File::create(&path).unwrap(), side, (24000, 1001), Profile::P4444).unwrap();
    for _ in 0..frames {
        mov.push(&encode_frame(&pic, side, quality).unwrap()).unwrap();
    }
    mov.finish().unwrap();
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=codec_name,profile,width,height,pix_fmt,r_frame_rate,nb_frames",
        ])
        .args(["-of", "csv=p=0"])
        .arg(&path)
        .output()
        .unwrap();
    let probe = String::from_utf8_lossy(&probe.stdout).trim().to_owned();
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv444p12le", "-"])
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let n = size.0 * size.1;
    assert_eq!(out.stdout.len(), n * 6 * frames, "ffmpeg decoded the wrong amount");
    let want = planes(&pic, size, size);
    let mut err = [0f64; 3];
    for (k, plane) in [&want.y, &want.cb, &want.cr].iter().enumerate() {
        // Planes are padded to whole macroblocks; ffmpeg's are the picture's size.
        let mut sum = 0u64;
        for y in 0..size.1 {
            for x in 0..size.0 {
                let at = (k * n + y * size.0 + x) * 2;
                let got = i64::from(u16::from_le_bytes([out.stdout[at], out.stdout[at + 1]]));
                sum += (got - i64::from(plane[y * want.stride + x])).unsigned_abs();
            }
        }
        err[k] = sum as f64 / n as f64;
    }
    (err, probe)
}

#[test]
fn ffmpeg_decodes_the_file_to_the_picture() {
    if !ffmpeg() {
        eprintln!("ffmpeg is not installed; the decode check is for hosts that have it (CI does)");
        return;
    }
    // Not a multiple of 16 on either side, and wider than one slice.
    let (err, probe) = roundtrip((150, 70), Quality::P4444, 2);
    assert_eq!(probe, "prores,4444,150,70,yuv444p12le,24000/1001,2");
    // The quantizer's step is 8 levels of 12 bits, so a plane is within a few levels of what was coded.
    assert!(err.iter().all(|&e| e < 4.0), "mean error {err:?} (12-bit levels)");
    let (fine, _) = roundtrip((150, 70), Quality::XQ, 1);
    assert!(fine.iter().all(|&e| e < 2.0), "XQ's mean error {fine:?} (12-bit levels)");
}

#[test]
fn chroma_blocks_are_coded_down_each_column() {
    if !ffmpeg() {
        return;
    }
    // Four blocks of different red, so a swapped pair of blocks shows up as a wrong chroma plane.
    let rgba: Vec<u16> =
        (0..256).flat_map(|i| [[10000u16, 20000, 40000, 60000][(i / 128) * 2 + (i % 16) / 8], 20000, 20000, 65535]).collect();
    let dir = std::env::temp_dir().join(format!("simee-prores-blocks-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("take.mov");
    let mut mov = MovWriter::new(std::fs::File::create(&path).unwrap(), (16, 16), (24, 1), Profile::P4444).unwrap();
    mov.push(&encode_frame(&rgba, (16, 16), Quality::XQ).unwrap()).unwrap();
    mov.finish().unwrap();
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&path)
        .args(["-f", "rawvideo", "-pix_fmt", "yuv444p12le", "-"])
        .output()
        .unwrap();
    std::fs::remove_dir_all(&dir).ok();
    let cr =
        |x: usize, y: usize| i64::from(u16::from_le_bytes([out.stdout[(512 + y * 16 + x) * 2], out.stdout[(512 + y * 16 + x) * 2 + 1]]));
    let want = planes(&rgba, (16, 16), (16, 16));
    for (x, y) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
        assert!((cr(x, y) - i64::from(want.cr[y * 16 + x])).abs() < 3, "block at {x},{y}");
    }
}
