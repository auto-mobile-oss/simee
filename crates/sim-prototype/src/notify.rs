//! The notifications module's call rules, ported from AutoMobile's `prototypeNotifications.ts`: a
//! literal `notifications.post` or `.schedule` channel names a declared channel and its action
//! ids are unique, and `notifications.cancel` names exactly one target.

use crate::platform_blocks::{duplicate_id, same_value};
use crate::validate::{Failure, fail};
use serde_json::{Map, Value};

type Raw = Map<String, Value>;

fn declared_channels(spec: &Value) -> &[Value] {
    spec.get("notifications").and_then(|n| n.get("channels")).and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default()
}

/// Cross-argument checks for `notifications.post`, `.schedule` and `.cancel` calls. A bound
/// channel or action list is the runtime's to check once it resolves.
pub(crate) fn call_error(action: &Raw, path: &str, spec: &Value) -> Failure {
    let empty = Raw::new();
    let args = action.get("args").and_then(Value::as_object).unwrap_or(&empty);
    match action.get("call").and_then(Value::as_str)? {
        "notifications.cancel" => {
            let targets = ["id", "group", "all"].iter().filter(|name| args.contains_key(**name)).count();
            (targets != 1).then(|| fail(format!("{path}.args"), "notifications.cancel takes exactly one of id, group or all"))
        }
        "notifications.post" | "notifications.schedule" => post_error(args, path, spec),
        _ => None,
    }
}

fn post_error(args: &Raw, path: &str, spec: &Value) -> Failure {
    let channel = args.get("channel").and_then(Value::as_object).and_then(|c| c.get("value")).and_then(Value::as_str);
    if let Some(channel) = channel {
        let declared = declared_channels(spec).iter().any(|c| same_value(c.get("id"), Some(&Value::String(channel.to_owned()))));
        if !declared {
            return Some(fail(format!("{path}.args.channel.value"), "Undeclared notification channel"));
        }
    }
    let actions = args.get("actions").and_then(Value::as_object).and_then(|a| a.get("value")).and_then(Value::as_array);
    duplicate_id(actions.map(Vec::as_slice).unwrap_or_default())
        .map(|index| fail(format!("{path}.args.actions.value[{index}].id"), "Duplicate action id"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn spec() -> Value {
        json!({"notifications": {"channels": [{"id": "messages"}, {"name": "no id"}]}})
    }

    fn call(name: &str, args: Value) -> Raw {
        json!({"type": "platform", "call": name, "args": args}).as_object().cloned().unwrap_or_default()
    }

    fn message(action: &Raw) -> Option<(String, String)> {
        call_error(action, "p", &spec()).map(|e| (e.path, e.message))
    }

    #[test]
    fn cancel_takes_exactly_one_target() {
        let expected = Some(("p.args".to_owned(), "notifications.cancel takes exactly one of id, group or all".to_owned()));
        assert_eq!(message(&call("notifications.cancel", json!({}))), expected);
        assert_eq!(message(&call("notifications.cancel", json!({"id": {"value": "a"}, "all": {"value": true}}))), expected);
        assert_eq!(message(&call("notifications.cancel", json!({"group": {"value": "g"}}))), None);
    }

    #[test]
    fn post_and_schedule_name_a_declared_channel() {
        for name in ["notifications.post", "notifications.schedule"] {
            let undeclared = message(&call(name, json!({"channel": {"value": "promos"}})));
            assert_eq!(undeclared, Some(("p.args.channel.value".to_owned(), "Undeclared notification channel".to_owned())));
            assert_eq!(message(&call(name, json!({"channel": {"value": "messages"}}))), None);
            // A bound channel resolves at runtime.
            assert_eq!(message(&call(name, json!({"channel": {"state": "which"}}))), None);
        }
        assert!(call_error(&call("notifications.post", json!({"channel": {"value": "x"}})), "p", &json!({})).is_some());
    }

    #[test]
    fn action_ids_are_unique() {
        let actions = json!({"actions": {"value": [{"id": "a"}, {"id": "b"}, {"id": "a"}]}});
        assert_eq!(
            message(&call("notifications.post", actions)),
            Some(("p.args.actions.value[2].id".to_owned(), "Duplicate action id".to_owned()))
        );
        assert_eq!(message(&call("notifications.post", json!({"actions": {"value": [{"id": "a"}, {"id": "b"}]}}))), None);
        assert_eq!(message(&call("notifications.post", json!({"actions": {"value": "text"}}))), None);
    }
}
