//! System alerts (#3345): the dialogs that take a device's touches away from the app under test,
//! found in an observe frame, and the button that answers each. The pure half of #2449: the
//! `system_alert` method, pressing and the device checks live there.
//!
//! - Android: the framework's own ids. `android:id/aerr_*` is the ANR and crash dialog
//!   (`aerr_wait`, `aerr_close`, `aerr_app_info`), `<permission controller>:id/permission_*_button`
//!   the runtime grant dialog, `android:id/button1..3` any other `AlertDialog`. The dialog's window
//!   is titled `Application Not Responding: <process>` or `Application Error: <process>` by the
//!   system itself, which no locale changes. The app chooser is told by its list's and buttons' ids
//!   (`android:id/resolver_list`, `button_once`, `button_always`, the share sheet's `chooser_*`).
//! - iOS: observe's alert windows (SpringBoard's prompts, an app's `UIAlertController`), told apart
//!   by their button labels, which `uikitcore-paste-strings.tsv` (AutoMobile's table of UIKitCore's
//!   Allow Paste labels, one row per locale) and the small tables below make localized. A label
//!   is matched whole, never by substring: an unknown label is `other`, so a deny action can't be
//!   taken for an allow.
//!
//! An ANR of a system process (System UI, the launcher, the phone), or of one the frame doesn't name, is always answered with "Wait":
//! closing it kills a process the device needs, so [`pick`] never returns its close button, for
//! `accept`, `deny` or a label.

use std::collections::HashSet;
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use sim_core::a11y::wire::{Node, ObserveFrame, Window};
use sim_core::a11y::{Bounds, Role};

/// AutoMobile's UIKitCore paste labels: `locale<TAB>allow<TAB>generic deny<TAB>runtimes`.
const PASTE_TABLE: &str = include_str!("../testdata/uikitcore-paste-strings.tsv");

/// What an alert is about.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// "`<App>` isn't responding".
    Anr,
    /// "`<App>` keeps stopping".
    Crash,
    /// A runtime permission other than location.
    Permission,
    /// iOS's "Allow Paste" prompt.
    Paste,
    /// A location permission (precise, approximate, while using).
    Location,
    /// Android's app chooser: which app opens a link or takes a share. Its buttons are the apps, then
    /// "Just once" and "Always" once one is chosen.
    Chooser,
    /// Any other dialog.
    Other,
}

/// What pressing a button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ButtonKind {
    /// Grants, or waits (an ANR's "Wait").
    Allow,
    /// Grants once ("Only this time", "Allow Once").
    AllowOnce,
    /// Refuses, or closes (an ANR's "Close app").
    Deny,
    Other,
}

/// A button of an alert, and where it is in the frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Button {
    /// The window holding it.
    pub window: i64,
    /// Its node's key in that window: what `act` takes.
    pub key: String,
    pub label: Option<String>,
    pub kind: ButtonKind,
    /// Its resource id (Android).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub bounds: Option<Bounds>,
}

/// The button [`pick`] chose.
pub type ButtonRef = Button;

/// A system alert in a frame.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Alert {
    pub kind: Kind,
    pub title: Option<String>,
    pub message: Option<String>,
    pub buttons: Vec<Button>,
    /// The window it is in; `None` when read from a window dump.
    pub window: Option<i64>,
    /// The process an ANR or crash dialog is about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<String>,
    /// Whether that process is the system's: its ANR is answered with Wait only.
    pub system_process: bool,
}

/// What a caller asks to press.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Press {
    Accept,
    Deny,
    /// A button's label.
    Label(String),
}

impl Press {
    /// `accept` and `deny` (any case), else a label.
    pub fn parse(s: &str) -> Press {
        match s.trim().to_lowercase().as_str() {
            "accept" => Press::Accept,
            "deny" => Press::Deny,
            _ => Press::Label(s.trim().to_owned()),
        }
    }
}

// ---- Detecting ----------------------------------------------------------------------------------

/// The alert on top of `frame`, if any: the first window, topmost first, that is one.
pub fn detect(frame: &ObserveFrame) -> Option<Alert> {
    frame.windows.iter().filter(|w| w.kind != "keyboard").find_map(|w| match frame.platform.as_str() {
        "ios" => detect_ios(w),
        _ => detect_android(w),
    })
}

/// An ANR dialog in a `dumpsys window` dump: its kind and process, with no buttons (a dump lists
/// none, so [`pick`] has nothing to answer with; read a frame for that).
pub fn detect_window_dump(text: &str) -> Option<Alert> {
    let process = sim_core::window::anr_dialog(text).or_else(|| sim_core::window::not_responding(text))?;
    Some(Alert {
        kind: Kind::Anr,
        title: Some(format!("{ANR_TITLE}{process}")),
        message: None,
        buttons: Vec::new(),
        window: None,
        system_process: is_system_process(&process),
        process: Some(process),
    })
}

const ANR_TITLE: &str = "Application Not Responding: ";
const CRASH_TITLE: &str = "Application Error: ";

/// Processes whose ANR must be waited out.
fn is_system_process(process: &str) -> bool {
    matches!(process, "android" | "system" | "system_server")
        || [
            "com.android.systemui",
            "com.android.phone",
            "com.android.launcher",
            "com.google.android.apps.nexuslauncher",
            "com.android.server.",
        ]
        .iter()
        .any(|p| process.starts_with(p))
}

fn id_name(id: &str) -> Option<(&str, &str)> {
    id.split_once(":id/")
}

fn text_of(n: &Node) -> Option<String> {
    let pick = |s: &Option<String>| s.as_deref().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    pick(&n.label)
        .or_else(|| n.native.get("text").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
        .or_else(|| n.native.get("desc").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
}

fn detect_android(w: &Window) -> Option<Alert> {
    let root = w.root.as_ref()?;
    let nodes = root.walk();
    let ids: Vec<(&Node, &str, &str)> =
        nodes.iter().filter_map(|n| n.identifier.as_deref().and_then(id_name).map(|(p, name)| (*n, p, name))).collect();
    let has = |name: &str| ids.iter().any(|(_, _, n)| *n == name);
    let aerr = ids.iter().any(|(_, p, n)| *p == "android" && n.starts_with("aerr_"));
    let title = w.title.as_deref();
    let titled_anr = title.is_some_and(|t| t.starts_with(ANR_TITLE));
    let titled_crash = title.is_some_and(|t| t.starts_with(CRASH_TITLE));
    let grant = ids.iter().any(|(_, p, n)| {
        (p.ends_with(".permissioncontroller") || p.ends_with(".packageinstaller")) && (*n == "grant_dialog" || n.starts_with("permission_"))
    });
    let dialog = has("alertTitle") || ids.iter().any(|(_, p, n)| *p == "android" && matches!(*n, "button1" | "button2" | "button3"));

    let kind = if titled_anr || has("aerr_wait") {
        Kind::Anr
    } else if titled_crash || aerr {
        Kind::Crash
    } else if grant {
        let location = ids.iter().any(|(_, _, n)| n.contains("location"))
            || ids
                .iter()
                .any(|(n, _, name)| *name == "permission_message" && text_of(n).is_some_and(|t| t.to_lowercase().contains("location")));
        if location { Kind::Location } else { Kind::Permission }
    } else if ids.iter().any(|(_, p, n)| chooser_id(p, n)) {
        Kind::Chooser
    } else if dialog || w.kind == "alert" {
        Kind::Other
    } else {
        return None;
    };

    let process = title.and_then(|t| t.strip_prefix(ANR_TITLE).or_else(|| t.strip_prefix(CRASH_TITLE))).map(|p| p.trim().to_owned());
    let by_id = |name: &str| ids.iter().find(|(_, _, n)| *n == name).and_then(|(n, _, _)| text_of(n));
    let title_text = by_id("alertTitle")
        .or_else(|| by_id("title").filter(|_| kind == Kind::Chooser))
        .or_else(|| by_id("permission_message"))
        .or_else(|| first_text(&nodes, 0));
    let message = by_id("message")
        .or_else(|| by_id("permission_message").filter(|m| Some(m) != title_text.as_ref()))
        .or_else(|| first_text(&nodes, 1));
    let message = message.filter(|_| kind != Kind::Chooser);
    let buttons = if kind == Kind::Chooser { chooser_buttons(w, root) } else { buttons_of(w, &nodes) };
    if buttons.is_empty() && kind == Kind::Other {
        return None;
    }
    // An observe window's title is the dialog's visible one ("System UI isn't responding"), not the
    // WindowManager's, so the process is often unknown: then the ANR is Wait-only, the safe side.
    let system_process = kind == Kind::Anr && process.as_deref().is_none_or(is_system_process);
    Some(Alert { kind, title: title_text, message, buttons, window: Some(w.id), process, system_process })
}

/// The ids only Android's app chooser has: the resolver's list and buttons (`ResolverActivity`), and the
/// share sheet's list and header. No locale changes them.
fn chooser_id(package: &str, name: &str) -> bool {
    matches!(package, "android" | "com.android.intentresolver")
        && matches!(name, "resolver_list" | "chooser_list" | "chooser_header" | "button_once" | "button_always")
}

/// The chooser's apps on screen (a row is told by its second line when it has one, as `share_sheet`
/// does), then its enabled buttons. A row whose middle is under the button bar can't be tapped, so it
/// isn't listed until the list is scrolled.
fn chooser_buttons(w: &Window, root: &Node) -> Vec<Button> {
    let named = |n: &Node, name: &str| n.identifier.as_deref().and_then(id_name).is_some_and(|(_, id)| id == name);
    let shown = |n: &&Node| n.enabled != Some(false) && n.bounds.is_none_or(|b| b.width > 0 && b.height > 0);
    let nodes = root.walk();
    let bar_top = nodes.iter().find(|n| named(n, "button_bar_container") || named(n, "button_bar")).and_then(|n| n.bounds).map(|b| b.y);
    let clear = |n: &&Node| n.bounds.zip(bar_top).is_none_or(|(b, top)| b.y + b.height / 2 < top);
    let lists = nodes.iter().filter(|n| named(n, "resolver_list") || named(n, "chooser_list"));
    let rows = lists.flat_map(|l| l.children.iter()).filter(shown).filter(clear).filter_map(|n| {
        let lines: Vec<String> = n.walk().into_iter().filter(|t| t.role == Role::Text && shown(t)).filter_map(text_of).collect();
        let label = lines.get(1).or(lines.first())?.clone();
        Some(Button {
            window: w.id,
            key: n.key.clone(),
            label: Some(label),
            kind: ButtonKind::Other,
            id: n.identifier.clone(),
            bounds: n.bounds,
        })
    });
    let bar = nodes.iter().filter(|n| named(n, "button_once") || named(n, "button_always")).copied().filter(shown).map(|n| Button {
        window: w.id,
        key: n.key.clone(),
        label: text_of(n),
        kind: if named(n, "button_once") { ButtonKind::AllowOnce } else { ButtonKind::Other },
        id: n.identifier.clone(),
        bounds: n.bounds,
    });
    rows.chain(bar).collect()
}

/// Where to tap `button`, one of the chooser's apps: its row offers no click (the list takes the touch).
pub fn chooser_row(alert: &Alert, button: &Button) -> Option<(i64, i64)> {
    let bar = button.id.as_deref().and_then(id_name).is_some_and(|(_, n)| n.starts_with("button_"));
    let b = button.bounds.filter(|_| alert.kind == Kind::Chooser && !bar)?;
    Some((i64::from(b.x) + i64::from(b.width) / 2, i64::from(b.y) + i64::from(b.height) / 2))
}

/// The button that opens the app in SpringBoard's "Open in ...?": the last of its two, in every
/// language. `None` for any other alert.
pub fn open_in_button(alert: &Alert) -> Option<&Button> {
    let asks = alert.kind == Kind::Other && alert.process.as_deref() == Some("com.apple.springboard");
    alert.buttons.last().filter(|_| asks && alert.buttons.len() == 2)
}

/// The `skip`th label of the window's text and heading nodes.
fn first_text(nodes: &[&Node], skip: usize) -> Option<String> {
    nodes.iter().filter(|n| matches!(n.role, Role::Text | Role::Heading)).filter_map(|n| text_of(n)).nth(skip)
}

fn buttons_of(w: &Window, nodes: &[&Node]) -> Vec<Button> {
    nodes
        .iter()
        .filter(|n| {
            n.role == Role::Button
                || n.identifier.as_deref().and_then(id_name).is_some_and(|(p, name)| {
                    (p == "android" && (name.starts_with("aerr_") || matches!(name, "button1" | "button2" | "button3")))
                        || name.starts_with("permission_") && name.ends_with("_button")
                })
        })
        .map(|n| {
            let label = text_of(n);
            let id = n.identifier.clone();
            let by_id = id.as_deref().and_then(id_name).and_then(|(p, name)| button_kind_by_id(p, name));
            let kind = by_id.unwrap_or_else(|| label.as_deref().map_or(ButtonKind::Other, button_kind_by_label));
            Button { window: w.id, key: n.key.clone(), label, kind, id, bounds: n.bounds }
        })
        .collect()
}

fn button_kind_by_id(package: &str, name: &str) -> Option<ButtonKind> {
    use ButtonKind::*;
    Some(match (package, name) {
        ("android", "aerr_wait" | "button1") => Allow,
        ("android", "aerr_close" | "button2") => Deny,
        ("android", "aerr_app_info" | "aerr_restart" | "button3") => Other,
        (_, "permission_allow_one_time_button") => AllowOnce,
        (_, n) if n.starts_with("permission_") && n.ends_with("_button") => {
            if n.contains("deny") || n.starts_with("permission_no_") {
                Deny
            } else if n.contains("allow") {
                Allow
            } else {
                Other
            }
        }
        _ => return None,
    })
}

/// The alert view in front of any other under `n` (a later sibling is drawn over an earlier one).
fn front_alert_view(n: &Node) -> Option<&Node> {
    if sim_core::a11y::ios_ax::is_alert_node(&n.native) { Some(n) } else { n.children.iter().rev().find_map(front_alert_view) }
}

/// The app iOS 18 and later ask the second half of the contacts question with ("Select Contacts" or
/// "Share All 6 Contacts"), after "Continue" on the prompt itself (#4854).
const CONTACTS_STEP: &str = "com.apple.ContactsUI.LimitedAccessPromptView";

/// A privacy prompt's first page's "Continue", which grants nothing: it leads to the page that does.
const NEXT_STEP: &str = "-learn-more-button";

/// Whether pressing `button` only opens the prompt's next page.
pub fn opens_next_step(button: &Button) -> bool {
    button.id.as_deref().is_some_and(|id| id.starts_with("kTCCService") && id.ends_with(NEXT_STEP))
}

/// The contacts prompt's second page: a whole screen, whose last button shares every contact in
/// every language; the one above it opens a picker. It has no refusal.
fn contacts_step(w: &Window, nodes: &[&Node]) -> Option<Alert> {
    let mut buttons = buttons_of(w, nodes);
    buttons.retain(|b| b.bounds.is_some_and(|b| b.width > 0 && b.height > 0));
    buttons.sort_by_key(|b| b.bounds.map(|b| b.y));
    if buttons.len() < 2 {
        return None;
    }
    let last = buttons.len() - 1;
    for (i, b) in buttons.iter_mut().enumerate() {
        b.kind = if i == last { ButtonKind::Allow } else { ButtonKind::Other };
    }
    let (title, message) = (first_text(nodes, 0), first_text(nodes, 1));
    Some(Alert { kind: Kind::Permission, title, message, buttons, window: Some(w.id), process: w.app.clone(), system_process: false })
}

fn detect_ios(w: &Window) -> Option<Alert> {
    let root = w.root.as_ref()?;
    if w.app.as_deref() == Some(CONTACTS_STEP) {
        return contacts_step(w, &root.walk());
    }
    // An app's own alert shares the app's window: only its view is the alert, not the page behind
    // it. SpringBoard's staged prompts have no such view, and their window holds nothing else.
    let nodes = front_alert_view(root).unwrap_or(root).walk();
    // iOS 27's staged prompts nest each button in another of the same name and place: one button.
    let mut buttons = buttons_of(w, &nodes);
    let mut seen = Vec::new();
    buttons.retain(|b| {
        let place = (b.label.clone(), b.bounds);
        let twice = b.bounds.is_some() && seen.contains(&place);
        seen.push(place);
        !twice
    });
    // A privacy prompt's buttons say which service asks and what they do, in every language.
    let service = |b: &Button| b.id.as_deref().and_then(|id| id.strip_prefix("kTCCService")).map(str::to_owned);
    let asks_service = buttons.iter().any(|b| service(b).is_some());
    for b in &mut buttons {
        match service(b) {
            Some(id) if id.ends_with("-deny-button") => b.kind = ButtonKind::Deny,
            // The first page's "Continue", which leads to the page that grants.
            Some(id) if id.ends_with(NEXT_STEP) => b.kind = ButtonKind::Allow,
            _ => {}
        }
    }
    let paste = buttons.iter().any(|b| b.label.as_deref().is_some_and(is_allow_paste_label));
    if w.kind != "alert" && !paste {
        return None;
    }
    if buttons.is_empty() {
        return None;
    }
    // Every permission prompt offers a refusal, so that is what marks an alert as one (AutoMobile's
    // rule, `SystemAlertDetection.ts`): an app's own alert with an "Allow" and no refusal isn't.
    let granting = buttons.iter().any(|b| b.kind == ButtonKind::Deny);
    let buttons = if granting { with_consent(buttons) } else { buttons };
    let title = first_text(&nodes, 0);
    let message = first_text(&nodes, 1);
    let location = buttons.iter().any(|b| {
        b.label.as_deref().is_some_and(|l| normalize(l) == "allow while using app" || LOCATION_WHILE_USING.contains(&normalize(l).as_str()))
    }) || (!asks_service && [&title, &message].into_iter().flatten().any(|m| m.to_lowercase().contains("location")));
    let kind = if paste {
        Kind::Paste
    } else if granting && location {
        Kind::Location
    } else if granting {
        Kind::Permission
    } else {
        Kind::Other
    };
    let buttons = open_in(buttons);
    // The paste prompt's other button refuses it, whatever its label says.
    let buttons = if paste {
        buttons
            .into_iter()
            .map(|mut b| {
                b.kind = if b.label.as_deref().is_some_and(is_allow_paste_label) { ButtonKind::Allow } else { ButtonKind::Deny };
                b
            })
            .collect()
    } else {
        buttons
    };
    Some(Alert { kind, title, message, buttons, window: Some(w.id), process: w.app.clone(), system_process: false })
}

/// "Open in “Maps”?", which iOS asks before a link of an app's own scheme reaches it (#4858): Open
/// lets it through and Cancel drops it. Only an alert with exactly those two buttons is that one.
fn open_in(mut buttons: Vec<Button>) -> Vec<Button> {
    let is = |b: &Button, label: &str| b.label.as_deref().is_some_and(|l| normalize(l) == label);
    if buttons.len() == 2 && buttons.iter().any(|b| is(b, "open")) && buttons.iter().any(|b| is(b, "cancel")) {
        for b in &mut buttons {
            b.kind = if is(b, "open") { ButtonKind::Allow } else { ButtonKind::Deny };
        }
    }
    buttons
}

/// A permission prompt's "OK" or "Continue" grants when no other button does; on any other alert it
/// says nothing about what it does.
fn with_consent(mut buttons: Vec<Button>) -> Vec<Button> {
    if !buttons.iter().any(|b| b.kind == ButtonKind::Allow) {
        let consents = |b: &&mut Button| b.label.as_deref().is_some_and(|l| CONSENT.contains(&normalize(l).as_str()));
        if let Some(b) = buttons.iter_mut().find(consents) {
            b.kind = ButtonKind::Allow;
        }
    }
    buttons
}

// ---- Labels --------------------------------------------------------------------------------------

/// Trimmed, lowercased, curly apostrophes straightened.
fn normalize(label: &str) -> String {
    label.trim().replace(['’', '‘'], "'").to_lowercase()
}

fn paste_rows() -> impl Iterator<Item = (&'static str, &'static str, &'static str)> {
    PASTE_TABLE.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()).filter_map(|l| {
        let mut c = l.split('\t');
        Some((c.next()?, c.next()?, c.next()?))
    })
}

/// Whether `label` is UIKitCore's Allow Paste in some locale: the whole label, not a substring.
pub fn is_allow_paste_label(label: &str) -> bool {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| paste_rows().map(|(_, allow, _)| normalize(allow)).collect()).contains(&normalize(label))
}

fn generic_deny_labels() -> &'static HashSet<String> {
    static SET: OnceLock<HashSet<String>> = OnceLock::new();
    SET.get_or_init(|| paste_rows().map(|(_, _, deny)| normalize(deny)).collect())
}

// Lowercase, one per line of meaning; the system's labels, English first.
const ALLOW: &[&str] = &[
    "allow",
    "allow while using app",
    "allow while using the app",
    "while using the app",
    "allow only while using the app",
    "allow all the time",
    "always allow",
    "allow full access",
    "allow access to all photos",
    "allow all photos",
    // de, fr, es, it, pt, nl, ja, ko, zh
    "erlauben",
    "beim verwenden der app erlauben",
    "autoriser",
    "permitir",
    "permitir al usar la app",
    "consenti",
    "permitir ao usar o app",
    "toestaan",
    "許可",
    "허용",
    "允许",
];
const ALLOW_ONCE: &[&str] = &[
    "allow once",
    "only this time",
    "ask next time or when i share",
    "einmal erlauben",
    "autoriser une fois",
    "permitir una vez",
    "consenti una volta",
    "permitir uma vez",
    "eenmalig toestaan",
    "1回のみ許可",
    "한 번 허용",
    "允许一次",
];
const CONSENT: &[&str] = &["ok", "continue"];
const DENY: &[&str] = &[
    "don't allow",
    "ask app not to track",
    "deny",
    "don't allow all photos",
    "nicht erlauben",
    "ne pas autoriser",
    "no permitir",
    "non consentire",
    "não permitir",
    "niet toestaan",
    "許可しない",
    "허용 안 함",
    "不允许",
];
const LOCATION_WHILE_USING: &[&str] = &["beim verwenden der app erlauben", "permitir al usar la app", "consenti mentre usi l'app"];

/// A button's kind from its label alone, in the languages above and the paste table's generic
/// "Don't Allow" of every iOS locale. A label that is none of them is `other`.
pub fn button_kind_by_label(label: &str) -> ButtonKind {
    let l = normalize(label);
    if ALLOW_ONCE.contains(&l.as_str()) {
        ButtonKind::AllowOnce
    } else if ALLOW.contains(&l.as_str()) {
        ButtonKind::Allow
    } else if DENY.contains(&l.as_str()) || generic_deny_labels().contains(&l) {
        ButtonKind::Deny
    } else {
        ButtonKind::Other
    }
}

/// [`pick`] on what a read found: refused when no alert is showing.
pub fn choose(alert: Option<&Alert>, press: &Press) -> Result<ButtonRef, String> {
    pick(alert.ok_or("no system alert is showing, so there is nothing to press")?, press)
}

// ---- Picking ---------------------------------------------------------------------------------------

/// The button that answers `alert` as `press` asks. `accept` is the first allow button (else the
/// first allow-once one); `deny` the first deny button; a label is matched whole, ignoring case and
/// curly apostrophes. An ANR of a system process answers every press with "Wait" and refuses a
/// label that names anything else; a crash dialog has only a close button, which both `accept` and
/// `deny` press.
pub fn pick(alert: &Alert, press: &Press) -> Result<ButtonRef, String> {
    let first = |kind: ButtonKind| alert.buttons.iter().find(|b| b.kind == kind);
    let found = match press {
        Press::Accept if alert.kind == Kind::Crash => first(ButtonKind::Deny),
        Press::Accept => first(ButtonKind::Allow).or_else(|| first(ButtonKind::AllowOnce)),
        Press::Deny if alert.kind == Kind::Anr && alert.system_process => first(ButtonKind::Allow),
        Press::Deny => first(ButtonKind::Deny),
        Press::Label(l) => {
            let want = normalize(l);
            let b = alert.buttons.iter().find(|b| b.label.as_deref().is_some_and(|x| normalize(x) == want));
            if alert.kind == Kind::Anr && alert.system_process && b.is_some_and(|b| b.kind != ButtonKind::Allow) {
                return Err(format!("`{l}` closes a system process; this alert is answered with Wait only"));
            }
            b
        }
    };
    found.cloned().ok_or_else(|| {
        let labels: Vec<&str> = alert.buttons.iter().filter_map(|b| b.label.as_deref()).collect();
        let what = match press {
            Press::Accept => "accept button".to_owned(),
            Press::Deny => "deny button".to_owned(),
            Press::Label(l) => format!("button labeled `{l}`"),
        };
        format!("the {:?} alert has no {what}; its buttons: {labels:?}", alert.kind)
    })
}

#[cfg(test)]
#[path = "system_alert_tests.rs"]
mod tests;
