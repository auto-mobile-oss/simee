//! Typed errors (#4279): a stable code, a class and a retry hint for every failed call, derived
//! from the error text at the edge (the socket's response, MCP's `structuredContent`), so the
//! text stays what it was and `error_detail` rides beside it.
//!
//! The contract is the text: a source that knows its code writes `code: message` with [`coded`],
//! and [`classify`] reads it back, under what a caller wrapped it in too. A message no source
//! tagged is matched by the phrases the backends use; what nothing matches is `failed` in class
//! `internal`.

use serde_json::{Value, json};

/// What kind of failure a code is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Bad parameters or an unknown method.
    Request,
    Unsupported,
    /// A lease or policy refused the caller.
    Ownership,
    /// A ceiling or admission refused the call.
    Capacity,
    /// The device died, hung or lost its control connection.
    Device,
    /// Tooling missing, disk, KVM.
    Host,
    /// Install, launch or crash of the app under test.
    App,
    Timeout,
    Internal,
}

impl Class {
    pub const ALL: [Class; 9] = [
        Class::Request,
        Class::Unsupported,
        Class::Ownership,
        Class::Capacity,
        Class::Device,
        Class::Host,
        Class::App,
        Class::Timeout,
        Class::Internal,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Class::Request => "request",
            Class::Unsupported => "unsupported",
            Class::Ownership => "ownership",
            Class::Capacity => "capacity",
            Class::Device => "device",
            Class::Host => "host",
            Class::App => "app",
            Class::Timeout => "timeout",
            Class::Internal => "internal",
        }
    }
}

/// One row of the published table.
#[derive(Clone, Copy, Debug)]
pub struct Code {
    pub code: &'static str,
    pub class: Class,
    /// Whether the same call can succeed later without the caller changing it.
    pub retryable: bool,
    /// Whether a retry must go to the same device (false: another device, or a replacement, does).
    pub same_device: bool,
    /// What it means, for `docs/api.md`.
    pub meaning: &'static str,
}

const fn row(code: &'static str, class: Class, retryable: bool, same_device: bool, meaning: &'static str) -> Code {
    Code { code, class, retryable, same_device, meaning }
}

/// Every code, the one published table.
pub const CODES: &[Code] = &[
    row("bad_request", Class::Request, false, true, "the request line or its parameters are invalid"),
    row("unknown_method", Class::Request, false, true, "no method has that name"),
    row("device_not_found", Class::Request, false, true, "no device matches the name or UDID"),
    row("session_not_found", Class::Request, false, true, "the broker has no session of that id, open or ended"),
    row("invalid_request_id", Class::Request, false, true, "`session_open`'s request_id isn't random enough to be a credential"),
    row("request_id_conflict", Class::Request, false, true, "the request_id opened a session with other parameters"),
    row("no_baseline", Class::Request, false, true, "nothing was captured for `reset` to put the device back to"),
    row("stale", Class::Request, false, true, "the node, window or frame the call names is gone or changed; observe again"),
    row("invalid_requirement", Class::Request, false, true, "a broker requirement is invalid"),
    row("unsupported", Class::Unsupported, false, true, "this platform, form factor, OS version or backend can't do it"),
    row("unsupported_hardware", Class::Unsupported, false, true, "no device the host can run matches the requirement"),
    row("runtime_incompatible", Class::Unsupported, false, true, "the runtime can't serve the requirement"),
    row("device_owned_by_other", Class::Ownership, true, true, "another owner holds the device's lease"),
    row("device_observer_read_only", Class::Ownership, false, true, "an observer's lease allows reads only"),
    row("device_busy", Class::Ownership, true, true, "another call holds the device's turn"),
    row("session_ended", Class::Ownership, false, false, "the broker session was released: open another"),
    row("token_expired", Class::Ownership, false, true, "a session token's `ttl_s` passed, and its session may go on: ask for another"),
    row("session_cap", Class::Capacity, true, true, "the session ceiling is reached"),
    row("device_cap", Class::Capacity, true, false, "every matching device is held or the device ceiling is reached"),
    row(
        "not_ready",
        Class::Device,
        true,
        false,
        "`session_open`'s device wasn't ready before the deadline, or never answered; it was given back",
    ),
    row("host_hold", Class::Capacity, true, false, "the host is loaded and holds new devices"),
    row("host_backoff", Class::Capacity, true, false, "the host asks for a backoff before new devices"),
    row("state_unavailable", Class::Host, false, true, "no matching device can be put at the state a session's requirement names"),
    row(
        "device_undoing",
        Class::Device,
        true,
        true,
        "a canceled call's undo is shutting the device down; nobody holds it, so send the same call again",
    ),
    row("device_lost", Class::Device, true, false, "the device exited, hung or dropped off adb"),
    row(
        "control_connection_lost",
        Class::Device,
        true,
        true,
        "the device is up but its control connection (CtrlProxy, console) closed or broke; reconnect",
    ),
    row("device_not_booted", Class::Device, true, true, "the device isn't booted"),
    row("missing_runtime", Class::Host, false, true, "a runtime, SDK component or tool the call needs is missing"),
    row("tool_missing", Class::Host, false, true, "a host tool (adb, simctl, ffmpeg) isn't installed"),
    row("host_resource", Class::Host, true, true, "the host is out of disk, memory or ports, or has no hypervisor"),
    row(
        "volume_missing",
        Class::Host,
        true,
        true,
        "the drive a directory option or a device is on isn't mounted; nothing was written there",
    ),
    row("app_not_installed", Class::App, false, true, "the app isn't installed on the device"),
    row("app_unavailable", Class::App, false, true, "an app `session_open` asks for isn't on the device and couldn't be installed"),
    row("app_install_failed", Class::App, false, true, "installing the app failed"),
    row("app_launch_failed", Class::App, true, true, "launching the app failed"),
    row("app_crashed", Class::App, false, true, "the app under test crashed"),
    row("timeout", Class::Timeout, true, true, "the call's wait ran out"),
    row("failed", Class::Internal, false, true, "an error no rule names"),
];

/// `retry_after_ms` of a `device_undoing` refusal. An estimate: the undo can't tell when its shutdown will
/// be over, which is mostly a matter of seconds. All it has is the time after which it is given up
/// (minutes), and a client told that would wait long after the device is free. This is the pace a waiting
/// `session_open` looks for a free device at; one that asks too early is told the same again.
pub const UNDO_RETRY_AFTER_MS: u64 = 2_000;

/// A failed call's detail.
#[derive(Clone, Debug, PartialEq)]
pub struct ErrorDetail {
    pub code: &'static str,
    pub class: Class,
    pub retryable: bool,
    pub retry_after_ms: Option<u64>,
    pub same_device: bool,
}

impl ErrorDetail {
    /// `error_detail` as JSON: `device` is the call's device parameter when it had one.
    pub fn to_json(&self, device: Option<&str>) -> Value {
        let mut v = json!({"code": self.code, "class": self.class.as_str(), "retryable": self.retryable,
            "retry_after_ms": self.retry_after_ms, "same_device": self.same_device});
        if let Some(d) = device {
            v["device"] = json!(d);
        }
        v
    }
}

/// The table's row for `code`.
pub fn lookup(code: &str) -> Option<&'static Code> {
    CODES.iter().find(|c| c.code == code)
}

/// `message` as a source that knows its code writes it, `code: message`; one that starts with a code
/// already keeps that one, which is nearer the cause.
pub fn coded(code: &str, message: impl std::fmt::Display) -> String {
    debug_assert!(lookup(code).is_some(), "`{code}` isn't in error_detail::CODES");
    let message = message.to_string();
    if prefix(&message).is_some() { message } else { format!("{code}: {message}") }
}

/// The code `message` starts with, and the text after it.
pub fn prefix(message: &str) -> Option<(&'static Code, &str)> {
    let (head, rest) = message.split_once(": ")?;
    lookup(head).map(|c| (c, rest))
}

/// A failed install or launch as `code` (`app_install_failed`, `app_launch_failed`), unless the
/// platform's text says the step never got that far: the device or its connection went away, the
/// app isn't there, or the time ran out.
pub fn app_failure(code: &str, message: impl std::fmt::Display) -> String {
    let message = message.to_string();
    let seen = classify(&message);
    let nearer = matches!(seen.class, Class::Device | Class::Timeout) || seen.code == "app_not_installed";
    coded(if nearer { seen.code } else { code }, message)
}

/// `error`, of a `method` that ran on `device` and found it up, when the device is now gone. What
/// the request or its caller got wrong stays what it was, and so does the refusal of a device that an undo
/// shuts down: it goes away because of that, and the same call works once it has.
pub fn lost(device: &str, method: &str, error: String) -> String {
    let seen = classify(&error);
    if seen.code == "device_undoing"
        || seen.code == "device_lost" && prefix(&error).is_some()
        || matches!(seen.class, Class::Request | Class::Unsupported | Class::Ownership | Class::Capacity)
    {
        return error;
    }
    format!("device_lost: {device} exited during {method}: {error}")
}

/// The codes `observe`, `watch` and `act` start their errors with (docs/observe.md "Errors") that
/// aren't the table's own. `ambiguous` (the action may have run) must not be sent again, so it is
/// never the retryable code its text would match.
const ALIASES: &[(&str, &str)] = &[
    ("not_booted", "device_not_booted"),
    ("busy", "device_busy"),
    ("not_built", "tool_missing"),
    ("ambiguous", "failed"),
    ("not_connected", "control_connection_lost"),
];

/// The code a source wrote at the start of `message`.
fn tagged(message: &str) -> Option<&'static Code> {
    let (head, _) = message.split_once(": ")?;
    lookup(head).or_else(|| ALIASES.iter().find(|(a, _)| *a == head).and_then(|(_, c)| lookup(c)))
}

/// The first code a source wrote that a caller put its own words before (`native failed:
/// app_install_failed: ...`). Only a code of two words or more: `timeout` or `failed` there is prose.
fn wrapped(message: &str) -> Option<&'static Code> {
    let (heads, _) = message.rsplit_once(": ")?;
    heads.split(": ").filter(|head| head.contains('_')).find_map(lookup)
}

/// How a message (lowercased) that refuses the request itself reads, checked before [`PHRASES`]: such
/// a message quotes parameter names and what the caller wrote, which can hold any phrase
/// (`timeout_s` in the list of the parameters a method takes, #4845).
fn request_mistake(lower: &str) -> bool {
    let missing = lower.starts_with("missing ") && (lower.contains(" parameter `") || lower.starts_with("missing parameter"));
    let unknown = lower.starts_with("unknown ") && lower.contains('`') && !lower.starts_with("unknown method");
    missing
        || unknown
        || lower.contains(" has no parameter ")
        || lower.contains("missing field `")
        || lower.starts_with("nothing is held as ")
        || (lower.starts_with('`') && ["` must be ", "` needs `", "` has no string `"].iter().any(|p| lower.contains(p)))
        || lower.starts_with("give ")
        || lower.contains(": give an absolute path")
        || lower.starts_with("no device type `")
        || lower.contains("` matches several devices")
}

/// Whether a message (lowercased) says an app is not on the device, not that a host tool is missing:
/// a bundle id or package (two dots or more, or one in backquotes) is what isn't installed.
fn app_missing(lower: &str) -> bool {
    let Some(at) = ["isn't installed", "is not installed"].iter().filter_map(|p| lower.find(p)).min() else { return false };
    let name = lower[..at].trim_end().rsplit(char::is_whitespace).next().unwrap_or_default();
    let bare = name.trim_matches('`');
    let id = !bare.is_empty() && bare.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    id && bare.contains('.') && (bare.matches('.').count() >= 2 || name.starts_with('`'))
}

/// Phrases (lowercased) and the code they name, first match wins.
const PHRASES: &[(&str, &str)] = &[
    ("the host didn't admit the boot", "host_hold"),
    ("unknown method", "unknown_method"),
    ("no device matches", "device_not_found"),
    ("` a simulator of ", "device_not_found"),
    ("bad request", "bad_request"),
    ("name the element to focus", "bad_request"),
    ("runs only a reviewed plan", "bad_request"),
    ("no host audio device has the uid", "bad_request"),
    ("no recording is running and no ring", "bad_request"),
    ("nothing to make a baseline of", "bad_request"),
    ("isn't available on", "unsupported"),
    ("not yet available on ios", "unsupported"),
    ("need a macos host", "unsupported"),
    ("is leased by", "device_owned_by_other"),
    ("exited during", "device_lost"),
    ("ctrlproxy connection", "control_connection_lost"),
    ("ctrlproxy closed the connection", "control_connection_lost"),
    ("console closed the session", "control_connection_lost"),
    ("connection lost", "control_connection_lost"),
    ("connection dropped", "control_connection_lost"),
    ("ui server closed the connection", "control_connection_lost"),
    ("no devices/emulators found", "device_lost"),
    ("device offline", "device_lost"),
    ("device not found", "device_lost"),
    ("device '", "device_lost"),
    ("is not booted", "device_not_booted"),
    ("not booted", "device_not_booted"),
    ("isn't booted", "device_not_booted"),
    ("isn't running; boot", "device_not_booted"),
    ("in current state: shutdown", "device_not_booted"),
    ("not supported", "unsupported"),
    ("unsupported", "unsupported"),
    ("isn't supported", "unsupported"),
    ("no touch screen", "unsupported"),
    ("button doesn't exist on", "unsupported"),
    ("install failed", "app_install_failed"),
    ("failed to install", "app_install_failed"),
    ("install_failed", "app_install_failed"),
    ("failed to launch", "app_launch_failed"),
    ("launch failed", "app_launch_failed"),
    ("crashed", "app_crashed"),
    ("timed out", "timeout"),
    ("timeout", "timeout"),
    ("didn't return within", "timeout"),
    ("no reply to ", "timeout"),
    ("admission hold", "host_hold"),
    ("admission backoff", "host_backoff"),
    ("no space left", "host_resource"),
    ("command not found", "tool_missing"),
    ("not installed", "tool_missing"),
    ("isn't installed", "tool_missing"),
    ("missing ", "missing_runtime"),
    ("requires ", "bad_request"),
    ("must be", "bad_request"),
    ("invalid", "bad_request"),
    ("is required", "bad_request"),
    ("missing parameter", "bad_request"),
];

/// The detail of a failed call from its error text.
pub fn classify(message: &str) -> ErrorDetail {
    let code = tagged(message)
        .or_else(|| {
            let lower = message.to_ascii_lowercase();
            if request_mistake(&lower) {
                return lookup("bad_request");
            }
            if let Some(code) = wrapped(message) {
                return Some(code);
            }
            if app_missing(&lower) {
                return lookup("app_not_installed");
            }
            PHRASES.iter().find(|(p, _)| lower.contains(p)).and_then(|(_, c)| lookup(c))
        })
        .unwrap_or_else(|| lookup("failed").expect("the table has `failed`"));
    ErrorDetail {
        code: code.code,
        class: code.class,
        retryable: code.retryable,
        retry_after_ms: if code.code == "device_undoing" { Some(UNDO_RETRY_AFTER_MS) } else { retry_after_ms(message) },
        same_device: code.same_device,
    }
}

/// `retry_after_ms 30000` as the broker's refusal text writes it.
fn retry_after_ms(message: &str) -> Option<u64> {
    let rest = &message[message.find("retry_after_ms ")? + "retry_after_ms ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The table as `help {errors: true}` answers it.
pub fn table_json() -> Value {
    Value::Array(
        CODES
            .iter()
            .map(|c| json!({"code": c.code, "class": c.class.as_str(), "retryable": c.retryable, "same_device": c.same_device, "meaning": c.meaning}))
            .collect(),
    )
}

/// `docs/api.md`'s table of the codes.
pub fn table_markdown() -> String {
    let mut out = String::from("| Code | Class | Retryable | Same device | Meaning |\n| --- | --- | --- | --- | --- |\n");
    for c in CODES {
        out.push_str(&format!("| `{}` | {} | {} | {} | {} |\n", c.code, c.class.as_str(), yes(c.retryable), yes(c.same_device), c.meaning));
    }
    out
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_unique_snake_case_and_cover_every_class() {
        let mut seen = std::collections::HashSet::new();
        for c in CODES {
            assert!(seen.insert(c.code), "{} twice", c.code);
            assert!(c.code.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'), "{}", c.code);
        }
        for class in Class::ALL {
            assert!(CODES.iter().any(|c| c.class == class), "no code in {}", class.as_str());
        }
    }

    #[test]
    fn the_docs_list_every_code_as_the_table_has_it() {
        let docs = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/api.md")).expect("docs/api.md");
        for line in table_markdown().lines() {
            assert!(docs.contains(line), "docs/api.md lacks `{line}`; regenerate the table from error_detail::table_markdown()");
        }
    }

    #[test]
    fn a_code_prefix_names_the_code() {
        let d = classify("device_owned_by_other: emulator-5554 is leased by `alice`");
        assert_eq!((d.code, d.class, d.retryable), ("device_owned_by_other", Class::Ownership, true));
    }

    #[test]
    fn the_brokers_retry_hint_is_read_back() {
        let d = classify("device_cap: every matching device is held (retryable, retry_after_ms 30000)");
        assert_eq!((d.code, d.class, d.retry_after_ms), ("device_cap", Class::Capacity, Some(30000)));
        assert!(!d.same_device);
        assert_eq!(classify("session_cap: x").retry_after_ms, None);
    }

    /// The undo of a canceled call has the device (#6214): no lease's refusal, and no lost device.
    #[test]
    fn a_device_being_undone_says_when_to_ask_again() {
        let refused = crate::device_lease::Refusal::Undoing { by: "simee-undo-7".into() }.message("emulator-5554");
        let detail = json!({"code": "device_undoing", "class": "device", "retryable": true, "retry_after_ms": 2000,
            "same_device": true, "device": "emulator-5554"});
        assert_eq!(classify(&refused).to_json(Some("emulator-5554")), detail);
        // Its device goes away meanwhile: that is the undo's doing.
        assert_eq!(lost("emulator-5554", "boot", refused.clone()), refused);
        // Under what a caller put before it too.
        let wrapped = format!("boot: {refused}");
        assert_eq!(classify(&wrapped).to_json(Some("emulator-5554")), detail);
        assert_eq!(lost("emulator-5554", "plan_run", wrapped.clone()), wrapped);
        assert!(app_failure("app_launch_failed", wrapped).starts_with("device_undoing: "));
        let owned = crate::device_lease::Refusal::Owned { holder: "alice".into(), expires_in_ms: 9_000, taken_ms: None }.message("d");
        assert_eq!((classify(&owned).code, classify(&owned).retry_after_ms), ("device_owned_by_other", None));
    }

    #[test]
    fn phrases_classify_untagged_text() {
        for (text, code) in [
            ("unknown method `nope`; call `help`", "unknown_method"),
            ("no device matches `nope`", "device_not_found"),
            ("device_lost: emulator-5554 exited during tap", "device_lost"),
            ("CtrlProxy connection failed", "control_connection_lost"),
            ("CtrlProxy connection: Connection refused", "control_connection_lost"),
            ("CtrlProxy closed the connection: eof", "control_connection_lost"),
            ("console closed the session", "control_connection_lost"),
            ("error: device offline", "device_lost"),
            ("adb: device 'emulator-5554' not found", "device_lost"),
            ("adb: failed to launch com.example/.Main", "app_launch_failed"),
            ("adb: install failed: INSTALL_FAILED_OLDER_SDK", "app_install_failed"),
            ("wait_idle timed out after 5000 ms", "timeout"),
            ("not supported on iOS", "unsupported"),
            ("`tap` isn't supported on Apple TV, which has no touch screen: use `button`", "unsupported"),
            ("tv has no touch screen (hw.screen=no-touch); use button up|down|left|right|select", "unsupported"),
            ("the back button doesn't exist on an Apple phone", "unsupported"),
            ("`tap` needs `x`, `y` in pixels, or `selector`, the element to tap", "bad_request"),
            ("give `link` (an id `links` lists) or `device`", "bad_request"),
            ("a.png: give an absolute path", "bad_request"),
            ("`ops[0]` has no string `key`", "bad_request"),
            ("`getprop` isn't available on iOS devices (it works on Android)", "unsupported"),
            ("cannot create an iOS device: iOS simulator devices need a macOS host with Xcode", "unsupported"),
            ("/d/nope/data doesn't exist: is `nope` a simulator of the default device set?", "device_not_found"),
            ("not_connected: `com.example` has no connection to the SDK channel", "control_connection_lost"),
        ] {
            assert_eq!(classify(text).code, code, "{text}");
        }
    }

    /// The messages of #4845, as the methods write them.
    #[test]
    fn a_mistake_in_the_request_is_never_a_timeout_or_a_missing_runtime() {
        for (text, code) in [
            ("`exec` has no parameter `argv` (did you mean `args`?); it takes args, device, timeout_s. Nothing was done.", "bad_request"),
            ("nothing is held as `nope`: it was released, or timed out", "bad_request"),
            ("missing string parameter `from`", "bad_request"),
            ("missing number parameter `y`", "bad_request"),
            ("shapes: missing field `type`", "bad_request"),
            ("unknown preset `timeout`", "bad_request"),
            ("unknown export format `x` (known: json)", "bad_request"),
            ("`timeout_ms` must be a whole number, not \"banana\"", "bad_request"),
            ("`com.nope` isn't installed on this device: `apps` lists the bundle ids that are", "app_not_installed"),
            ("com.example.gone isn't installed", "app_not_installed"),
            ("`com.nope` is not installed on this device: no bundle container and no system app with that ID", "app_not_installed"),
            ("ffmpeg isn't installed (none on PATH)", "tool_missing"),
            ("xcodes isn't installed (brew install xcodes)", "tool_missing"),
            ("admission hold: ceiling: 1 devices run and the farm's ceiling is 1", "host_hold"),
            ("admission backoff: memory", "host_backoff"),
            ("admission: the host didn't admit the boot within 60 s (hold: load timeout); nothing was booted", "host_hold"),
            ("stale: the window is gone; observe again", "stale"),
            ("missing system image system-images;android-36;google_apis;arm64-v8a", "missing_runtime"),
        ] {
            assert_eq!(classify(text).code, code, "{text}");
        }
        assert!(classify("admission hold: memory").retryable);
        assert!(!classify("`exec` has no parameter `argv`; it takes timeout_s. Nothing was done.").retryable);
    }

    /// Every code the broker refuses with is a row, as retryable as the broker says it is.
    #[test]
    fn the_brokers_codes_are_the_tables() {
        use crate::broker::admission::Code as Broker;
        for code in Broker::ALL {
            let row = lookup(code.as_str()).unwrap_or_else(|| panic!("`{}` isn't in CODES", code.as_str()));
            assert_eq!(row.retryable, code.retryable(), "{}", row.code);
            assert_eq!(classify(&format!("{}: timeout_s 30 isn't installed", code.as_str())).code, code.as_str());
        }
    }

    #[test]
    fn a_source_names_its_code_once_and_a_wrapped_one_is_read() {
        assert_eq!(coded("device_cap", "full"), "device_cap: full");
        assert_eq!(coded("app_launch_failed", "device_lost: gone"), "device_lost: gone");
        for (text, code) in [
            ("native failed: app_install_failed: pm failed: odd; then stock failed: app_install_failed: odd", "app_install_failed"),
            ("the lease: device_owned_by_other: d is leased by `a`", "device_owned_by_other"),
            ("missing parameter `x`: device_lost: x", "bad_request"),
            ("a build step: failed: something odd", "failed"),
            ("not_booted: Pixel isn't running; boot it first", "device_not_booted"),
            ("busy: another process reads it", "device_busy"),
            ("not_built: the UI server's dex can't be built: javac isn't there", "tool_missing"),
            ("extract: the UI server closed the connection (is it running? `ui_start` starts it)", "control_connection_lost"),
            ("ambiguous: the action may or may not have run: the UI server closed the connection", "failed"),
            ("`Phone` matches several devices; use a UDID: A; B", "bad_request"),
        ] {
            assert_eq!(classify(text).code, code, "{text}");
        }
        assert!(!classify("ambiguous: the UI server closed the connection").retryable);
    }

    #[test]
    fn an_app_step_keeps_a_nearer_cause() {
        for (text, code) in [
            ("pm failed: Failure [INSTALL_FAILED_INVALID_APK: unsupported]", "app_install_failed"),
            ("adb failed: error: device offline", "device_lost"),
            ("`pm install` timed out after 60s; stopped it", "timeout"),
            ("`com.nope` isn't installed on this device", "app_not_installed"),
        ] {
            let said = app_failure("app_install_failed", text);
            assert_eq!(said, format!("{code}: {text}"));
            assert_eq!(classify(&said).code, code);
        }
    }

    #[test]
    fn a_device_that_went_away_is_lost_unless_the_request_was_wrong() {
        let gone = lost("emulator-5554", "tap", "console 5554: refused".into());
        assert_eq!(gone, "device_lost: emulator-5554 exited during tap: console 5554: refused");
        assert_eq!(lost("emulator-5554", "tap", gone.clone()), gone);
        assert!(lost("d", "launch", "app_launch_failed: x".into()).starts_with("device_lost: d exited during launch: "));
        assert_eq!(lost("d", "tap", "missing number parameter `y`".into()), "missing number parameter `y`");
    }

    #[test]
    fn the_rest_is_failed_in_internal() {
        let d = classify("something odd");
        assert_eq!((d.code, d.class), ("failed", Class::Internal));
        assert!(lookup(d.code).is_some());
    }

    #[test]
    fn json_has_the_published_fields() {
        let v = classify("device_lost: x").to_json(Some("emulator-5554"));
        assert_eq!(
            v,
            json!({"code": "device_lost", "class": "device", "retryable": true, "retry_after_ms": null, "same_device": false, "device": "emulator-5554"})
        );
        assert!(classify("x").to_json(None).get("device").is_none());
    }
}
