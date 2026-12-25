//! The system alert policy (#4471): what to do with a permission prompt that is in the way of an
//! action, before and after it. The pure half of `system_alert_policy` and of the `system_alerts`
//! parameter on `act`, `tap`, `swipe` and plan steps, ported from AutoMobile's `SystemAlertGate.ts`
//! and `SystemAlertDetection.ts` (`chooseSystemAlertButton`). Detecting an alert and choosing a
//! button by `accept`, `deny` or label are [`crate::system_alert`]'s; reading and pressing are the
//! caller's ([`Io`]).
//!
//! - A [`Policy`] is a [`Mode`] (`report`, `allow`, `deny`, `allow_once`) and optional [`Match`]
//!   entries that name a button for an alert whose text contains something, in any language. A
//!   match entry wins over the mode; `report` leaves what no entry answers.
//! - The mode answers only an OS permission prompt (permission, location, paste): an ANR, a crash
//!   or an app's own dialog is never answered by mode, only by a match entry, and an ANR of a
//!   system process only ever with Wait ([`crate::system_alert::pick`]).
//! - After a press [`run`] waits [`SETTLE_INTERVAL_MS`] before it reads again (a dialog still
//!   animating out would read as one that stayed).
//! - [`run`] answers at most [`MAX_ANSWERS_PER_ACTION`] alerts in a row, each only after two reads
//!   [`SETTLE_INTERVAL_MS`] apart agree on its text and where its buttons are (up to
//!   [`SETTLE_MAX_READS`] reads: a dialog still animating in takes a tap badly), and stops at an
//!   alert that is still there after being answered. Everything it saw and did comes back in the
//!   [`Report`]: an answer is never silent, and a read or press that failed is a warning, never a
//!   reason to block the action.

use serde::Serialize;
use serde_json::{Value, json};

use crate::system_alert::{Alert, Button, ButtonKind, Kind, Press, opens_next_step, pick};

/// AutoMobile's `SYSTEM_ALERT_MAX_ANSWERS_PER_ACTION`.
pub const MAX_ANSWERS_PER_ACTION: u32 = 3;
/// AutoMobile's `SYSTEM_ALERT_SETTLE_INTERVAL_MS`.
pub const SETTLE_INTERVAL_MS: u64 = 250;
/// AutoMobile's `SYSTEM_ALERT_SETTLE_MAX_READS`.
pub const SETTLE_MAX_READS: u32 = 8;
/// How many reads, [`SETTLE_INTERVAL_MS`] apart, a prompt's second page gets to come up: another
/// process shows it, about a second after "Continue" (iOS 27.2's contacts prompt, #4854).
pub const NEXT_STEP_MAX_READS: u32 = 20;

/// How alerts are answered. Off is no policy at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// Never press: say what is showing.
    Report,
    /// Press the grant button.
    Allow,
    /// Press the refuse button.
    Deny,
    /// Press a one-time grant where the alert offers one, else the grant button.
    AllowOnce,
}

impl Mode {
    pub const CHOICES: &'static str = "off|report|allow|deny|allow_once";

    /// A mode's name (`allowOnce`, AutoMobile's spelling, too); `off` is `Ok(None)`.
    pub fn parse(name: &str) -> Result<Option<Mode>, String> {
        match name.trim().to_ascii_lowercase().as_str() {
            "off" | "none" => Ok(None),
            "report" => Ok(Some(Mode::Report)),
            "allow" => Ok(Some(Mode::Allow)),
            "deny" => Ok(Some(Mode::Deny)),
            "allow_once" | "allowonce" => Ok(Some(Mode::AllowOnce)),
            other => Err(format!("a system alert mode is one of {}, not `{other}`", Mode::CHOICES)),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Report => "report",
            Mode::Allow => "allow",
            Mode::Deny => "deny",
            Mode::AllowOnce => "allow_once",
        }
    }
}

/// Answers an alert by naming a button: on alerts whose text contains `text_contains` (any alert
/// when it is `None`), press the button labeled `button`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Match {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_contains: Option<String>,
    pub button: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Policy {
    pub mode: Mode,
    #[serde(rename = "match", skip_serializing_if = "Vec::is_empty")]
    pub matches: Vec<Match>,
}

/// The most match entries a policy keeps.
pub const MAX_MATCHES: usize = 32;

impl Policy {
    /// The `match` parameter: an array of `{text_contains?, button}`.
    pub fn matches_from(value: Option<&Value>) -> Result<Vec<Match>, String> {
        let list = match value {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(Value::Array(a)) => a,
            Some(_) => return Err("`match` is a list of {text_contains?, button}".into()),
        };
        if list.len() > MAX_MATCHES {
            return Err(format!("`match` has at most {MAX_MATCHES} entries, not {}", list.len()));
        }
        list.iter()
            .enumerate()
            .map(|(i, entry)| {
                let o = entry.as_object().ok_or_else(|| format!("`match[{i}]` is an object {{text_contains?, button}}"))?;
                if let Some(k) = o.keys().find(|k| !matches!(k.as_str(), "text_contains" | "button")) {
                    return Err(format!("`match[{i}].{k}` isn't a field: use text_contains and button"));
                }
                let button = o.get("button").and_then(Value::as_str).map(str::trim).filter(|b| !b.is_empty());
                let button = button.ok_or_else(|| format!("`match[{i}].button` is the label of the button to press"))?.to_owned();
                let text_contains = match o.get("text_contains") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) if !s.trim().is_empty() => Some(s.trim().to_owned()),
                    Some(other) => return Err(format!("`match[{i}].text_contains` is a non-empty string, not {other}")),
                };
                Ok(Match { text_contains, button })
            })
            .collect()
    }
}

/// What a policy does with one alert.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// Leave it, saying so (mode `report`).
    Report,
    /// Nothing answers it: no match entry fits, and the mode doesn't answer this alert.
    Unmatched,
    Press(Button),
}

fn text_of(alert: &Alert) -> String {
    [alert.title.as_deref(), alert.message.as_deref()].into_iter().flatten().collect::<Vec<_>>().join(" ").to_lowercase()
}

/// An OS permission prompt: the only alerts a mode answers.
fn recognized(alert: &Alert) -> bool {
    matches!(alert.kind, Kind::Permission | Kind::Location | Kind::Paste)
}

/// What `policy` does with `alert`.
pub fn decide(alert: &Alert, policy: &Policy) -> Decision {
    let text = text_of(alert);
    for entry in &policy.matches {
        if entry.text_contains.as_ref().is_some_and(|t| !text.contains(&t.to_lowercase())) {
            continue;
        }
        // `pick` keeps its refusals: an ANR of a system process is answered with Wait only.
        if let Ok(button) = pick(alert, &Press::Label(entry.button.clone())) {
            return Decision::Press(button);
        }
    }
    if policy.mode == Mode::Report {
        return Decision::Report;
    }
    if !recognized(alert) {
        return Decision::Unmatched;
    }
    let first = |kind: ButtonKind| alert.buttons.iter().find(|b| b.kind == kind).cloned();
    let button = match policy.mode {
        Mode::Allow => first(ButtonKind::Allow),
        Mode::Deny => first(ButtonKind::Deny),
        Mode::AllowOnce => first(ButtonKind::AllowOnce).or_else(|| first(ButtonKind::Allow)),
        Mode::Report => None,
    };
    button.map_or(Decision::Unmatched, Decision::Press)
}

/// Reads and presses for [`run`].
pub trait Io {
    /// The alert showing now, if any.
    fn read(&mut self) -> Result<Option<Alert>, String>;
    /// Presses one of the alert's buttons; an error is a press that didn't take.
    fn press(&mut self, button: &Button) -> Result<(), String>;
    fn sleep_ms(&mut self, ms: u64);
}

/// Before or after the action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Before,
    After,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Before => "before",
            Phase::After => "after",
        }
    }
}

/// An alert the gate answered.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Answer {
    pub kind: Kind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// The button pressed.
    pub button: Option<String>,
    pub button_kind: ButtonKind,
}

/// What one run of the gate did.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Report {
    pub phase: &'static str,
    pub answered: Vec<Answer>,
    /// Alerts it left, reads and presses that failed: each a sentence.
    pub warnings: Vec<String>,
    /// Reads of the screen.
    pub reads: u32,
}

impl Report {
    /// Whether anything was pressed: the screen is not the one the action left.
    pub fn pressed(&self) -> bool {
        !self.answered.is_empty()
    }

    /// Nothing seen and nothing said: a result need not mention it.
    pub fn is_quiet(&self) -> bool {
        self.answered.is_empty() && self.warnings.is_empty()
    }

    pub fn to_json(&self) -> Value {
        json!({"answered": self.answered, "warnings": self.warnings, "reads": self.reads})
    }
}

fn label_of(button: &Button) -> String {
    button.label.clone().unwrap_or_else(|| button.key.clone())
}

fn buttons_of(alert: &Alert) -> String {
    alert.buttons.iter().map(|b| format!("\"{}\"", label_of(b))).collect::<Vec<_>>().join(", ")
}

fn describe(alert: &Alert) -> String {
    let what = format!("{:?}", alert.kind).to_lowercase();
    match alert.message.as_deref().or(alert.title.as_deref()) {
        Some(text) => format!("{what} alert \"{text}\""),
        None => format!("{what} alert with buttons {}", buttons_of(alert)),
    }
}

/// An alert's content and buttons, not where they are: what a second read must repeat.
fn alert_key(alert: &Alert) -> String {
    format!("{:?}\u{0}{:?}\u{0}{}", alert.title, alert.message, alert.buttons.iter().map(label_of).collect::<Vec<_>>().join("\u{0}"))
}

/// The alert's content and where its buttons sit: unequal across reads while it animates.
fn layout_key(alert: &Alert) -> String {
    let at: Vec<String> = alert.buttons.iter().map(|b| format!("{:?}", b.bounds)).collect();
    format!("{}\u{0}{}", alert_key(alert), at.join("\u{0}"))
}

/// Answers the alerts showing, as `policy` says, until none is, three are answered, or one stays.
pub fn run(phase: Phase, policy: &Policy, io: &mut dyn Io) -> Report {
    let mut report = Report { phase: phase.as_str(), answered: Vec::new(), warnings: Vec::new(), reads: 0 };
    let mut last: Option<(String, String)> = None;
    let mut answered = 0u32;
    loop {
        let Some(alert) = read(io, &mut report) else { return report };
        if let Some((key, label)) = &last
            && *key == alert_key(&alert)
        {
            report
                .warnings
                .push(format!("the {} is still showing after pressing \"{label}\"; it was left for you to answer", describe(&alert)));
            return report;
        }
        if answered >= MAX_ANSWERS_PER_ACTION {
            report.warnings.push(format!(
                "the {} is showing after {answered} alerts were answered {} this action; it was left for you to answer",
                describe(&alert),
                phase.as_str()
            ));
            return report;
        }
        let mut alert = alert;
        let mut decision = decide(&alert, policy);
        if matches!(decision, Decision::Press(_)) {
            // A dialog raised by the action is still animating in when first read: wait until two
            // reads agree before pressing.
            match settle(io, &mut report, alert) {
                Some(settled) => alert = settled,
                None => return report,
            }
            decision = decide(&alert, policy);
        }
        match decision {
            Decision::Report => {
                report.warnings.push(format!(
                    "the {} is showing (buttons {}); the report policy left it for you to answer",
                    describe(&alert),
                    buttons_of(&alert)
                ));
                return report;
            }
            Decision::Unmatched => {
                report.warnings.push(format!(
                    "the {} is unmatched: none of its buttons ({}) fits the {} policy, so it was left for you to answer; add a match entry naming the button to answer it",
                    describe(&alert),
                    buttons_of(&alert),
                    policy.mode.as_str()
                ));
                return report;
            }
            Decision::Press(button) => {
                if let Err(e) = io.press(&button) {
                    report.warnings.push(format!("failed to answer the {} with \"{}\": {e}", describe(&alert), label_of(&button)));
                    return report;
                }
                // The dialog takes a moment to go: a read at once would find it still on its way out
                // and call it "still showing". Wait as long as the gate waits between settle reads.
                io.sleep_ms(SETTLE_INTERVAL_MS);
                last = Some((alert_key(&alert), label_of(&button)));
                report.answered.push(Answer {
                    kind: alert.kind,
                    title: alert.title.clone(),
                    message: alert.message.clone(),
                    button: button.label.clone(),
                    button_kind: button.kind,
                });
                answered += 1;
                if opens_next_step(&button) {
                    await_next_step(io, &mut report, &alert);
                }
            }
        }
    }
}

/// Waits until something other than `first` (the page whose "Continue" was pressed) is showing; the
/// loop then answers that. A page that never comes is a warning: nothing has been granted yet.
fn await_next_step(io: &mut dyn Io, report: &mut Report, first: &Alert) {
    let first = alert_key(first);
    for _ in 0..NEXT_STEP_MAX_READS {
        let failed = report.warnings.len();
        match read(io, report) {
            Some(next) if alert_key(&next) != first => return,
            None if report.warnings.len() > failed => return,
            _ => io.sleep_ms(SETTLE_INTERVAL_MS),
        }
    }
    report.warnings.push("the prompt has a second page, which didn't come up: access isn't decided yet; read `system_alert` again".into());
}

fn read(io: &mut dyn Io, report: &mut Report) -> Option<Alert> {
    report.reads += 1;
    match io.read() {
        Ok(alert) => alert,
        Err(e) => {
            report.warnings.push(format!("could not check for a system alert {}: {e}", report.phase));
            None
        }
    }
}

/// Reads again until two reads agree on the alert and where its buttons are; `None` when it went
/// away meanwhile (or a read failed). After [`SETTLE_MAX_READS`] it answers the latest layout
/// rather than leave the prompt.
fn settle(io: &mut dyn Io, report: &mut Report, first: Alert) -> Option<Alert> {
    let mut current = first;
    for _ in 0..SETTLE_MAX_READS {
        io.sleep_ms(SETTLE_INTERVAL_MS);
        let next = read(io, report)?;
        if layout_key(&next) == layout_key(&current) {
            return Some(next);
        }
        current = next;
    }
    Some(current)
}

#[cfg(test)]
#[path = "alert_policy_tests.rs"]
mod tests;
