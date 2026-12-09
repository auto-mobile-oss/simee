//! How a scene change's progress follows time (#2154): the curve set `scene_set` and a timeline's
//! steps name with `ease`, the desktop's motion eases by, and the software render
//! (`scene_render {at_ms}`) evaluates. One set, so the window and the API move a change the same way.

/// How a motion's progress follows time: `apply(0) == 0`, `apply(1) == 1`, monotonic between.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ease {
    Linear,
    /// Slow out of rest and into the target: a motion from a still value.
    #[default]
    InOutCubic,
    /// Fast out, slow in: a motion that interrupts another, so it moves at once instead of
    /// pausing.
    OutCubic,
    /// Slow out, fast in: a motion that leaves gently and arrives at speed.
    InCubic,
}

impl Ease {
    pub const ALL: [Ease; 4] = [Ease::Linear, Ease::InOutCubic, Ease::OutCubic, Ease::InCubic];

    pub fn name(self) -> &'static str {
        match self {
            Ease::Linear => "linear",
            Ease::InOutCubic => "in_out_cubic",
            Ease::OutCubic => "out_cubic",
            Ease::InCubic => "in_cubic",
        }
    }

    /// An ease by its name (`-` and `_` alike, any case).
    pub fn parse(s: &str) -> Option<Ease> {
        let s = s.trim().to_ascii_lowercase().replace('-', "_");
        Ease::ALL.into_iter().find(|e| e.name() == s)
    }

    /// An ease by its name, or why not, naming the ones there are.
    pub fn parse_or_explain(s: &str) -> Result<Ease, String> {
        Ease::parse(s).ok_or_else(|| {
            let names: Vec<&str> = Ease::ALL.iter().map(|e| e.name()).collect();
            format!("unknown ease `{s}`; the eases are {}", names.join(", "))
        })
    }

    /// Progress at `t`, clamped to 0..1.
    pub fn apply(self, t: f32) -> f32 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Ease::Linear => t,
            Ease::InOutCubic if t < 0.5 => 4.0 * t * t * t,
            Ease::InOutCubic => 1.0 - (-2.0 * t + 2.0).powi(3) / 2.0,
            Ease::OutCubic => 1.0 - (1.0 - t).powi(3),
            Ease::InCubic => t * t * t,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eases_start_at_zero_end_at_one_and_never_go_back() {
        for ease in Ease::ALL {
            assert_eq!(ease.apply(0.0), 0.0, "{ease:?}");
            assert_eq!(ease.apply(1.0), 1.0, "{ease:?}");
            assert_eq!(ease.apply(-1.0), 0.0, "{ease:?} clamps before the start");
            assert_eq!(ease.apply(2.0), 1.0, "{ease:?} clamps after the end");
            let mut last = 0.0;
            for i in 1..=100 {
                let v = ease.apply(i as f32 / 100.0);
                assert!(v >= last, "{ease:?} at {i}");
                last = v;
            }
        }
        // In-out is symmetric and halfway at half time; out is ahead of linear, in behind it.
        assert!((Ease::InOutCubic.apply(0.5) - 0.5).abs() < 1e-6);
        assert!((Ease::InOutCubic.apply(0.25) + Ease::InOutCubic.apply(0.75) - 1.0).abs() < 1e-6);
        assert!(Ease::OutCubic.apply(0.25) > 0.25);
        assert!(Ease::InCubic.apply(0.25) < 0.25);
        assert!((Ease::InCubic.apply(0.3) + Ease::OutCubic.apply(0.7) - 1.0).abs() < 1e-6, "in is out reversed");
    }

    #[test]
    fn eases_parse_by_name() {
        assert_eq!(Ease::parse(" In-Out-Cubic "), Some(Ease::InOutCubic));
        assert_eq!(Ease::parse("bounce"), None);
        assert!(Ease::ALL.iter().all(|e| Ease::parse(e.name()) == Some(*e)));
        let err = Ease::parse_or_explain("bounce").expect_err("unknown");
        assert!(err.contains("linear, in_out_cubic, out_cubic, in_cubic"), "{err}");
    }
}
