//! What a host may inject into a shown prototype (#4049), a port of AutoMobile's
//! `prototypePlatformSimulation.ts` and `prototypePlatformOutcomes.ts`: a platform event with its data, or
//! the outcome of the next platform call. Each is checked before anything reaches the device.

use serde_json::{Map, Value, json};

use crate::contract::contract;
use crate::media_item;

/// The codes a platform call can fail with.
pub const PLATFORM_ERROR_CODES: [&str; 8] =
    ["unsupported", "unavailable", "permission_denied", "invalid_args", "cancelled", "timeout", "too_many_in_flight", "platform_error"];

/// The longest clock step one call takes, in milliseconds: a week, the longest a scheduled notification waits.
pub const MAX_ADVANCE_MS: u64 = 604_800_000;

/// The longest step a runtime takes in one message, in milliseconds.
pub const ADVANCE_STEP_MS: u64 = 3_600_000;

/// The event a simulated push is delivered as (#4093). Its data is the push.
pub const PUSH_EVENT: &str = "notifications.push";

/// The steps a clock step of `ms` is sent as.
pub fn advance_steps(ms: u64) -> impl Iterator<Item = u64> {
    (0..ms.div_ceil(ADVANCE_STEP_MS)).map(move |n| (ms - n * ADVANCE_STEP_MS).min(ADVANCE_STEP_MS))
}

/// What a delivered event or outcome may weigh as compact JSON, so the runtime never cuts it.
fn budget() -> usize {
    let limits = contract().raw.get("limits");
    limits
        .and_then(|l| l.get("MAX_PROTOTYPE_EMIT_PAYLOAD_BYTES"))
        .and_then(Value::as_u64)
        .and_then(|n| usize::try_from(n).ok())
        .unwrap_or(4096)
}

/// Whether the contract's module `name` starts with has `member` under `table` (`calls` or `events`).
fn known(name: &str, table: &str) -> bool {
    let Some((module, member)) = name.split_once('.') else { return false };
    let modules = contract().raw.get("platformModules");
    modules.and_then(|m| m.get(module)).and_then(|m| m.get(table)).and_then(|t| t.get(member)).is_some()
}

/// Whether `event` with `data` may be delivered to a prototype.
pub fn check_event(event: &str, data: &Value) -> Result<(), String> {
    if !known(event, "events") {
        return Err(format!(
            "unknown platform event `{event}`: use <module>.<event> of the prototype contract, for example location.updated"
        ));
    }
    let Some(fields) = data.as_object() else {
        return Err("`data` must be a JSON object, the event's payload".into());
    };
    if event == PUSH_EVENT {
        return check_push(data, fields);
    }
    let bytes = json!({"event": event, "data": data, "simulated": true}).to_string().len();
    let most = budget();
    if bytes > most {
        return Err(format!("the event is {bytes} bytes as the prototype gets it, over the {most}-byte limit; send less `data`"));
    }
    if event == "commerce.entitlementsChanged" && !entitlement_change(fields) {
        return Err("`data` for commerce.entitlementsChanged is {productId, change: renew|expire|refund|gracePeriod|billingRetry}, or \
                    {transactionId, resolution: approved|declined} for a pending or deferred purchase"
            .into());
    }
    crate::ble::check_event(event, fields).map_err(|e| format!("`data`: {e}"))
}

/// The most a push weighs as compact JSON, in bytes: APNs' own limit.
const MAX_PUSH_BYTES: usize = 4096;

/// Whether `push` is one a device takes: `{type, data?, notification?}`, a port of AutoMobile's `prototypePush.ts`.
fn check_push(push: &Value, fields: &Map<String, Value>) -> Result<(), String> {
    let shape = "`data` for notifications.push is {type, data?: an object, notification?: {title, body?, channel?, group?, badge?}}";
    let key = |v: &Value| v.as_str().is_some_and(crate::template::state_key);
    let text = |v: &Value, most: usize| v.as_str().is_some_and(|s| s.encode_utf16().count() <= most);
    if let Some(extra) = fields.keys().find(|k| !matches!(k.as_str(), "type" | "data" | "notification")) {
        return Err(format!("{shape}; it has `{extra}`"));
    }
    if !fields.get("type").is_some_and(key) {
        return Err(format!("{shape}; `type` is a name such as `message` (letters, digits and _)"));
    }
    if fields.get("data").is_some_and(|d| !d.is_object()) {
        return Err(format!("{shape}; its own `data` is not an object"));
    }
    if let Some(alert) = fields.get("notification") {
        let alert = alert.as_object().ok_or_else(|| format!("{shape}; `notification` is not an object"))?;
        if !alert.contains_key("title") {
            return Err(format!("{shape}; `notification` has no `title`"));
        }
        for (name, value) in alert {
            let ok = match name.as_str() {
                "title" => text(value, 128) && value.as_str().is_some_and(|s| !s.trim().is_empty()),
                "body" => text(value, 1024),
                "group" => text(value, 128),
                "channel" => key(value),
                "badge" => value.as_u64().is_some_and(|n| n <= 9999),
                _ => return Err(format!("{shape}; `notification` has `{name}`")),
            };
            if !ok {
                return Err(format!(
                    "`notification.{name}` of the push is not valid: `title` is 1 to 128 characters, `body` up to 1024, `group` up to 128, \
                     `channel` a declared channel's id, `badge` 0 to 9999"
                ));
            }
        }
    }
    let bytes = push.to_string().len();
    if bytes > MAX_PUSH_BYTES {
        return Err(format!("the push is {bytes} bytes, over the {MAX_PUSH_BYTES}-byte limit APNs has too; send less `data`"));
    }
    Ok(())
}

/// `push` (one [`check_event`] took) as the APNs payload a closed iOS app's prototype `id` is reached by. The app
/// reads `prototypePushData` when the notification is tapped. `notification` names this one among the app's.
pub fn apns(id: &str, push: &Value, notification: &str) -> Result<Value, String> {
    let alert = push
        .get("notification")
        .and_then(Value::as_object)
        .ok_or("the prototype isn't running where this server reaches it, and a push without a `notification` has nothing to show")?;
    let mut aps =
        json!({"alert": {"title": alert["title"], "body": alert.get("body").cloned().unwrap_or_else(|| json!(""))}, "sound": "default"});
    for (from, to) in [("badge", "badge"), ("group", "thread-id")] {
        if let Some(value) = alert.get(from) {
            aps[to] = value.clone();
        }
    }
    let data = push.get("data").cloned().unwrap_or_else(|| json!({}));
    let mut out = json!({"aps": aps, "prototypeId": id, "notificationId": notification, "prototypePushData": data.to_string()});
    if let Some(channel) = alert.get("channel") {
        out["channel"] = channel.clone();
    }
    let bytes = out.to_string().len();
    if bytes > MAX_PUSH_BYTES {
        return Err(format!("the push is {bytes} bytes as APNs takes it, over its {MAX_PUSH_BYTES}-byte limit; send less `data`"));
    }
    Ok(out)
}

/// What the fake store takes from a host; whether the product is held, or the transaction open, is the
/// device's to say.
fn entitlement_change(data: &Map<String, Value>) -> bool {
    let one_of = |id: &str, field: &str, values: &[&str]| {
        data.get(id).is_some_and(Value::is_string) && data.get(field).and_then(Value::as_str).is_some_and(|v| values.contains(&v))
    };
    data.len() == 2
        && (one_of("productId", "change", &["renew", "expire", "refund", "gracePeriod", "billingRetry"])
            || one_of("transactionId", "resolution", &["approved", "declined"]))
}

/// Whether `outcome` may answer the next `call`: `{result}` or `{error: {code, message?}}`.
pub fn check_outcome(call: &str, outcome: &Value) -> Result<(), String> {
    if !known(call, "calls") {
        return Err(format!("unknown platform call `{call}`: use <module>.<call> of the prototype contract, for example share.open"));
    }
    let shape = || {
        format!("`outcome` is {{result: any JSON}} or {{error: {{code, message?}}}}, with code one of {}", PLATFORM_ERROR_CODES.join(", "))
    };
    let one = outcome.as_object().filter(|o| o.len() == 1).ok_or_else(shape)?;
    if let Some(result) = one.get("result") {
        if media_item::most_files(call).is_some() {
            // Paths stay on the host, so the device's limit isn't theirs.
            return media_item::result_files(call, result).map(drop);
        }
        result_error(call, result).map_or(Ok(()), Err)?;
    } else {
        let error = one.get("error").and_then(Value::as_object).ok_or_else(shape)?;
        let code = error.get("code").and_then(Value::as_str).is_some_and(|c| PLATFORM_ERROR_CODES.contains(&c));
        let message = error.get("message").is_none_or(|m| m.as_str().is_some_and(|m| m.encode_utf16().count() <= 200));
        if !code || !message || error.keys().any(|k| k != "code" && k != "message") {
            return Err(shape() + ", and a message of at most 200 characters");
        }
    }
    let (bytes, most) = (outcome.to_string().len(), budget());
    if bytes > most {
        return Err(format!("the outcome is {bytes} bytes, over the {most}-byte limit"));
    }
    Ok(())
}

/// Why a result can't stand for `call`'s, for the calls with one of their own.
fn result_error(call: &str, result: &Value) -> Option<String> {
    match call {
        "share.open" => {
            let ok = |r: &Map<String, Value>| {
                matches!(r.get("outcome").and_then(Value::as_str), Some("shared" | "unknown"))
                    && r.get("target").is_none_or(|t| t.as_str().is_some_and(|t| (1..=256).contains(&t.encode_utf16().count())))
                    && r.keys().all(|k| k == "outcome" || k == "target")
            };
            (!result.as_object().is_some_and(ok)).then(|| {
                "a share.open result is {outcome: \"shared\" or \"unknown\", target?}; for a cancel, give {error: {code: \"cancelled\"}}".into()
            })
        }
        // The device looks the account up in the spec and signs it in, so a result says who and no more.
        "auth.signIn" => {
            let ok = |r: &Map<String, Value>| r.len() == 1 && r.get("userId").is_some_and(Value::is_string);
            (!result.as_object().is_some_and(ok)).then(|| {
                "an auth.signIn result is {userId: an id in the spec's auth.accounts}; for a cancel, give {error: {code: \"cancelled\"}}".into()
            })
        }
        "commerce.purchase" => {
            let ok = |r: &Map<String, Value>| {
                matches!(r.get("status").and_then(Value::as_str), Some("purchased" | "deferred" | "pending"))
                    && r.get("transactionId").is_none_or(|t| t.as_str().is_some_and(|t| (1..=64).contains(&t.encode_utf16().count())))
                    && r.keys().all(|k| k == "status" || k == "transactionId")
            };
            (!result.as_object().is_some_and(ok)).then(|| {
                "a commerce.purchase result is {status: \"purchased\", \"deferred\" or \"pending\", transactionId?}; for a failed one, give {error: {code: \"cancelled\" or \"platform_error\", message?}}".into()
            })
        }
        // The device answers with what it holds, so a result can't name entitlements.
        "commerce.restore" => (!result.as_object().is_some_and(Map::is_empty)).then(|| {
            "a commerce.restore result is {}: the device restores what it holds; change that with event commerce.entitlementsChanged".into()
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn an_event_is_one_the_contract_has_with_an_object_that_fits() {
        check_event("location.updated", &json!({"latitude": 1})).unwrap();
        let alert = json!({"title": "Ada", "body": "Hi", "channel": "chat", "group": "g", "badge": 1});
        for push in
            [json!({"type": "m"}), json!({"type": "m", "data": {"x": "y".repeat(4060)}}), json!({"type": "m", "notification": alert})]
        {
            check_event("notifications.push", &push).unwrap();
        }
        for data in [json!({"productId": "pro", "change": "renew"}), json!({"transactionId": "t1", "resolution": "declined"})] {
            check_event("commerce.entitlementsChanged", &data).unwrap();
        }
        for (event, data, want) in [
            ("location.moved", json!({}), "unknown platform event"),
            ("location", json!({}), "unknown platform event"),
            ("share.open", json!({}), "unknown platform event"),
            ("battery.changed", json!([1]), "JSON object"),
            ("battery.changed", json!({"x": "y".repeat(4096)}), "over the 4096-byte limit"),
            ("commerce.entitlementsChanged", json!({}), "is {productId, change"),
            ("commerce.entitlementsChanged", json!({"productId": "pro", "change": "purchased"}), "is {productId, change"),
            ("commerce.entitlementsChanged", json!({"productId": "pro", "change": "renew", "receipt": "r"}), "is {productId, change"),
            ("commerce.entitlementsChanged", json!({"transactionId": "t1", "resolution": "maybe"}), "is {productId, change"),
            ("ble.adapter", json!({"peripherals": [{"id": "x"}]}), "`data`: peripherals[0].name must be"),
            ("notifications.push", json!({}), "`type` is a name"),
            ("notifications.push", json!({"type": "a b"}), "`type` is a name"),
            ("notifications.push", json!({"type": "m", "to": 1}), "it has `to`"),
            ("notifications.push", json!({"type": "m", "data": 1}), "not an object"),
            ("notifications.push", json!({"type": "m", "notification": 1}), "`notification` is not an object"),
            ("notifications.push", json!({"type": "m", "notification": {"body": "b"}}), "has no `title`"),
            ("notifications.push", json!({"type": "m", "notification": {"title": " "}}), "`notification.title`"),
            ("notifications.push", json!({"type": "m", "notification": {"title": "t", "badge": 10000}}), "`notification.badge`"),
            ("notifications.push", json!({"type": "m", "notification": {"title": "t", "sound": "x"}}), "has `sound`"),
            ("notifications.push", json!({"type": "m", "data": {"x": "y".repeat(4096)}}), "over the 4096-byte limit"),
        ] {
            let e = check_event(event, &data).unwrap_err();
            assert!(e.contains(want), "{event}: {e}");
        }
    }

    #[test]
    fn an_outcome_is_one_result_or_one_known_error() {
        // `/a.png` has no drive, so it isn't absolute on Windows.
        let at = |name: String| std::env::temp_dir().join(name);
        for (call, outcome) in [
            ("commerce.purchase", json!({"result": {"status": "purchased"}})),
            ("commerce.purchase", json!({"result": {"status": "pending", "transactionId": "t1"}})),
            ("commerce.purchase", json!({"error": {"code": "platform_error", "message": "declined"}})),
            ("commerce.restore", json!({"result": {}})),
            ("test.echo", json!({"result": null})),
            ("share.open", json!({"result": {"outcome": "shared", "target": "Mail"}})),
            ("mediaLibrary.pick", json!({"result": {"files": vec![at(format!("{}.png", "p".repeat(100))); 64]}})),
            ("camera.capture", json!({"error": {"code": "cancelled"}})),
            ("auth.signIn", json!({"result": {"userId": "u2"}})),
            ("auth.signIn", json!({"error": {"code": "unavailable"}})),
            ("auth.signOut", json!({"result": {}})),
            ("biometric.authenticate", json!({"error": {"code": "permission_denied", "message": "no"}})),
        ] {
            check_outcome(call, &outcome).unwrap();
        }
        for (call, outcome, want) in [
            ("share.close", json!({"result": 1}), "unknown platform call"),
            ("test.echo", json!({}), "`outcome` is"),
            ("test.echo", json!({"result": 1, "error": {"code": "timeout"}}), "`outcome` is"),
            ("test.echo", json!({"error": {"code": "broken"}}), "code one of"),
            ("test.echo", json!({"error": {"code": "timeout", "message": "m".repeat(201)}}), "200 characters"),
            ("test.echo", json!({"result": "r".repeat(4096)}), "over the 4096-byte limit"),
            ("share.open", json!({"result": {"outcome": "shared", "simulated": true}}), "share.open result"),
            ("mediaLibrary.pick", json!({"result": {"files": [at("a.gif".into())]}}), "1 to 64 absolute paths"),
            ("auth.signIn", json!({"result": {"userId": "u2", "token": "t"}}), "auth.signIn result"),
            ("auth.signIn", json!({"result": {"userId": 2}}), "auth.signIn result"),
            ("commerce.purchase", json!({"result": {"status": "declined"}}), "commerce.purchase result"),
            ("commerce.purchase", json!({"result": {"status": "pending", "transactionId": ""}}), "commerce.purchase result"),
            ("commerce.purchase", json!({"result": {"status": "purchased", "receipt": "r"}}), "commerce.purchase result"),
            ("commerce.restore", json!({"result": {"entitlements": {"pro": "active"}}}), "commerce.restore result"),
        ] {
            let e = check_outcome(call, &outcome).unwrap_err();
            assert!(e.contains(want), "{call} {outcome}: {e}");
        }
    }

    #[test]
    fn a_push_for_a_closed_ios_app_keeps_its_data_beside_the_alert() {
        let push = json!({"type": "message", "data": {"sender": "Ada"}, "notification": {"title": "Ada", "body": "Hi", "channel": "chat", "group": "g", "badge": 2}});
        let want = json!({"aps": {"alert": {"title": "Ada", "body": "Hi"}, "sound": "default", "badge": 2, "thread-id": "g"},
            "prototypeId": "home", "notificationId": "push-1", "channel": "chat", "prototypePushData": "{\"sender\":\"Ada\"}"});
        assert_eq!(apns("home", &push, "push-1").unwrap(), want);
        let bare = apns("home", &json!({"type": "a", "notification": {"title": "T"}}), "p").unwrap();
        assert_eq!((&bare["aps"]["alert"]["body"], &bare["prototypePushData"]), (&json!(""), &json!("{}")));
        assert!(apns("home", &json!({"type": "a"}), "p").unwrap_err().contains("nothing to show"));
        let long = json!({"type": "a", "data": {"x": "y".repeat(4000)}, "notification": {"title": "T"}});
        assert!(apns("home", &long, "p").unwrap_err().contains("as APNs takes it"));
    }
}
