//! A tap under a system bar (#4464), as AutoMobile judges an app control drawn under the bars
//! (`resolveAppTapUnderSystemBar` in `prototypeTapUnderSystemBars.ts`, `tapPointPlanner.ts`).
//!
//! The visible status bar and a three-button navigation bar take every touch in their bands, so an
//! app drawn edge to edge without insets has controls a tap can't reach. A control partly under a
//! bar is tapped in its reachable part: the point moves to the middle of the rows of the control's
//! visible box that no bar covers. One wholly under the status bar, or under a three-button bar,
//! is refused, naming the bar. The thin gesture navigation bar lets touches through (the platform
//! reports that as `tappable_element`: the bar's height on three-button navigation, 0 on gesture
//! navigation), so a control in it is tapped where it is. Only bars the display's `insets` say are
//! showing count (`system_bars.visible`); a display without `insets` leaves every tap alone.
//!
//! The rule judges the whole band of a bar by the point's row, as AutoMobile does: it has no
//! opt-out, and a coordinate tap (no node, so no box to move it within) isn't judged.

use crate::Bounds;
use crate::wire::DisplayInsets;

/// A bar that takes the touch a tap sends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    Status,
    Navigation,
}

impl Bar {
    pub fn as_str(self) -> &'static str {
        match self {
            Bar::Status => "status bar",
            Bar::Navigation => "navigation bar",
        }
    }
}

/// What to do with a tap at a point on a node's visible box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Tap here: the point asked for, or one moved into the reachable part.
    Proceed((i32, i32)),
    /// No part of the box is reachable, and the bar at the point takes the touch.
    Refuse(Bar),
}

/// The decision for a tap at `point` on a node whose visible box is `visible`, on a display
/// `screen_height` pixels tall with `insets`.
pub fn resolve(insets: &DisplayInsets, screen_height: i32, visible: Bounds, point: (i32, i32)) -> Decision {
    let bars = insets.system_bars.visible;
    let top = bars.top.max(0);
    let bottom_start = screen_height - bars.bottom.max(0);
    if screen_height <= 0 || (point.1 >= top && point.1 < bottom_start) {
        return Decision::Proceed(point);
    }
    let reachable_top = visible.y.max(top);
    let reachable_bottom = (visible.y + visible.height).min(bottom_start);
    if reachable_bottom > reachable_top {
        // Floor, as AutoMobile's `Math.floor`: rows are never negative here.
        return Decision::Proceed((point.0, (reachable_top + reachable_bottom).div_euclid(2)));
    }
    if point.1 < top {
        Decision::Refuse(Bar::Status)
    } else if insets.tappable_element.bottom > 0 {
        Decision::Refuse(Bar::Navigation)
    } else {
        // The gesture bar: the touch goes through (the system's own swipes may still claim it).
        Decision::Proceed(point)
    }
}

#[cfg(test)]
#[path = "android_bars_tests.rs"]
mod tests;
