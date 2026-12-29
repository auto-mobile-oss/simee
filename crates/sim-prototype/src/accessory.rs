//! `ios.bottomAccessory`: the view iOS shows above a tab bar (#4074). It is authored inside a
//! bar's `ios` block, where no check after the contract walk looks for nodes. The checks read a copy
//! of the spec with a bar's accessory as the bar's `child`, a slot the contract gives no bar, and
//! what they answer is told with the authored path. On any other node an accessory is never drawn,
//! and stays where it is.

use crate::validate::Ctx;
use serde_json::{Map, Value};

const SLOT: &str = ".child";
const AUTHORED: &str = ".ios.bottomAccessory";

/// A spec whose bars have their accessories as children, and those bars' paths, outer ones first.
pub(crate) struct Placed {
    pub spec: Value,
    hosts: Vec<String>,
}

/// The accessory of `node`, when `node` is a bar iOS draws one above.
pub(crate) fn drawn(node: &Map<String, Value>) -> Option<&Value> {
    matches!(node.get("type").and_then(Value::as_str), Some("tabBar" | "bottomNav"))
        .then(|| node.get("ios")?.get("bottomAccessory"))
        .flatten()
        .filter(|a| a.is_object())
}

/// `spec` with its accessories placed; `None` when no bar has one.
pub(crate) fn placed(spec: &Value) -> Option<Placed> {
    if !crate::semantic::walk_nodes(spec).iter().any(|(node, _)| drawn(node).is_some()) {
        return None;
    }
    let mut spec = spec.clone();
    let mut hosts = Vec::new();
    place(spec.get_mut("root")?, "root", &mut hosts);
    Some(Placed { spec, hosts })
}

fn place(node: &mut Value, path: &str, hosts: &mut Vec<String>) {
    let Some(node) = node.as_object_mut() else { return };
    if drawn(node).is_some()
        && let Some(accessory) = node.get_mut("ios").and_then(Value::as_object_mut).and_then(|ios| ios.remove("bottomAccessory"))
    {
        node.insert("child".into(), accessory);
        hosts.push(path.to_owned());
    }
    let adaptive = node.get("type").and_then(Value::as_str) == Some("adaptive");
    let list = node.get("type").and_then(Value::as_str) == Some("list");
    for (key, value) in node.iter_mut() {
        match (key.as_str(), value) {
            ("children", Value::Array(items)) => {
                for (i, item) in items.iter_mut().enumerate() {
                    place(item, &format!("{path}.children[{i}]"), hosts);
                }
            }
            ("screens", Value::Object(screens)) => {
                for (name, screen) in screens.iter_mut() {
                    place(screen, &format!("{path}.screens[{}]", crate::json::stringify(&Value::String(name.clone()))), hosts);
                }
            }
            ("child", value) => place(value, &format!("{path}.child"), hosts),
            ("header" | "footer", value) if list => place(value, &format!("{path}.{key}"), hosts),
            ("list" | "detail" | "content" | "main" | "supporting", value) if adaptive => {
                place(value, &format!("{path}.{key}"), hosts);
            }
            _ => {}
        }
    }
}

fn under<'p>(path: &'p str, prefix: &str) -> Option<&'p str> {
    path.strip_prefix(prefix).filter(|rest| rest.is_empty() || rest.starts_with('.') || rest.starts_with('['))
}

impl Placed {
    /// Names the walked nodes and actions as the placed spec has them.
    pub(crate) fn locate(&self, ctx: &mut Ctx<'_>) {
        for located in ctx.nodes.iter_mut().chain(ctx.actions.iter_mut()) {
            let moved = self.hosts.iter().rev().find_map(|host| {
                let rest = under(&located.path, &format!("{}{AUTHORED}", self.authored(host)))?;
                Some(format!("{host}{SLOT}{rest}"))
            });
            if let Some(path) = moved {
                located.path = path;
            }
        }
    }

    /// `path`, a path in the placed spec, as its author wrote it.
    pub(crate) fn authored(&self, path: &str) -> String {
        // Inner bars first: an outer bar's path is a prefix of theirs and is still unchanged.
        self.hosts.iter().rev().fold(path.to_owned(), |path, host| match under(&path, &format!("{host}{SLOT}")) {
            Some(rest) => format!("{host}{AUTHORED}{rest}"),
            None => path,
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::validate::ValidationOptions;
    use serde_json::{Value, json};

    fn spec(host: &str, accessory: &Value) -> Value {
        json!({"id": "a", "window": {"placement": {"type": "fullscreen"}}, "state": {"tab": 0, "on": false},
        "root": {"type": "column", "children": [
            {"type": "button", "label": "Top", "onTap": [{"type": "scrollTo", "scroll": "queue", "to": "end"}]},
            {"type": "scroll", "id": if host == "text" { "queue" } else { "main" }, "child": {"type": "text", "text": "x"}},
            {"type": host, "ios": {"bottomAccessory": accessory},
             (if host == "text" { "text" } else { "stateKey" }): "tab",
             (if host == "text" { "testTag" } else { "items" }): if host == "text" { json!("t") } else { json!([{"label": "A", "icon": "home"}, {"label": "B", "icon": "person"}]) }}
        ]}})
    }

    fn refusal(spec: &Value) -> Option<String> {
        crate::validate_value(spec, &ValidationOptions::default()).err().map(|e| e.path)
    }

    fn queue(extra: &Value) -> Value {
        json!({"type": "scroll", "id": "queue", "child": {"type": "row", "children": [extra]}})
    }

    #[test]
    fn a_bars_accessory_is_part_of_the_spec() {
        for host in ["tabBar", "bottomNav"] {
            assert_eq!(refusal(&spec(host, &queue(&json!({"type": "text", "text": "Playing"})))), None, "{host}");
            assert_eq!(
                refusal(&spec(host, &queue(&json!({"type": "switch", "label": "On", "stateKey": "absent"})))).as_deref(),
                Some("root.children[2].ios.bottomAccessory.child.children[0].stateKey"),
                "{host}"
            );
        }
        let ignored = spec("text", &json!({"type": "switch", "label": "On", "stateKey": "absent"}));
        assert_eq!(refusal(&ignored), None);
    }

    #[test]
    fn repeat_rows_and_capabilities_reach_into_it() {
        let rows = json!({"type": "row", "repeat": {"items": [{"n": "a"}, {"n": "b"}], "as": "item"},
            "children": [{"type": "text", "text": "{item.n}", "semantics": {"label": "Song {item.n}"}}]});
        let spec = spec("tabBar", &queue(&rows));
        assert_eq!(refusal(&spec), None);
        let gate = crate::capability::required_capabilities(&spec, None).into_iter().find(|r| r.capability == "prototype_semantics_v1");
        assert_eq!(
            gate.map(|g| g.fields),
            Some(vec!["root.children[2].ios.bottomAccessory.child.children[0].children[0].semantics".into()])
        );
    }
}
