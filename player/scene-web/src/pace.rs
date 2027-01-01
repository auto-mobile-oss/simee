//! When the scene draws: only when what it would draw has changed, and between two pictures not for every
//! animation frame. A canvas drawn twice as often as the video gives the system twice the pictures to take in,
//! and Chromium then skips video frames.

/// How long a drawing stands while only the hinge or a scripted camera moves, milliseconds.
pub const BETWEEN_MS: f64 = 30.0;

/// What came of asking for a drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Drawn,
    /// The canvas shows it already.
    Same,
    /// It has changed, but not for long enough: ask again in the next animation frame.
    Wait,
}

/// What is on the canvas. `T` is everything a drawing is made from; of it, `P` can't wait: the pictures, the
/// canvas's size and its color.
#[derive(Debug)]
pub struct Pace<T, P> {
    drawn: Option<(T, P, f64)>,
}

impl<T, P> Default for Pace<T, P> {
    fn default() -> Self {
        Pace { drawn: None }
    }
}

impl<T: PartialEq, P: PartialEq> Pace<T, P> {
    /// Whether to draw `look` at `now_ms` ([`Answer::Drawn`]: do it, then tell [`Pace::drew`]). `at_once` is for a
    /// scene at rest and a camera moved by hand.
    pub fn ask(&self, look: &T, pictures: &P, now_ms: f64, at_once: bool) -> Answer {
        match &self.drawn {
            Some((l, p, _)) if l == look && p == pictures => Answer::Same,
            // A clock that went back is no reason to wait.
            Some((_, p, at)) if p == pictures && !at_once && (0.0..BETWEEN_MS).contains(&(now_ms - at)) => Answer::Wait,
            _ => Answer::Drawn,
        }
    }

    pub fn drew(&mut self, look: T, pictures: P, now_ms: f64) {
        self.drawn = Some((look, pictures, now_ms));
    }

    /// The canvas shows nothing of it any more.
    pub fn forget(&mut self) {
        self.drawn = None;
    }
}

/// The size drawn at for one that was asked for, whole pixels of at most `max` a side, and its pixels to one of the
/// asked: both sides are cut by one factor, so the picture isn't stretched. None without an area.
pub fn fit(width: f64, height: f64, max: u32) -> Option<((u32, u32), f64)> {
    let (width, height) = (width.round(), height.round());
    if !(width >= 1.0 && height >= 1.0) {
        return None;
    }
    let scale = (f64::from(max) / width).min(f64::from(max) / height).min(1.0);
    let side = |v: f64| (v * scale).round().max(1.0) as u32;
    Some(((side(width), side(height)), scale))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_draws_a_change_once() {
        let mut p = Pace::default();
        assert_eq!(p.ask(&1, &'a', 0.0, false), Answer::Drawn);
        p.drew(1, 'a', 0.0);
        assert_eq!(p.ask(&1, &'a', 1000.0, true), Answer::Same);
        p.forget();
        assert_eq!(p.ask(&1, &'a', 1000.0, true), Answer::Drawn);
    }

    /// A pause is at rest, so its last pose never stays undrawn: the canvas shows the paused time, not one up to
    /// 30 ms before it.
    #[test]
    fn a_new_picture_a_hand_and_a_pause_dont_wait() {
        let mut p = Pace::default();
        p.drew(1, 'a', 100.0);
        assert_eq!(p.ask(&2, &'a', 116.0, false), Answer::Wait);
        assert_eq!(p.ask(&2, &'b', 116.0, false), Answer::Drawn);
        assert_eq!(p.ask(&2, &'a', 116.0, true), Answer::Drawn);
        assert_eq!(p.ask(&2, &'a', 130.0, false), Answer::Drawn);
        assert_eq!(p.ask(&2, &'a', 50.0, false), Answer::Drawn, "the clock went back");
    }

    /// A 60 Hz page playing 30 pictures a second with a moving hinge draws each picture once and little else.
    #[test]
    fn playing_draws_about_as_often_as_the_video() {
        let mut p = Pace::default();
        let mut drawings = 0;
        for i in 0..60u32 {
            let (now, picture) = (f64::from(i) * 16.67, i / 2);
            if p.ask(&i, &picture, now, false) == Answer::Drawn {
                p.drew(i, picture, now);
                drawings += 1;
            }
        }
        assert_eq!(drawings, 30);
    }

    #[test]
    fn a_size_past_the_largest_texture_keeps_its_shape() {
        assert_eq!(fit(900.4, 600.0, 8192), Some(((900, 600), 1.0)));
        assert_eq!(fit(16_384.0, 4096.0, 8192), Some(((8192, 2048), 0.5)));
        assert_eq!(fit(1e9, 1.0, 8192).map(|f| f.0), Some((8192, 1)));
        for (w, h) in [(0.4, 5.0), (-5.0, 5.0), (f64::NAN, 5.0)] {
            assert_eq!(fit(w, h, 8192), None);
        }
    }
}
