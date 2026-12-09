//! `content` on Android (#2476, #2775): a content provider's query, insert, update, delete and
//! call. Two backends (#2428): stock is the guest's `content` command over adb's shell; native is
//! simee's guest agent (`sim_android::settings_agent`, the app_process server `settings` and
//! `intent` use) calling the provider's `IContentProvider` directly, from API 30 (the agent's
//! floor). Both answer the same shape. The parameters, the command's words, the agent's request
//! and the reading of each path's answer are `sim_core::content_provider`'s.

use std::time::Duration;

use serde_json::{Value, json};
use sim_core::content_provider::{self as cp, Request};
use sim_core::settings_provider::User;

/// How long one call may take on either path: a large query on a loaded guest.
const LIMIT: Duration = Duration::from_secs(30);

/// Runs one shell line in the guest: whether it succeeded, and what it printed.
pub(crate) trait Guest {
    fn shell(&self, line: &str) -> Result<(bool, String), String>;
}

impl Guest for sim_android::apps::Adb {
    fn shell(&self, line: &str) -> Result<(bool, String), String> {
        self.shell_output(line, LIMIT)
    }
}

/// Sends one request to simee's guest agent and returns its reply's fields (an `ok: false` reply
/// is an error with the agent's words).
pub(crate) trait Agent {
    fn request(&self, req: &Value) -> Result<Value, String>;
}

/// The native path's agent on a device: its adb, and the Android settings that say where its dex
/// comes from.
pub(crate) struct DeviceAgent<'a> {
    pub adb: sim_android::apps::Adb,
    pub android: &'a sim_android::Android,
}

impl Agent for DeviceAgent<'_> {
    fn request(&self, req: &Value) -> Result<Value, String> {
        self.adb.agent_request(&|| sim_android::settings_agent::local_dex(self.android), req, LIMIT)
    }
}

/// `content`'s native check: the request reads, the device has adb, and this host can supply the
/// agent. Touches no device.
pub(crate) fn native_check<'a>(
    d: &sim_android::Device,
    android: &'a sim_android::Android,
    p: &Value,
) -> Result<(Request, DeviceAgent<'a>), String> {
    let req = Request::parse(p)?;
    let adb = d.adb(android)?;
    sim_android::settings_agent::available(android)?;
    Ok((req, DeviceAgent { adb, android }))
}

/// Adds what every result carries: the action, the uri and what ran.
fn stamp(mut result: Value, req: &Request, command: String) -> Value {
    result["action"] = req.action_name().into();
    result["uri"] = req.uri.clone().into();
    result["command"] = command.into();
    result
}

/// Runs `req` through the agent: the same result as [`run`], with the provider call it made as
/// its `command`.
/// A provider that throws SecurityException refused before acting (the agent calls as shell,
/// stock `content` as its real caller, root under a root adbd), so `auto` runs stock for that call.
pub(crate) fn run_native(agent: &impl Agent, req: &Request) -> Result<Value, String> {
    let call = req.agent_call();
    let denied = format!("{}: java.lang.SecurityException", req.action_name());
    let reply = agent.request(&req.agent_request()).map_err(|e| {
        let why = format!("{call}: {e}");
        if e.contains(&denied) { sim_core::backend::refused(why) } else { why }
    })?;
    let result = cp::agent_json(req, &reply).map_err(|e| format!("{call}: {e}"))?;
    Ok(stamp(result, req, call))
}

/// `user: current` as an id: `content` takes only a number for `--user` (its `current` is a
/// usage error), so the stock path asks `am get-current-user` first.
fn resolve_current(sh: &impl Guest, req: &Request) -> Result<Request, String> {
    if req.user != Some(User::Current) {
        return Ok(req.clone());
    }
    let (_, out) = sh.shell("am get-current-user")?;
    let id = sim_core::android_users::parse_current(&out)
        .ok_or_else(|| format!("`am get-current-user` didn't name the current user: {}", out.trim()))?;
    Ok(Request { user: Some(User::Id(id)), ..req.clone() })
}

/// Runs `req` and returns its result: `{action, uri, command, ...}` with `rows` for a query, and
/// `result` and `bundle` for a call. A failure `content` printed under exit 0 is an error.
pub(crate) fn run(sh: &impl Guest, req: &Request) -> Result<Value, String> {
    let req = resolve_current(sh, req)?;
    let argv = req.argv();
    let line = argv.iter().map(|a| sim_core::intent::quote(a)).collect::<Vec<_>>().join(" ");
    let (ok, out) = sh.shell(&line)?;
    let action = req.action_name();
    if !ok {
        return Err(format!("`{line}` failed: {}", out.trim()));
    }
    if let Some(why) = cp::failure(action, &out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    let result = match action {
        "query" => cp::query_json(&out, req.columns()),
        "call" => cp::call_json(&out),
        _ => json!({"output": out.trim()}),
    };
    Ok(stamp(result, &req, line))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A guest that answers `content` with canned output.
    struct Fake {
        reply: (&'static str, bool),
        ran: RefCell<Vec<String>>,
    }

    impl Guest for Fake {
        fn shell(&self, line: &str) -> Result<(bool, String), String> {
            self.ran.borrow_mut().push(line.to_owned());
            if line == "am get-current-user" {
                return Ok((true, "10\n".to_owned()));
            }
            Ok((self.reply.1, self.reply.0.to_owned()))
        }
    }

    /// An agent that answers with a canned reply and keeps what it was asked.
    struct FakeAgent {
        reply: Result<Value, String>,
        asked: RefCell<Vec<Value>>,
    }

    impl Agent for FakeAgent {
        fn request(&self, req: &Value) -> Result<Value, String> {
            self.asked.borrow_mut().push(req.clone());
            self.reply.clone()
        }
    }

    fn native(reply: Result<Value, String>, p: Value) -> (Result<Value, String>, Vec<Value>) {
        let agent = FakeAgent { reply, asked: RefCell::new(Vec::new()) };
        let r = run_native(&agent, &Request::parse(&p).expect("parses"));
        (r, agent.asked.into_inner())
    }

    #[test]
    fn user_current_runs_as_the_current_users_id_on_stock() {
        let sh = Fake { reply: ("Row: 0 name=a\n", true), ran: RefCell::new(Vec::new()) };
        let r = run(&sh, &Request::parse(&json!({"action": "query", "uri": "content://x/y", "user": "current"})).expect("parses"))
            .expect("runs");
        let ran = sh.ran.into_inner();
        assert_eq!(ran[0], "am get-current-user");
        assert!(ran[1].contains("'--user' '10'"), "{ran:?}");
        assert_eq!(r["command"], ran[1]);
        // An `am` that can't say is an error, not a query as some other user.
        struct NoAm;
        impl Guest for NoAm {
            fn shell(&self, _: &str) -> Result<(bool, String), String> {
                Ok((true, "Unknown command: get-current-user\n".into()))
            }
        }
        let e = run(&NoAm, &Request::parse(&json!({"action": "delete", "uri": "content://x/y", "user": "current"})).expect("parses"))
            .expect_err("refused");
        assert!(e.contains("current user"), "{e}");
    }

    #[test]
    fn the_native_path_answers_as_stock_does() {
        let p = json!({"action": "query", "uri": "content://settings/system", "projection": ["name", "value"], "user": "current"});
        let (r, asked) = native(Ok(json!({"ok": true, "columns": ["name", "value"], "rows": [["a", "1"], ["b", null]]})), p.clone());
        let r = r.expect("runs");
        assert_eq!(asked[0]["op"], "content");
        assert_eq!(asked[0]["user"], -2, "the agent resolves the current user itself");
        let stock = go(("Row: 0 name=a, value=1\nRow: 1 name=b, value=NULL\n", true), p).expect("runs");
        let diffs = sim_core::backend::parity_diff(&r, &stock, crate::backend::parity_ignored("content"));
        assert!(diffs.is_empty(), "{diffs:?}");
        assert_eq!(r["command"], "IContentProvider.query(content://settings/system)");
    }

    #[test]
    fn the_native_paths_writes_and_calls_answer_as_stocks() {
        for (p, reply, out) in [
            (json!({"action": "insert", "uri": "content://x/y", "values": {"a": 1}}), json!({"ok": true, "uri": "content://x/y/3"}), ""),
            (
                json!({"action": "update", "uri": "content://x/y", "values": {"a": 1}, "where": "_id=3"}),
                json!({"ok": true, "count": 1}),
                "",
            ),
            (json!({"action": "delete", "uri": "content://x/y"}), json!({"ok": true, "count": 0}), ""),
        ] {
            let (r, _) = native(Ok(reply), p.clone());
            let stock = go((out, true), p).expect("stock");
            let diffs = sim_core::backend::parity_diff(&r.expect("native"), &stock, crate::backend::parity_ignored("content"));
            assert!(diffs.is_empty(), "{diffs:?}");
        }
        let call = json!({"action": "call", "uri": "content://p", "method": "m", "extras": {"k": "v"}});
        let (r, asked) = native(Ok(json!({"ok": true, "result": "Bundle[{success=true, result=[1]}]"})), call.clone());
        assert_eq!(asked[0]["extras"], json!([{"key": "k", "type": "s", "value": "v"}]));
        let stock = go(("Result: Bundle[{success=true, result=[1]}]\n", true), call).expect("stock");
        assert!(sim_core::backend::parity_diff(&r.expect("native"), &stock, &["command"]).is_empty());
    }

    #[test]
    fn a_native_refusal_names_the_call() {
        let (r, _) = native(
            Err("the settings agent: query: java.lang.SecurityException: Permission Denial".into()),
            json!({"action": "query", "uri": "content://x/y"}),
        );
        let e = r.expect_err("refused");
        let why = "IContentProvider.query(content://x/y): the settings agent: query: java.lang.SecurityException: Permission Denial";
        assert_eq!(e, sim_core::backend::refused(why), "a SecurityException is a refusal before acting: auto may run stock");
        let (r, _) = native(
            Err("the settings agent: delete: java.lang.IllegalStateException: busy".into()),
            json!({"action": "delete", "uri": "content://x/y"}),
        );
        let e = r.expect_err("failed");
        assert!(e.starts_with("IContentProvider.delete(content://x/y): ") && !e.contains('\u{0}'), "any other failure may have run: {e}");
        let (r, _) = native(Ok(json!({"ok": true})), json!({"action": "query", "uri": "content://x/y"}));
        assert!(r.expect_err("malformed").contains("columns"));
    }

    fn go(reply: (&'static str, bool), p: Value) -> Result<Value, String> {
        let sh = Fake { reply, ran: RefCell::new(Vec::new()) };
        run(&sh, &Request::parse(&p)?)
    }

    #[test]
    fn a_query_returns_its_rows_and_the_command_that_ran() {
        let r = go(
            ("Row: 0 name=a, value=1\nRow: 1 name=b, value=NULL\n", true),
            json!({"action": "query", "uri": "content://settings/system", "projection": ["name", "value"]}),
        )
        .expect("runs");
        assert_eq!(r["count"], 2);
        assert_eq!(r["rows"][1], json!({"name": "b", "value": null}));
        assert_eq!(r["columns"], json!(["name", "value"]));
        assert_eq!(r["command"], "'content' 'query' '--uri' 'content://settings/system' '--projection' 'name:value'");
    }

    #[test]
    fn a_failure_printed_under_exit_zero_is_an_error() {
        let e = go(
            ("java.lang.SecurityException: Permission Denial: opening provider\n\tat x\n", true),
            json!({"action": "query", "uri": "content://x/y"}),
        )
        .expect_err("fails");
        assert!(e.contains("Permission Denial") && e.contains("content"), "{e}");
        let e = go(("Error: nope\n", true), json!({"action": "delete", "uri": "content://x/y"})).expect_err("fails");
        assert!(e.contains("Error: nope"), "{e}");
        let e = go(("boom\n", false), json!({"action": "delete", "uri": "content://x/y"})).expect_err("fails");
        assert!(e.contains("boom"), "{e}");
        let e = go(("", true), json!({"action": "query", "uri": "content://x/y"})).expect_err("fails");
        assert!(e.contains("printed nothing"), "{e}");
    }

    #[test]
    fn a_write_that_prints_nothing_succeeded() {
        let r = go(("", true), json!({"action": "insert", "uri": "content://x/y", "values": {"a": 1}})).expect("runs");
        assert_eq!((r["action"].as_str(), r["output"].as_str()), (Some("insert"), Some("")));
    }

    #[test]
    fn a_call_returns_its_bundle() {
        let r = go(("Result: Bundle[{success=true, result=[1]}]\n", true), json!({"action": "call", "uri": "content://p", "method": "m"}))
            .expect("runs");
        assert_eq!(r["bundle"]["success"], "true");
    }

    #[test]
    fn a_hostile_value_is_one_quoted_word() {
        let r = go(("", true), json!({"action": "delete", "uri": "content://x/y", "where": "a'; reboot; '"})).expect("runs");
        assert!(r["command"].as_str().expect("line").ends_with(r#"'--where' 'a'\''; reboot; '\'''"#), "{r}");
    }
}
