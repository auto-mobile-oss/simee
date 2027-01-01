//! `app_ops` (#2472): an app's app ops on Android, read and set with `appops`. The commands and
//! the reading of their output are here; `sim-api` runs them over adb. `appops` exits 0 when it
//! fails (an unknown op, a missing package), so the output is what says whether it worked.
//!
//! Every value that reaches the guest's shell is validated against a grammar and then single
//! quoted with [`crate::intent::quote`], so none of them can add a command.

use serde_json::{Value, json};

use crate::intent::quote;
use crate::notifications::Look;

/// The modes `appops set` takes.
pub const MODES: &[&str] = &["allow", "ignore", "deny", "default", "foreground"];

/// An op name as `appops` takes it: `SCHEDULE_EXACT_ALARM` or `android:schedule_exact_alarm` (the
/// prefix is dropped: `appops` says "Unknown operation string" for it). Letters, digits and `_`;
/// nothing a shell reads specially.
pub fn op_name(op: &str) -> Result<&str, String> {
    let bare = op.strip_prefix("android:").unwrap_or(op);
    if !bare.is_empty() && bare.len() <= 64 && bare.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(bare)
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

/// One step `app_ops` and `notification_policy` take on a device, by either path (#2472): stock
/// runs [`Command::shell_line`] over adb; native sends [`Command::agent_request`] to simee's guest
/// agent, which runs the same arguments through the service's own shell command
/// (`IBinder.shellCommand`, what `cmd <service>` does), its dump (`IBinder.dump`, what `dumpsys
/// <service>` does) or the settings provider, and [`Command::agent_output`] reads its reply as the
/// shell's output. Both paths then read the same text the same way, so their results agree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `appops get <package> [<op>]`.
    OpsGet { package: String, op: Option<String> },
    /// `appops set <package> <op> <mode>`.
    OpsSet { package: String, op: String, mode: String },
    /// `settings get secure <key>`.
    Setting { key: String },
    /// `cmd notification allow_listener|disallow_listener <component>`.
    Listener { component: String, allow: bool },
    /// `cmd notification allow_dnd|disallow_dnd <package>`.
    Dnd { package: String, allow: bool },
    /// `pm grant|revoke <package> android.permission.POST_NOTIFICATIONS`.
    Permission { package: String, grant: bool },
    /// `dumpsys package <package>`.
    DumpPackage { package: String },
    /// `dumpsys activity service <component>`: what a running app service says of itself.
    DumpService { component: String },
    /// `dumpsys notification --noredact`.
    DumpNotification,
    /// `getprop ro.build.version.sdk`.
    Sdk,
    /// `cmd notification post [-S bigpicture --picture file://<device path>] [-t <title>] <tag> <text>` (#2471).
    Post { tag: String, title: Option<String>, text: String, picture: Option<String> },
    /// A post with a channel or action buttons (#2471), which only the agent can make: `cmd
    /// notification post` has no option for either.
    Notify { tag: String, title: Option<String>, text: String, picture: Option<String>, look: Look },
}

/// `NotificationManager.IMPORTANCE_*` by number.
const IMPORTANCES: [&str; 6] = ["none", "min", "low", "default", "high", "max"];

/// A picture on the device as `cmd notification`'s icon spec.
fn file(path: &str) -> String {
    format!("file://{path}")
}

impl Command {
    /// The stock path's shell line: every value validated by the request and single quoted.
    pub fn shell_line(&self) -> String {
        use crate::notification_policy as np;
        match self {
            Command::OpsGet { package, op } => get_command(package, op.as_deref()),
            Command::OpsSet { package, op, mode } => set_command(package, op, mode),
            Command::Setting { key } => np::read_setting_command(key),
            Command::Listener { component, allow } => np::listener_command(component, *allow),
            Command::Dnd { package, allow } => np::dnd_command(package, *allow),
            Command::Permission { package, grant } => np::permission_command(package, *grant),
            Command::DumpPackage { package } => np::package_command(package),
            Command::DumpService { component } => format!("dumpsys activity service {}", quote(component)),
            Command::DumpNotification => "dumpsys notification --noredact".to_owned(),
            Command::Sdk => "getprop ro.build.version.sdk".to_owned(),
            Command::Post { tag, title, text, picture } => {
                let picture =
                    picture.as_deref().map_or_else(String::new, |p| format!("-S bigpicture --picture {} ", crate::intent::quote(&file(p))));
                let title = title.as_deref().map_or_else(String::new, |t| format!("-t {} ", crate::intent::quote(t)));
                format!("cmd notification post {picture}{title}{} {}", crate::intent::quote(tag), crate::intent::quote(text))
            }
            // The agent's call: no shell line does it.
            Command::Notify { .. } => "INotificationManager.enqueueNotificationWithTag".to_owned(),
        }
    }

    /// Whether the command changes the device (so a failure after it was sent may have changed it).
    pub fn changes(&self) -> bool {
        matches!(
            self,
            Command::OpsSet { .. }
                | Command::Listener { .. }
                | Command::Dnd { .. }
                | Command::Permission { .. }
                | Command::Post { .. }
                | Command::Notify { .. }
        )
    }

    /// The native path's request to the guest agent (`native/SimeeSettings.java`'s `svc` op, a
    /// settings `get`, or a `ping` for the API level). The arguments are the stock command's words,
    /// unquoted: they never pass through a shell.
    pub fn agent_request(&self) -> Value {
        let shell = |service: &str, args: Vec<&str>| json!({"op": "svc", "call": "shell", "service": service, "args": args});
        let dump = |service: &str, args: Vec<&str>| json!({"op": "svc", "call": "dump", "service": service, "args": args});
        match self {
            Command::OpsGet { package, op } => {
                let mut args = vec!["get", package.as_str()];
                args.extend(op.as_deref());
                shell("appops", args)
            }
            Command::OpsSet { package, op, mode } => shell("appops", vec!["set", package, op, mode]),
            // As `settings get` with no `--user` reads it: the system user's.
            Command::Setting { key } => json!({"op": "get", "ns": "secure", "user": 0, "key": key}),
            Command::Listener { component, allow } => {
                shell("notification", vec![if *allow { "allow_listener" } else { "disallow_listener" }, component])
            }
            Command::Dnd { package, allow } => shell("notification", vec![if *allow { "allow_dnd" } else { "disallow_dnd" }, package]),
            Command::Permission { package, grant } => {
                shell("package", vec![if *grant { "grant" } else { "revoke" }, package, crate::notification_policy::POST_PERMISSION])
            }
            Command::DumpPackage { package } => dump("package", vec![package]),
            Command::DumpService { component } => dump("activity", vec!["service", component]),
            Command::DumpNotification => dump("notification", vec!["--noredact"]),
            Command::Sdk => json!({"op": "ping"}),
            Command::Post { tag, title, text, picture } => {
                let picture = picture.as_deref().map(file);
                let mut args = vec!["post"];
                if let Some(p) = &picture {
                    args.extend(["-S", "bigpicture", "--picture", p]);
                }
                if let Some(t) = title {
                    args.extend(["-t", t.as_str()]);
                }
                args.extend([tag.as_str(), text.as_str()]);
                shell("notification", args)
            }
            Command::Notify { tag, title, text, picture, look } => {
                let actions: Vec<Value> = look.actions.iter().map(|a| json!({"label": a.label, "intent": a.intent})).collect();
                json!({"op": "notify", "tag": tag, "title": title, "text": text, "picture": picture,
                    "channel": look.channel, "importance": look.importance, "actions": actions})
            }
        }
    }

    /// The agent's reply as the shell would have printed it: the output and whether it exited 0
    /// (a service command's result code; a dump has none, as `dumpsys` exits 0). A setting reads
    /// `null` when unset, as `settings get` prints it.
    pub fn agent_output(&self, reply: &Value) -> Result<(String, bool), String> {
        let malformed = |what: &str| format!("the settings agent's reply to `{}` has no {what}: {reply}", self.shell_line());
        match self {
            Command::Setting { .. } => match reply.get("value") {
                Some(Value::String(v)) => Ok((format!("{v}\n"), true)),
                Some(Value::Null) => Ok(("null\n".to_owned(), true)),
                _ => Err(malformed("`value`")),
            },
            // Nothing was posted: the channel was there, and Android lets an app lower a channel, never raise it.
            Command::Notify { look, .. } if reply.get("posted") == Some(&Value::Bool(false)) => {
                let is = reply.get("importance").and_then(Value::as_u64).and_then(|i| IMPORTANCES.get(i as usize)).unwrap_or(&"unknown");
                Err(sim_core::error_detail::coded(
                    "bad_request",
                    format!(
                        "nothing was posted: the channel `{}` has importance {is}, which can't be raised once the channel is there; give another `channel`",
                        look.channel
                    ),
                ))
            }
            Command::Sdk => reply.get("api").and_then(Value::as_u64).map(|a| (format!("{a}\n"), true)).ok_or_else(|| malformed("`api`")),
            _ => {
                let output = reply.get("output").and_then(Value::as_str).ok_or_else(|| malformed("`output`"))?;
                let ok = match reply.get("code") {
                    None | Some(Value::Null) => true,
                    Some(code) => code.as_i64().ok_or_else(|| malformed("integer `code`"))? == 0,
                };
                Ok((output.to_owned(), ok))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Each step's stock line and its agent request carry the same words: the request's are the
    /// line's, unquoted, for the service the stock tool is (`appops` and `pm` are `cmd appops` and
    /// `cmd package`); only the changes say they change.
    #[test]
    fn each_command_is_the_same_words_on_both_paths() {
        let pkg = "com.example.app".to_owned();
        let cases = [
            (
                Command::OpsGet { package: pkg.clone(), op: None },
                "appops get 'com.example.app'",
                json!(["shell", "appops", ["get", "com.example.app"]]),
            ),
            (
                Command::OpsGet { package: pkg.clone(), op: Some("POST_NOTIFICATION".into()) },
                "appops get 'com.example.app' 'POST_NOTIFICATION'",
                json!(["shell", "appops", ["get", "com.example.app", "POST_NOTIFICATION"]]),
            ),
            (
                Command::OpsSet { package: pkg.clone(), op: "android:write_settings".into(), mode: "allow".into() },
                "appops set 'com.example.app' 'android:write_settings' 'allow'",
                json!(["shell", "appops", ["set", "com.example.app", "android:write_settings", "allow"]]),
            ),
            (
                Command::Listener { component: "com.example.app/.Svc$Inner".into(), allow: false },
                "cmd notification disallow_listener 'com.example.app/.Svc$Inner'",
                json!(["shell", "notification", ["disallow_listener", "com.example.app/.Svc$Inner"]]),
            ),
            (
                Command::Dnd { package: pkg.clone(), allow: true },
                "cmd notification allow_dnd 'com.example.app'",
                json!(["shell", "notification", ["allow_dnd", "com.example.app"]]),
            ),
            (
                Command::Permission { package: pkg.clone(), grant: false },
                "pm revoke 'com.example.app' 'android.permission.POST_NOTIFICATIONS'",
                json!(["shell", "package", ["revoke", "com.example.app", "android.permission.POST_NOTIFICATIONS"]]),
            ),
            (
                Command::DumpPackage { package: pkg.clone() },
                "dumpsys package 'com.example.app'",
                json!(["dump", "package", ["com.example.app"]]),
            ),
            (
                Command::DumpService { component: "com.example.app/.Svc".into() },
                "dumpsys activity service 'com.example.app/.Svc'",
                json!(["dump", "activity", ["service", "com.example.app/.Svc"]]),
            ),
            (Command::DumpNotification, "dumpsys notification --noredact", json!(["dump", "notification", ["--noredact"]])),
            (
                Command::Post { tag: "t".into(), title: Some("It's".into()), text: "hi".into(), picture: None },
                "cmd notification post -t 'It'\\''s' 't' 'hi'",
                json!(["shell", "notification", ["post", "-t", "It's", "t", "hi"]]),
            ),
            (
                Command::Post { tag: "t".into(), title: None, text: "hi".into(), picture: None },
                "cmd notification post 't' 'hi'",
                json!(["shell", "notification", ["post", "t", "hi"]]),
            ),
            (
                Command::Post { tag: "t".into(), title: None, text: "hi".into(), picture: Some("/data/local/tmp/a.png".into()) },
                "cmd notification post -S bigpicture --picture 'file:///data/local/tmp/a.png' 't' 'hi'",
                json!(["shell", "notification", ["post", "-S", "bigpicture", "--picture", "file:///data/local/tmp/a.png", "t", "hi"]]),
            ),
        ];
        for (cmd, line, svc) in cases {
            assert_eq!(cmd.shell_line(), line);
            let req = cmd.agent_request();
            assert_eq!((&req["op"], json!([req["call"], req["service"], req["args"]])), (&json!("svc"), svc), "{line}");
            assert_eq!(
                cmd.changes(),
                matches!(
                    cmd,
                    Command::OpsSet { .. }
                        | Command::Listener { .. }
                        | Command::Dnd { .. }
                        | Command::Permission { .. }
                        | Command::Post { .. }
                )
            );
        }
        let look = Look::parse(
            &json!({"channel": "alerts", "importance": "high", "actions": [{"label": "Go", "intent": {"action": "a.B", "kind": "broadcast"}}]}),
        );
        let look = look.expect("ok").expect("a look");
        let notify = Command::Notify { tag: "t".into(), title: None, text: "hi".into(), picture: None, look };
        let req = notify.agent_request();
        assert_eq!((&req["op"], &req["channel"], &req["importance"]), (&json!("notify"), &json!("alerts"), &json!(4)));
        assert_eq!(
            (&req["actions"][0]["label"], &req["actions"][0]["intent"]["kind"], notify.changes()),
            (&json!("Go"), &json!("broadcast"), true)
        );
        assert_eq!(notify.agent_output(&json!({"ok": true, "output": "", "code": 0})), Ok((String::new(), true)));
        let e = notify.agent_output(&json!({"ok": true, "posted": false, "importance": 2})).expect_err("not posted");
        assert!(e.starts_with("bad_request: ") && e.contains("`alerts` has importance low"), "{e}");
        let setting = Command::Setting { key: "enabled_notification_listeners".into() };
        assert_eq!(setting.shell_line(), "settings get secure 'enabled_notification_listeners'");
        assert_eq!(setting.agent_request(), json!({"op": "get", "ns": "secure", "user": 0, "key": "enabled_notification_listeners"}));
        assert_eq!(Command::Sdk.agent_request(), json!({"op": "ping"}));
        assert!(!setting.changes() && !Command::Sdk.changes());
    }

    /// The agent's replies read as the shell's output: a service command's result code is its exit
    /// status, a dump has none, an unset setting prints `null`, and a reply missing its field is an
    /// error that names the command.
    #[test]
    fn agent_replies_read_as_the_shells_output() {
        let get = Command::OpsGet { package: "com.example.app".into(), op: None };
        assert_eq!(get.agent_output(&json!({"ok": true, "output": "No operations.\n", "code": 0})), Ok(("No operations.\n".into(), true)));
        assert_eq!(get.agent_output(&json!({"ok": true, "output": "Error: x\n", "code": -1})), Ok(("Error: x\n".into(), false)));
        assert_eq!(Command::DumpNotification.agent_output(&json!({"ok": true, "output": "d", "code": null})), Ok(("d".into(), true)));
        let e = get.agent_output(&json!({"ok": true})).expect_err("no output");
        assert!(e.contains("appops get 'com.example.app'") && e.contains("`output`"), "{e}");
        let setting = Command::Setting { key: "k".into() };
        assert_eq!(setting.agent_output(&json!({"ok": true, "value": null})), Ok(("null\n".into(), true)));
        assert_eq!(setting.agent_output(&json!({"ok": true, "value": "a:b"})), Ok(("a:b\n".into(), true)));
        assert_eq!(Command::Sdk.agent_output(&json!({"ok": true, "api": 30})), Ok(("30\n".into(), true)));
        assert!(Command::Sdk.agent_output(&json!({"ok": true})).is_err());
    }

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
        assert_eq!(op_name("android:SYSTEM_ALERT_WINDOW"), Ok("SYSTEM_ALERT_WINDOW"));
        assert_eq!(op_name("SYSTEM_ALERT_WINDOW"), Ok("SYSTEM_ALERT_WINDOW"));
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
