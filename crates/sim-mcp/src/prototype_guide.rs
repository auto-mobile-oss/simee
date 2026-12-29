//! The prototype authoring guide: what a spec can say (its fields, node kinds, actions, events and
//! platform modules, which runtime supports each) printed from `sim-prototype`'s contract, so it
//! cannot go stale, and starter specs for common screens. Both are resources
//! (`simee://prototype/guide`, `simee://prototype/starters/{name}`), as is the lookup of the icon
//! names a spec can use (`simee://prototype/icons?query=…`), outside `tools/list` and its
//! size budget. A test generates the guide from a changed contract and checks that it changes with it.

use std::fmt::Write as _;

use serde_json::Value;

/// The guide's URI.
pub const GUIDE: &str = "simee://prototype/guide";
/// What a starter's URI starts with.
pub const STARTER_PREFIX: &str = "simee://prototype/starters/";

/// The icon names a spec can use, looked up with `?query=<substring>`.
pub const ICONS: &str = "simee://prototype/icons";
/// The same under AutoMobile's name, which the validator's unknown icon error gives: its messages
/// are AutoMobile's word for word (#4964).
pub const ICONS_ALIAS: &str = "automobile:prototype/icons";
/// The most icon names one lookup answers, as AutoMobile's.
pub const ICON_LOOKUP_LIMIT: usize = 100;

/// The icon names that contain `query` in any case, as AutoMobile answers them; an empty query
/// matches nothing.
pub fn icons(query: &str) -> Value {
    let needle = query.trim().to_lowercase();
    let found: Vec<&String> = sim_prototype::validate::icon_names().iter().filter(|n| !needle.is_empty() && n.contains(&needle)).collect();
    let names = &found[..found.len().min(ICON_LOOKUP_LIMIT)];
    serde_json::json!({"query": query, "total": found.len(), "truncated": found.len() > names.len(), "names": names})
}

/// A starter spec: a complete, valid prototype to show, patch or take apart.
pub struct Starter {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub spec: &'static str,
}

// The specs are copies of the reference concepts' `today.json` in `ondevice/test/fixtures/prototype-concepts`
// (a published crate can't include files outside itself); a test keeps each equal to its original.
pub const STARTERS: &[Starter] = &[
    Starter {
        name: "chat",
        title: "Chat starter (messaging)",
        description: "A messaging app: chat list with unread counts and a pinned chat, conversations with reply quotes and delivery ticks, \
                      hold-to-record voice notes, a voice call, status updates and a call log",
        spec: include_str!("prototype_starters/chat.json"),
    },
    Starter {
        name: "ride",
        title: "Ride-hailing starter",
        description: "A ride-hailing app: a \"Where to?\" sheet, ride options with fares and ETAs, payment choice, matching, the trip, then a rating and tip",
        spec: include_str!("prototype_starters/ride.json"),
    },
    Starter {
        name: "band",
        title: "Fitness band companion starter",
        description: "A fitness-band companion: pairing, a live workout with heart-rate zones, and step, heart-rate and sleep history",
        spec: include_str!("prototype_starters/band.json"),
    },
];

/// The starter a URI names.
pub fn starter(uri: &str) -> Option<&'static Starter> {
    let name = uri.strip_prefix(STARTER_PREFIX)?;
    STARTERS.iter().find(|s| s.name == name)
}

pub fn starter_uri(starter: &Starter) -> String {
    format!("{STARTER_PREFIX}{}", starter.name)
}

/// The guide for the embedded contract.
pub fn guide() -> String {
    render(&sim_prototype::contract::contract().raw)
}

fn keys(v: &Value) -> impl Iterator<Item = &String> {
    v.as_object().into_iter().flat_map(|m| m.keys())
}

/// An object rule's field names, `*` after a required one, without the tag member `type`.
fn fields(rule: &Value) -> String {
    let Some(fields) = rule.get("fields").and_then(Value::as_object) else { return String::new() };
    fields
        .iter()
        .filter(|(name, _)| name.as_str() != "type")
        .map(|(name, f)| if f["optional"] == false { format!("`{name}`*") } else { format!("`{name}`") })
        .collect::<Vec<_>>()
        .join(", ")
}

fn list(items: impl Iterator<Item = String>) -> String {
    items.map(|i| format!("`{i}`")).collect::<Vec<_>>().join(", ")
}

/// A value rule in a few words.
fn shape(rule: &Value) -> String {
    let kind = rule["kind"].as_str().unwrap_or("?");
    match kind {
        "enum" => rule["values"]
            .as_array()
            .map(|v| v.iter().map(|x| x.as_str().map_or(x.to_string(), str::to_owned)).collect::<Vec<_>>().join("|"))
            .unwrap_or_default(),
        "number" => {
            let base = if rule["integer"] == true { "integer" } else { "number" };
            match (rule.get("min"), rule.get("max")) {
                (Some(lo), Some(hi)) => format!("{base} {lo}..{hi}"),
                _ => base.to_owned(),
            }
        }
        other => other.to_owned(),
    }
}

/// The guide for `contract`, a parsed `prototype-spec-contract.json`.
pub fn render(contract: &Value) -> String {
    let defs = &contract["definitions"];
    let mut out = String::new();
    let _ = writeln!(
        out,
        "# Writing a prototype spec\n\n\
         Generated from the spec contract simee validates every spec against, so it lists what the validator accepts. \
         A spec is a JSON object: a `root` node, optional `state` (scalars the nodes read and actions write), `data`, \
         `theme`, `requires` and the module blocks below. `*` marks a required field.\n\n\
         ## Show it\n\n\
         - `prototype` with `action: show` and `spec` (an object, JSON text or a file path) validates the spec first and \
         refuses an invalid one with its JSON path, before anything is sent. Android only; iOS answers unsupported.\n\
         - `patch` changes `/data` and `/state` (and `replaceNode`) with a `base_revision`; `dismiss` removes it; `status` and \
         `inspect` say what is shown.\n\
         - Starter specs are resources: read one, edit it, show it. Start from the closest one.\n\n\
         ## Simulate it\n\n\
         - A tap, change or timer runs the node's actions on the device. An `emit` action sends an event to you: \
         `prototype` with `action: await_event` (`name`, `kind`, `after_sequence`) returns the next one, so you answer it with \
         a `patch` (a reply, a new row, a state change). That is how to stand in for a backend.\n\
         - `startTimer` and `cancelTimer` drive time; `request` calls a mock backend; `data` and the data actions \
         (`setData`, `appendData`, `prependData`, `upsertData`, `removeData`) hold what lists show.\n\
         - Platform modules (below) answer from the device; their state is read with `{{\"platform\": \"/<module>/<key>\"}}` \
         and their events arrive under `platform.on`.\n"
    );

    let spec = &defs["spec"];
    let _ = writeln!(out, "## Spec\n\nFields: {}.\n", fields(spec));

    let node = &defs["node"]["variants"];
    let _ = writeln!(out, "## Nodes\n\nA node is `{{\"type\": <kind>, ...}}`; each kind's fields:\n");
    for (kind, rule) in node.as_object().into_iter().flatten() {
        let _ = writeln!(out, "- `{kind}`: {}", fields(rule));
    }

    let _ = writeln!(out, "\n## Actions\n\nAn action is `{{\"type\": <kind>, ...}}`, in a handler such as `onTap`:\n");
    for (kind, rule) in defs["action"]["variants"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "- `{kind}`: {}", fields(rule));
    }

    let _ = writeln!(
        out,
        "\n## Events\n\nEvent kinds a prototype sends to `await_event`: {}.\n",
        list(contract["eventKinds"].as_array().into_iter().flatten().filter_map(|k| k.as_str().map(str::to_owned)))
    );
    for (kind, rule) in contract["eventPayloads"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "- `{kind}` payload: {}", fields(rule));
    }

    let _ = writeln!(
        out,
        "\n## Platform modules\n\nDeclare the modules a spec uses in `requires.platform`. Each has a capability a runtime advertises; \
         a spec that needs one the device lacks is refused. A `platform` action calls `<module>.<call>`; state keys list the \
         runtimes that serve them.\n"
    );
    for (module, m) in contract["platformModules"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "### `{module}` (capability `{}`)\n", m["capability"].as_str().unwrap_or(""));
        for (call, c) in m["calls"].as_object().into_iter().flatten() {
            let args = c["args"]
                .as_object()
                .map(|a| {
                    a.iter()
                        .map(|(n, v)| if v["optional"] == true { format!("`{n}`") } else { format!("`{n}`*") })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .unwrap_or_default();
            let mut line = format!("- call `{call}`");
            if !args.is_empty() {
                let _ = write!(line, " ({args})");
            }
            let needs = list(c["permissions"].as_array().into_iter().flatten().filter_map(|p| p.as_str().map(str::to_owned)));
            if !needs.is_empty() {
                let _ = write!(line, "; permissions {needs}");
            }
            let _ = writeln!(out, "{line}");
        }
        if !keys(&m["events"]).next().is_none() {
            let _ = writeln!(out, "- events: {}", list(keys(&m["events"]).cloned()));
        }
        for (key, s) in m["state"].as_object().into_iter().flatten() {
            let runtimes = s["platforms"].as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
            let _ = writeln!(out, "- state `{key}` ({}; {runtimes})", shape(&s["value"]));
        }
        out.push('\n');
    }
    let _ = writeln!(out, "Platform namespaces (`ios`, `android`) hold per-runtime fields:\n");
    for (ns, entries) in contract["platformNamespaces"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "- `{ns}`: {}", list(keys(entries).cloned()));
    }

    let _ = writeln!(out, "\n## Checks\n\nA text field or slider `check` takes these controls (and the nodes each applies to):\n");
    for (control, nodes) in contract["checkControls"].as_object().into_iter().flatten() {
        let nodes = nodes.as_array().into_iter().flatten().filter_map(Value::as_str).collect::<Vec<_>>().join(", ");
        let _ = writeln!(out, "- `{control}`: {nodes}");
    }

    let _ = writeln!(out, "\n## Limits\n");
    for (name, value) in contract["limits"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "- `{name}` = {value}");
    }
    for (budget, limits) in contract["runtimeBudgets"].as_object().into_iter().flatten() {
        let _ = writeln!(out, "\nA runtime that advertises `{budget}` raises:\n");
        for (name, value) in limits.as_object().into_iter().flatten() {
            let _ = writeln!(out, "- `{name}` = {value}");
        }
    }

    let _ = writeln!(out, "\n## Starters\n");
    for s in STARTERS {
        let _ = writeln!(out, "- `{}`: {}. Read `{}`.", s.name, s.description, starter_uri(s));
    }
    out
}

#[cfg(test)]
mod tests;
