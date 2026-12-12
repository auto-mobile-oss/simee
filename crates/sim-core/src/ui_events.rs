//! Transient UI events (#3048): what a device shows or says for a moment and an observe frame
//! misses. A toast, a snackbar or another live region, and an accessibility announcement
//! ("Message sent", "Copied") can come and go between two reads, or leave nothing on screen at all.
//!
//! The device's reader reports them as they happen (Android: simee's UiAutomation server, from its
//! accessibility events; `crates/sim-android/native/SimeeUi.java`. iOS: the accessibility helper,
//! from the notifications its observer gets; `crates/sim-coresim/native/axserver.m`), and `watch`
//! answers them beside its frames (`docs/observe.md` "UI events"). This module is the pure part:
//! the reader's raw event turned into a [`UiEvent`] ([`from_android`], [`from_ios`]), the repeats
//! one appearance makes dropped ([`Dedupe`]), and `watch`'s `kinds` filter ([`parse_kinds`]).

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What a transient event was.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// A toast (Android): its text and the package that posted it.
    Toast,
    /// A Material snackbar (Android): a live region holding a `snackbar_text` view.
    Snackbar,
    /// Any other live region whose content changed: what a screen reader speaks without focus.
    LiveRegion,
    /// An accessibility announcement (`announceForAccessibility`, `UIAccessibility.post(.announcement)`).
    Announcement,
    /// A status bar notification posted (Android's notification event that isn't a toast).
    Notification,
}

impl Kind {
    /// Every kind, in the order the docs list them.
    pub const ALL: [Kind; 5] = [Kind::Toast, Kind::Snackbar, Kind::LiveRegion, Kind::Announcement, Kind::Notification];

    /// The kind's name on the wire.
    pub fn name(self) -> &'static str {
        match self {
            Kind::Toast => "toast",
            Kind::Snackbar => "snackbar",
            Kind::LiveRegion => "live_region",
            Kind::Announcement => "announcement",
            Kind::Notification => "notification",
        }
    }

    /// The kind named `name`.
    pub fn parse(name: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.name() == name)
    }
}

/// One transient event, as `watch` answers it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UiEvent {
    pub kind: Kind,
    /// What it said: its text pieces trimmed, inner whitespace collapsed, joined with a space, at
    /// most [`MAX_TEXT`] characters. `None` when it had none (a toast of a custom view).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The app it came from (Android's package, iOS's bundle id; a toast's is the app that posted
    /// it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    /// The class of the view or object that raised it (`android.widget.Toast`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<String>,
    /// When it happened on the device's clock: Android's `SystemClock.uptimeMillis()`, iOS's mach
    /// clock (a simulator's is the host's): the clock an observe frame's `device_uptime_ms` reads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_uptime_ms: Option<u64>,
    /// When the host received it (`sim_hostclock::mono_ns()`), the clock of a frame's `captured_ns`.
    pub captured_ns: u64,
}

/// The most characters an event's `text` keeps; a longer one is cut there and ends with `…`.
pub const MAX_TEXT: usize = 2000;

/// How close two equal events must be to count as one appearance ([`Dedupe`]), in ms.
pub const DEDUPE_MS: u64 = 1000;

/// The Android reader's event (`{"t": "event", ...}` from `SimeeUi.java`) as a [`UiEvent`]
/// received at `captured_ns`; `None` for one that isn't transient UI.
///
/// - `notification_state_changed`: a toast when its class is a toast's (since API 30 SystemUI
///   draws text toasts and raises the event with the posting app's package), otherwise a
///   notification (the event carries a `Notification`: `notification: true`).
/// - `announcement`: an announcement.
/// - `live_region`: a live region that appeared or whose text changed; a snackbar when one of its
///   views' resource ids ends in `snackbar_text` or its class is a snackbar's.
pub fn from_android(raw: &Value, captured_ns: u64) -> Option<UiEvent> {
    let s = |name: &str| raw.get(name).and_then(Value::as_str).map(str::trim).filter(|v| !v.is_empty()).map(str::to_owned);
    let strings = |name: &str| -> Vec<String> {
        raw.get(name).and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect()).unwrap_or_default()
    };
    let class = s("class");
    let is = |needle: &str| class.as_deref().is_some_and(|c| c.contains(needle));
    let kind = match raw.get("type").and_then(Value::as_str)? {
        "notification_state_changed" => {
            if is("Toast") || !raw.get("notification").and_then(Value::as_bool).unwrap_or(false) {
                Kind::Toast
            } else {
                Kind::Notification
            }
        }
        "announcement" => Kind::Announcement,
        "live_region" => {
            if is("Snackbar") || strings("ids").iter().any(|id| id.ends_with("snackbar_text")) {
                Kind::Snackbar
            } else {
                Kind::LiveRegion
            }
        }
        _ => return None,
    };
    let mut pieces = strings("text");
    if pieces.iter().all(|p| p.trim().is_empty())
        && let Some(d) = s("description")
    {
        pieces = vec![d];
    }
    Some(UiEvent {
        kind,
        text: join_text(&pieces),
        package: s("package"),
        class,
        device_uptime_ms: raw.get("uptime_ms").and_then(Value::as_u64),
        captured_ns,
    })
}

/// The iOS helper's event (`{"t": "event", ...}` from `axserver.m`) as a [`UiEvent`] received at
/// `captured_ns`; `None` for one that isn't transient UI.
///
/// - `announcement`: `UIAccessibility.post(notification: .announcement, argument:)` (the observer's
///   notification 1008, which comes with VoiceOver off): `text` is what was announced, `bundle` the
///   posting app's when it is on screen, `ms` the helper's mach clock in ms.
pub fn from_ios(raw: &Value, captured_ns: u64) -> Option<UiEvent> {
    let kind = match raw.get("type").and_then(Value::as_str)? {
        "announcement" => Kind::Announcement,
        _ => return None,
    };
    let text = raw.get("text").and_then(Value::as_str).map(str::to_owned);
    Some(UiEvent {
        kind,
        text: join_text(text.as_slice()),
        package: raw.get("bundle").and_then(Value::as_str).map(str::trim).filter(|b| !b.is_empty()).map(str::to_owned),
        class: None,
        device_uptime_ms: raw.get("ms").and_then(Value::as_f64).filter(|m| m.is_finite() && *m >= 0.0).map(|m| m.round() as u64),
        captured_ns,
    })
}

/// Text pieces as one line: each trimmed with its inner whitespace collapsed, empty ones left
/// out, joined with a space, cut at [`MAX_TEXT`] characters.
pub fn join_text(pieces: &[String]) -> Option<String> {
    let words: Vec<&str> = pieces.iter().flat_map(|p| p.split_whitespace()).collect();
    if words.is_empty() {
        return None;
    }
    let joined = words.join(" ");
    if joined.chars().count() <= MAX_TEXT {
        return Some(joined);
    }
    let mut cut: String = joined.chars().take(MAX_TEXT - 1).collect();
    cut.push('…');
    Some(cut)
}

/// Drops the repeats of one appearance: an event equal to one kept within [`DEDUPE_MS`] before it
/// (same kind, text and package). A live region raises one event per change of its views, so one
/// snackbar can arrive more than once; two toasts of the same text a second apart are both kept.
/// Times are the device's when both events have one, else the host's.
#[derive(Debug, Default)]
pub struct Dedupe {
    /// The events kept in the last [`DEDUPE_MS`], oldest first.
    recent: VecDeque<UiEvent>,
}

impl Dedupe {
    /// Whether `event` is new (and remembers it), or a repeat to drop.
    pub fn admit(&mut self, event: &UiEvent) -> bool {
        let window_ns = DEDUPE_MS * 1_000_000;
        while self.recent.front().is_some_and(|old| event.captured_ns.saturating_sub(old.captured_ns) > window_ns) {
            self.recent.pop_front();
        }
        let repeat = self.recent.iter().any(|old| {
            let apart_ms = match (old.device_uptime_ms, event.device_uptime_ms) {
                (Some(a), Some(b)) => a.abs_diff(b),
                _ => old.captured_ns.abs_diff(event.captured_ns) / 1_000_000,
            };
            old.kind == event.kind && old.text == event.text && old.package == event.package && apart_ms <= DEDUPE_MS
        });
        if !repeat {
            self.recent.push_back(event.clone());
        }
        !repeat
    }
}

/// `watch`'s `kinds`: the kinds of event to answer; left out (or null), all of them.
pub fn parse_kinds(value: Option<&Value>) -> Result<Vec<Kind>, String> {
    let names = || Kind::ALL.iter().map(|k| k.name()).collect::<Vec<_>>().join(", ");
    match value {
        None | Some(Value::Null) => Ok(Kind::ALL.to_vec()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_str().and_then(Kind::parse).ok_or_else(|| format!("`kinds` holds {item}: each is one of {}", names())))
            .collect(),
        Some(other) => Err(format!("`kinds` must be a list of event kinds ({}), not {other}", names())),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const MS: u64 = 1_000_000;

    fn event(kind: Kind, text: &str, uptime: u64, captured_ms: u64) -> UiEvent {
        UiEvent {
            kind,
            text: Some(text.to_owned()),
            package: Some("com.example".into()),
            class: None,
            device_uptime_ms: Some(uptime),
            captured_ns: captured_ms * MS,
        }
    }

    #[test]
    fn a_toast_since_api_30_is_systemuis_event_with_the_posting_package() {
        let raw = json!({"t": "event", "type": "notification_state_changed", "package": "com.example.app",
            "class": "android.widget.Toast", "text": ["  Saved\n to  drafts "], "uptime_ms": 81234, "notification": false});
        let e = from_android(&raw, 5 * MS).expect("a toast");
        assert_eq!(e.kind, Kind::Toast);
        assert_eq!(e.text.as_deref(), Some("Saved to drafts"));
        assert_eq!(e.package.as_deref(), Some("com.example.app"));
        assert_eq!(e.device_uptime_ms, Some(81234));
        assert_eq!(e.captured_ns, 5 * MS);
        let wire = serde_json::to_value(&e).expect("json");
        assert_eq!(wire["kind"], "toast");
        assert_eq!(wire["class"], "android.widget.Toast");
    }

    #[test]
    fn a_notification_event_carrying_a_notification_is_not_a_toast() {
        let raw = json!({"type": "notification_state_changed", "package": "com.chat", "class": "android.app.Notification",
            "text": ["New message"], "notification": true, "uptime_ms": 1});
        assert_eq!(from_android(&raw, 0).expect("event").kind, Kind::Notification);
        // A toast's class wins even if a Parcelable came along.
        let toast = json!({"type": "notification_state_changed", "class": "android.widget.Toast", "notification": true});
        assert_eq!(from_android(&toast, 0).expect("event").kind, Kind::Toast);
    }

    #[test]
    fn announcements_live_regions_and_snackbars() {
        let a = json!({"type": "announcement", "package": "com.example", "text": ["Copied"], "uptime_ms": 9});
        assert_eq!(from_android(&a, 0).map(|e| (e.kind, e.text)), Some((Kind::Announcement, Some("Copied".into()))));
        let snack = json!({"type": "live_region", "class": "android.widget.FrameLayout",
            "ids": ["com.example:id/snackbar_text", "com.example:id/snackbar_action"], "text": ["Message archived", "UNDO"]});
        assert_eq!(from_android(&snack, 0).map(|e| (e.kind, e.text)), Some((Kind::Snackbar, Some("Message archived UNDO".into()))));
        let region = json!({"type": "live_region", "text": [], "description": "3 results"});
        assert_eq!(from_android(&region, 0).map(|e| (e.kind, e.text)), Some((Kind::LiveRegion, Some("3 results".into()))));
    }

    #[test]
    fn other_events_and_textless_ones() {
        assert_eq!(from_android(&json!({"type": "view_clicked", "text": ["OK"]}), 0), None);
        assert_eq!(from_android(&json!({"text": ["OK"]}), 0), None);
        let custom = from_android(&json!({"type": "notification_state_changed", "text": ["  ", ""]}), 0).expect("a toast");
        assert_eq!((custom.kind, custom.text, custom.package), (Kind::Toast, None, None));
    }

    #[test]
    fn an_ios_announcement_carries_its_text_app_and_device_time() {
        // The helper's frame for UIAccessibility's announcement (1008), VoiceOver off.
        let raw = json!({"t": "event", "type": "announcement", "text": " Saved\n draft 3 ", "pid": 14791,
            "bundle": "dev.simee.research.announce", "ms": 29227504.6});
        let e = from_ios(&raw, 7 * MS).expect("an announcement");
        assert_eq!(e.kind, Kind::Announcement);
        assert_eq!(e.text.as_deref(), Some("Saved draft 3"));
        assert_eq!(e.package.as_deref(), Some("dev.simee.research.announce"));
        assert_eq!(e.class, None);
        assert_eq!(e.device_uptime_ms, Some(29227505), "the helper's mach clock, the frames' device_uptime_ms");
        assert_eq!(e.captured_ns, 7 * MS);
    }

    #[test]
    fn ios_events_without_parts_or_of_other_types() {
        let bare = from_ios(&json!({"type": "announcement"}), 0).expect("an announcement");
        assert_eq!((bare.text, bare.package, bare.device_uptime_ms), (None, None, None));
        let odd = from_ios(&json!({"type": "announcement", "text": 3, "bundle": "", "ms": -1.0}), 0).expect("an announcement");
        assert_eq!((odd.text, odd.package, odd.device_uptime_ms), (None, None, None));
        assert_eq!(from_ios(&json!({"type": "layout_changed", "text": "x"}), 0), None);
        assert_eq!(from_ios(&json!({"text": "x"}), 0), None);
        // Android's types are Android's.
        assert_eq!(from_ios(&json!({"type": "notification_state_changed", "text": ["x"]}), 0), None);
    }

    #[test]
    fn long_text_is_cut_on_a_character() {
        let long = "é".repeat(MAX_TEXT + 10);
        let cut = join_text(&[long]).expect("text");
        assert_eq!(cut.chars().count(), MAX_TEXT);
        assert!(cut.ends_with('…'));
        assert_eq!(join_text(&["a".repeat(MAX_TEXT)]).map(|t| t.len()), Some(MAX_TEXT));
    }

    #[test]
    fn dedupe_drops_one_appearances_repeats_only() {
        let mut d = Dedupe::default();
        assert!(d.admit(&event(Kind::Snackbar, "Archived", 1000, 10)));
        // The same snackbar's next live-region change, 40 ms on.
        assert!(!d.admit(&event(Kind::Snackbar, "Archived", 1040, 50)));
        // Another kind, text or package is another event.
        assert!(d.admit(&event(Kind::Toast, "Archived", 1041, 51)));
        assert!(d.admit(&event(Kind::Snackbar, "Undone", 1042, 52)));
        let mut other_app = event(Kind::Snackbar, "Archived", 1043, 53);
        other_app.package = Some("com.other".into());
        assert!(d.admit(&other_app));
        // The same text more than a second later is a second appearance.
        assert!(d.admit(&event(Kind::Snackbar, "Archived", 2100, 1110)));
    }

    #[test]
    fn dedupe_reads_the_device_clock_when_both_have_it() {
        let mut d = Dedupe::default();
        assert!(d.admit(&event(Kind::Toast, "Hi", 1000, 10)));
        // Received together (a burst over a slow link), but 1.5 s apart on the device: two toasts.
        assert!(d.admit(&event(Kind::Toast, "Hi", 2500, 12)));
        // No device time: the host's.
        let mut a = event(Kind::Announcement, "Done", 0, 100);
        let mut b = event(Kind::Announcement, "Done", 0, 400);
        a.device_uptime_ms = None;
        b.device_uptime_ms = None;
        assert!(d.admit(&a));
        assert!(!d.admit(&b));
    }

    #[test]
    fn kinds_default_to_all_and_refuse_unknown_names() {
        assert_eq!(parse_kinds(None), Ok(Kind::ALL.to_vec()));
        assert_eq!(parse_kinds(Some(&Value::Null)), Ok(Kind::ALL.to_vec()));
        assert_eq!(parse_kinds(Some(&json!(["toast", "announcement"]))), Ok(vec![Kind::Toast, Kind::Announcement]));
        assert_eq!(parse_kinds(Some(&json!([]))), Ok(vec![]));
        assert!(parse_kinds(Some(&json!(["popup"]))).expect_err("unknown").contains("toast, snackbar"));
        assert!(parse_kinds(Some(&json!("toast"))).is_err());
        for k in Kind::ALL {
            assert_eq!(Kind::parse(k.name()), Some(k));
            assert_eq!(serde_json::to_value(k).expect("json"), json!(k.name()));
        }
    }
}
