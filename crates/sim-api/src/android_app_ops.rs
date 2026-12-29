//! `app_ops` and `notification_policy` on Android (#2472): an app's app ops, and who may listen to
//! notifications, hold do-not-disturb access and post. Two backends (#2428), one procedure: each
//! step is a `sim_core::app_ops::Command`, which stock runs as `appops`, `cmd notification`, `pm`,
//! `dumpsys` and `settings` over the `adb` binary, and native sends to simee's guest agent
//! (`sim_android::settings_agent`, the app_process server `settings`, `content` and `ime` use),
//! which runs the same arguments through the service's own shell command (`IBinder.shellCommand`,
//! what `cmd appops`, `cmd notification` and `cmd package` are) or its dump, with no shell, from
//! API 30 (the agent's floor). Both paths read the same output the same way into one result. `appops`
//! and `cmd` exit 0 on failure, so each command's output is read for a refusal. The commands and
//! the reading of their output are `sim_core::app_ops`'s and `sim_core::notification_policy`'s;
//! every caller value reaches the stock shell single quoted.

use std::cell::{Cell, RefCell};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_android::apps::Adb;
use sim_android::{Android, Device};
use sim_core::app_ops::{self as ops, Command, Op};
use sim_core::error_detail::coded;
use sim_core::notification_feed::{Arrival, Cursor, package_of};
use sim_core::notification_policy as np;
use sim_core::notifications::{self as notes, Look, Notification};
use sim_core::platform::Platform;

use crate::android_ime::{Agent, DeviceAgent};
use crate::params::{app_param, opt_bool, opt_whole, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 5] = ["app_ops", "notification_policy", "notifications", "notifications_watch", "notification_post"];

/// How long one command may take.
const LIMIT: Duration = Duration::from_secs(30);

/// The op a notification post is gated by (API 33+).
pub(crate) const POST_OP: &str = "POST_NOTIFICATION";

/// What the procedure needs of a device: one command's output and whether it exited 0.
pub(crate) trait Guest {
    fn run(&self, cmd: &Command) -> Result<(String, bool), String>;
}

impl Guest for Adb {
    fn run(&self, cmd: &Command) -> Result<(String, bool), String> {
        let (ok, out) = self.shell_output(&cmd.shell_line(), LIMIT)?;
        Ok((out, ok))
    }
}

/// The native path: each command is one request to the guest agent. It keeps whether a change
/// may have run, and whether the agent was refused (a SecurityException, which the service
/// threw before running anything) while nothing had.
pub(crate) struct AgentGuest<'a, A: Agent> {
    agent: &'a A,
    acted: Cell<bool>,
    refused: Cell<bool>,
    /// The commands that changed something and were answered with exit 0, in order.
    applied: RefCell<Vec<String>>,
}

impl<A: Agent> AgentGuest<'_, A> {
    /// Whether the agent was refused a command before anything changed.
    pub(crate) fn refused(&self) -> bool {
        self.refused.get()
    }
}

impl<A: Agent> Guest for AgentGuest<'_, A> {
    fn run(&self, cmd: &Command) -> Result<(String, bool), String> {
        let sent = self.agent.request(&cmd.agent_request());
        let denied = matches!(&sent, Err(e) if e.contains("java.lang.SecurityException") || sim_android::settings_agent::nothing_ran(e));
        if denied && !self.acted.get() {
            self.refused.set(true);
        } else if cmd.changes() {
            // Sent, and not refused: it may have run, whatever came back.
            self.acted.set(true);
        }
        let out = cmd.agent_output(&sent?)?;
        if cmd.changes() && out.1 {
            self.applied.borrow_mut().push(cmd.shell_line());
        }
        Ok(out)
    }
}

/// Runs `procedure` on the agent: its result, with an error that the agent's refusal (or a dead
/// agent that couldn't be brought back, #4183) ended while nothing had changed marked refused, so
/// `backend: auto` runs stock for that call. A failure after a change was sent (a SecurityException
/// included) is never marked: stock would run it again. It names what had already changed, so a
/// caller sees a partial change rather than a bare error.
pub(crate) fn run_native<A: Agent>(
    agent: &A,
    procedure: impl FnOnce(&AgentGuest<'_, A>) -> Result<Value, String>,
) -> Result<Value, String> {
    let g = AgentGuest { agent, acted: Cell::new(false), refused: Cell::new(false), applied: RefCell::default() };
    procedure(&g).map_err(|e| {
        let applied = g.applied.borrow();
        if g.refused.get() && !g.acted.get() {
            sim_core::backend::refused(e)
        } else if applied.is_empty() {
            e
        } else {
            let ran: Vec<String> = applied.iter().map(|l| format!("`{l}`")).collect();
            format!("{e} (partly applied: {} had already run)", ran.join(", "))
        }
    })
}

/// The native path's check: the request reads, the device has adb, and this host can supply the
/// agent. Touches no device.
pub(crate) fn native_check<'a, R>(d: &Device, android: &'a Android, req: Result<R, String>) -> Result<(R, DeviceAgent<'a>), String> {
    let req = req?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok((req, DeviceAgent { adb, android }))
}

/// The device's API level: the AVD's image's, else the guest's own `ro.build.version.sdk`.
pub(crate) fn api_level(g: &impl Guest, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let out = run(g, &Command::Sdk, |_| None)?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// Whether `package` holds `POST_NOTIFICATIONS`, if `dumpsys package` lists it as granted or not.
fn post_granted(g: &impl Guest, package: &str) -> Result<Option<bool>, String> {
    let dump = run(g, &Command::DumpPackage { package: package.to_owned() }, |_| None)?;
    let pkg = sim_core::android_settings::parse_package(&dump, package)?;
    Ok(pkg.granted.get(np::POST_PERMISSION).copied())
}

pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    let api = d.api_level(android);
    match method {
        "app_ops" => crate::backend::run(
            "app_ops",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (
                |_: &mut ()| native_check(d, android, ops_request(p)),
                |_: &mut (), (req, agent): (OpsRequest, DeviceAgent)| run_native(&agent, |g| app_ops_run(g, &req)),
            ),
            (
                |_: &mut ()| Ok((ops_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (OpsRequest, Adb)| app_ops_run(&adb, &req),
            ),
        ),
        "notification_policy" => crate::backend::run(
            "notification_policy",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (
                |_: &mut ()| native_check(d, android, policy_request(p)),
                |_: &mut (), (req, agent): (PolicyRequest, DeviceAgent)| run_native(&agent, |g| policy_run(g, &req, api)),
            ),
            (
                |_: &mut ()| Ok((policy_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (PolicyRequest, Adb)| policy_run(&adb, &req, api),
            ),
        ),
        "notifications" => crate::backend::run(
            "notifications",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (
                |_: &mut ()| native_check(d, android, list_request(p)),
                |_: &mut (), (req, agent): (ListRequest, DeviceAgent)| run_native(&agent, |g| notifications_run(g, &req)),
            ),
            (
                |_: &mut ()| Ok((list_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (ListRequest, Adb)| notifications_run(&adb, &req),
            ),
        ),
        "notifications_watch" => crate::backend::run(
            "notifications_watch",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (
                |_: &mut ()| native_check(d, android, watch_request(p)),
                |_: &mut (), (req, agent): (WatchRequest, DeviceAgent)| run_native(&agent, |g| notifications_watch(g, &req, WATCH_POLL)),
            ),
            (
                |_: &mut ()| Ok((watch_request(p)?, d.adb_stock(android)?)),
                |_: &mut (), (req, adb): (WatchRequest, Adb)| notifications_watch(&adb, &req, WATCH_POLL),
            ),
        ),
        "notification_post" => crate::backend::run(
            "notification_post",
            Platform::Android,
            p,
            &mut (),
            |_| api,
            (
                |_: &mut ()| native_check(d, android, post_request(p)),
                |_: &mut (), (req, agent): (PostRequest, DeviceAgent)| {
                    with_picture(&agent.adb, &req, || run_native(&agent, |g| post_run(g, &req)))
                },
            ),
            (
                |_: &mut ()| {
                    let req = post_request(p)?;
                    if req.look.is_some() {
                        return Err(coded(
                            "unsupported",
                            "`cmd notification post` has no option for a channel, an importance or action buttons: \
                             simee's guest agent posts with them (backend native or auto, API 30+)",
                        ));
                    }
                    Ok((req, d.adb_stock(android)?))
                },
                |_: &mut (), (req, adb): (PostRequest, Adb)| with_picture(&adb, &req, || post_run(&adb, &req)),
            ),
        ),
        other => Err(format!("{other} isn't an app ops method")),
    }
}

/// `cmd`'s output; a non-zero exit or a refusal in the text is the error, named by the stock
/// command line on either path.
pub(crate) fn run(g: &impl Guest, cmd: &Command, refusal: fn(&str) -> Option<String>) -> Result<String, String> {
    let (out, ok) = g.run(cmd)?;
    if let Some(why) = refusal(&out) {
        return Err(format!("`{}` failed: {why}", cmd.shell_line()));
    }
    if !ok {
        return Err(format!("`{}` failed: {}", cmd.shell_line(), out.trim()));
    }
    Ok(out)
}

fn package(p: &Value) -> Result<Option<String>, String> {
    app_param(p).map(|n| sim_core::wear::package_name(n).map(str::to_owned)).transpose()
}

/// `app_ops`' parameters, checked before anything reaches the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct OpsRequest {
    package: String,
    op: Option<String>,
    mode: Option<String>,
}

pub(crate) fn ops_request(p: &Value) -> Result<OpsRequest, String> {
    let package = package(p)?.ok_or("missing `bundle_id` (the app's package)")?;
    let op = str_param(p, "op").map(|o| ops::op_name(o).map(str::to_owned)).transpose()?;
    let mode = str_param(p, "mode").map(|m| ops::mode_name(m).map(str::to_owned)).transpose()?;
    if mode.is_some() && op.is_none() {
        return Err("`mode` sets an op: give `op` too".into());
    }
    Ok(OpsRequest { package, op, mode })
}

pub(crate) fn read_ops(g: &impl Guest, package: &str, op: Option<&str>) -> Result<Vec<Op>, String> {
    let cmd = Command::OpsGet { package: package.to_owned(), op: op.map(str::to_owned) };
    Ok(ops::parse(&run(g, &cmd, ops::refusal)?))
}

/// `app_ops` on either path: the ops read, or one op set and read back.
pub(crate) fn app_ops_run(g: &impl Guest, req: &OpsRequest) -> Result<Value, String> {
    let listed = |v: &[Op]| v.iter().map(Op::to_json).collect::<Vec<_>>();
    let mut out = json!({"bundle_id": req.package});
    let Some(op) = req.op.as_deref() else {
        let all = read_ops(g, &req.package, None)?;
        out["ops"] = json!(listed(&all));
        return Ok(out);
    };
    let read = read_ops(g, &req.package, Some(op))?;
    let before = ops::mode_of(&read, op);
    out["op"] = json!(op);
    let Some(want) = req.mode.as_deref() else {
        out["mode"] = json!(before);
        out["scope"] = json!(ops::effective(&read, op).and_then(|o| o.scope.map(ops::Scope::as_str)));
        return Ok(out);
    };
    let set = Command::OpsSet { package: req.package.clone(), op: op.to_owned(), mode: want.to_owned() };
    run(g, &set, ops::refusal)?;
    let now = read_ops(g, &req.package, Some(op))?;
    let after = ops::mode_of(&now, op);
    if after != want {
        let why = ops::uid_override(&now, op, want).map_or_else(String::new, |w| format!(": {w}"));
        return Err(format!("`{op}` of {} reads {after} after setting it to {want}{why}", req.package));
    }
    out["mode"] = json!(after);
    out["scope"] = json!(ops::effective(&now, op).and_then(|o| o.scope.map(ops::Scope::as_str)));
    out["previous_mode"] = json!(before);
    out["changed"] = json!(before != want);
    Ok(out)
}

/// `notification_policy`'s parameters, checked before anything reaches the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PolicyRequest {
    package: Option<String>,
    enabled: Option<bool>,
    dnd_access: Option<bool>,
    listener: Option<String>,
    listener_access: Option<bool>,
}

pub(crate) fn policy_request(p: &Value) -> Result<PolicyRequest, String> {
    let req = PolicyRequest {
        package: package(p)?,
        enabled: opt_bool(p, "enabled")?,
        dnd_access: opt_bool(p, "dnd_access")?,
        listener: str_param(p, "listener").map(|c| np::component(c).map(np::expand_component)).transpose()?,
        listener_access: opt_bool(p, "listener_access")?,
    };
    if (req.enabled.is_some() || req.dnd_access.is_some()) && req.package.is_none() {
        return Err("`enabled` and `dnd_access` are about one app: give `bundle_id`".into());
    }
    if req.listener_access.is_some() && req.listener.is_none() {
        return Err("`listener_access` needs `listener`, the component (package/class) to allow or disallow".into());
    }
    if req.listener.is_some() && req.listener_access.is_none() {
        return Err("`listener` needs `listener_access` (true to allow it, false to disallow it)".into());
    }
    Ok(req)
}

fn setting(g: &impl Guest, key: &str) -> Result<Vec<String>, String> {
    Ok(np::parse_list(&run(g, &Command::Setting { key: key.to_owned() }, |_| None)?))
}

/// The packages with do-not-disturb access: `dumpsys notification`'s condition provider approvals
/// (`np::policy_access`), which record the grant on every API level, else, with no dump or one
/// without that list, the secure setting API 30 also keeps and an API 36 image leaves unset (#2932).
fn dnd_access(g: &impl Guest, dump: Option<&str>) -> Result<Vec<String>, String> {
    match dump.and_then(np::policy_access) {
        Some(packages) => Ok(packages),
        None => setting(g, np::POLICY_ACCESS_SETTING),
    }
}

pub(crate) fn dump_notification(g: &impl Guest) -> Result<String, String> {
    run(g, &Command::DumpNotification, |_| None)
}

/// `notification_policy` on either path: each change made and read back, then the policy read.
pub(crate) fn policy_run(g: &impl Guest, req: &PolicyRequest, api: Option<u32>) -> Result<Value, String> {
    let api = match req.package {
        Some(_) => Some(api_level(g, api)?),
        None => api,
    };
    let permission = api.is_some_and(|a| a >= np::POST_PERMISSION_API);
    let mut changes = Vec::new();
    if let (Some(component), Some(allow)) = (&req.listener, req.listener_access) {
        run(g, &Command::Listener { component: component.clone(), allow }, np::refusal)?;
        let now = setting(g, np::LISTENERS_SETTING)?;
        let stored = np::expand_component(component);
        if now.iter().any(|c| *c == stored || c == component) != allow {
            return Err(format!("{component} is {} the enabled listeners after the call", if allow { "not in" } else { "still in" }));
        }
        changes.push(json!({"listener": component, "allowed": allow}));
    }
    if let (Some(pkg), Some(allow)) = (&req.package, req.dnd_access) {
        run(g, &Command::Dnd { package: pkg.clone(), allow }, np::refusal)?;
        // Read back from the dump: one that fails is the error, as any read-back's failure is.
        let dump = dump_notification(g)?;
        if dnd_access(g, Some(&dump))?.iter().any(|c| c == pkg) != allow {
            return Err(format!("{pkg} {} do not disturb access after the call", if allow { "doesn't have" } else { "still has" }));
        }
        changes.push(json!({"dnd_access": allow, "bundle_id": pkg}));
    }
    if let (Some(pkg), Some(enabled)) = (&req.package, req.enabled) {
        if permission {
            // From API 33 the permission controller keeps the op in step with the runtime
            // permission, so the permission is what changes posting.
            run(g, &Command::Permission { package: pkg.clone(), grant: enabled }, np::refusal)?;
            let granted = post_granted(g, pkg)?;
            if granted != Some(enabled) {
                let now = granted.map_or("nothing".to_owned(), |g| g.to_string());
                return Err(format!("{} of {pkg} reads granted={now} after the call", np::POST_PERMISSION));
            }
        } else {
            // Enabling puts the op back to its default, which allows posting: an API 30 image
            // stores `allow` for this op as no entry, so a set to `allow` reads back `default`.
            let mode = if enabled { "default" } else { "deny" };
            let o = OpsRequest { package: pkg.clone(), op: Some(POST_OP.into()), mode: Some(mode.into()) };
            app_ops_run(g, &o).map_err(|e| format!("{e} (an app's posting is the {POST_OP} app op, which Android has from API 33)"))?;
        }
        changes.push(json!({"notifications_enabled": enabled, "bundle_id": pkg}));
    }
    let dump = dump_notification(g);
    let mut out = json!({
        "listeners": setting(g, np::LISTENERS_SETTING)?,
        "dnd_access": dnd_access(g, dump.as_deref().ok())?,
        "changes": changes,
    });
    if let Some(pkg) = &req.package {
        out["bundle_id"] = json!(pkg);
        // A read that fails (below API 33 there is no such op) leaves the posting state unknown,
        // with the reason beside it, rather than guessed. The app's importance on its record in
        // `dumpsys notification` counts too: NONE is blocked whatever the op and permission say.
        match &dump {
            Ok(dump) => out["channels"] = json!(np::parse_channels(dump, pkg).iter().map(np::Channel::to_json).collect::<Vec<_>>()),
            Err(e) => {
                out["channels"] = Value::Null;
                out["channels_error"] = json!(e);
            }
        }
        let granted = if permission { post_granted(g, pkg) } else { Ok(None) };
        let read = read_ops(g, pkg, Some(POST_OP)).and_then(|v| Ok((v, granted?, dump?)));
        match read {
            Ok((v, granted, dump)) => {
                let importance = np::app_importance(&dump, pkg);
                out["notifications_enabled"] = json!(np::posting_enabled(&ops::mode_of(&v, POST_OP), granted, importance.as_deref()));
                out["importance"] = json!(importance);
            }
            Err(e) => {
                out["notifications_enabled"] = Value::Null;
                out["notifications_error"] = json!(e);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// An agent that answers each request in turn from `replies`, keeping what it was asked.
    struct Scripted {
        replies: RefCell<Vec<Result<Value, String>>>,
        asked: RefCell<Vec<Value>>,
    }

    impl Scripted {
        fn new(replies: Vec<Result<Value, String>>) -> Scripted {
            Scripted { replies: RefCell::new(replies.into_iter().rev().collect()), asked: RefCell::default() }
        }
    }

    impl Agent for Scripted {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.asked.borrow_mut().push(req.clone());
            self.replies.borrow_mut().pop().unwrap_or_else(|| Err("no more replies".into()))
        }
    }

    fn out(text: &str) -> Result<Value, String> {
        Ok(json!({"ok": true, "output": text, "code": 0}))
    }

    const DENIED: &str = "the settings agent: cmd appops get: java.lang.SecurityException: Permission Denial";

    /// The service files a post after `cmd` returns: the first dump still lists the post it
    /// replaces under the same tag, and the read waits for the new one (#4183, seen on android-36).
    #[test]
    fn a_post_is_read_back_once_the_service_lists_it_not_the_one_it_replaced() {
        let dump = |text: &str| {
            format!(
                "  Notification List:\n    NotificationRecord(0x1: pkg=com.android.shell user=UserHandle{{0}} id=2020 tag=ci importance=3 key=0|com.android.shell|2020|ci|2000: Notification(channel=shell_cmd flags=0x0))\n      extras={{\n        android.text=String ({text})\n      }}\n"
            )
        };
        let req = post_request(&json!({"text": "second", "tag": "ci"})).expect("req");
        let agent = Scripted::new(vec![out(""), out(&dump("first")), out(&dump("first")), out(&dump("second"))]);
        let got = run_native(&agent, |g| post_run(g, &req)).expect("posted");
        assert_eq!(got["notification"]["text"], "second", "{got}");
        assert_eq!(agent.asked.borrow().len(), 4, "the post, then three reads");
        // Never listed: an error that says the post ran.
        let agent = Scripted::new((0..=POST_READS).map(|i| if i == 0 { out("") } else { out(&dump("first")) }).collect());
        let e = run_native(&agent, |g| post_run(g, &req)).expect_err("not listed");
        assert!(e.contains("lists no notification tagged ci with its text"), "{e}");
    }

    /// #5630: a new one, one posted again and one gone, each app's own, and a wait that ends with one.
    #[test]
    fn a_watch_answers_what_the_list_gained_and_lost_after_its_cursor() {
        let dump = |notes: &[(&str, &str, u64)]| {
            let records = notes.iter().map(|(app, tag, at)| {
                format!("    NotificationRecord(0x1: pkg={app} id=1 tag={tag} importance=3 key=0|{app}|1|{tag}|10: Notification(channel=c flags=0x0))\n      mUpdateTimeMs={at}\n")
            });
            out(&format!("  Notification List:\n{}", records.collect::<String>()))
        };
        let ask = |p: Value, replies: Vec<Result<Value, String>>| {
            let agent = Scripted::new(replies);
            let got = run_native(&agent, |g| notifications_watch(g, &watch_request(&p).expect("req"), Duration::ZERO)).expect("read");
            (got, agent.asked.borrow().len())
        };
        let (a, b) = (("a.chat", "x", 5), ("a.mail", "y", 5));
        let (start, _) = ask(json!({"wait_ms": 60_000}), vec![dump(&[a, b])]);
        assert_eq!((&start["added"], &start["removed"]), (&json!([]), &json!([])), "it only starts, without a wait");
        let cursor = start["cursor"].as_str().expect("cursor");
        let (got, reads) =
            ask(json!({"cursor": cursor, "wait_ms": 60_000}), vec![dump(&[a, b]), dump(&[("a.chat", "x", 9), ("a.chat", "z", 9)])]);
        let added: Vec<_> = got["added"].as_array().into_iter().flatten().map(|n| (n["tag"].as_str(), n["again"].as_bool())).collect();
        assert_eq!((added, reads), (vec![(Some("x"), Some(true)), (Some("z"), Some(false))], 2));
        assert_eq!(got["removed"], json!([{"key": "0|a.mail|1|y|10", "bundle_id": "a.mail"}]));
        // Another app's come and go unsaid, and the cursor has them.
        let (none, _) = ask(json!({"cursor": cursor, "bundle_id": "a.none"}), vec![dump(&[a])]);
        assert_eq!((&none["added"], &none["removed"]), (&json!([]), &json!([])));
        let (after, _) = ask(json!({"cursor": none["cursor"]}), vec![dump(&[a])]);
        assert_eq!(after["removed"], json!([]));
        assert!(watch_request(&json!({"cursor": "f3|"})).expect_err("another feed's").contains("notifications_watch"));
        assert!(watch_request(&json!({"wait_ms": "soon"})).expect_err("no number").contains("`wait_ms`"));
    }

    /// A picture is checked on the host, named to `cmd` by its place on the device, and has to be in the notification listed.
    #[test]
    fn a_picture_is_posted_from_the_device_and_read_back() {
        let dir = std::env::temp_dir().join(format!("simee-notification-picture-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let (png, text) = (dir.join("a.bin"), dir.join("b.png"));
        std::fs::write(&png, b"\x89PNG\r\n\x1a\n").expect("png");
        std::fs::write(&text, b"hello").expect("text");
        let ask = |path: &Path| post_request(&json!({"text": "t", "tag": "ci", "picture": path}));
        assert!(ask(&text).expect_err("no picture").contains("PNG, JPEG"));
        assert!(ask(&dir.join("none")).expect_err("no file").starts_with("`picture`: "));
        let req = ask(&png).expect("req");
        let dump = |extra: &str| {
            format!(
                "  Notification List:\n    NotificationRecord(0x1: pkg=com.android.shell id=2020 tag=ci key=k: Notification(channel=shell_cmd flags=0x0))\n      extras={{\n        android.text=String (t)\n{extra}      }}\n"
            )
        };
        let agent = Scripted::new(vec![out(""), out(&dump("")), out(&dump("        android.picture=Bitmap (64x64)\n"))]);
        let got = run_native(&agent, |g| post_run(g, &req)).expect("posted");
        assert_eq!(got["notification"]["picture"], true, "{got}");
        let args = agent.asked.borrow()[0]["args"].to_string();
        assert!(
            args.contains("\"bigpicture\",\"--picture\",\"file:///data/local/tmp/simee-notification-") && args.contains(".png\""),
            "{args}"
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn only_a_security_exception_before_any_change_is_a_refusal() {
        let set = ops_request(&json!({"bundle_id": "com.example.app", "op": "WRITE_SETTINGS", "mode": "allow"})).expect("ok");
        // Refused on the first read: nothing ran, so auto may run stock.
        let agent = Scripted::new(vec![Err(DENIED.into())]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("denied");
        assert_eq!(e, sim_core::backend::refused(DENIED), "marked refused");
        // Refused on the set itself: the service threw before running it, so still a refusal.
        let agent = Scripted::new(vec![out("No operations.\n"), Err(DENIED.replace("get", "set"))]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("set denied");
        assert!(e.starts_with('\u{0}'), "{e:?}");
        // The same exception after the set was sent: it may have run, so it is never retried.
        let agent = Scripted::new(vec![out("No operations.\n"), out(""), Err(DENIED.into())]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("read back denied");
        assert!(e.starts_with(DENIED) && !e.starts_with('\u{0}'), "not marked refused: {e:?}");
        assert!(e.contains("partly applied") && e.contains("appops set"), "{e}");
        // Any other failure, before or after, is never a refusal.
        let agent = Scripted::new(vec![Err("the settings agent: cmd appops get: java.lang.IllegalStateException: busy".into())]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("busy");
        assert!(!e.starts_with('\u{0}'), "{e:?}");
        // A set that ran reads back and reports as stock does; the agent got the command's words.
        let agent = Scripted::new(vec![out("No operations.\n"), out(""), out("WRITE_SETTINGS: allow\n")]);
        let r = run_native(&agent, |g| app_ops_run(g, &set)).expect("set");
        assert_eq!((&r["mode"], &r["previous_mode"], &r["changed"]), (&json!("allow"), &json!("default"), &json!(true)), "{r}");
        let asked = agent.asked.borrow();
        assert_eq!(
            asked[1],
            json!({"op": "svc", "call": "shell", "service": "appops", "args": ["set", "com.example.app", "WRITE_SETTINGS", "allow"]})
        );
    }

    /// A dead agent that stayed dead after its restart ran nothing: refused, so `auto` runs stock.
    /// One that died after a change was applied reports that change instead of a bare error (#4183).
    #[test]
    fn a_dead_agent_is_a_refusal_before_a_change_and_a_partial_change_after_one() {
        let dead = format!("{}the settings agent: cmd appops get: DeadObjectException", sim_android::settings_agent::STALE);
        let set = ops_request(&json!({"bundle_id": "com.example.app", "op": "WRITE_SETTINGS", "mode": "allow"})).expect("ok");
        let agent = Scripted::new(vec![Err(dead.clone())]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("dead");
        assert_eq!(e, sim_core::backend::refused(&dead));
        let agent = Scripted::new(vec![out("No operations.\n"), out(""), Err(dead.clone())]);
        let e = run_native(&agent, |g| app_ops_run(g, &set)).expect_err("died after the set");
        assert!(!e.starts_with('\u{0}'), "stock would set it again: {e:?}");
        assert!(e.contains("DeadObjectException") && e.contains("partly applied") && e.contains("appops set"), "{e}");
    }

    /// Below API 33 enabling an app's posting puts its POST_NOTIFICATION op back to the default
    /// (allowed), which reads back as `default` on an API 30 image, where a set to `allow` also
    /// reads `default` and so failed the read-back; disabling denies it.
    #[test]
    fn below_api_33_enabling_posting_resets_the_op() {
        let req = policy_request(&json!({"bundle_id": "com.example.app", "enabled": true})).expect("ok");
        let none = || Ok(json!({"ok": true, "value": null}));
        let agent = Scripted::new(vec![
            out("POST_NOTIFICATION: deny\n"),
            out(""),
            out("No operations.\n"),
            // A dump without the condition providers' list: the setting is read for dnd_access.
            out("Current Notification Manager state:\n"),
            none(),
            none(),
            out("No operations.\n"),
        ]);
        let r = run_native(&agent, |g| policy_run(g, &req, Some(30))).expect("enabled");
        assert_eq!((&r["notifications_enabled"], &r["changes"][0]["notifications_enabled"]), (&json!(true), &json!(true)), "{r}");
        assert_eq!(agent.asked.borrow()[1]["args"], json!(["set", "com.example.app", "POST_NOTIFICATION", "default"]));
    }

    #[test]
    fn a_policy_change_then_a_refused_read_is_not_a_refusal() {
        let req = policy_request(&json!({"bundle_id": "com.example.app", "dnd_access": true})).expect("ok");
        let denied = "the settings agent: get: java.lang.SecurityException: no";
        let agent = Scripted::new(vec![out(""), Err(denied.into())]);
        let e = run_native(&agent, |g| policy_run(g, &req, Some(36))).expect_err("read back denied");
        // Not marked refused, and it names the change that did run (#4183).
        assert!(e.starts_with(denied) && !e.starts_with('\u{0}'), "{e:?}");
        assert!(e.contains("partly applied") && e.contains("allow_dnd"), "{e}");
        // A non-zero result code is the command's failure, named by its stock line.
        let agent = Scripted::new(vec![Ok(json!({"ok": true, "output": "boom\n", "code": 255}))]);
        let e = run_native(&agent, |g| policy_run(g, &req, Some(36))).expect_err("exit");
        assert_eq!(e, "`cmd notification allow_dnd 'com.example.app'` failed: boom");
    }

    #[test]
    fn app_ops_parameters_are_checked_first() {
        let ok = ops_request(&json!({"bundle_id": "com.example.app", "op": "POST_NOTIFICATION", "mode": "deny"})).expect("ok");
        assert_eq!((ok.op.as_deref(), ok.mode.as_deref()), (Some("POST_NOTIFICATION"), Some("deny")));
        assert!(ops_request(&json!({})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "mode": "allow"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "op": "X", "mode": "allow; reboot"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "com.example.app", "op": "X;reboot"})).is_err());
        assert!(ops_request(&json!({"bundle_id": "x; reboot"})).is_err());
    }

    #[test]
    fn policy_parameters_are_checked_first() {
        assert!(policy_request(&json!({})).is_ok());
        assert!(policy_request(&json!({"enabled": true})).is_err());
        assert!(policy_request(&json!({"bundle_id": "com.example.app", "dnd_access": "yes"})).is_err());
        assert!(policy_request(&json!({"listener": "com.example.app/.S"})).is_err());
        assert!(policy_request(&json!({"listener_access": true})).is_err());
        assert!(policy_request(&json!({"listener": "com.example.app/.S;reboot", "listener_access": true})).is_err());
        let short = policy_request(&json!({"listener": "com.example.app/.S", "listener_access": true})).expect("short name");
        assert_eq!(short.listener.as_deref(), Some("com.example.app/com.example.app.S"), "a short class name is expanded");
    }
}

/// `notifications`' parameters: the app to list, if one.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ListRequest {
    package: Option<String>,
}

pub(crate) fn list_request(p: &Value) -> Result<ListRequest, String> {
    Ok(ListRequest { package: package(p)? })
}

fn active(g: &impl Guest) -> Result<Vec<Notification>, String> {
    Ok(notes::parse(&dump_notification(g)?))
}

/// `notifications` on either path (#2471): `dumpsys notification`'s active list, one app's with `bundle_id`.
pub(crate) fn notifications_run(g: &impl Guest, req: &ListRequest) -> Result<Value, String> {
    let all: Vec<Value> =
        active(g)?.iter().filter(|n| req.package.as_ref().is_none_or(|p| *p == n.package)).map(Notification::to_json).collect();
    Ok(json!({"count": all.len(), "notifications": all}))
}

/// How often a waiting `notifications_watch` reads the list again.
pub(crate) const WATCH_POLL: Duration = Duration::from_millis(500);
/// The longest one call waits, as for the other feeds.
const MAX_WATCH: Duration = Duration::from_secs(60);

/// `notifications_watch`'s parameters: the app, where the caller's reading stands, and the wait.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct WatchRequest {
    package: Option<String>,
    cursor: Option<Cursor>,
    wait: Duration,
}

pub(crate) fn watch_request(p: &Value) -> Result<WatchRequest, String> {
    watch_of(p, package(p)?)
}

/// `notifications_watch`'s parameters on either platform, for the app `package`.
pub(crate) fn watch_of(p: &Value, package: Option<String>) -> Result<WatchRequest, String> {
    let wait = Duration::from_millis(opt_whole(p, "wait_ms")?.unwrap_or(0)).min(MAX_WATCH);
    Ok(WatchRequest { package, cursor: str_param(p, "cursor").map(Cursor::parse).transpose()?, wait })
}

/// `notifications_watch` on either path (#5630): what the list gained and lost after the cursor. The
/// cursor is of the whole list, whatever app is asked for, so a caller can ask for another with it.
fn notifications_watch(g: &impl Guest, req: &WatchRequest, poll: Duration) -> Result<Value, String> {
    watch_list(|| Ok(active(g)?.iter().map(Notification::to_json).collect()), req, poll)
}

/// `notifications_watch` of the list `read` answers, as `notifications` lists it.
pub(crate) fn watch_list(
    mut read: impl FnMut() -> Result<Vec<Value>, String>,
    req: &WatchRequest,
    poll: Duration,
) -> Result<Value, String> {
    let deadline = Instant::now() + req.wait;
    let of_app = |package: Option<&str>| req.package.is_none() || package == req.package.as_deref();
    loop {
        let list = read()?;
        let now = Cursor::of(&list);
        let Some(then) = &req.cursor else {
            return Ok(json!({"cursor": now.encode(), "added": [], "removed": []}));
        };
        let mut added = Vec::new();
        for mut n in list.into_iter().filter(|n| of_app(n["bundle_id"].as_str())) {
            if let Some(how) = then.arrival(&n) {
                n["again"] = json!(how == Arrival::Again);
                added.push(n);
            }
        }
        let gone = then.gone(&now).map(|key| (key, package_of(key))).filter(|(_, package)| of_app(*package));
        let removed: Vec<Value> = gone.map(|(key, package)| json!({"key": key, "bundle_id": package})).collect();
        let left = deadline.saturating_duration_since(Instant::now());
        if !added.is_empty() || !removed.is_empty() || left.is_zero() {
            return Ok(json!({"cursor": now.encode(), "added": added, "removed": removed}));
        }
        std::thread::sleep(poll.min(left));
    }
}

/// `notification_post`'s parameters, checked before anything reaches the device.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct PostRequest {
    tag: String,
    title: Option<String>,
    text: String,
    /// The host's file, and where it is on the device while the post reads it.
    picture: Option<(PathBuf, String)>,
    /// A channel and buttons, which only the agent can post with.
    look: Option<Look>,
}

pub(crate) fn post_request(p: &Value) -> Result<PostRequest, String> {
    if str_param(p, "bundle_id").is_some() {
        return Err(coded(
            "unsupported",
            "`bundle_id` is iOS's: on Android the post is the shell package's own (`push` sends a message to an app)",
        ));
    }
    let text = str_param(p, "text").ok_or("missing `text` (the notification's text)")?;
    let (tag, title, text) = notes::post_args(str_param(p, "tag"), str_param(p, "title"), text)?;
    let picture = str_param(p, "picture").map(|path| picture(Path::new(path))).transpose()?;
    Ok(PostRequest { tag, title, text, picture, look: Look::parse(p)? })
}

fn picture(path: &Path) -> Result<(PathBuf, String), String> {
    let failed = |e| format!("`picture`: {}: {e}", path.display());
    let mut file = std::fs::File::open(path).map_err(failed)?;
    if file.metadata().map_err(failed)?.len() > notes::MAX_PICTURE {
        return Err(format!("`picture` is at most {} MiB", notes::MAX_PICTURE >> 20));
    }
    let mut head = Vec::new();
    file.by_ref().take(16).read_to_end(&mut head).map_err(failed)?;
    let ext = notes::picture_ext(&head)?;
    Ok((path.to_owned(), format!("/data/local/tmp/simee-notification-{}.{ext}", std::process::id())))
}

/// Runs `post` with the request's picture on the device, where the notification service (another
/// user than the shell's) can read it. It loads the picture as it posts, so the file goes after.
fn with_picture(adb: &Adb, req: &PostRequest, post: impl FnOnce() -> Result<Value, String>) -> Result<Value, String> {
    let Some((local, remote)) = &req.picture else { return post() };
    adb.push_file(local, remote, LIMIT)?;
    adb.shell_output(&format!("chmod 644 {remote}"), LIMIT)?;
    let posted = post();
    let _ = adb.shell_output(&format!("rm -f {remote}"), LIMIT);
    posted
}

/// `notification_post` on either path (#2471): `cmd notification post` (the shell's own, as the
/// `com.android.shell` package), or the agent's own post of that package when the request has a
/// channel or buttons, then the notification read back from the dump by its tag. `cmd`
/// exits 0 on failure, so a post that isn't listed afterward is the error.
pub(crate) fn post_run(g: &impl Guest, req: &PostRequest) -> Result<Value, String> {
    let (tag, title, text) = (req.tag.clone(), req.title.clone(), req.text.clone());
    let picture = req.picture.as_ref().map(|(_, on)| on.clone());
    let post = match &req.look {
        None => Command::Post { tag, title, text, picture },
        Some(look) => Command::Notify { tag, title, text, picture, look: look.clone() },
    };
    run(g, &post, np::refusal)?;
    // The service files the post a moment after `cmd` returns: read the dump until it lists this
    // one, not the one it replaced under the same tag (#4183).
    for tries_left in (0..POST_READS).rev() {
        let active = active(g)?;
        let posted = notes::posted(&active, &req.tag, req.title.as_deref(), &req.text);
        let whole = |n: &&Notification| (n.picture || req.picture.is_none()) && req.look.as_ref().is_none_or(|l| l.is_on(n));
        if let Some(n) = posted.filter(whole) {
            return Ok(json!({"tag": req.tag, "notification": n.to_json()}));
        }
        if tries_left > 0 {
            std::thread::sleep(POST_WAIT);
        }
    }
    let with = match (&req.picture, &req.look) {
        (Some(_), None) => "text and picture",
        (_, Some(_)) => "text, channel and buttons",
        _ => "text",
    };
    Err(format!("`{}` ran, but `dumpsys notification` lists no notification tagged {} with its {with}", post.shell_line(), req.tag))
}

/// How many times `notification_post` reads the dump for its post, and the wait between reads.
const POST_READS: u32 = 20;
#[cfg(not(test))]
const POST_WAIT: std::time::Duration = std::time::Duration::from_millis(100);
#[cfg(test)]
const POST_WAIT: std::time::Duration = std::time::Duration::from_millis(1);
