//! The realtime module's call rules: a `realtime.*` call names a declared channel, and a
//! `realtime.send` body fits the send limit on a websocket channel. Ported from AutoMobile's
//! `prototypeChannels.ts` (`prototypeChannelCallError`).

use crate::contract::contract;
use crate::validate::{Failure, fail};
use serde_json::{Map, Value};

type Raw = Map<String, Value>;

/// The channel a call's `channel` argument names: a plain string or a `{value}` literal.
fn selected_channel<'a>(action: &Raw, spec: &'a Value) -> Option<&'a Raw> {
    let selector = action.get("args")?.as_object()?.get("channel")?;
    let id = match selector {
        Value::String(id) => id,
        other => other.as_object()?.get("value")?.as_str()?,
    };
    spec.get("channels")?.as_object()?.get(id)?.as_object()
}

/// A `{value}` body measured as the runtime sends it: a string as is, anything else as JSON.
fn send_body_error(action: &Raw, path: &str) -> Failure {
    let body = action.get("args")?.as_object()?.get("body")?.as_object()?;
    if action.get("call").and_then(Value::as_str) != Some("realtime.send") {
        return None;
    }
    let value = body.get("value")?;
    let bytes = match value {
        Value::String(text) => text.len(),
        other => crate::json::stringify(other).len(),
    };
    (bytes > contract().limits.count("MAX_PROTOTYPE_CHANNEL_SEND_BYTES"))
        .then(|| fail(format!("{path}.args.body.value"), "realtime.send body exceeds the byte limit"))
}

/// The cross-argument checks of a `realtime.*` call (a channel selector is static; the body stays
/// an ordinary value binding).
pub(crate) fn call_error(action: &Raw, path: &str, spec: &Value) -> Failure {
    let call = action.get("call").and_then(Value::as_str)?;
    if !call.starts_with("realtime.") {
        return None;
    }
    let Some(channel) = selected_channel(action, spec) else {
        return Some(fail(format!("{path}.args.channel"), "channel must name a declared channel"));
    };
    send_body_error(action, path).or_else(|| {
        (call == "realtime.send" && channel.get("kind").and_then(Value::as_str) != Some("websocket"))
            .then(|| fail(format!("{path}.call"), "realtime.send requires a websocket channel"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({"channels": {"chat": {"kind": "websocket"}, "feed": {"kind": "sse"}}})
    }

    fn call(args: Value, name: &str) -> Raw {
        json!({"type": "platform", "call": name, "args": args}).as_object().cloned().unwrap_or_default()
    }

    #[test]
    fn an_undeclared_or_dynamic_channel_is_refused() {
        for channel in [json!("nope"), json!({"value": "nope"}), json!({"event": "/c"}), json!({"value": 3})] {
            let action = call(json!({"channel": channel}), "realtime.connect");
            let error = call_error(&action, "root.onTap[0]", &spec()).expect("refused");
            assert_eq!(
                (error.path.as_str(), error.message.as_str()),
                ("root.onTap[0].args.channel", "channel must name a declared channel")
            );
        }
        assert!(call_error(&call(json!({"channel": "chat"}), "realtime.connect"), "p", &spec()).is_none());
        assert!(call_error(&call(json!({}), "haptics.perform"), "p", &spec()).is_none());
    }

    #[test]
    fn a_send_body_is_measured_in_bytes_as_sent() {
        let limit = contract().limits.count("MAX_PROTOTYPE_CHANNEL_SEND_BYTES");
        let send = |body: Value| call_error(&call(json!({"channel": "chat", "body": {"value": body}}), "realtime.send"), "p", &spec());
        assert!(send(json!("x".repeat(limit))).is_none());
        assert_eq!(send(json!("x".repeat(limit + 1))).map(|e| e.path), Some("p.args.body.value".into()));
        // Two bytes per character, and a JSON string carries its quotes.
        assert!(send(json!("é".repeat(limit / 2))).is_none());
        assert!(send(json!("é".repeat(limit / 2 + 1))).is_some());
        assert!(send(json!(["x".repeat(limit - 4)])).is_none());
        assert!(send(json!(["x".repeat(limit - 3)])).is_some());
        // The limit only binds `send`.
        let connect = call(json!({"channel": "chat", "body": {"value": "x".repeat(limit + 1)}}), "realtime.connect");
        assert!(call_error(&connect, "p", &spec()).is_none());
    }

    #[test]
    fn send_needs_a_websocket_channel() {
        let error = call_error(&call(json!({"channel": "feed"}), "realtime.send"), "p", &spec()).expect("refused");
        assert_eq!((error.path.as_str(), error.message.as_str()), ("p.call", "realtime.send requires a websocket channel"));
        assert!(call_error(&call(json!({"channel": "feed"}), "realtime.disconnect"), "p", &spec()).is_none());
    }
}
