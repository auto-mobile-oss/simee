//! Typed errors (#4279): a stable code, a class and a retry hint for every failed call, derived
//! from the error text at the edge (the socket's response, MCP's `structuredContent`), so the
//! text stays what it was and `error_detail` rides beside it.
//!
//! A message that starts with a code from [`CODES`] (`device_owned_by_other: ...`, the broker's
//! `device_cap: ...`) has that code. Any other message is matched by the phrases the backends
//! use; what nothing matches is `failed` in class `internal`.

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
    row("invalid_requirement", Class::Request, false, true, "a broker requirement is invalid"),
    row("unsupported", Class::Unsupported, false, true, "this platform, form factor, OS version or backend can't do it"),
    row("unsupported_hardware", Class::Unsupported, false, true, "no device the host can run matches the requirement"),
    row("runtime_incompatible", Class::Unsupported, false, true, "the runtime can't serve the requirement"),
    row("device_owned_by_other", Class::Ownership, true, true, "another owner holds the device's lease"),
    row("device_observer_read_only", Class::Ownership, false, true, "an observer's lease allows reads only"),
    row("device_busy", Class::Ownership, true, true, "another call holds the device's turn"),
    row("session_cap", Class::Capacity, true, true, "the session ceiling is reached"),
    row("device_cap", Class::Capacity, true, false, "every matching device is held or the device ceiling is reached"),
    row("host_hold", Class::Capacity, true, false, "the host is loaded and holds new devices"),
    row("host_backoff", Class::Capacity, true, false, "the host asks for a backoff before new devices"),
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
    row("app_install_failed", Class::App, false, true, "installing the app failed"),
    row("app_launch_failed", Class::App, true, true, "launching the app failed"),
    row("app_crashed", Class::App, false, true, "the app under test crashed"),
    row("timeout", Class::Timeout, true, true, "the call's wait ran out"),
    row("failed", Class::Internal, false, true, "an error no rule names"),
];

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

/// Phrases (lowercased) and the code they name, first match wins.
const PHRASES: &[(&str, &str)] = &[
    ("unknown method", "unknown_method"),
    ("no device matches", "device_not_found"),
    ("bad request", "bad_request"),
    ("is leased by", "device_owned_by_other"),
    ("exited during", "device_lost"),
    ("ctrlproxy connection", "control_connection_lost"),
    ("ctrlproxy closed the connection", "control_connection_lost"),
    ("console closed the session", "control_connection_lost"),
    ("connection lost", "control_connection_lost"),
    ("device offline", "device_lost"),
    ("device not found", "device_lost"),
    ("device '", "device_lost"),
    ("is not booted", "device_not_booted"),
    ("not booted", "device_not_booted"),
    ("not supported", "unsupported"),
    ("unsupported", "unsupported"),
    ("install failed", "app_install_failed"),
    ("failed to install", "app_install_failed"),
    ("install_failed", "app_install_failed"),
    ("failed to launch", "app_launch_failed"),
    ("launch failed", "app_launch_failed"),
    ("crashed", "app_crashed"),
    ("timed out", "timeout"),
    ("timeout", "timeout"),
    ("no space left", "host_resource"),
    ("command not found", "tool_missing"),
    ("not installed", "tool_missing"),
    ("missing ", "missing_runtime"),
    ("requires ", "bad_request"),
    ("must be", "bad_request"),
    ("invalid", "bad_request"),
    ("is required", "bad_request"),
    ("missing parameter", "bad_request"),
];

/// The detail of a failed call from its error text.
pub fn classify(message: &str) -> ErrorDetail {
    let code = message
        .split_once(": ")
        .map(|(head, _)| head)
        .and_then(lookup)
        .or_else(|| {
            let lower = message.to_ascii_lowercase();
            PHRASES.iter().find(|(p, _)| lower.contains(p)).and_then(|(_, c)| lookup(c))
        })
        .unwrap_or_else(|| lookup("failed").expect("the table has `failed`"));
    ErrorDetail {
        code: code.code,
        class: code.class,
        retryable: code.retryable,
        retry_after_ms: retry_after_ms(message),
        same_device: code.same_device,
    }
}

/// `retry_after_ms 30000` as the broker's refusal text writes it.
fn retry_after_ms(message: &str) -> Option<u64> {
    let rest = &message[message.find("retry_after_ms ")? + "retry_after_ms ".len()..];
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The table as the `help` method and the docs list it.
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
        ] {
            assert_eq!(classify(text).code, code, "{text}");
        }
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
