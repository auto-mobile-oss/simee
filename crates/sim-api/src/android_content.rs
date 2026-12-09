//! `content` on Android (#2476): a content provider's query, insert, update, delete and call over
//! the guest's `content` command. Two backends (#2428): stock is adb's shell; native, the app_process
//! server's `ContentResolver`, isn't built yet (`backend::DECLARED` says missing), so `auto` runs
//! stock. The parameters, the command's words and the reading of its output are
//! `sim_core::content_provider`'s.

use serde_json::{Value, json};
use sim_core::content_provider::{self as cp, Request};

/// Runs one shell line in the guest: whether it succeeded, and what it printed.
pub(crate) trait Guest {
    fn shell(&self, line: &str) -> Result<(bool, String), String>;
}

impl Guest for sim_android::apps::Adb {
    fn shell(&self, line: &str) -> Result<(bool, String), String> {
        self.shell_output(line, std::time::Duration::from_secs(30))
    }
}

/// Runs `req` and returns its result: `{action, uri, command, ...}` with `rows` for a query, and
/// `result` and `bundle` for a call. A failure `content` printed under exit 0 is an error.
pub(crate) fn run(sh: &impl Guest, req: &Request) -> Result<Value, String> {
    let argv = req.argv();
    let line = argv.iter().map(|a| sim_core::intent::quote(a)).collect::<Vec<_>>().join(" ");
    let (ok, out) = sh.shell(&line)?;
    let action = argv[1].as_str();
    if !ok {
        return Err(format!("`{line}` failed: {}", out.trim()));
    }
    if let Some(why) = cp::failure(action, &out) {
        return Err(format!("`{line}` failed: {why}"));
    }
    let mut result = match action {
        "query" => cp::query_json(&out, req.columns()),
        "call" => cp::call_json(&out),
        _ => json!({"output": out.trim()}),
    };
    result["action"] = action.into();
    result["uri"] = req.uri.clone().into();
    result["command"] = line.into();
    Ok(result)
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
            Ok((self.reply.1, self.reply.0.to_owned()))
        }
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
