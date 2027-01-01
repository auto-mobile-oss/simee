//! A rectangle of the screen cut out of its screenshot (#4778): clipped to the screen, moved from the
//! units taps and bounds are in to the picture's pixels, and rounded outwards. AutoMobile's
//! `snapshotOf` geometry; both are upright here, so there is no turn to undo.

use sim_a11y::Bounds;

/// The widest `padding`, in the screen's units.
pub const MAX_PADDING: i32 = 1_000;

/// How far the two axes' scales may differ: more, and the picture is of another screen.
const SKEW: f64 = 0.02;

/// Where to cut.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    /// What was asked for, padding included.
    pub requested: Bounds,
    /// The part of it on the screen.
    pub shown: Bounds,
    /// That part in the picture's pixels.
    pub pixels: Bounds,
    /// The picture's pixels per screen unit.
    pub scale: (f64, f64),
}

impl Cut {
    pub fn clipped(&self) -> bool {
        self.requested != self.shown
    }
}

/// `part` of a `screen`-sized screen, `padding` wider on every side, in its `image`-sized picture.
pub fn cut(part: Bounds, padding: i32, screen: (i32, i32), image: (u32, u32)) -> Result<Cut, String> {
    let (w, h) = screen;
    if part.width <= 0 || part.height <= 0 {
        return Err(format!("`crop` is {}x{}: nothing to show", part.width, part.height));
    }
    if w <= 0 || h <= 0 || image.0 == 0 || image.1 == 0 {
        return Err("the screen's size couldn't be read".into());
    }
    let requested = Bounds {
        x: part.x.saturating_sub(padding),
        y: part.y.saturating_sub(padding),
        width: part.width.saturating_add(2 * padding),
        height: part.height.saturating_add(2 * padding),
    };
    let on_screen = |b: Bounds| {
        let (right, bottom) = (b.x.saturating_add(b.width), b.y.saturating_add(b.height));
        Bounds::from_corners(b.x.clamp(0, w), b.y.clamp(0, h), right.clamp(0, w), bottom.clamp(0, h))
    };
    let seen = on_screen(part);
    if seen.width == 0 || seen.height == 0 {
        return Err(format!("`crop` ({}, {}, {}x{}) is outside the {w}x{h} screen", part.x, part.y, part.width, part.height));
    }
    let shown = on_screen(requested);
    let scale = (f64::from(image.0) / f64::from(w), f64::from(image.1) / f64::from(h));
    if (scale.0 / scale.1 - 1.0).abs() > SKEW {
        return Err(format!(
            "the screenshot is {}x{} and the screen {w}x{h}: it turned or folded while it was read, try again",
            image.0, image.1
        ));
    }
    let low = |at: i32, by: f64| (f64::from(at) * by).floor() as i32;
    let high = |at: i32, by: f64, end: u32| ((f64::from(at) * by).ceil() as i32).min(i32::try_from(end).unwrap_or(i32::MAX));
    let pixels = Bounds::from_corners(
        low(shown.x, scale.0),
        low(shown.y, scale.1),
        high(shown.x + shown.width, scale.0, image.0),
        high(shown.y + shown.height, scale.1, image.1),
    );
    Ok(Cut { requested, shown, pixels, scale })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn b(x: i32, y: i32, width: i32, height: i32) -> Bounds {
        Bounds { x, y, width, height }
    }

    #[test]
    fn a_part_is_padded_clipped_and_moved_to_pixels() {
        let same = cut(b(10, 20, 30, 40), 0, (100, 200), (100, 200)).unwrap();
        assert_eq!((same.pixels, same.clipped(), same.scale), (b(10, 20, 30, 40), false, (1.0, 1.0)));
        // Points to a 3x picture, turned on its side.
        assert_eq!(cut(b(10, 20, 30, 40), 0, (874, 402), (2622, 1206)).unwrap().pixels, b(30, 60, 90, 120));
        let edge = cut(b(90, 0, 30, 10), 5, (100, 200), (100, 200)).unwrap();
        assert_eq!((edge.requested, edge.shown, edge.clipped()), (b(85, -5, 40, 20), b(85, 0, 15, 15), true));
        // A folded screen's picture smaller than its units: rounded outwards, never past the picture.
        let odd = cut(b(1, 1, 99, 199), 0, (100, 200), (33, 66)).unwrap();
        assert_eq!(odd.pixels, b(0, 0, 33, 66));
    }

    #[test]
    fn a_part_that_shows_nothing_is_refused() {
        for (part, why) in [(b(100, 0, 10, 10), "outside"), (b(-20, 0, 20, 10), "outside"), (b(0, 0, 0, 10), "nothing to show")] {
            let e = cut(part, 0, (100, 200), (100, 200)).unwrap_err();
            assert!(e.contains(why), "{e}");
        }
        // Padding doesn't bring one back: the element isn't on the screen.
        assert!(cut(b(105, 0, 10, 10), 20, (100, 200), (100, 200)).is_err());
        assert!(cut(b(0, 0, 10, 10), 0, (100, 200), (200, 100)).unwrap_err().contains("turned or folded"));
        assert!(cut(b(i32::MAX, 0, i32::MAX, 1), 0, (100, 200), (100, 200)).is_err());
    }
}
