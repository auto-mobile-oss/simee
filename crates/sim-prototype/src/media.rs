//! The media module's call rule, ported from AutoMobile's `prototypeMedia.ts`: a literal `player`
//! argument of a `media.*` call names a declared player (`platform.rs` collects them).

use crate::validate::{Failure, fail};
use serde_json::{Map, Value};
use std::collections::BTreeSet;

type Raw = Map<String, Value>;

/// A `media.*` call whose literal `player` argument names no declared player.
pub(crate) fn call_error(action: &Raw, path: &str, players: &BTreeSet<&str>) -> Failure {
    if !action.get("call").and_then(Value::as_str)?.starts_with("media.") {
        return None;
    }
    let player = action.get("args")?.get("player")?.get("value")?.as_str()?;
    (!players.contains(player)).then(|| fail(format!("{path}.args.player.value"), "Unknown media player"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_literal_unknown_player_is_refused() {
        let set: BTreeSet<&str> = ["main", "inline"].into_iter().collect();
        let call = |name: &str, player: Value| {
            json!({"type": "platform", "call": name, "args": {"player": player}}).as_object().cloned().unwrap_or_default()
        };
        let error = call_error(&call("media.play", json!({"value": "ghost"})), "p", &set).expect("refused");
        assert_eq!((error.path.as_str(), error.message.as_str()), ("p.args.player.value", "Unknown media player"));
        assert!(call_error(&call("media.play", json!({"value": "main"})), "p", &set).is_none());
        assert!(call_error(&call("media.play", json!({"event": "/player"})), "p", &set).is_none());
        assert!(call_error(&call("haptics.perform", json!({"value": "ghost"})), "p", &set).is_none());
    }
}
