//! `resample`: linear-interpolating rate conversion over stereo `f32` frames (#2952).
//!
//! emu's sound card converts between the guest's rate and the host device's with it, and
//! `audio_transcribe` brings a capture to the 16 kHz a speech model takes (`wav::Pcm::mono_at`).
//! It lives here so a front end can convert without linking the VMM.

/// One stereo frame: left, right.
pub type Frame = [f32; 2];

/// Linear-interpolating rate converter over a stream of stereo frames.
#[derive(Clone, Debug)]
pub struct Resampler {
    /// Input frames per output frame.
    step: f64,
    /// Position between `prev` (0) and `next` (1).
    t: f64,
    prev: Frame,
    next: Frame,
}

impl Resampler {
    pub fn new(from_hz: u32, to_hz: u32) -> Resampler {
        // t = 2: the first output pulls two input frames and is exactly the first one.
        Resampler { step: f64::from(from_hz.max(1)) / f64::from(to_hz.max(1)), t: 2.0, prev: [0.0; 2], next: [0.0; 2] }
    }

    /// The next output frame, pulling input frames as needed; None (with nothing consumed past
    /// what was pulled) when `pull` runs dry.
    pub fn next(&mut self, mut pull: impl FnMut() -> Option<Frame>) -> Option<Frame> {
        while self.t >= 1.0 {
            let n = pull()?;
            self.prev = self.next;
            self.next = n;
            self.t -= 1.0;
        }
        let t = self.t as f32;
        let out = [self.prev[0] + (self.next[0] - self.prev[0]) * t, self.prev[1] + (self.next[1] - self.prev[1]) * t];
        self.t += self.step;
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resamples_linearly() {
        let ramp = |n: usize| (0..n).map(|i| [i as f32, 0.0]).collect::<Vec<_>>();
        let run = |from: u32, to: u32, input: Vec<Frame>| {
            let mut it = input.into_iter();
            let mut rs = Resampler::new(from, to);
            std::iter::from_fn(|| rs.next(|| it.next())).map(|f| f[0]).collect::<Vec<_>>()
        };
        assert_eq!(run(48_000, 48_000, ramp(4)), [0.0, 1.0, 2.0], "same rate: input, less the last frame held back");
        assert_eq!(run(24_000, 48_000, ramp(3)), [0.0, 0.5, 1.0, 1.5], "doubling interpolates");
        assert_eq!(run(48_000, 24_000, ramp(7)), [0.0, 2.0, 4.0], "halving takes every other frame");
        // 44.1 kHz to 48 kHz: 441 frames in, about 480 out, monotone.
        let out = run(44_100, 48_000, ramp(441));
        assert!((478..=481).contains(&out.len()), "{}", out.len());
        assert!(out.windows(2).all(|w| w[1] > w[0]));

        // Running dry consumes nothing: the next call resumes where it stopped.
        let mut rs = Resampler::new(1, 1);
        assert_eq!(rs.next(|| None), None);
        let mut src = vec![[1.0, 1.0], [2.0, 2.0]].into_iter();
        assert_eq!(rs.next(|| src.next()), Some([1.0, 1.0]));
    }

    #[test]
    fn a_zero_rate_is_one_hertz_not_a_division_by_zero() {
        let mut rs = Resampler::new(0, 0);
        let mut src = vec![[1.0, 2.0], [3.0, 4.0]].into_iter();
        assert_eq!(rs.next(|| src.next()), Some([1.0, 2.0]));
    }
}
