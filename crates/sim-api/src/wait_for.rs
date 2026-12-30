//! `wait_for` (#4768): wait until an element shows, goes, can be tapped, has the focus, shows an
//! exact text, stops changing in number, or until the screen stops changing, in one call.
//!
//! AutoMobile's `observe {waitFor, settled}` with its names in snake case. The screen is read as
//! `observe` does, every `poll_ms`, and each read is judged by itself; `quiet_ms` then asks that the
//! condition held, and nothing on screen changed, for that long. A wait that runs out isn't an
//! error: it answers `matched: false` with what the last read held (`reason`, `target`, `on_screen`).
//! A read that fails, or one without the app's elements (`ObserveFrame::unread`, #5111), says
//! nothing of what isn't there, so it can't prove that an element is gone or that the screen holds still.

use serde_json::{Map, Value, json};
use sim_core::a11y::wire::{Node, ObserveFrame};
use sim_core::selector::still::Still;
use sim_core::selector::{self as lookup, Intent, Resolved};

use crate::by_selector::{Io, SHOWN, Target, describe, has_focus, parsed, texts_on_screen};
use crate::params::{opt_u64, str_param};

/// AutoMobile's `DEFAULT_WAIT_FOR_TIMEOUT_MS`.
const TIMEOUT_MS: u64 = 5_000;
const MAX_TIMEOUT_MS: u64 = 60_000;
/// AutoMobile's poll interval.
const POLL_MS: u64 = 150;
/// How long a count or a screen has to stay the same when `quiet_ms` isn't given: two polls.
const STILL_MS: u64 = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum For {
    Appear,
    Disappear,
    Clickable,
    Focused,
    TextEquals,
    CountStable,
    Stable,
}

impl For {
    const ALL: [(&'static str, For); 7] = [
        ("appear", For::Appear),
        ("disappear", For::Disappear),
        ("clickable", For::Clickable),
        ("focused", For::Focused),
        ("text_equals", For::TextEquals),
        ("count_stable", For::CountStable),
        ("stable", For::Stable),
    ];

    /// Whether the condition is about all that is on screen, so a read short of it can't meet it.
    fn needs_all(self) -> bool {
        matches!(self, For::Disappear | For::CountStable | For::Stable)
    }

    fn name(self) -> &'static str {
        For::ALL.iter().find(|(_, f)| *f == self).map_or("", |(n, _)| n)
    }
}

/// A `wait_for` call, read; nothing touches the device.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    what: For,
    target: Option<Target>,
    /// `text_equals`'s exact text.
    text: Option<String>,
    timeout_ms: u64,
    poll_ms: u64,
    quiet_ms: u64,
}

impl Request {
    pub(crate) fn parse(p: &Value) -> Result<Request, String> {
        let name = str_param(p, "for").unwrap_or("appear");
        let what = For::ALL.iter().find(|(n, _)| *n == name).map(|(_, f)| *f).ok_or_else(|| {
            let names: Vec<&str> = For::ALL.iter().map(|(n, _)| *n).collect();
            format!("`for` is one of {}, not `{name}`", names.join(", "))
        })?;
        let target = Target::of("selector", p)?;
        let text = str_param(p, "text").map(str::to_owned);
        if what != For::TextEquals && text.is_some() {
            return Err("`text` goes with `for: text_equals`; name an element by its text in `selector`".into());
        }
        match (what, &target, &text) {
            (For::Stable, Some(_), _) => return Err("`for: stable` is about the whole screen: it takes no `selector`".into()),
            (For::TextEquals, _, None) => return Err("`for: text_equals` needs `text`, the exact text to wait for".into()),
            (For::Stable | For::Focused | For::TextEquals, None, _) => {}
            (_, None, _) => return Err(format!("`for: {name}` needs `selector`, the element to wait for")),
            _ => {}
        }
        let timeout_ms = opt_u64(p, "timeout_ms").unwrap_or(TIMEOUT_MS);
        if timeout_ms > MAX_TIMEOUT_MS {
            return Err(format!("`timeout_ms` is at most {MAX_TIMEOUT_MS}"));
        }
        let still = if matches!(what, For::CountStable | For::Stable) { STILL_MS } else { 0 };
        Ok(Request {
            what,
            target,
            text,
            timeout_ms,
            poll_ms: opt_u64(p, "poll_ms").unwrap_or(POLL_MS).clamp(20, 5_000),
            quiet_ms: opt_u64(p, "quiet_ms").unwrap_or(still),
        })
    }
}

/// What one read says.
struct Seen {
    /// The element, when the condition is about one that is there.
    at: Option<Value>,
    /// Why the condition doesn't hold.
    unmet: Option<String>,
    count: Option<usize>,
}

impl Seen {
    fn met(at: Option<Value>) -> Seen {
        Seen { at, unmet: None, count: None }
    }

    fn unmet(at: Option<Value>, why: impl Into<String>) -> Seen {
        Seen { at, unmet: Some(why.into()), count: None }
    }
}

/// Why the node can't be tapped now: disabled, taking no clicks, or covered.
fn untappable(found: &Resolved<'_>, frame: &ObserveFrame) -> Option<String> {
    let n = found.node;
    if n.enabled == Some(false) {
        return Some("it is disabled".into());
    }
    if !n.role.is_control() && !n.actions.iter().any(|a| a == "click") {
        return Some("it takes no taps".into());
    }
    found.tap_point(frame).err()
}

/// The texts an element shows itself: its text or value, and its label.
fn shown(n: &Node) -> Vec<&str> {
    let native = n.native.get("text").and_then(Value::as_str);
    [native, n.value.as_deref(), n.label.as_deref()].into_iter().flatten().collect()
}

/// The condition with no element named: the focus or text of any element on screen, or the screen itself.
fn judge_any(req: &Request, frame: &ObserveFrame) -> Seen {
    let first = |holds: &dyn Fn(&Node) -> bool| {
        lookup::nodes_on_screen(frame).into_iter().find(|n| holds(n)).map(|n| json!({"key": n.key, "label": n.label}))
    };
    let (at, why) = match (req.what, &req.text) {
        (For::Focused, _) => (first(&|n| n.focused == Some(true)), "nothing has the input focus".to_owned()),
        (For::TextEquals, Some(want)) => {
            (first(&|n| shown(n).contains(&want.as_str())), format!("nothing on screen shows exactly {want:?}"))
        }
        _ => return Seen::met(None),
    };
    if at.is_some() { Seen::met(at) } else { Seen::unmet(None, why) }
}

fn judge(req: &Request, frame: &ObserveFrame) -> Result<Seen, String> {
    let Some(target) = &req.target else { return Ok(judge_any(req, frame)) };
    let intent = if req.what == For::Clickable { Intent::Tap } else { Intent::Inspect };
    let found = match lookup::resolve(frame, &target.query, intent) {
        // An unusable selector won't be better in the next read.
        Err(e @ lookup::Error::Invalid(_)) => return Err(e.to_string()),
        found => found,
    };
    if req.what == For::CountStable {
        let count = lookup::resolve_all(frame, &target.query, Intent::Inspect).map_or(0, |all| all.len());
        return Ok(Seen { at: None, unmet: None, count: Some(count) });
    }
    let found = match found {
        Ok(found) => found,
        Err(lookup::Error::NotFound) if req.what == For::Disappear => return Ok(Seen::met(None)),
        Err(lookup::Error::NotFound) => return Ok(Seen::unmet(None, "no element matches")),
        Err(e) => return Ok(Seen::unmet(None, e.to_string())),
    };
    let (cx, cy) = found.bounds.center();
    let point = found.tap_point(frame).unwrap_or((i64::from(cx), i64::from(cy)));
    let unmet = match req.what {
        For::Disappear => Some("it is still there".to_owned()),
        For::Clickable => untappable(&found, frame),
        For::Focused => (!has_focus(frame, &found.node.key, point)).then(|| "it doesn't have the input focus".to_owned()),
        For::TextEquals => {
            let want = req.text.as_deref().unwrap_or_default();
            let texts = shown(found.matched);
            let shows = texts.first().map_or("no text".to_owned(), |t| format!("{t:?}"));
            (!texts.contains(&want)).then(|| format!("it shows {shows}, not {want:?}"))
        }
        _ => None,
    };
    Ok(Seen { at: Some(describe(&found, point)), unmet, count: None })
}

/// Reads until the condition has held for `quiet_ms`, or the time is up.
pub(crate) fn run(io: &mut dyn Io, req: &Request) -> Result<Value, String> {
    // The time counts from the end of the first read: starting the device's reader isn't the screen's delay.
    let mut start = None;
    let mut polls = 0u32;
    // Which path read the screen, as `observe` says it.
    let mut path = Map::new();
    // Since when the condition has held, and for `count_stable` with how many matches.
    let mut held: Option<(Option<usize>, u64)> = None;
    let mut still = Still::default();
    loop {
        polls += 1;
        let raw = io.observe();
        // Nothing to wait on: the device or its reader is not there. A reader that answers it couldn't read the screen is,
        // as on a device that has just booted: a later read may do.
        if let (1, Err(e)) = (polls, &raw)
            && !e.contains("the UI server refused `observe` (extract)")
        {
            return Err(e.clone());
        }
        if let Ok(f) = &raw {
            for k in ["backend_used", "fallback_reason"] {
                f.get(k).and_then(|v| path.insert(k.into(), v.clone()));
            }
        }
        let read = raw.and_then(|f| parsed(&f));
        let now = io.now_ms();
        let waited = now.saturating_sub(*start.get_or_insert(now));
        let (mut seen, frame) = match &read {
            Err(e) => (Seen::unmet(None, format!("the screen couldn't be read: {e}")), None),
            Ok(f) => match f.unread().filter(|_| req.what.needs_all() || f.windows.iter().all(|w| w.root.is_none())) {
                Some(why) => (Seen::unmet(None, why), None),
                None => (judge(req, f)?, Some(f)),
            },
        };
        held = match (&seen.unmet, frame) {
            (None, Some(frame)) => {
                let moved = still.moved(frame) && seen.count.is_none();
                Some((seen.count, held.filter(|(n, _)| !moved && *n == seen.count).map_or(now, |(_, since)| since)))
            }
            (_, frame) => {
                if let Some(frame) = frame {
                    still.moved(frame);
                }
                None
            }
        };
        if seen.count.is_none() && still.ticking() > 0 {
            path.insert("volatile_nodes".into(), json!(still.ticking()));
        }
        if held.is_some_and(|(_, since)| now.saturating_sub(since) >= req.quiet_ms) {
            return Ok(answer(req, true, (waited, polls), &seen, None, path));
        }
        if waited >= req.timeout_ms || io.canceled() {
            seen.unmet.get_or_insert_with(|| format!("it didn't stay the same for {} ms", req.quiet_ms));
            return Ok(answer(req, false, (waited, polls), &seen, frame, path));
        }
        io.sleep_ms(req.poll_ms.min(req.timeout_ms - waited));
    }
}

fn answer(
    req: &Request,
    matched: bool,
    (waited, polls): (u64, u32),
    seen: &Seen,
    missed: Option<&ObserveFrame>,
    path: Map<String, Value>,
) -> Value {
    let mut o = path;
    o.insert("for".into(), json!(req.what.name()));
    o.insert("matched".into(), json!(matched));
    o.insert("waited_ms".into(), json!(waited));
    o.insert("polls".into(), json!(polls));
    if let Some(at) = &seen.at {
        o.insert("target".into(), at.clone());
    }
    if let Some(n) = seen.count {
        o.insert("count".into(), json!(n));
    }
    if let Some(why) = &seen.unmet {
        o.insert("reason".into(), json!(why));
    }
    if let Some(frame) = missed {
        o.insert("on_screen".into(), json!(texts_on_screen(frame).into_iter().take(SHOWN).collect::<Vec<_>>()));
    }
    Value::Object(o)
}

#[cfg(test)]
#[path = "wait_for_tests.rs"]
mod tests;
