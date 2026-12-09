//! `app_ops` (#2472): an app's app ops on Android, read and set with `appops`. The commands and
//! the reading of their output are here; `sim-api` runs them over adb. `appops` exits 0 when it
//! fails (an unknown op, a missing package), so the output is what says whether it worked.
//!
//! Every value that reaches the guest's shell is validated against a grammar and then single
//! quoted with [`crate::intent::quote`], so none of them can add a command.

use serde_json::{Value, json};

use crate::intent::quote;

/// The modes `appops set` takes.
pub const MODES: &[&str] = &["allow", "ignore", "deny", "default", "foreground"];

/// An op name as the caller wrote it: `SCHEDULE_EXACT_ALARM`, or `android:schedule_exact_alarm`.
/// Letters, digits, `_` and one optional `android:` prefix; nothing a shell reads specially.
pub fn op_name(op: &str) -> Result<&str, String> {
    let bare = op.strip_prefix("android:").unwrap_or(op);
    if !bare.is_empty() && bare.len() <= 64 && bare.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(op)
    } else {
        Err(format!("`{op}` isn't an app op name (like SCHEDULE_EXACT_ALARM)"))
    }
}

/// `mode` if `appops set` takes it.
pub fn mode_name(mode: &str) -> Result<&str, String> {
    if MODES.contains(&mode) { Ok(mode) } else { Err(format!("`{mode}` isn't an app op mode ({})", MODES.join(", "))) }
}

/// The shell command that reads `op` (or, with none, every op) of `package`.
pub fn get_command(package: &str, op: Option<&str>) -> String {
    match op {
        Some(op) => format!("appops get {} {}", quote(package), quote(op)),
        None => format!("appops get {}", quote(package)),
    }
}

/// The shell command that sets `op` of `package` to `mode`.
pub fn set_command(package: &str, op: &str, mode: &str) -> String {
    format!("appops set {} {} {}", quote(package), quote(op), quote(mode))
}

/// One op's state as `appops get` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub op: String,
    pub mode: String,
    /// What follows the mode (`time=+2d1h ago`), as printed.
    pub detail: Option<String>,
}

impl Op {
    pub fn to_json(&self) -> Value {
        json!({"op": self.op, "mode": self.mode, "detail": self.detail})
    }
}

/// Why `appops` refused, if its output says so: it exits 0 either way.
pub fn refusal(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| {
            l.starts_with("Error")
                || l.starts_with("Unknown")
                || l.contains("Exception")
                || l.starts_with("Usage:")
                || (l.starts_with("Package") && l.contains("not found"))
                || l.contains("Bad argument")
        })
        .map(str::to_owned)
}

/// The ops `appops get` printed, in order. `No operations.` is an empty list.
pub fn parse(out: &str) -> Vec<Op> {
    out.lines()
        .filter_map(|line| {
            let (name, rest) = line.trim().split_once(": ")?;
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                || name.chars().any(|c| c.is_ascii_lowercase())
            {
                return None;
            }
            let (mode, detail) = match rest.split_once(';') {
                Some((m, d)) => (m.trim(), Some(d.trim().to_owned()).filter(|d| !d.is_empty())),
                None => (rest.trim(), None),
            };
            (!mode.is_empty()).then(|| Op { op: name.to_owned(), mode: mode.to_owned(), detail })
        })
        .collect()
}

/// `op`'s mode in `ops`, matching `SCHEDULE_EXACT_ALARM` and `android:schedule_exact_alarm` alike.
/// An op `appops get` didn't list is at its default.
pub fn mode_of(ops: &[Op], op: &str) -> String {
    let want = op.strip_prefix("android:").unwrap_or(op).to_ascii_uppercase();
    ops.iter().find(|o| o.op == want).map_or_else(|| "default".to_owned(), |o| o.mode.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    // The shape `appops get` prints (AppOpsService's shell command), written by hand: no device
    // output is committed for it yet.
    const ALL: &str =
        "SCHEDULE_EXACT_ALARM: allow; time=+3d4h5m ago\nPOST_NOTIFICATION: ignore\nSYSTEM_ALERT_WINDOW: default; rejectTime=+1h ago\n";

    #[test]
    fn parses_each_op_with_its_mode_and_detail() {
        let ops = parse(ALL);
        assert_eq!(ops.len(), 3);
        assert_eq!(ops[0], Op { op: "SCHEDULE_EXACT_ALARM".into(), mode: "allow".into(), detail: Some("time=+3d4h5m ago".into()) });
        assert_eq!(ops[1], Op { op: "POST_NOTIFICATION".into(), mode: "ignore".into(), detail: None });
        assert_eq!(ops[2].mode, "default");
    }

    #[test]
    fn no_operations_is_an_empty_list_and_not_a_refusal() {
        assert!(parse("No operations.\n").is_empty());
        assert_eq!(refusal("No operations.\n"), None);
        assert_eq!(refusal(ALL), None);
    }

    #[test]
    fn refusals_are_read_from_the_text() {
        assert!(refusal("Error: Unknown operation string: NOPE\n").is_some());
        assert!(refusal("Unknown operation string: NOPE\n").is_some());
        assert!(refusal("Package com.missing.app not found\n").is_some());
        assert!(refusal("java.lang.IllegalArgumentException: bad\n\tat x\n").is_some());
        assert!(refusal("Usage: appops set [--user <USER_ID>] <PACKAGE | UID> <OP> <MODE>\n").is_some());
    }

    #[test]
    fn an_op_not_listed_is_at_its_default() {
        let ops = parse(ALL);
        assert_eq!(mode_of(&ops, "android:post_notification"), "ignore");
        assert_eq!(mode_of(&ops, "WRITE_SETTINGS"), "default");
    }

    #[test]
    fn names_and_modes_are_checked_before_a_shell_sees_them() {
        assert!(op_name("SCHEDULE_EXACT_ALARM").is_ok());
        assert!(op_name("android:schedule_exact_alarm").is_ok());
        for bad in ["", "A B", "A;reboot", "$(reboot)", "A'B", "A\nB"] {
            assert!(op_name(bad).is_err(), "{bad:?}");
        }
        assert!(mode_name("allow").is_ok());
        assert!(mode_name("allow; reboot").is_err());
    }

    #[test]
    fn commands_quote_every_value_including_a_dollar() {
        assert_eq!(get_command("com.example.app", Some("POST_NOTIFICATION")), "appops get 'com.example.app' 'POST_NOTIFICATION'");
        assert_eq!(get_command("com.example.app", None), "appops get 'com.example.app'");
        assert_eq!(set_command("com.example.app", "X", "allow"), "appops set 'com.example.app' 'X' 'allow'");
        // Quoting alone keeps `$` and `'` from running anything, whatever validation let through.
        assert_eq!(get_command("a$(reboot)'b", None), r"appops get 'a$(reboot)'\''b'");
    }
}
