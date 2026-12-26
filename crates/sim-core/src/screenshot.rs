//! A screenshot's size and format as a caller asks for it (#200): full-size PNG unless told
//! otherwise, else scaled down (a factor, or a cap on the longest side) and encoded as PNG or JPEG.
//! Agents rarely need a lossless 1-4 MB PNG; a half-size JPEG is a small fraction of it.
//!
//! Scaling only shrinks the picture. Coordinates a caller sends back (`tap`, `swipe`) stay in the
//! full-size screen's units, whatever size the image was sent at.

use std::borrow::Cow;

use crate::colorvision::Simulation;
use crate::frame::{Frame, encode_rgba};
use sim_png::strips;

mod jpeg;

/// The image encoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    /// Lossless, 8-bit (the default).
    Png,
    /// Lossy, baseline JPEG, alpha dropped.
    Jpeg,
    /// No encoding: 8-bit RGBA rows, top row first, `width * 4` bytes each (#121). Costs a capture
    /// and no encode; for a local client that wants pixels.
    Raw,
    /// No image: [`crate::shot::hash_rows`] of the pixels as 16 hex digits, for a caller that only
    /// asks whether the picture changed.
    Hash,
}

impl Format {
    /// The names [`Format::parse`] takes.
    pub const NAMES: &'static str = "png, jpeg, raw, hash";

    /// `png`, `jpeg` (`jpg`), `raw` or `hash`.
    pub fn parse(name: &str) -> Result<Self, String> {
        match name.to_ascii_lowercase().as_str() {
            "png" => Ok(Self::Png),
            "jpeg" | "jpg" => Ok(Self::Jpeg),
            "raw" => Ok(Self::Raw),
            "hash" => Ok(Self::Hash),
            "webp" => Err("format `webp` isn't available yet: there is no pure-Rust lossy WebP encoder; use `jpeg`".into()),
            _ => Err(format!("unknown format `{name}` ({})", Self::NAMES)),
        }
    }

    /// The name a result labels its bytes with (`png`, `jpeg`).
    pub fn name(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpeg",
            Self::Raw => "raw",
            Self::Hash => "hash",
        }
    }

    /// The media type (`image/png`, `image/jpeg`).
    pub fn mime(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Raw => "application/octet-stream",
            Self::Hash => "text/plain",
        }
    }
}

/// How big the image is, relative to the screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Size {
    /// The screen's own pixels.
    Full,
    /// Each side times a factor in (0, 1].
    Factor(f64),
    /// The longest side at most this many pixels; left as it is when it already fits.
    MaxSide(u32),
}

/// JPEG's quality when none is given: on a phone home screen it keeps text readable at a small
/// fraction of the PNG's size.
pub const DEFAULT_JPEG_QUALITY: u8 = 80;

/// A screenshot's requested size and format.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    pub size: Size,
    pub format: Format,
    /// 1-100, for JPEG.
    pub quality: u8,
    /// A color-vision simulation applied to the image (#675).
    pub simulate: Option<Simulation>,
}

impl Default for Shape {
    fn default() -> Self {
        Self { size: Size::Full, format: Format::Png, quality: DEFAULT_JPEG_QUALITY, simulate: None }
    }
}

impl Shape {
    /// A shape from its optional parts, checked: `scale` in (0, 1], `max_size` (0: full size; not
    /// both), `quality` 1-100 and only for JPEG.
    pub fn new(scale: Option<f64>, max_size: Option<u64>, format: Option<&str>, quality: Option<u64>) -> Result<Self, String> {
        let size = match (scale, max_size) {
            (Some(_), Some(_)) => return Err("give `scale` or `max_size`, not both".into()),
            (Some(s), None) if s.is_finite() && s > 0.0 && s <= 1.0 => {
                if s == 1.0 {
                    Size::Full
                } else {
                    Size::Factor(s)
                }
            }
            (Some(s), None) => return Err(format!("`scale` must be over 0 and at most 1 (screenshots only shrink), not {s}")),
            (None, Some(0)) => Size::Full,
            (None, Some(n)) => Size::MaxSide(u32::try_from(n).map_err(|_| format!("`max_size` is too large: {n}"))?),
            (None, None) => Size::Full,
        };
        let format = format.map(Format::parse).transpose()?.unwrap_or(Format::Png);
        let quality = match (quality, format) {
            (None, _) => DEFAULT_JPEG_QUALITY,
            (Some(_), Format::Png | Format::Raw | Format::Hash) => {
                return Err("`quality` is for `format: jpeg`; a PNG is lossless, and raw and hash are not encoded".into());
            }
            (Some(q), Format::Jpeg) => u8::try_from(q).ok().filter(|q| (1..=100).contains(q)).ok_or("`quality` must be 1-100")?,
        };
        Ok(Self { size, format, quality, simulate: None })
    }

    /// This shape with a color-vision simulation (`simulate`, `severity` of a call): the mode
    /// names it, `severity` is 0-1 (default 1).
    pub fn simulating(mut self, mode: Option<&str>, severity: Option<f64>) -> Result<Self, String> {
        self.simulate = match (mode, severity) {
            (None, None) => None,
            (None, Some(_)) => return Err("`severity` needs `simulate`".into()),
            (Some(m), s) => Some(Simulation::new(crate::colorvision::Mode::parse(m)?, s)?),
        };
        Ok(self)
    }

    /// True for the full-size PNG every screenshot was before shapes: the caller may keep its own
    /// fast path (a cached PNG, the emulator's file passed through).
    pub fn is_default(&self) -> bool {
        self.size == Size::Full && self.format == Format::Png && self.simulate.is_none()
    }

    /// The image's size for a `width` x `height` screen: each side at least 1.
    pub fn target(&self, width: u32, height: u32) -> (u32, u32) {
        let by = |f: f64| ((f64::from(width) * f).round().max(1.0) as u32, (f64::from(height) * f).round().max(1.0) as u32);
        match self.size {
            Size::Full => (width, height),
            Size::Factor(f) => by(f),
            Size::MaxSide(max) => {
                let long = width.max(height);
                if long <= max { (width, height) } else { by(f64::from(max) / f64::from(long)) }
            }
        }
    }

    /// The whole number of screen pixels a side of an image pixel covers, when it is the same over 1
    /// on both sides of a `width` x `height` screen: [`crate::pixels::downscale`] by it is then all the
    /// resizing there is, so whoever holds the pixels may do it, and [`Shape::at_full_size`] the rest.
    pub fn whole_factor(&self, width: u32, height: u32) -> Option<u32> {
        let (w, h) = self.target(width, height);
        let factor = width.checked_div(w)?;
        (factor > 1 && (w * factor, h * factor) == (width, height)).then_some(factor)
    }

    /// This shape for a frame that has its size already.
    pub fn at_full_size(self) -> Self {
        Self { size: Size::Full, ..self }
    }

    /// `frame`'s pixels at this shape, before any encoding: resized and simulated as it says.
    pub fn pixels<'a>(&self, frame: &'a Frame) -> Cow<'a, Frame> {
        let (w, h) = self.target(frame.width, frame.height);
        let src = if (w, h) == (frame.width, frame.height) { Cow::Borrowed(frame) } else { Cow::Owned(resize(frame, w, h)) };
        match self.simulate {
            Some(sim) => Cow::Owned(sim.frame(&src)),
            None => src,
        }
    }

    /// `frame` at this shape: the image's width, height and encoded bytes.
    pub fn render(&self, frame: &Frame) -> Result<(u32, u32, Vec<u8>), String> {
        let src = self.pixels(frame);
        if self.format == Format::Raw {
            return Ok((src.width, src.height, src.into_owned().rgba));
        }
        Ok((src.width, src.height, self.encode(src.width, src.height, &src.rgba)?))
    }

    /// [`Shape::render`] of rows somebody else holds, which are not copied unless the shape is raw or
    /// simulates a vision.
    pub fn render_rgba(&self, width: u32, height: u32, rgba: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
        if self.format == Format::Raw || self.simulate.is_some() {
            return self.render(&Frame { width, height, rgba: rgba.to_vec() });
        }
        let (w, h) = self.target(width, height);
        if (w, h) == (width, height) {
            return Ok((w, h, self.encode(w, h, rgba)?));
        }
        let small = resize_rgba(width, height, rgba, w, h);
        Ok((small.width, small.height, self.encode(small.width, small.height, &small.rgba)?))
    }

    fn encode(&self, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
        match self.format {
            Format::Png => encode_rgba(width, height, rgba),
            Format::Jpeg => encode_jpeg_rgba(width, height, rgba, self.quality),
            Format::Raw => Ok(rgba.to_vec()),
            Format::Hash => {
                let row = width as usize * 4;
                let hash = crate::shot::hash_rows(rgba, row, height as usize, row).ok_or("the frame is shorter than its size says")?;
                Ok(hash_text(hash).into_bytes())
            }
        }
    }

    /// This shape as words of a console line, which [`Shape::from_words`] reads: `jpeg scale=0.5 80`.
    /// `None` for one that emu doesn't make: raw rows, a hash, or a simulated vision.
    pub fn to_words(&self) -> Option<String> {
        if matches!(self.format, Format::Raw | Format::Hash) || self.simulate.is_some() {
            return None;
        }
        let size = match self.size {
            Size::Full => "full".to_owned(),
            Size::Factor(f) => format!("scale={f}"),
            Size::MaxSide(n) => format!("max={n}"),
        };
        Some(format!("{} {size} {}", self.format.name(), self.quality))
    }

    /// The shape that [`Shape::to_words`] wrote, checked as [`Shape::new`] checks a call's.
    pub fn from_words(words: [&str; 3]) -> Result<Self, String> {
        let [format, size, quality] = words;
        let bad = || format!("no such picture: {format} {size} {quality}");
        let (scale, max) = match size.split_once('=') {
            None if size == "full" => (None, None),
            Some(("scale", f)) => (Some(f.parse().map_err(|_| bad())?), None),
            Some(("max", n)) => (None, Some(n.parse().map_err(|_| bad())?)),
            _ => return Err(bad()),
        };
        let quality = quality.parse().map_err(|_| bad())?;
        // A PNG has no quality to check.
        let shape = Shape::new(scale, max, Some(format), (Format::parse(format)? == Format::Jpeg).then_some(quality))?;
        if matches!(shape.format, Format::Raw | Format::Hash) { Err(bad()) } else { Ok(shape) }
    }
}

/// A `hash` screenshot's answer: 16 hex digits.
pub fn hash_text(hash: u64) -> String {
    format!("{hash:016x}")
}

/// What a `raw` screenshot's bytes are, for the reply: the pixel format name, and a row's bytes.
pub const RAW_PIXEL_FORMAT: &str = "rgba8";

/// A `scale` argument as text (a CLI flag), checked like [`Shape::new`]'s `scale`. A command
/// line must refuse `nan` and `inf` itself: JSON can't carry them, so they would reach the method
/// as no `scale` at all and come back full size (#799).
pub fn parse_scale(text: &str) -> Result<f64, String> {
    let s: f64 = text.trim().parse().map_err(|_| format!("`scale` must be a number, not `{text}`"))?;
    Shape::new(Some(s), None, None, None)?;
    Ok(s)
}

/// The format a file name's extension implies (`.png`; `.jpg`, `.jpeg`), any case.
pub fn path_format(path: &std::path::Path) -> Option<Format> {
    match path.extension()?.to_str()?.to_ascii_lowercase().as_str() {
        "png" => Some(Format::Png),
        "jpg" | "jpeg" => Some(Format::Jpeg),
        _ => None,
    }
}

/// A note when `format` disagrees with the image extension `path` ends in (JPEG into `.png`, PNG
/// into `.jpg`), since viewers and agents that go by the extension would misread it (#801).
pub fn extension_note(path: &std::path::Path, format: Format) -> Option<String> {
    let named = path_format(path)?;
    let upper = |f: Format| f.name().to_ascii_uppercase();
    (named != format).then(|| format!("writing {} to {}, whose extension says {}", upper(format), path.display(), upper(named)))
}

/// Why writing an image to `path` failed, naming the path and, for the common causes, the fix
/// (#801): a bare OS error doesn't say which file, nor which process tried to write it.
pub fn write_error(path: &std::path::Path, e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    let dir = path.parent().filter(|d| !d.as_os_str().is_empty());
    let why = match (e.kind(), dir) {
        (ErrorKind::NotFound, Some(dir)) => format!("its directory {} doesn't exist", dir.display()),
        (ErrorKind::NotFound, None) => "its directory doesn't exist".to_owned(),
        (ErrorKind::PermissionDenied, _) => "permission denied".to_owned(),
        (ErrorKind::IsADirectory, _) => "it is a directory; name a file in it".to_owned(),
        (ErrorKind::NotADirectory, _) => "part of its directory is a file".to_owned(),
        _ => e.to_string(),
    };
    format!("can't write {}: {why}", path.display())
}

/// `frame` shrunk to `width` x `height` (each at most the frame's) by area averaging: each output
/// pixel is the mean of the source area it covers, fractional edges weighted. Reads the frame
/// once, keeping one source-width row of sums a thread, never a full-size copy. A whole factor that
/// divides both sides takes [`crate::pixels::downscale`]'s faster block average.
pub fn resize(frame: &Frame, width: u32, height: u32) -> Frame {
    resize_rgba(frame.width, frame.height, &frame.rgba, width, height)
}

/// [`resize`] of `from_width` x `from_height` tightly packed RGBA.
fn resize_rgba(from_width: u32, from_height: u32, rgba: &[u8], width: u32, height: u32) -> Frame {
    let (sw, sh) = (from_width as usize, from_height as usize);
    let (width, height) = (width.clamp(1, from_width.max(1)), height.clamp(1, from_height.max(1)));
    let (dw, dh) = (width as usize, height as usize);
    if (dw, dh) == (sw, sh) || sw == 0 || sh == 0 {
        return Frame { width: from_width, height: from_height, rgba: rgba.to_vec() };
    }
    if sw.is_multiple_of(dw) && sh.is_multiple_of(dh) && sw / dw == sh / dh {
        let (w, h, rgba) = crate::pixels::downscale(from_width, from_height, rgba, (sw / dw) as u32);
        return Frame { width: w, height: h, rgba };
    }
    // Each output row reads its own source rows, so a large frame's are shared between threads.
    let bands = sh.div_ceil(strips::rows_per_strip(sw, sh));
    Frame { width, height, rgba: average((sw, sh), rgba, dw, dh, bands, strips::threads()) }
}

/// [`resize`]'s area average, the output cut into `bands` for `threads` threads.
fn average((sw, sh): (usize, usize), source: &[u8], dw: usize, dh: usize, bands: usize, threads: usize) -> Vec<u8> {
    let (cols, rows) = (taps(sw, dw), taps(sh, dh));
    let mut rgba = vec![0u8; dw * dh * 4];
    let band = dh.div_ceil(bands.max(1));
    let work = rgba.chunks_mut(band * dw * 4).zip(rows.chunks(band)).collect();
    strips::each(work, threads, |(out, rows)| {
        let mut sums = vec![0f32; sw * 4];
        for (out, (start, weights)) in out.chunks_exact_mut(dw * 4).zip(rows) {
            sums.fill(0.0);
            for (k, wy) in weights.iter().enumerate() {
                let row = &source[(start + k) * sw * 4..][..sw * 4];
                for (s, &v) in sums.iter_mut().zip(row) {
                    *s += wy * f32::from(v);
                }
            }
            for (out, (start, weights)) in out.as_chunks_mut::<4>().0.iter_mut().zip(&cols) {
                let mut px = [0f32; 4];
                for (s, wx) in sums[start * 4..].as_chunks::<4>().0.iter().zip(weights) {
                    for c in 0..4 {
                        px[c] += wx * s[c];
                    }
                }
                *out = px.map(|v| (v + 0.5).clamp(0.0, 255.0) as u8);
            }
        }
    });
    rgba
}

/// For each of `dst` output positions, the first of the `src` positions it covers and each one's
/// share (summing to 1).
fn taps(src: usize, dst: usize) -> Vec<(usize, Vec<f32>)> {
    let step = src as f64 / dst as f64;
    (0..dst)
        .map(|i| {
            let (a, b) = (i as f64 * step, ((i + 1) as f64 * step).min(src as f64));
            let (start, end) = (a.floor() as usize, (b.ceil() as usize).min(src));
            let weights = (start..end).map(|j| ((b.min((j + 1) as f64) - a.max(j as f64)) / step) as f32).collect();
            (start, weights)
        })
        .collect()
}

/// `frame` as a baseline JPEG at `quality` (1-100); alpha is dropped. Chroma is subsampled 2x2
/// below quality 90, kept whole at 90 and over. A large frame is encoded on up to four threads.
pub fn encode_jpeg(frame: &Frame, quality: u8) -> Result<Vec<u8>, String> {
    encode_jpeg_rgba(frame.width, frame.height, &frame.rgba, quality)
}

fn encode_jpeg_rgba(width: u32, height: u32, rgba: &[u8], quality: u8) -> Result<Vec<u8>, String> {
    let side = |n: u32| u16::try_from(n).ok().filter(|n| *n > 0);
    let (Some(w), Some(h)) = (side(width), side(height)) else {
        return Err(format!("a JPEG is 1-65535 pixels a side, not {width}x{height}"));
    };
    jpeg::encode(rgba, w, h, quality.clamp(1, 100), sim_png::strips::threads())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::{decode_png, png_size};

    /// #5152: emu makes the picture from its own capture, asked for in words: the same file as here.
    #[test]
    fn a_shape_sent_as_words_makes_the_same_file_from_borrowed_rows() {
        let (w, h) = (90u32, 60u32);
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| if i % 4 == 3 { 255 } else { (i * 7 % 251) as u8 }).collect();
        let frame = Frame { width: w, height: h, rgba };
        for (scale, max, format, quality) in [
            (None, None, "png", None),
            (Some(0.5), None, "png", None),
            (Some(0.5), None, "jpeg", None),
            (Some(1.0 / 3.0), None, "jpeg", Some(95)),
            (Some(0.37), None, "jpeg", Some(1)),
            (None, Some(45), "jpeg", None),
            (None, Some(4000), "png", None),
        ] {
            let shape = Shape::new(scale, max, Some(format), quality).expect("shape");
            let words = shape.to_words().expect("words");
            let [a, b, c] = words.split(' ').collect::<Vec<_>>()[..] else { panic!("three words: {words}") };
            assert_eq!(Shape::from_words([a, b, c]), Ok(shape), "{words}");
            assert_eq!(shape.render_rgba(w, h, &frame.rgba), shape.render(&frame), "{words}");
        }
        let raw = Shape::new(None, None, Some("raw"), None).expect("raw");
        let blurred = Shape::default().simulating(Some("blur"), None).expect("blur");
        assert_eq!((raw.to_words(), blurred.to_words()), (None, None));
        for shape in [raw, blurred] {
            assert_eq!(shape.render_rgba(w, h, &frame.rgba), shape.render(&frame));
        }
        for bad in [
            ["raw", "full", "80"],
            ["gif", "full", "80"],
            ["jpeg", "half", "80"],
            ["jpeg", "scale=2", "80"],
            ["jpeg", "scale=x", "80"],
            ["jpeg", "max=-1", "80"],
            ["jpeg", "full", "0"],
            ["jpeg", "full", "x"],
        ] {
            assert!(Shape::from_words(bad).is_err(), "{bad:?}");
        }
    }

    fn solid(width: u32, height: u32, px: [u8; 4]) -> Frame {
        Frame { width, height, rgba: px.repeat(width as usize * height as usize) }
    }

    /// Deterministic busy pixels: an encoder can't shrink them to nothing.
    fn busy(width: u32, height: u32) -> Frame {
        let rgba = (0..(width * height) as usize)
            .flat_map(|i| {
                let v = i.wrapping_mul(2_654_435_761) >> 7;
                [v as u8, (v >> 8) as u8, (v >> 16) as u8, 0xff]
            })
            .collect();
        Frame { width, height, rgba }
    }

    #[test]
    fn a_simulation_makes_the_shape_non_default_and_changes_the_pixels() {
        let shape = Shape::default().simulating(Some("deuteranopia"), None).expect("mode");
        assert!(!shape.is_default());
        let frame = Frame { width: 1, height: 1, rgba: vec![255, 0, 0, 255] };
        let (_, _, png) = shape.render(&frame).expect("render");
        assert_eq!(crate::frame::decode_png(&png).expect("png").rgba[..3], [163, 144, 0]);
        assert!(Shape::default().simulating(None, None).expect("none").is_default());
        assert!(Shape::default().simulating(None, Some(0.5)).is_err());
        assert!(Shape::default().simulating(Some("nope"), None).is_err());
    }

    #[test]
    fn no_parts_is_the_full_size_png_of_before() {
        let shape = Shape::new(None, None, None, None).expect("default");
        assert_eq!(shape, Shape::default());
        assert!(shape.is_default());
        assert!(Shape::new(Some(1.0), None, Some("png"), None).expect("same").is_default());
        let frame = busy(5, 3);
        let (w, h, bytes) = shape.render(&frame).expect("render");
        assert_eq!((w, h), (5, 3));
        assert_eq!(bytes, crate::frame::encode_png(&frame).expect("png"), "the same bytes as encode_png");
    }

    #[test]
    fn parts_are_checked_and_explain_themselves() {
        let err = |s, m, f, q| Shape::new(s, m, f, q).expect_err("refused");
        assert!(err(Some(0.5), Some(10), None, None).contains("not both"));
        for bad in [0.0, -1.0, 1.5, f64::NAN] {
            assert!(err(Some(bad), None, None, None).contains("only shrink"), "{bad}");
        }
        assert!(err(None, Some(u64::MAX), None, None).contains("too large"));
        assert!(Shape::new(None, Some(0), None, None).expect("0 is full size").is_default(), "as stream_start's max_size");
        assert!(err(None, None, Some("gif"), None).contains("png, jpeg, raw, hash"));
        assert!(err(None, None, Some("webp"), None).contains("WebP"));
        assert_eq!(Shape::new(None, None, Some("JPEG"), None).expect("upper").format, Format::Jpeg);
        assert_eq!(Shape::new(None, None, Some("Png"), None).expect("mixed").format, Format::Png);
        assert!(err(None, None, None, Some(80)).contains("lossless"));
        assert!(err(None, None, Some("jpeg"), Some(0)).contains("1-100"));
        assert!(err(None, None, Some("jpeg"), Some(101)).contains("1-100"));
        let jpeg = Shape::new(Some(0.5), None, Some("jpg"), Some(60)).expect("jpeg");
        assert_eq!(jpeg, Shape { size: Size::Factor(0.5), format: Format::Jpeg, quality: 60, simulate: None });
        assert!(!jpeg.is_default());
        assert_eq!(Shape::new(None, None, Some("jpeg"), None).expect("jpeg").quality, DEFAULT_JPEG_QUALITY);
        assert_eq!((Format::Jpeg.name(), Format::Jpeg.mime(), Format::Png.mime()), ("jpeg", "image/jpeg", "image/png"));
    }

    #[test]
    fn a_hash_changes_with_one_pixel_and_no_encoder_makes_it() {
        let hash = Shape::new(None, None, Some("hash"), None).expect("hash");
        let text = |f: &Frame| String::from_utf8(hash.render(f).expect("renders").2).expect("text");
        let frame = busy(80, 60);
        let first = text(&frame);
        assert_eq!((first.len(), text(&frame.clone())), (16, first.clone()), "the same picture, the same hash");
        let mut other = frame.clone();
        other.rgba[4 * 80 * 59 + 1] ^= 1;
        assert_ne!(text(&other), first);
        assert_eq!(hash.render_rgba(80, 60, &frame.rgba).expect("rows").2, first.as_bytes());
        // emu makes no hash, and a quality says nothing about one.
        assert_eq!(hash.to_words(), None);
        assert!(Shape::from_words(["hash", "full", "80"]).is_err());
        assert!(Shape::new(None, None, Some("hash"), Some(80)).is_err());
        assert!(!hash.is_default());
    }

    #[test]
    fn the_target_is_the_factor_or_the_cap_on_the_longest_side() {
        let shape = |size| Shape { size, ..Shape::default() };
        assert_eq!(shape(Size::Full).target(1206, 2622), (1206, 2622));
        assert_eq!(shape(Size::Factor(0.5)).target(1206, 2622), (603, 1311));
        assert_eq!(shape(Size::Factor(0.001)).target(1206, 2622), (1, 3), "never 0 a side");
        assert_eq!(shape(Size::MaxSide(1024)).target(1206, 2622), (471, 1024));
        assert_eq!(shape(Size::MaxSide(1024)).target(2622, 1206), (1024, 471), "landscape");
        assert_eq!(shape(Size::MaxSide(4000)).target(1206, 2622), (1206, 2622), "already fits");
    }

    #[test]
    fn a_whole_factor_shrinks_before_the_shape_does_with_the_same_result() {
        let shape = |size| Shape { size, format: Format::Raw, ..Shape::default() };
        assert_eq!(shape(Size::Factor(0.5)).whole_factor(1080, 2400), Some(2));
        assert_eq!(shape(Size::MaxSide(800)).whole_factor(1080, 2400), Some(3));
        assert_eq!(shape(Size::Full).whole_factor(1080, 2400), None);
        assert_eq!(shape(Size::Factor(0.5)).whole_factor(1080, 2401), None, "an odd side");
        assert_eq!(shape(Size::MaxSide(1024)).whole_factor(1080, 2400), None);
        assert_eq!(shape(Size::Factor(0.01)).whole_factor(4, 2), None, "4 and 2 to a side");
        assert_eq!(shape(Size::MaxSide(800)).whole_factor(0, 0), None);
        let (frame, half) = (busy(80, 60), shape(Size::Factor(0.5)).simulating(Some("protanopia"), None).expect("shape"));
        let (width, height, rgba) = crate::pixels::downscale(80, 60, &frame.rgba, 2);
        assert_eq!(half.at_full_size().render(&Frame { width, height, rgba }), half.render(&frame));
    }

    #[test]
    fn resizing_averages_the_area_each_pixel_covers() {
        // 3x1: red, green, blue. To 2x1 each output covers 1.5 source pixels.
        let frame = Frame { width: 3, height: 1, rgba: [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]].concat() };
        let small = resize(&frame, 2, 1);
        assert_eq!((small.width, small.height), (2, 1));
        // Left: 1 red + 0.5 green over 1.5; right: 0.5 green + 1 blue.
        assert_eq!(small.rgba, [170, 85, 0, 255, 0, 85, 170, 255]);
        // A flat color stays that color at any size, odd ones included.
        let flat = resize(&solid(1206, 2622, [10, 200, 30, 255]), 471, 1024);
        assert_eq!((flat.width, flat.height), (471, 1024));
        assert!(flat.rgba.as_chunks::<4>().0.iter().all(|p| *p == [10, 200, 30, 255]));
        // A whole factor takes the block average and matches it.
        let frame = busy(8, 6);
        let (w, h, blocks) = crate::pixels::downscale(8, 6, &frame.rgba, 2);
        assert_eq!(resize(&frame, 4, 3), Frame { width: w, height: h, rgba: blocks });
        // The same size, or bigger, is the frame as it is.
        assert_eq!(resize(&frame, 8, 6), frame);
        assert_eq!(resize(&frame, 80, 60), frame);
    }

    #[test]
    fn a_resize_is_the_same_on_any_number_of_threads() {
        let frame = busy(301, 217);
        let whole = average((301, 217), &frame.rgba, 100, 71, 1, 1);
        assert_eq!(whole.len(), 100 * 71 * 4);
        for (bands, threads) in [(2, 1), (3, 4), (8, 4), (71, 2), (500, 4)] {
            assert!(average((301, 217), &frame.rgba, 100, 71, bands, threads) == whole, "{bands} bands, {threads} threads");
        }
        assert!(resize(&frame, 100, 71).rgba == whole);
    }

    #[test]
    fn a_scaled_png_decodes_at_its_target_size() {
        let shape = Shape::new(Some(0.5), None, None, None).expect("half");
        let (w, h, png) = shape.render(&busy(101, 51)).expect("render");
        assert_eq!((w, h), (51, 26));
        assert_eq!(png_size(&png), Some((51, 26)));
        assert_eq!(decode_png(&png).expect("decode").rgba.len(), 51 * 26 * 4);
    }

    #[test]
    fn a_half_size_jpeg_is_a_small_fraction_of_the_full_png() {
        // A wallpaper-like picture: a gradient with a little sensor-style noise and a grid of
        // flat icons. The ratio on a real home screen is measured on devices (docs/benchmarks.md).
        let (width, height) = (1206u32, 2622u32);
        let rgba = (0..height)
            .flat_map(|y| {
                (0..width).flat_map(move |x| {
                    let n = ((x.wrapping_mul(2_654_435_761) ^ y.wrapping_mul(40_503)) >> 13) as u8 % 9;
                    let icon = (x % 300) < 180 && (y % 330) < 180 && y > 300;
                    if icon { [240, 240, 245, 255] } else { [(x / 6) as u8 + n, (y / 12) as u8 + n, 160 + n, 255] }
                })
            })
            .collect();
        let frame = Frame { width, height, rgba };
        let png = crate::frame::encode_png(&frame).expect("png");
        let shape = Shape::new(Some(0.5), None, Some("jpeg"), None).expect("jpeg");
        let (w, h, jpeg) = shape.render(&frame).expect("render");
        assert_eq!((w, h), (603, 1311));
        assert!(jpeg.starts_with(&[0xff, 0xd8, 0xff]) && jpeg.ends_with(&[0xff, 0xd9]), "a JPEG");
        assert!(jpeg.len() * 5 <= png.len(), "jpeg {} B vs png {} B", jpeg.len(), png.len());
    }

    #[test]
    fn jpeg_quality_trades_size_and_refuses_what_it_cannot_encode() {
        let frame = busy(64, 64);
        let low = encode_jpeg(&frame, 20).expect("low");
        let high = encode_jpeg(&frame, 95).expect("high");
        assert!(low.len() < high.len(), "{} vs {}", low.len(), high.len());
        assert!(encode_jpeg(&Frame { width: 0, height: 4, rgba: Vec::new() }, 80).expect_err("empty").contains("1-65535"));
        assert!(encode_jpeg(&Frame { width: 70_000, height: 1, rgba: Vec::new() }, 80).is_err());
    }

    /// #799: a `scale` from a command line is refused when it isn't a finite factor in (0, 1],
    /// with `Shape::new`'s message, `nan` and `inf` included.
    #[test]
    fn a_scale_flag_must_be_a_finite_factor() {
        assert_eq!(parse_scale("0.5"), Ok(0.5));
        assert_eq!(parse_scale("1"), Ok(1.0));
        for (text, shown) in
            [("nan", "NaN"), ("NaN", "NaN"), ("inf", "inf"), ("-inf", "-inf"), ("infinity", "inf"), ("0", "0"), ("1.5", "1.5")]
        {
            let e = parse_scale(text).expect_err(text);
            assert_eq!(e, format!("`scale` must be over 0 and at most 1 (screenshots only shrink), not {shown}"), "{text}");
        }
        assert_eq!(parse_scale("half"), Err("`scale` must be a number, not `half`".into()));
    }

    /// #801: a format that disagrees with an image extension is named; an unknown extension isn't.
    #[test]
    fn a_format_that_disagrees_with_the_extension_is_noted() {
        use std::path::Path;
        assert_eq!(
            extension_note(Path::new("shot.png"), Format::Jpeg).as_deref(),
            Some("writing JPEG to shot.png, whose extension says PNG")
        );
        assert_eq!(
            extension_note(Path::new("a/shot.JPG"), Format::Png).as_deref(),
            Some("writing PNG to a/shot.JPG, whose extension says JPEG")
        );
        assert_eq!(extension_note(Path::new("shot.jpeg"), Format::Jpeg), None);
        assert_eq!(extension_note(Path::new("shot.PNG"), Format::Png), None);
        assert_eq!(extension_note(Path::new("shot"), Format::Jpeg), None);
        assert_eq!(extension_note(Path::new("shot.img"), Format::Jpeg), None);
        assert_eq!(path_format(Path::new("x.Jpeg")), Some(Format::Jpeg));
    }

    /// #801: a failed write names the path and, for the common causes, what to fix.
    #[test]
    fn a_write_error_names_the_path_and_the_cause() {
        use std::io::{Error, ErrorKind};
        use std::path::Path;
        let e = |kind| Error::from(kind);
        let missing = Path::new("/nonexistent/dir/e.png");
        assert_eq!(
            write_error(missing, &e(ErrorKind::NotFound)),
            "can't write /nonexistent/dir/e.png: its directory /nonexistent/dir doesn't exist"
        );
        assert_eq!(write_error(Path::new("e.png"), &e(ErrorKind::NotFound)), "can't write e.png: its directory doesn't exist");
        assert_eq!(write_error(Path::new("/r/e.png"), &e(ErrorKind::PermissionDenied)), "can't write /r/e.png: permission denied");
        assert!(write_error(Path::new("/tmp"), &e(ErrorKind::IsADirectory)).ends_with("it is a directory; name a file in it"));
        let other = write_error(Path::new("/x.png"), &Error::other("disk full"));
        assert_eq!(other, "can't write /x.png: disk full");
    }
}
