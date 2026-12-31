//! Where the flat screen lies in the 3D view's slot: the margins the stage leaves for the body round
//! it, by one rule for the view that lays the screen out and the pass that samples it there.

use sim_body::scene::frame::{fit, margin};

/// The band the stage keeps round the flat screen, points: the inset the desktop's slot carries (its bezel, a band
/// the pointer can press) and the one the tests fit bodies in.
pub const BAND: f32 = 24.0;

/// The flat screen inside a slot at `rect` (`[x, y, w, h]`, device pixels) with `scale` device
/// pixels per point, from the slot's payload `[inset, aspect, bleed x, bleed y]`: the largest
/// rect of the screen's aspect inside the stage's margin, centered, as the view lays it out. The
/// margin on each side is the stage's padding (`inset`, points) or the body's bleed past the
/// screen face on at 1:1 (`gpu::bleed`, a share of the screen's width or height), whichever is
/// wider ([`margin`]): so the 3D view's face-on body fits the slot at 1:1 at any size.
pub fn screen_rect(rect: [f32; 4], scale: f32, data: [f32; 4]) -> [f32; 4] {
    screen_rect_sides(rect, scale, data, data[2])
}

/// `screen_rect` with the right margin made for `right` (a share of the screen, as the payload's
/// `bleed x` is for the left): a pair's stage reaches farther on one side (#506).
pub fn screen_rect_sides(rect: [f32; 4], scale: f32, [inset, aspect, left, up]: [f32; 4], right: f32) -> [f32; 4] {
    let (pl, pr, py) = margins(rect, scale, inset, [left, right, up]);
    // Equal sides take one margin twice, as a body alone always has (to the bit).
    let across = if pl == pr { rect[2] - 2.0 * pl } else { rect[2] - pl - pr };
    fit([rect[0] + pl, rect[1] + py, across, rect[3] - 2.0 * py], aspect)
}

/// The flat screen of a pair's second device: the largest rect of its `aspect`
/// inside the stage's right margin, centered, as the view lays it out (`view::right_margin` is
/// the margin's one child). The scene samples this rect for the second body's screen, so it is the
/// view's own layout, not a second guess at it; a test holds the two together.
pub fn companion_rect(rect: [f32; 4], scale: f32, [inset, _, left, up]: [f32; 4], right: f32, aspect: f32) -> [f32; 4] {
    let (_, pr, py) = margins(rect, scale, inset, [left, right, up]);
    fit([rect[0] + rect[2] - pr, rect[1] + py, pr, rect[3] - 2.0 * py], aspect)
}

/// The stage's margin on the left, the right and down, device pixels: the padding or the share
/// [`shares`] takes of the stage, whichever is wider. A pair's right margin is the share of what
/// the left leaves ([`inner_right`]), so a left held to the padding doesn't leave the right
/// margin wider than the head unit needs.
fn margins(rect: [f32; 4], scale: f32, inset: f32, bleed: [f32; 3]) -> (f32, f32, f32) {
    let pad = inset * scale;
    let [ml, mr, my] = shares(bleed);
    let pl = pad.max(rect[2] * ml);
    let pr = if bleed[0] == bleed[1] { pad.max(rect[2] * mr) } else { pad.max((rect[2] - pl) * inner_right(bleed[1])) };
    (pl, pr, pad.max(rect[3] * my))
}

/// The share of the stage that remains once the left margin is laid that a pair's right margin
/// takes: `right / (1 + right)` (a screen filling the rest has `right` of its width at its right).
pub fn inner_right(right: f32) -> f32 {
    let right = if right.is_finite() { right.max(0.0) } else { 0.0 };
    right / (1.0 + right)
}

/// The share of the stage's width each side's margin takes, and of its height the margin down,
/// from the bleed `[left, right, up]`: a screen filling the rest has `left` of its own width of
/// room at its left and `right` at its right, so the margins are `left / (1 + left + right)` and
/// `right / (1 + left + right)`. With equal sides that is [`margin`], exactly.
pub fn shares([left, right, up]: [f32; 3]) -> [f32; 3] {
    if left == right {
        return [margin(left), margin(right), margin(up)];
    }
    let clean = |b: f32| if b.is_finite() { b.max(0.0) } else { 0.0 };
    let (left, right) = (clean(left), clean(right));
    let whole = 1.0 + left + right;
    [left / whole, right / whole, margin(up)]
}
