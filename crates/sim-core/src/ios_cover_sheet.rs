//! iOS's cover sheet in an observe frame (#3795): the lock screen told from Notification Center,
//! both drawn by SpringBoard's `SBCoverSheetWindow`. A port of AutoMobile's cover sheet hints
//! (`notificationHints.ts`); `notification_tray` reads its rows (#2471). notifyutil's lock state (`foreground`) can't see the cover sheet.
//!
//! - The lock screen is marked by a node whose identifier is `proud-lock`. It wins: the indicator
//!   can sit beside the cover sheet window, and a locked device shows no tray.
//! - Notification Center is a `UIWindow` identified `SBCoverSheetWindow` that holds the tray's
//!   clock (`lockscreen-date-view`, what an empty tray shows) or the list (`combined-list-view`, or
//!   one of its cells: iOS 26.5 gives the list no name, and drops the clock once it is scrolled).
//!   A clock or list outside such a window is nothing.
//! - It lists notifications when a node under that window carries one of AutoMobile's class hints
//!   (`NCNotification`, `PLPlatterView`...) as its class, identifier or label.

use crate::a11y::wire::{Node, ObserveFrame};

const LOCK_INDICATOR: &str = "proud-lock";
const COVER_SHEET_WINDOW: &str = "SBCoverSheetWindow";
const COVER_SHEET_MARKERS: [&str; 3] = ["combined-list-view", "lockscreen-date-view", "ListCell"];
const NOTIFICATION_HINTS: [&str; 6] =
    ["NotificationCenter", "NCNotification", "NotificationList", "NotificationShortLookView", "NotificationLongLookView", "PLPlatterView"];

/// What an iOS frame shows of the cover sheet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoverSheet {
    LockScreen,
    NotificationCenter {
        /// A notification list is on it, not only the empty tray's clock.
        has_notifications: bool,
    },
}

fn class(n: &Node) -> &str {
    n.native.get("class").and_then(|v| v.as_str()).unwrap_or("")
}

fn identifier(n: &Node) -> &str {
    n.identifier.as_deref().unwrap_or("")
}

fn is_cover_sheet_window(n: &Node) -> bool {
    // AutoMobile's runner gives a window its private class as its identifier; simee's reader, as its class.
    class(n) == COVER_SHEET_WINDOW || class(n) == "UIWindow" && identifier(n) == COVER_SHEET_WINDOW
}

fn has_hint(n: &Node) -> bool {
    let label = n.label.as_deref().unwrap_or("");
    NOTIFICATION_HINTS.iter().any(|h| class(n).contains(h) || identifier(n).contains(h) || label.contains(h))
}

/// The cover sheet in a frame, or `None` for an Android frame and for anything else on screen.
pub fn detect(frame: &ObserveFrame) -> Option<CoverSheet> {
    if frame.platform != "ios" {
        return None;
    }
    let nodes: Vec<&Node> = frame.windows.iter().filter_map(|w| w.root.as_ref()).flat_map(Node::walk).collect();
    if nodes.iter().any(|n| identifier(n) == LOCK_INDICATOR) {
        return Some(CoverSheet::LockScreen);
    }
    nodes.iter().filter(|n| is_cover_sheet_window(n)).find_map(|sheet| {
        let below = sheet.walk();
        below
            .iter()
            .any(|n| COVER_SHEET_MARKERS.contains(&identifier(n)))
            .then(|| CoverSheet::NotificationCenter { has_notifications: below.iter().any(|n| has_hint(n)) })
    })
}

#[cfg(test)]
#[path = "ios_cover_sheet_tests.rs"]
pub(crate) mod tests;
