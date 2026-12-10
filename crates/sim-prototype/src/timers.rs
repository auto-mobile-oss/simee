//! Timer actions, ported from AutoMobile's `prototypeTimers.ts` (`prototypeTimersError`): a
//! `maxRuns` needs `everyMs`, and a spec starts at most `MAX_PROTOTYPE_TIMERS` distinct ids.

use crate::validate::{Failure, Located, fail};
use serde_json::Value;
use std::collections::BTreeSet;

pub(crate) fn timer_errors(actions: &[Located<'_>], max_timers: usize) -> Failure {
    let mut ids: BTreeSet<&str> = BTreeSet::new();
    for Located { value, path } in actions {
        if value.get("type").and_then(Value::as_str) != Some("startTimer") {
            continue;
        }
        if value.contains_key("maxRuns") && !value.contains_key("everyMs") {
            return Some(fail(format!("{path}.maxRuns"), "maxRuns requires everyMs"));
        }
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            ids.insert(id);
        }
        if ids.len() > max_timers {
            return Some(fail(format!("{path}.id"), "Too many distinct timer ids"));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn run(actions: &[Value], max: usize) -> Option<(String, String)> {
        let located: Vec<Located<'_>> = actions
            .iter()
            .enumerate()
            .filter_map(|(i, a)| Some(Located { value: a.as_object()?, path: format!("root.onTap[{i}]") }))
            .collect();
        timer_errors(&located, max).map(|e| (e.path, e.message))
    }

    #[test]
    fn max_runs_needs_every_ms() {
        let start = json!({"type": "startTimer", "id": "t", "afterMs": 100, "maxRuns": 3});
        assert_eq!(run(&[start], 8), Some(("root.onTap[0].maxRuns".into(), "maxRuns requires everyMs".into())));
        assert_eq!(run(&[json!({"type": "startTimer", "id": "t", "everyMs": 100, "maxRuns": 3})], 8), None);
    }

    #[test]
    fn distinct_ids_are_capped_and_a_restart_is_not_new() {
        let start = |id: &str| json!({"type": "startTimer", "id": id, "afterMs": 100});
        let ids: Vec<Value> = ["a", "b", "a", "c"].into_iter().map(start).collect();
        assert_eq!(run(&ids, 3), None);
        assert_eq!(run(&ids, 2), Some(("root.onTap[3].id".into(), "Too many distinct timer ids".into())));
        // Other action types never count.
        assert_eq!(run(&[json!({"type": "cancelTimer", "id": "z"}), start("a")], 1), None);
    }
}
