//! Chat lists, ported from AutoMobile's `prototypeChatScroll.ts` (`prototypeChatScrollError`): the
//! chat options (`reverse`, `stickToEnd`, `atEndKey`, `onStartReached`) need a vertical scroll, and
//! a `scrollTo` names exactly one scroll by `id`.

use crate::validate::{Failure, Located, fail};
use serde_json::Value;
use std::collections::HashMap;

const OPTIONS: [&str; 4] = ["reverse", "stickToEnd", "atEndKey", "onStartReached"];

pub(crate) fn chat_scroll_errors(nodes: &[Located<'_>], actions: &[Located<'_>]) -> Failure {
    let mut ids: HashMap<&str, usize> = HashMap::new();
    for Located { value, path } in nodes {
        if value.get("type").and_then(Value::as_str) != Some("scroll") {
            continue;
        }
        if let Some(option) = OPTIONS.iter().find(|option| value.contains_key(**option))
            && value.get("axis").and_then(Value::as_str) == Some("horizontal")
        {
            return Some(fail(format!("{path}.{option}"), "Chat scroll options need a vertical scroll"));
        }
        if let Some(id) = value.get("id").and_then(Value::as_str) {
            *ids.entry(id).or_default() += 1;
        }
    }
    for Located { value, path } in actions {
        let Some(scroll) =
            value.get("scroll").and_then(Value::as_str).filter(|_| value.get("type").and_then(Value::as_str) == Some("scrollTo"))
        else {
            continue;
        };
        match ids.get(scroll).copied().unwrap_or_default() {
            1 => {}
            0 => return Some(fail(format!("{path}.scroll"), "Unknown scroll id")),
            _ => return Some(fail(format!("{path}.scroll"), "Duplicate scroll id")),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn locate<'a>(items: &'a [Value], base: &str) -> Vec<Located<'a>> {
        items.iter().enumerate().filter_map(|(i, v)| Some(Located { value: v.as_object()?, path: format!("{base}[{i}]") })).collect()
    }

    fn run(nodes: &[Value], actions: &[Value]) -> Option<(String, String)> {
        chat_scroll_errors(&locate(nodes, "n"), &locate(actions, "a")).map(|e| (e.path, e.message))
    }

    #[test]
    fn chat_options_need_a_vertical_scroll() {
        let message = Some(("n[0].stickToEnd".into(), "Chat scroll options need a vertical scroll".into()));
        assert_eq!(run(&[json!({"type": "scroll", "axis": "horizontal", "stickToEnd": true})], &[]), message);
        assert_eq!(run(&[json!({"type": "scroll", "stickToEnd": true, "reverse": true})], &[]), None);
        assert_eq!(run(&[json!({"type": "column", "axis": "horizontal", "reverse": true})], &[]), None);
    }

    #[test]
    fn scroll_to_names_exactly_one_scroll() {
        let scroll = |id: &str| json!({"type": "scroll", "id": id});
        let to = json!({"type": "scrollTo", "scroll": "list", "to": "end"});
        assert_eq!(run(&[scroll("list")], std::slice::from_ref(&to)), None);
        assert_eq!(run(&[scroll("other")], std::slice::from_ref(&to)), Some(("a[0].scroll".into(), "Unknown scroll id".into())));
        assert_eq!(
            run(&[scroll("list"), scroll("list")], std::slice::from_ref(&to)),
            Some(("a[0].scroll".into(), "Duplicate scroll id".into()))
        );
    }
}
