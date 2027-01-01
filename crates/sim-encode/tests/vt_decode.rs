//! VideoToolbox decode (#1055) of streams the host's ffmpeg encodes at test time: H.264 (libx264,
//! Annex B with access unit delimiters) and VP9 (libvpx-vp9, IVF). Every frame is one solid color
//! of its own, so a picture says which frame it is. Checks the frame count, size and colors, that
//! pictures are IOSurface-backed, and that a seek (decoding from a GOP's keyframe on the same
//! persistent session) gives the right frame. ffmpeg comes from `SIMEE_FFMPEG`, else
//! `/opt/homebrew/bin/ffmpeg`, else `PATH`; without it (or its encoder) the tests print SKIP.
#![cfg(target_os = "macos")]

use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};

use simee_encode::Decoder;
use simee_encode::annexb::{self, NAL_IDR};

const W: u32 = 128;
const H: u32 = 96;
const FRAMES: usize = 20;
/// A keyframe every 5 frames.
const GOP: usize = 5;

/// Frame `n`'s color: far enough from every other frame's that the nearest one is `n`.
fn color(n: usize) -> [u8; 3] {
    [(16 + n * 11) as u8, (230 - n * 9) as u8, (40 + (n * 53) % 170) as u8]
}

/// The frame whose color is nearest to `px`.
fn frame_of(px: [u8; 3]) -> usize {
    let d = |c: [u8; 3]| (0..3).map(|i| (i32::from(c[i]) - i32::from(px[i])).pow(2)).sum::<i32>();
    (0..FRAMES).min_by_key(|&n| d(color(n))).expect("frames")
}

fn ffmpeg() -> Option<PathBuf> {
    let candidates = std::env::var_os("SIMEE_FFMPEG").map(PathBuf::from).into_iter().chain([PathBuf::from("/opt/homebrew/bin/ffmpeg")]);
    candidates
        .chain(std::env::var_os("PATH").into_iter().flat_map(|p| std::env::split_paths(&p).map(|d| d.join("ffmpeg")).collect::<Vec<_>>()))
        .find(|p| p.is_file())
}

/// The fixture frames through ffmpeg with `args` (the encoder and container), its output; `None`
/// (with a SKIP line) when ffmpeg or the encoder is missing.
fn encode(args: &[&str]) -> Option<Vec<u8>> {
    let Some(ffmpeg) = ffmpeg() else {
        eprintln!("SKIP: no ffmpeg (set SIMEE_FFMPEG)");
        return None;
    };
    let size = format!("{W}x{H}");
    let mut child = Command::new(ffmpeg)
        .args(["-hide_banner", "-loglevel", "error", "-f", "rawvideo", "-pix_fmt", "rgb24", "-s", &size, "-r", "10", "-i", "pipe:0"])
        // BT.709 limited range, what the decoder is told and every simee encoder writes.
        .args(["-vf", "scale=out_color_matrix=bt709:out_range=tv"])
        .args(args)
        .args(sim_core::color::Color::SCREEN.ffmpeg_output())
        .arg("pipe:1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("ffmpeg starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let writer = std::thread::spawn(move || {
        for n in 0..FRAMES {
            let px: Vec<u8> = (0..W * H).flat_map(|_| color(n)).collect();
            if stdin.write_all(&px).is_err() {
                return;
            }
        }
    });
    let out = child.wait_with_output().expect("ffmpeg runs");
    writer.join().expect("writer");
    if !out.status.success() {
        eprintln!("SKIP: ffmpeg {args:?} failed: {}", String::from_utf8_lossy(&out.stderr).trim());
        return None;
    }
    Some(out.stdout)
}

/// libx264's Annex B stream cut into access units at its delimiters (NAL type 9).
fn h264_units() -> Option<Vec<Vec<u8>>> {
    let keyint = format!("keyint={GOP}:min-keyint={GOP}:scenecut=0:aud=1");
    let stream = encode(&["-c:v", "libx264", "-bf", "0", "-pix_fmt", "yuv420p", "-x264-params", &keyint, "-f", "h264"])?;
    let mut units: Vec<Vec<u8>> = Vec::new();
    for nal in annexb::annex_b_units(&stream) {
        if annexb::nal_type(nal) == 9 || units.is_empty() {
            units.push(Vec::new());
        }
        let au = units.last_mut().expect("a unit");
        au.extend_from_slice(&[0, 0, 0, 1]);
        au.extend_from_slice(nal);
    }
    Some(units)
}

/// libvpx-vp9's frames from its IVF (32-byte header, then 12-byte frame headers).
fn vp9_frames() -> Option<Vec<Vec<u8>>> {
    let g = GOP.to_string();
    let ivf = encode(&[
        "-c:v",
        "libvpx-vp9",
        "-g",
        &g,
        "-keyint_min",
        &g,
        "-crf",
        "10",
        "-b:v",
        "0",
        "-auto-alt-ref",
        "0",
        "-lag-in-frames",
        "0",
        "-pix_fmt",
        "yuv420p",
        "-f",
        "ivf",
    ])?;
    assert_eq!(&ivf[..4], b"DKIF");
    let mut at = usize::from(u16::from_le_bytes([ivf[6], ivf[7]]));
    let mut frames = Vec::new();
    while at + 12 <= ivf.len() {
        let len = u32::from_le_bytes(ivf[at..at + 4].try_into().expect("4 bytes")) as usize;
        frames.push(ivf[at + 12..at + 12 + len].to_vec());
        at += 12 + len;
    }
    Some(frames)
}

/// The picture's center pixel's frame, after checking its size and backing.
fn shown(decoder: &mut Decoder, unit: &[u8]) -> usize {
    let picture = decoder.decode_picture(unit, true).expect("decodes").expect("a picture");
    assert_eq!(picture.size(), (W, H));
    assert!(picture.iosurface_backed(), "the picture is an IOSurface");
    let rgba = picture.rgba().expect("readable");
    assert_eq!(rgba.len(), (W * H * 4) as usize);
    let at = ((H / 2 * W + W / 2) * 4) as usize;
    let px = [rgba[at], rgba[at + 1], rgba[at + 2]];
    let n = frame_of(px);
    let want = color(n);
    for i in 0..3 {
        assert!(px[i].abs_diff(want[i]) <= 12, "pixel {px:?} is near frame {n}'s {want:?}");
    }
    n
}

/// Every unit in order shows its own frame; then seeks on the same session: from the keyframe of
/// a GOP through a frame in it, the frames before it decoded without pictures.
fn plays_and_seeks(mut decoder: Decoder, units: &[Vec<u8>], keyframe: impl Fn(&[u8]) -> bool) {
    assert_eq!(units.len(), FRAMES, "one unit per frame");
    for (n, unit) in units.iter().enumerate() {
        assert_eq!(keyframe(unit), n % GOP == 0, "frame {n}'s keyframe flag");
        assert_eq!(shown(&mut decoder, unit), n, "in order");
    }
    for target in [13, 2, 19, 10, 7] {
        let key = target - target % GOP;
        for unit in &units[key..target] {
            assert!(decoder.decode_picture(unit, false).expect("decodes").is_none(), "no picture unasked");
        }
        assert_eq!(shown(&mut decoder, &units[target]), target, "the seek to frame {target}");
    }
}

#[test]
fn h264_from_ffmpeg_decodes_every_frame_and_seeks_to_a_gop() {
    let Some(units) = h264_units() else { return };
    let idr = |au: &[u8]| annexb::annex_b_units(au).iter().any(|n| annexb::nal_type(n) == NAL_IDR);
    plays_and_seeks(Decoder::new(), &units, idr);
}

#[test]
fn vp9_from_ffmpeg_decodes_every_frame_and_seeks_to_a_gop() {
    let support = simee_encode::vp9_support();
    eprintln!("VP9 on this host: {support:?}");
    if !simee_encode::vp9_available() {
        assert!(simee_encode::Decoder::vp9(W, H, Default::default()).is_err(), "unavailable is an error, not a crash");
        eprintln!("SKIP: VideoToolbox has no VP9 decoder here");
        return;
    }
    let Some(frames) = vp9_frames() else { return };
    // A VP9 keyframe: frame_marker, profile 0, show_existing_frame 0, frame_type 0.
    let key = |f: &[u8]| f[0] >> 6 == 0b10 && f[0] & 0b0000_1100 == 0;
    plays_and_seeks(Decoder::vp9(W, H, Default::default()).expect("a VP9 decoder"), &frames, key);
}

#[test]
fn a_p_frame_before_any_keyframe_is_an_error() {
    let Some(units) = h264_units() else { return };
    assert!(Decoder::new().decode_picture(&units[1], true).is_err(), "no SPS/PPS before it");
}
