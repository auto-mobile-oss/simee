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

/// Where an op's mode is set: for the app's whole uid or for the package. AppOpsService's shell
/// prints the uid's modes first, with `Uid mode: ` once before the first of them and every other
/// uid op on its own unprefixed line, then the package's `OP: mode; …` lines; nothing in the text
/// marks where the uid's end (see [`parse`]).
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
    /// Where the mode is set, when the output says so; `None` where it can't (see [`parse`]).
    pub scope: Option<Scope>,
    /// What follows the mode (`time=+2d1h ago`), as printed.
    pub detail: Option<String>,
}

impl Op {
    pub fn to_json(&self) -> Value {
        json!({"op": self.op, "mode": self.mode, "scope": self.scope.map(Scope::as_str), "detail": self.detail})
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

/// The ops `appops get` printed, in order, each with its scope where the text proves it.
/// AppOpsService's shell prints the uid's ops first (`Uid mode: ` before the first of them only,
/// as an API 36 device does), then the package's, and the two blocks look alike: one op a line,
/// each block in op-code order. So:
/// - no `Uid mode: ` line: every op is the package's;
/// - the `Uid mode: ` line is the uid's;
/// - an op listed twice is the uid's the first time and the package's the second (a block lists an
///   op once);
/// - a line with access times (`; time=…`) is the package's (the uid's entries carry none), and so
///   is every line after the first line known to be the package's;
/// - any other line after `Uid mode: ` may be either: its scope is `None`. Its mode is still the
///   op's, since the op is listed once. Read one op (`appops get <pkg> <OP>`) where its scope
///   matters: with one op, the uid line is the prefixed one.
///
/// `No operations.` is an empty list.
pub fn parse(out: &str) -> Vec<Op> {
    struct Line<'a> {
        name: &'a str,
        mode: &'a str,
        detail: Option<&'a str>,
        uid_prefix: bool,
    }
    let lines: Vec<Line> = out
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (uid_prefix, line) = match line.strip_prefix("Uid mode:") {
                Some(rest) => (true, rest.trim_start()),
                None => (false, line),
            };
            let (name, rest) = line.split_once(": ")?;
            if name.is_empty()
                || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                || name.chars().any(|c| c.is_ascii_lowercase())
            {
                return None;
            }
            let (mode, detail) = match rest.split_once(';') {
                Some((m, d)) => (m.trim(), Some(d.trim()).filter(|d| !d.is_empty())),
                None => (rest.trim(), None),
            };
            (!mode.is_empty()).then_some(Line { name, mode, detail, uid_prefix })
        })
        .collect();
    let uid_start = lines.iter().position(|l| l.uid_prefix);
    let mut package_started = uid_start.is_none();
    let mut seen = std::collections::HashSet::new();
    lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let after_uid = uid_start.is_some_and(|u| i > u);
            let repeat = !seen.insert(l.name);
            if after_uid && (repeat || l.detail.is_some()) {
                package_started = true;
            }
            let scope = if l.uid_prefix {
                Some(Scope::Uid)
            } else if package_started {
                Some(Scope::Package)
            } else if after_uid && lines[i + 1..].iter().any(|m| m.name == l.name) {
                // Listed again below: this one is the uid's.
                Some(Scope::Uid)
            } else {
                None
            };
            Op { op: l.name.to_owned(), mode: l.mode.to_owned(), scope, detail: l.detail.map(str::to_owned) }
        })
        .collect()
}

/// `op`'s effective mode in `ops`, matching `SCHEDULE_EXACT_ALARM` and
/// `android:schedule_exact_alarm` alike: a uid mode other than `default` wins over the package's
/// (as AppOpsService checks them), then the package's, then a line of unknown scope (an op listed
/// once, so its only mode). An op `appops get` didn't list is at its default.
pub fn mode_of(ops: &[Op], op: &str) -> String {
    effective(ops, op).map_or_else(|| "default".to_owned(), |o| o.mode.clone())
}

/// The entry that decides `op`'s mode (see [`mode_of`]), if `appops get` listed one.
pub fn effective<'a>(ops: &'a [Op], op: &str) -> Option<&'a Op> {
    let want = op.strip_prefix("android:").unwrap_or(op).to_ascii_uppercase();
    let of = |scope: Option<Scope>| ops.iter().find(|o| o.op == want && o.scope == scope);
    of(Some(Scope::Uid))
        .filter(|o| o.mode != "default")
        .or_else(|| of(Some(Scope::Package)))
        .or_else(|| of(None))
        .or_else(|| of(Some(Scope::Uid)))
}

/// Why a set of `op` to `want` reads back as something else, when `read` (a read of that op after
/// the set) shows the uid's mode overriding the package's.
pub fn uid_override(read: &[Op], op: &str, want: &str) -> Option<String> {
    let decided = effective(read, op)?;
    if decided.scope != Some(Scope::Uid) || decided.mode == want {
        return None;
    }
    let want_op = op.strip_prefix("android:").unwrap_or(op).to_ascii_uppercase();
    let package = read.iter().find(|o| o.op == want_op && o.scope == Some(Scope::Package)).map_or("default", |o| o.mode.as_str());
    let mut why =
        format!("the uid-level mode ({}) overrides the package mode, which `appops set` changes (it reads {package})", decided.mode);
    if want_op == "POST_NOTIFICATION" {
        why.push_str(
            "; from API 33 the uid-level mode is kept by the runtime permission android.permission.POST_NOTIFICATIONS: \
             use notification_policy {enabled} instead",
        );
    }
    Some(why)
}

#[cfg(test)]
mod tests {
    use super::*;

    // A package's ops with no uid modes, in the shape `appops get` prints them (access times after
    // `;`), written by hand: the device captures below all have uid modes.
    const ALL: &str =
        "SCHEDULE_EXACT_ALARM: allow; time=+3d4h5m ago\nPOST_NOTIFICATION: ignore\nSYSTEM_ALERT_WINDOW: default; rejectTime=+1h ago\n";

    #[test]
    fn parses_each_op_with_its_mode_and_detail() {
        let ops = parse(ALL);
        assert_eq!(ops.len(), 3);
        let op = |op: &str, mode: &str, detail: Option<&str>| Op {
            op: op.into(),
            mode: mode.into(),
            scope: Some(Scope::Package),
            detail: detail.map(Into::into),
        };
        assert_eq!(ops[0], op("SCHEDULE_EXACT_ALARM", "allow", Some("time=+3d4h5m ago")));
        assert_eq!(ops[1], op("POST_NOTIFICATION", "ignore", None));
        assert_eq!(ops[2].mode, "default");
        assert_eq!(ops[0].to_json()["scope"], "package");
    }

    // Captured from an API 36 AVD (com.android.chrome, targetSdk 34); README.md beside them says
    // what each state is.
    const FULL: [&str; 4] = [
        include_str!("../testdata/app-ops-api36/appops-get-1-initial.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-2-after-revoke.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-3-after-deny.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-4-after-grant-default.txt"),
    ];
    const ONE: [&str; 4] = [
        include_str!("../testdata/app-ops-api36/appops-get-POST_NOTIFICATION-1-initial.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-POST_NOTIFICATION-2-after-revoke.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-POST_NOTIFICATION-3-after-deny.txt"),
        include_str!("../testdata/app-ops-api36/appops-get-POST_NOTIFICATION-4-after-grant-default.txt"),
    ];

    fn scopes(ops: &[Op]) -> (usize, usize, usize) {
        let n = |s| ops.iter().filter(|o| o.scope == s).count();
        (n(Some(Scope::Uid)), n(Some(Scope::Package)), n(None))
    }

    #[test]
    fn the_full_listing_reads_uid_lines_after_the_one_prefix() {
        let post = |ops: &[Op]| ops.iter().filter(|o| o.op == "POST_NOTIFICATION").map(|o| (o.mode.clone(), o.scope)).collect::<Vec<_>>();
        // (ops, (uid, package, unknown) scopes, POST_NOTIFICATION's lines, its mode, the deciding line's scope)
        type Lines = Vec<(&'static str, Option<Scope>)>;
        type Counts = (usize, usize, usize);
        let expect: [(usize, Counts, Lines, &str, Option<Scope>); 4] = [
            (45, (1, 0, 44), vec![("ignore", None)], "ignore", None),
            (45, (1, 0, 44), vec![("ignore", None)], "ignore", None),
            // The uid's ignore, 36 more uid lines, then the package's allow: the uid's wins.
            (46, (2, 1, 43), vec![("ignore", Some(Scope::Uid)), ("allow", Some(Scope::Package))], "ignore", Some(Scope::Uid)),
            // Granted: the uid has no POST_NOTIFICATION line and the package's allow is listed
            // once, so its scope isn't in the text (the one-op read below says package).
            (45, (1, 0, 44), vec![("allow", None)], "allow", None),
        ];
        for (i, (text, (len, sc, lines, mode, scope))) in FULL.iter().zip(expect).enumerate() {
            let ops = parse(text);
            assert_eq!(ops.len(), len, "file {}", i + 1);
            assert_eq!(scopes(&ops), sc, "file {}", i + 1);
            let want: Vec<(String, Option<Scope>)> = lines.iter().map(|(m, s)| ((*m).to_owned(), *s)).collect();
            assert_eq!(post(&ops), want, "file {}", i + 1);
            assert_eq!(mode_of(&ops, "POST_NOTIFICATION"), mode, "file {}", i + 1);
            assert_eq!(mode_of(&ops, "android:post_notification"), mode, "file {}", i + 1);
            assert_eq!(effective(&ops, "POST_NOTIFICATION").map(|o| o.scope), Some(scope), "file {}", i + 1);
            // The first line is the uid's, behind its prefix; the rest are read alike.
            assert_eq!((ops[0].op.as_str(), ops[0].mode.as_str(), ops[0].scope), ("COARSE_LOCATION", "foreground", Some(Scope::Uid)));
            assert_eq!(mode_of(&ops, "FINE_LOCATION"), "foreground", "file {}", i + 1);
            assert_eq!(mode_of(&ops, "CAMERA"), "ignore", "file {}", i + 1);
            assert_eq!(mode_of(&ops, "SCHEDULE_EXACT_ALARM"), "default", "file {}", i + 1);
            assert_eq!(effective(&ops, "SCHEDULE_EXACT_ALARM"), None, "file {}", i + 1);
            assert!(ops.iter().all(|o| o.detail.is_none()), "file {}", i + 1);
            assert_eq!(refusal(text), None, "file {}", i + 1);
        }
    }

    #[test]
    fn one_op_reads_have_exact_scopes() {
        // (lines as (mode, scope), the effective mode, its scope)
        type Lines = Vec<(&'static str, Scope)>;
        let expect: [(Lines, &str, Scope); 4] = [
            (vec![("ignore", Scope::Uid)], "ignore", Scope::Uid),
            (vec![("ignore", Scope::Uid)], "ignore", Scope::Uid),
            // After `appops set … deny`: the package line reads allow, and the uid's ignore decides.
            (vec![("ignore", Scope::Uid), ("allow", Scope::Package)], "ignore", Scope::Uid),
            (vec![("allow", Scope::Package)], "allow", Scope::Package),
        ];
        for (i, (text, (lines, mode, scope))) in ONE.iter().zip(expect).enumerate() {
            let ops = parse(text);
            let got: Vec<(&str, Option<Scope>)> = ops.iter().map(|o| (o.mode.as_str(), o.scope)).collect();
            let want: Vec<(&str, Option<Scope>)> = lines.iter().map(|(m, s)| (*m, Some(*s))).collect();
            assert_eq!(got, want, "file {}", i + 1);
            assert!(ops.iter().all(|o| o.op == "POST_NOTIFICATION"), "file {}", i + 1);
            assert_eq!(mode_of(&ops, "POST_NOTIFICATION"), mode, "file {}", i + 1);
            assert_eq!(effective(&ops, "post_notification").map(|o| o.scope), Some(Some(scope)), "file {}", i + 1);
        }
    }

    #[test]
    fn a_set_the_uid_mode_overrides_says_so() {
        // File 3 is the read after `appops set … POST_NOTIFICATION deny`; so is it after allow.
        let read = parse(ONE[2]);
        for want in ["deny", "allow"] {
            let why = uid_override(&read, "POST_NOTIFICATION", want).expect("overridden");
            assert!(why.contains("uid-level mode (ignore) overrides the package mode"), "{why}");
            assert!(why.contains("(it reads allow)"), "{why}");
            assert!(why.contains("notification_policy {enabled}"), "{why}");
        }
        // Nothing to explain when the uid's mode is the one asked for, or the package's decides.
        assert_eq!(uid_override(&read, "POST_NOTIFICATION", "ignore"), None);
        assert_eq!(uid_override(&parse(ONE[3]), "POST_NOTIFICATION", "deny"), None);
        let why = uid_override(&parse("Uid mode: RUN_IN_BACKGROUND: ignore\n"), "RUN_IN_BACKGROUND", "allow").expect("uid");
        assert!(why.contains("(it reads default)") && !why.contains("notification_policy"), "{why}");
    }

    #[test]
    fn a_default_uid_mode_leaves_the_package_s_in_force() {
        let ops = parse("Uid mode: POST_NOTIFICATION: default\nPOST_NOTIFICATION: ignore; rejectTime=+1m ago\n");
        assert_eq!(mode_of(&ops, "POST_NOTIFICATION"), "ignore");
        assert_eq!(effective(&ops, "POST_NOTIFICATION").map(|o| o.scope), Some(Some(Scope::Package)));
        // A uid line alone is the mode.
        assert_eq!(mode_of(&parse("Uid mode: POST_NOTIFICATION: default\n"), "POST_NOTIFICATION"), "default");
        assert_eq!(mode_of(&parse("Uid mode: RUN_IN_BACKGROUND: deny\n"), "RUN_IN_BACKGROUND"), "deny");
        // A line with access times ends the uid's block: it and every line after are the package's.
        let ops = parse("Uid mode: CAMERA: ignore\nREAD_SMS: ignore\nWAKE_LOCK: allow; time=+1m ago\nTOAST_WINDOW: allow\n");
        let got: Vec<Option<Scope>> = ops.iter().map(|o| o.scope).collect();
        assert_eq!(got, [Some(Scope::Uid), None, Some(Scope::Package), Some(Scope::Package)]);
        assert_eq!(ops[1].to_json()["scope"], Value::Null);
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
