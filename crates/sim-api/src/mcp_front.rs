//! The MCP front beside a socket server (`simee serve --mcp-http`, #5460): one process with both, so
//! `session_open {mcp}` on the socket gets its endpoint from the MCP listener here, and
//! `session_close` ends it (and `session_token` narrows it, #5506). The front lives above this crate (`simee-mcp`), which registers it
//! before the socket serves. It wraps the whole call, so the token it adds to a reply is in no call
//! trace, session record or receipt.

use std::sync::{Arc, OnceLock};
use std::time::Duration;

use serde_json::Value;

/// Runs a method as the socket would have.
pub type CallMethod<'a> = &'a mut dyn FnMut(&str, &Value) -> Result<Value, String>;

/// An MCP listener in this process.
pub trait McpFront: Send + Sync {
    /// Runs `session_open`, `session_token` or `session_close` through `call`, minting or ending the session's tokens.
    fn call(&self, method: &str, params: &Value, call: CallMethod<'_>) -> Result<Value, String>;

    /// Waits up to `limit` for the MCP calls in flight at a shutdown; whether they all ended.
    fn drain(&self, limit: Duration) -> bool;
}

static FRONT: OnceLock<Arc<dyn McpFront>> = OnceLock::new();

/// Makes `front` this process's MCP front, for the sockets it serves. The first call wins.
pub fn set_mcp_front(front: Arc<dyn McpFront>) {
    let _ = FRONT.set(front);
}

pub(crate) fn front() -> Option<&'static dyn McpFront> {
    FRONT.get().map(|f| &**f)
}

/// Runs a socket's call, through `front` where it is one of the front's.
pub(crate) fn run(front: Option<&dyn McpFront>, method: &str, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
    match front {
        Some(front) if matches!(method, "session_open" | "session_token" | "session_close") => front.call(method, params, call),
        _ => call(method, params),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    struct Marks;

    impl McpFront for Marks {
        fn call(&self, method: &str, params: &Value, call: CallMethod<'_>) -> Result<Value, String> {
            let mut answer = call(method, params)?;
            answer["fronted"] = json!(true);
            Ok(answer)
        }

        fn drain(&self, _: Duration) -> bool {
            true
        }
    }

    #[test]
    fn only_what_makes_or_ends_a_token_goes_through_the_front() {
        let mut call = |method: &str, params: &Value| Ok(json!({"method": method, "params": params}));
        for (method, fronted) in
            [("session_open", true), ("session_token", true), ("session_close", true), ("session_heartbeat", false), ("tap", false)]
        {
            let answer = run(Some(&Marks), method, &json!({"a": 1}), &mut call).expect("runs");
            assert_eq!((answer["method"] == method, answer["fronted"] == true, &answer["params"]), (true, fronted, &json!({"a": 1})));
            assert!(run(None, method, &json!({}), &mut call).expect("runs")["fronted"].is_null());
        }
    }
}
