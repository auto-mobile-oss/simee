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

/// Where an op's mode is set: for the app's whole uid (`Uid mode: OP: mode`, which `appops get`
/// prints first) or for the package (`OP: mode; …`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Uid,
    Package,
}

impl Scope {
    pub fn as_str(self) -> &'static str {
        match self {
            Scope::Uid => "uid",
            Scope::Package => "package",
        }
    }
}

/// One op's state as `appops get` prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Op {
    pub op: String,
    pub mode: String,
    pub scope: Scope,
    /// What follows the mode (`time=+2d1h ago`), as printed.
    pub detail: Option<String>,
}

impl Op {
    pub fn to_json(&self) -> Value {
        json!({"op": self.op, "mode": self.mode, "scope": self.scope.as_str(), "detail": self.detail})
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

/// The ops `appops get` printed, in order, each with its scope: AppOpsService's shell prints the
/// uid's modes as `Uid mode: POST_NOTIFICATION: ignore` before the package's `OP: mode; time=…`
/// lines. `No operations.` is an empty list.
pub fn parse(out: &str) -> Vec<Op> {
    out.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (scope, line) = match line.strip_prefix("Uid mode:") {
                Some(rest) => (Scope::Uid, rest.trim_start()),
                None => (Scope::Package, line),
            };
            let (name, rest) = line.split_once(": ")?;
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
            (!mode.is_empty()).then(|| Op { op: name.to_owned(), mode: mode.to_owned(), scope, detail })
        })
        .collect()
}

/// `op`'s effective mode in `ops`, matching `SCHEDULE_EXACT_ALARM` and
/// `android:schedule_exact_alarm` alike: a uid mode other than `default` wins over the package's
/// (as AppOpsService checks them), then the package's. An op `appops get` didn't list is at its
/// default.
pub fn mode_of(ops: &[Op], op: &str) -> String {
    effective(ops, op).map_or_else(|| "default".to_owned(), |o| o.mode.clone())
}

/// The entry that decides `op`'s mode (see [`mode_of`]), if `appops get` listed one.
pub fn effective<'a>(ops: &'a [Op], op: &str) -> Option<&'a Op> {
    let want = op.strip_prefix("android:").unwrap_or(op).to_ascii_uppercase();
    let of = |scope: Scope| ops.iter().find(|o| o.op == want && o.scope == scope);
    of(Scope::Uid).filter(|o| o.mode != "default").or_else(|| of(Scope::Package)).or_else(|| of(Scope::Uid))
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
        let op = |op: &str, mode: &str, detail: Option<&str>| Op {
            op: op.into(),
            mode: mode.into(),
            scope: Scope::Package,
            detail: detail.map(Into::into),
        };
        assert_eq!(ops[0], op("SCHEDULE_EXACT_ALARM", "allow", Some("time=+3d4h5m ago")));
        assert_eq!(ops[1], op("POST_NOTIFICATION", "ignore", None));
        assert_eq!(ops[2].mode, "default");
    }

    // AppOpsService.Shell's `get`, in AOSP's format, written by hand: the uid's modes first
    // (`Uid mode: <OP>: <mode>`), then the package's. Device-captured fixtures (an API 33+ AVD) are
    // owed.
    const UID_DENIED: &str = "Uid mode: POST_NOTIFICATION: ignore\nPOST_NOTIFICATION: allow; time=+5m2s ago\n";
    const UID_DEFAULT: &str = "Uid mode: POST_NOTIFICATION: default\nPOST_NOTIFICATION: ignore; rejectTime=+1m ago\n";

    #[test]
    fn uid_lines_are_read_with_their_scope() {
        let ops = parse(UID_DENIED);
        assert_eq!(ops.len(), 2);
        assert_eq!((ops[0].op.as_str(), ops[0].mode.as_str(), ops[0].scope), ("POST_NOTIFICATION", "ignore", Scope::Uid));
        assert_eq!((ops[1].mode.as_str(), ops[1].scope), ("allow", Scope::Package));
        assert_eq!(ops[0].to_json()["scope"], "uid");
        assert_eq!(ops[1].to_json()["scope"], "package");
    }

    #[test]
    fn a_uid_mode_other_than_default_wins() {
        // Denied for the uid: the package's allow doesn't make it allowed.
        assert_eq!(mode_of(&parse(UID_DENIED), "POST_NOTIFICATION"), "ignore");
        assert_eq!(effective(&parse(UID_DENIED), "android:post_notification").map(|o| o.scope), Some(Scope::Uid));
        // A default uid mode leaves the package's in force.
        assert_eq!(mode_of(&parse(UID_DEFAULT), "POST_NOTIFICATION"), "ignore");
        assert_eq!(effective(&parse(UID_DEFAULT), "POST_NOTIFICATION").map(|o| o.scope), Some(Scope::Package));
        // A uid line alone is the mode.
        assert_eq!(mode_of(&parse("Uid mode: POST_NOTIFICATION: default\n"), "POST_NOTIFICATION"), "default");
        assert_eq!(mode_of(&parse("Uid mode: RUN_IN_BACKGROUND: deny\n"), "RUN_IN_BACKGROUND"), "deny");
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
