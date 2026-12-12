//! Bodies side by side in one scene (#155, #506): where a second body stands beside the first, and
//! the box both fill.
//!
//! A scene of several devices (an iPhone and the head unit showing its CarPlay screen, the
//! pairing #427 describes) draws every body at its real size, in millimeters, the way
//! [`fn@super::mesh`] builds it: no body is scaled to match another, so a phone beside a head unit
//! is as much smaller as the real ones are. A box is `(center, half extents)`, world mm, of a
//! body as the scene lays it (rolled to read upright).

/// A box: its center and half extents, mm.
pub type Bounds = ([f32; 3], [f32; 3]);

/// The room between a body and the one beside it, mm, measured between their boxes. An estimate.
/// A head unit's box includes its dash, which reaches 40 mm past its housing, so the housing
/// itself stands about 70 mm from the phone.
pub const GAP: f32 = 30.0;

/// Where the center of a body whose box has half extents `half` goes to stand beside `anchor`: to
/// its right, [`GAP`] away, level with it (centers on one height), and with the front of its box
/// (a head unit's knob tip) in the anchor's front plane, so one camera looking at the anchor's screen face on looks at both.
pub fn beside((center, anchor): Bounds, half: [f32; 3]) -> [f32; 3] {
    [center[0] + anchor[0] + GAP + half[0], center[1], center[2] + anchor[2] - half[2]]
}

/// The smallest box holding both.
pub fn union(a: Bounds, b: Bounds) -> Bounds {
    let lo: [f32; 3] = std::array::from_fn(|k| (a.0[k] - a.1[k]).min(b.0[k] - b.1[k]));
    let hi: [f32; 3] = std::array::from_fn(|k| (a.0[k] + a.1[k]).max(b.0[k] + b.1[k]));
    (std::array::from_fn(|k| (lo[k] + hi[k]) / 2.0), std::array::from_fn(|k| (hi[k] - lo[k]) / 2.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_body_stands_to_the_right_with_a_gap_level_and_front_flush() {
        let anchor: Bounds = ([1.0, 2.0, 3.0], [35.0, 75.0, 4.0]);
        let half = [80.0, 50.0, 10.0];
        let at = beside(anchor, half);
        // Its left edge is a gap past the anchor's right edge.
        assert_eq!(at[0] - half[0], 1.0 + 35.0 + GAP);
        // Level, and the front faces (center z + half z) in one plane.
        assert_eq!(at[1], 2.0);
        assert_eq!(at[2] + half[2], 3.0 + 4.0);
    }

    #[test]
    fn the_union_holds_both_boxes_and_nothing_more() {
        let a: Bounds = ([0.0, 0.0, 0.0], [10.0, 20.0, 2.0]);
        let b: Bounds = ([50.0, 5.0, 1.0], [8.0, 6.0, 4.0]);
        let (c, h) = union(a, b);
        assert_eq!((c[0] - h[0], c[0] + h[0]), (-10.0, 58.0));
        assert_eq!((c[1] - h[1], c[1] + h[1]), (-20.0, 20.0));
        assert_eq!((c[2] - h[2], c[2] + h[2]), (-3.0, 5.0));
        assert_eq!(union(a, a), a);
        assert_eq!(union(a, b), union(b, a));
    }
}
