//! A stamped app's launcher icon (#4050): the layers of an Android adaptive icon as PNGs, from an image
//! the caller gives or from the first letter of the app's label. The background is a color, set in the
//! app's resources, not drawn here.
//!
//! A layer is 108 dp square, of which a launcher shows the middle 72 dp in a shape of its own and moves
//! the rest into view; an image is fitted to that middle, and a letter to well inside it.

/// A layer's side in pixels: 4 a dp.
pub const SIDE: usize = 432;
/// The side of the middle a launcher shows.
const VISIBLE: usize = 288;

/// An image, 4 bytes a pixel (red, green, blue, alpha, not premultiplied).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

/// The layers in front of the background, as PNGs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Layers {
    pub foreground: Vec<u8>,
    /// What a themed icon is tinted from: only its alpha counts.
    pub monochrome: Vec<u8>,
}

/// The most pixels an image may have, and its longest side.
pub const MAX_PIXELS: usize = 16_000_000;
pub const MAX_SIDE: usize = 8192;

/// Whether an image of this size is read.
pub fn check_size(width: usize, height: usize) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_SIDE || height > MAX_SIDE || width * height > MAX_PIXELS {
        return Err(format!("an icon of {width}x{height} pixels: at most {MAX_SIDE} a side and {MAX_PIXELS} together are read"));
    }
    Ok(())
}

/// Reads a PNG of any kind.
pub fn read_png(bytes: &[u8]) -> Result<Image, String> {
    let damaged = |e: png::DecodingError| format!("the icon isn't a PNG that reads: {e}");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(damaged)?;
    let (width, height) = (reader.info().width as usize, reader.info().height as usize);
    check_size(width, height)?;
    let mut buf = vec![0; reader.output_buffer_size().ok_or("the icon is too large")?];
    let info = reader.next_frame(&mut buf).map_err(damaged)?;
    let buf = &buf[..info.buffer_size()];
    let rgba: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf.to_vec(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        png::ColorType::GrayscaleAlpha => buf.as_chunks::<2>().0.iter().flat_map(|p| [p[0], p[0], p[0], p[1]]).collect(),
        png::ColorType::Grayscale => buf.iter().flat_map(|v| [*v, *v, *v, 255]).collect(),
        png::ColorType::Indexed => return Err("the icon's palette didn't unpack".into()),
    };
    if rgba.len() != width * height * 4 {
        return Err("the icon isn't a whole PNG".into());
    }
    Ok(Image { width, height, rgba })
}

/// The layers of `image`, fitted whole into the part a launcher shows. An image with no transparency has
/// no outline to tint, so its themed icon is `letter`, or a plain square without one.
pub fn from_image(image: &Image, letter: Option<char>) -> Result<Layers, String> {
    let (w, h) = (image.width, image.height);
    check_size(w, h)?;
    if image.rgba.len() != w * h * 4 {
        return Err("the icon has too few pixels for its size".into());
    }
    let long = w.max(h);
    let (tw, th) = ((w * VISIBLE / long).max(1), (h * VISIBLE / long).max(1));
    let (left, top) = ((SIDE - tw) / 2, (SIDE - th) / 2);
    let mut front = vec![0u8; SIDE * SIDE * 4];
    for y in 0..th {
        // The rows and columns of the image this pixel covers: at least one, so a small image is enlarged.
        let (y0, y1) = (y * h / th, ((y + 1) * h / th).max(y * h / th + 1));
        for x in 0..tw {
            let (x0, x1) = (x * w / tw, ((x + 1) * w / tw).max(x * w / tw + 1));
            let (mut sum, mut alpha) = ([0u64; 3], 0u64);
            for row in y0..y1 {
                for p in image.rgba[(row * w + x0) * 4..(row * w + x1) * 4].as_chunks::<4>().0 {
                    let a = u64::from(p[3]);
                    alpha += a;
                    (0..3).for_each(|i| sum[i] += u64::from(p[i]) * a);
                }
            }
            let count = ((y1 - y0) * (x1 - x0)) as u64;
            let at = ((top + y) * SIDE + left + x) * 4;
            if let Some(half) = alpha.checked_div(2).filter(|_| alpha > 0) {
                (0..3).for_each(|i| front[at + i] = ((sum[i] + half) / alpha) as u8);
                front[at + 3] = ((alpha + count / 2) / count) as u8;
            }
        }
    }
    let opaque = image.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255);
    let monochrome = match letter.filter(|_| opaque).and_then(|c| drawn(c, [255; 3])) {
        Some(letter) => letter,
        None => front.as_chunks::<4>().0.iter().flat_map(|p| [255, 255, 255, p[3]]).collect(),
    };
    Ok(Layers { foreground: encode(&front)?, monochrome: encode(&monochrome)? })
}

/// The layers of the letter or digit `c`, dark or white, whichever shows on `background` (`0xAARRGGBB`);
/// `None` for a character there is no drawing of.
pub fn monogram(c: char, background: u32) -> Result<Option<Layers>, String> {
    let [_, r, g, b] = over_white(background).to_be_bytes().map(u32::from);
    // Rec. 601 luma, in thousandths.
    let ink = if 299 * r + 587 * g + 114 * b > 150_000 { [0x26, 0x32, 0x38] } else { [255; 3] };
    let Some((front, mono)) = drawn(c, ink).zip(drawn(c, [255; 3])) else { return Ok(None) };
    Ok(Some(Layers { foreground: encode(&front)?, monochrome: encode(&mono)? }))
}

/// The icon as one opaque PNG, `side` pixels square: the part of `front` a launcher shows, over `background`
/// (`0xAARRGGBB`). An iOS app's icon (#4052), whose corners the system rounds.
pub fn flat(front: &Layers, background: u32, side: usize) -> Result<Vec<u8>, String> {
    let front = read_png(&front.foreground)?;
    if (front.width, front.height) != (SIDE, SIDE) || !(1..=VISIBLE).contains(&side) {
        return Err(format!("an icon of {side} pixels can't be drawn from a layer of {}x{}", front.width, front.height));
    }
    let [_, r, g, b] = over_white(background).to_be_bytes().map(u64::from);
    let edge = (SIDE - VISIBLE) / 2;
    let mut out = Vec::with_capacity(side * side * 4);
    for y in 0..side {
        for x in 0..side {
            let (mut sum, mut count) = ([0u64; 3], 0u64);
            for row in y * VISIBLE / side..(y + 1) * VISIBLE / side {
                let at = |x: usize| ((edge + row) * SIDE + edge + x * VISIBLE / side) * 4;
                for p in front.rgba[at(x)..at(x + 1)].as_chunks::<4>().0 {
                    let a = u64::from(p[3]);
                    [r, g, b].iter().enumerate().for_each(|(i, back)| sum[i] += u64::from(p[i]) * a + back * (255 - a));
                    count += 255;
                }
            }
            out.extend(sum.map(|s| ((s + count / 2) / count) as u8));
            out.push(255);
        }
    }
    sim_core::frame::encode_rgba(side as u32, side as u32, &out)
}

/// The first letter or digit of `label` there is a drawing of.
pub fn letter(label: &str) -> Option<char> {
    label.chars().map(|c| c.to_ascii_uppercase()).find(|c| strokes(*c).is_some())
}

/// `0xAARRGGBB` laid over white, opaque: a splash screen has nothing behind it.
pub fn over_white(argb: u32) -> u32 {
    let [a, rgb @ ..] = argb.to_be_bytes().map(u32::from);
    let [r, g, b] = rgb.map(|c| ((c * a + 255 * (255 - a) + 127) / 255) as u8);
    u32::from_be_bytes([255, r, g, b])
}

fn encode(rgba: &[u8]) -> Result<Vec<u8>, String> {
    sim_core::frame::encode_rgba(SIDE as u32, SIDE as u32, rgba)
}

/// One stroke of a letter, in a box 10 high, y down: a line through points, or an arc of an ellipse
/// (center, radii, from and to in degrees, clockwise from the right).
enum Stroke {
    Line(&'static [(f32, f32)]),
    Arc(f32, f32, f32, f32, f32, f32),
}

/// The letters and digits, as strokes.
fn strokes(c: char) -> Option<&'static [Stroke]> {
    use Stroke::{Arc, Line};
    Some(match c {
        'A' => &[Line(&[(0., 10.), (3.5, 0.), (7., 10.)]), Line(&[(1.2, 6.6), (5.8, 6.6)])],
        'B' => &[
            Line(&[(3.2, 0.), (0., 0.), (0., 10.), (3.2, 10.)]),
            Line(&[(0., 4.8), (3.2, 4.8)]),
            Arc(3.2, 2.4, 2.4, 2.4, -90., 90.),
            Arc(3.2, 7.4, 2.8, 2.6, -90., 90.),
        ],
        'C' => &[Arc(3.7, 5., 3.7, 5., 45., 315.)],
        'D' => &[Line(&[(2., 0.), (0., 0.), (0., 10.), (2., 10.)]), Arc(2., 5., 4.4, 5., -90., 90.)],
        'E' => &[Line(&[(5.6, 0.), (0., 0.), (0., 10.), (5.6, 10.)]), Line(&[(0., 5.), (4.8, 5.)])],
        'F' => &[Line(&[(5.6, 0.), (0., 0.), (0., 10.)]), Line(&[(0., 5.), (4.8, 5.)])],
        'G' => &[Arc(3.7, 5., 3.7, 5., 0., 315.), Line(&[(4.2, 5.), (7.4, 5.)])],
        'H' => &[Line(&[(0., 0.), (0., 10.)]), Line(&[(6., 0.), (6., 10.)]), Line(&[(0., 5.), (6., 5.)])],
        'I' => &[Line(&[(0., 0.), (0., 10.)])],
        'J' => &[Line(&[(5., 0.), (5., 7.)]), Arc(2.5, 7., 2.5, 3., 0., 180.)],
        'K' => &[Line(&[(0., 0.), (0., 10.)]), Line(&[(5.8, 0.), (0., 6.2)]), Line(&[(2.2, 3.9), (6.2, 10.)])],
        'L' => &[Line(&[(0., 0.), (0., 10.), (5.2, 10.)])],
        'M' => &[Line(&[(0., 10.), (0., 0.), (3.8, 6.4), (7.6, 0.), (7.6, 10.)])],
        'N' => &[Line(&[(0., 10.), (0., 0.), (6.2, 10.), (6.2, 0.)])],
        'O' => &[Arc(3.9, 5., 3.9, 5., 0., 360.)],
        'P' => &[Line(&[(3.1, 0.), (0., 0.), (0., 10.)]), Line(&[(0., 5.8), (3.1, 5.8)]), Arc(3.1, 2.9, 2.9, 2.9, -90., 90.)],
        'Q' => &[Arc(3.9, 5., 3.9, 5., 0., 360.), Line(&[(4.8, 7.2), (7.6, 10.4)])],
        'R' => &[Line(&[(3.1, 0.), (0., 0.), (0., 10.)]), Line(&[(0., 5.6), (3.1, 5.6), (6.2, 10.)]), Arc(3.1, 2.8, 2.8, 2.8, -90., 90.)],
        'S' => &[Arc(3., 2.5, 3., 2.5, 90., 330.), Arc(3., 7.5, 3., 2.5, -90., 150.)],
        'T' => &[Line(&[(0., 0.), (6.6, 0.)]), Line(&[(3.3, 0.), (3.3, 10.)])],
        'U' => &[Line(&[(0., 0.), (0., 6.8)]), Line(&[(6., 0.), (6., 6.8)]), Arc(3., 6.8, 3., 3.2, 0., 180.)],
        'V' => &[Line(&[(0., 0.), (3.4, 10.), (6.8, 0.)])],
        'W' => &[Line(&[(0., 0.), (2.3, 10.), (4.7, 2.4), (7.1, 10.), (9.4, 0.)])],
        'X' => &[Line(&[(0., 0.), (6.2, 10.)]), Line(&[(6.2, 0.), (0., 10.)])],
        'Y' => &[Line(&[(0., 0.), (3.2, 5.2), (6.4, 0.)]), Line(&[(3.2, 5.2), (3.2, 10.)])],
        'Z' => &[Line(&[(0., 0.), (6., 0.), (0., 10.), (6., 10.)])],
        '0' => &[Arc(3., 5., 3., 5., 0., 360.)],
        '1' => &[Line(&[(0., 2.2), (2.6, 0.), (2.6, 10.)])],
        '2' => &[Arc(3., 2.9, 3., 2.9, -170., 40.), Line(&[(5.3, 4.76), (0., 10.), (6., 10.)])],
        '3' => &[Arc(2.8, 2.45, 2.6, 2.45, -150., 90.), Arc(2.8, 7.4, 3., 2.6, -90., 150.)],
        '4' => &[Line(&[(4.6, 10.), (4.6, 0.), (0., 6.8), (6.4, 6.8)])],
        '5' => &[Line(&[(5.4, 0.), (0.9, 0.), (0.6, 4.6)]), Arc(2.8, 6.7, 3.1, 3.3, -140., 140.)],
        '6' => &[Arc(3., 6.9, 3., 3.1, 0., 360.), Line(&[(0.4, 5.4), (3.9, 0.)])],
        '7' => &[Line(&[(0., 0.), (6., 0.), (2.2, 10.)])],
        '8' => &[Arc(3., 2.4, 2.5, 2.4, 0., 360.), Arc(3., 7.4, 3., 2.6, 0., 360.)],
        '9' => &[Arc(3., 3.1, 3., 3.1, 0., 360.), Line(&[(5.6, 4.6), (2.1, 10.)])],
        _ => return None,
    })
}

/// The letter `c` in `ink` on nothing, [`SIDE`] square.
fn drawn(c: char, ink: [u8; 3]) -> Option<Vec<u8>> {
    /// Pixels a unit of the letter's box, and half a stroke's width.
    const UNIT: f32 = 15.2;
    const HALF: f32 = 19.;
    let mut lines: Vec<Vec<(f32, f32)>> = Vec::new();
    for s in strokes(c)? {
        lines.push(match *s {
            Stroke::Line(points) => points.to_vec(),
            Stroke::Arc(x, y, rx, ry, from, to) => {
                let steps = 48;
                (0..=steps)
                    .map(|i| {
                        let t = (from + (to - from) * i as f32 / steps as f32).to_radians();
                        (x + rx * libm::cosf(t), y + ry * libm::sinf(t))
                    })
                    .collect()
            }
        });
    }
    let xs = || lines.iter().flatten().map(|p| p.0);
    let (low, high) = (xs().fold(f32::MAX, f32::min), xs().fold(f32::MIN, f32::max));
    let middle = SIDE as f32 / 2.;
    let place = |(x, y): (f32, f32)| (middle + (x - (low + high) / 2.) * UNIT, middle + (y - 5.) * UNIT);
    let mut cover = vec![0f32; SIDE * SIDE];
    for (a, b) in lines.iter().flat_map(|l| l.windows(2)).map(|w| (place(w[0]), place(w[1]))) {
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len = (dx * dx + dy * dy).max(1e-6);
        let range = |p: f32, q: f32| (p.min(q) - HALF - 1.).max(0.) as usize..((p.max(q) + HALF + 2.) as usize).min(SIDE);
        for y in range(a.1, b.1) {
            for x in range(a.0, b.0) {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((px * dx + py * dy) / len).clamp(0., 1.);
                let (ex, ey) = (px - t * dx, py - t * dy);
                let c = (HALF + 0.5 - libm::sqrtf(ex * ex + ey * ey)).clamp(0., 1.);
                let at = &mut cover[y * SIDE + x];
                *at = at.max(c);
            }
        }
    }
    Some(cover.into_iter().flat_map(|c| [ink[0], ink[1], ink[2], (c * 255. + 0.5) as u8]).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn pixel(png: &[u8], x: usize, y: usize) -> [u8; 4] {
        let i = read_png(png).unwrap();
        assert_eq!((i.width, i.height), (SIDE, SIDE));
        i.rgba[(y * SIDE + x) * 4..][..4].try_into().unwrap()
    }

    #[test]
    fn a_flat_icon_is_opaque_and_shows_the_part_a_launcher_does() {
        let mut rgba = vec![0; SIDE * SIDE * 4];
        // Red outside what a launcher shows; inside, the left half is green and the right one see-through.
        let edge = (SIDE - VISIBLE) / 2;
        for (i, p) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i % SIDE, i / SIDE);
            let inside = (edge..SIDE - edge).contains(&x) && (edge..SIDE - edge).contains(&y);
            *p = if !inside {
                [255, 0, 0, 255]
            } else if x < SIDE / 2 {
                [0, 255, 0, 255]
            } else {
                [0; 4]
            };
        }
        let layer = sim_core::frame::encode_rgba(SIDE as u32, SIDE as u32, &rgba).unwrap();
        let icon = read_png(&flat(&Layers { foreground: layer.clone(), monochrome: layer }, 0xff00_00ff, 120).unwrap()).unwrap();
        assert_eq!((icon.width, icon.height), (120, 120));
        let at = |x: usize, y: usize| &icon.rgba[(y * 120 + x) * 4..][..4];
        assert_eq!((at(0, 0), at(119, 0), at(30, 119)), (&[0, 255, 0, 255][..], &[0, 0, 255, 255][..], &[0, 255, 0, 255][..]));
        assert!(icon.rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255));
    }

    #[test]
    fn every_letter_and_digit_is_drawn_apart_and_inside_what_a_launcher_always_shows() {
        let mut seen = std::collections::HashSet::new();
        for c in ('A'..='Z').chain('0'..='9') {
            let rgba = drawn(c, [255; 3]).unwrap();
            // The circle every launcher's shape holds: 66 dp across.
            for (i, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = ((i % SIDE) as f32 - 215.5, (i / SIDE) as f32 - 215.5);
                assert!(p[3] == 0 || x * x + y * y <= 132. * 132., "{c} reaches {x},{y}");
            }
            assert!(seen.insert(rgba), "{c} looks like another");
        }
        assert_eq!(letter("«ünews»"), Some('N'));
        assert_eq!(letter("新闻"), None);
        assert!(monogram('新', 0).unwrap().is_none());
    }

    #[test]
    fn a_letter_is_dark_on_light_and_white_on_dark() {
        // The middle of an I.
        for (background, ink) in [(0xffff_ffff, [0x26, 0x32, 0x38, 255]), (0xff10_2030, [255; 4]), (0x0000_0000, [0x26, 0x32, 0x38, 255])] {
            let layers = monogram('I', background).unwrap().unwrap();
            assert_eq!(pixel(&layers.foreground, 216, 216), ink, "{background:#x}");
            assert_eq!(pixel(&layers.monochrome, 216, 216), [255; 4]);
            assert_eq!(pixel(&layers.foreground, 5, 5)[3], 0);
        }
    }

    #[test]
    fn an_image_is_fitted_to_the_part_a_launcher_shows() {
        // Twice as wide as high, red.
        let red = Image { width: 4, height: 2, rgba: [200, 0, 0, 255].repeat(8) };
        let l = from_image(&red, Some('I')).unwrap();
        for (x, y, want) in [(72, 216, 255), (359, 216, 255), (71, 216, 0), (216, 144, 255), (216, 143, 0)] {
            assert_eq!(pixel(&l.foreground, x, y)[3], want, "{x},{y}");
        }
        assert_eq!(pixel(&l.foreground, 216, 216), [200, 0, 0, 255]);
        // It has no outline, so the themed icon is the letter; one with an outline is its own.
        assert_eq!((pixel(&l.monochrome, 216, 216)[3], pixel(&l.monochrome, 100, 216)[3]), (255, 0));
        let mut half = red.clone();
        half.rgba[3] = 0;
        let l = from_image(&half, Some('I')).unwrap();
        assert_eq!((pixel(&l.monochrome, 80, 150)[3], pixel(&l.monochrome, 300, 216)), (0, [255; 4]));
        // Shrinking averages: a checkerboard of black and white is gray.
        let board = Image { width: 1152, height: 1152, rgba: (0..1152 * 1152).flat_map(|i| [((i % 2) * 255) as u8, 0, 0, 255]).collect() };
        assert_eq!(pixel(&from_image(&board, None).unwrap().foreground, 216, 216)[0], 128);
    }

    #[test]
    fn an_icon_that_does_not_read_is_refused() {
        assert!(read_png(b"\x89PNG\r\n\x1a\nxxxx").is_err());
        assert!(from_image(&Image { width: 2, height: 2, rgba: vec![0; 4] }, None).is_err());
        assert!(check_size(MAX_SIDE + 1, 1).is_err() && check_size(5000, 5000).is_err() && check_size(0, 1).is_err());
        assert_eq!(over_white(0x8000_0000), 0xff7f_7f7f);
    }
}
