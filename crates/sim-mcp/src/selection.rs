//! `set_tool_enabled` (#4773; AutoMobile's `setToolEnabled`): a client turns tools or whole toolsets
//! on or off in its own `tools/list` without a restart. The toolsets the server was started with are
//! where each client begins; what the operator removed (`SIMEE_MCP_DISABLED_TOOLS`) and what the
//! client's policy leaves out stay out whatever it asks for.

use std::sync::{Mutex, PoisonError};

use serde_json::{Value, json};

use crate::policy::ClientPolicy;
use crate::tools::{self, SET_TOOL, Toolsets};

/// How many clients' choices are kept: a client names itself, so the table is bounded, and the one
/// not heard from for longest starts over.
const KEPT: usize = 256;

/// Each client's own choice, the latest used last; a client that made none has the server's.
#[derive(Default)]
pub struct Selections {
    kept: Mutex<Vec<(String, Toolsets)>>,
}

/// What a call asks for, checked.
#[derive(Debug, PartialEq)]
struct Ask {
    /// The tools named, without `set_tool_enabled` itself.
    tools: Vec<&'static str>,
    /// The toolsets named (`None`: none).
    sets: Option<Toolsets>,
    enabled: bool,
    /// Whether `set_tool_enabled` was named: it is always served, so that changes nothing.
    skipped: bool,
}

impl Ask {
    fn parse(args: &Value) -> Result<Ask, String> {
        if let Some(unknown) = args
            .as_object()
            .into_iter()
            .flatten()
            .map(|(k, _)| k)
            .find(|k| !matches!(k.as_str(), "tools" | "toolsets" | "enabled" | "confirm"))
        {
            return Err(format!("unknown argument `{unknown}` (`{SET_TOOL}` takes tools, toolsets and enabled)"));
        }
        let names = |key: &str| -> Result<String, String> {
            let wrong = || format!("`{key}` must be a list of names");
            match &args[key] {
                Value::Null => Ok(String::new()),
                Value::Array(list) => Ok(list
                    .iter()
                    .map(|v| v.as_str().map(str::trim).filter(|n| !n.is_empty()))
                    .collect::<Option<Vec<_>>>()
                    .ok_or_else(wrong)?
                    .join(",")),
                _ => Err(wrong()),
            }
        };
        let mut tools = tools::tool_names(&names("tools")?, "`tools`")?;
        let named = tools.len();
        tools.retain(|t| *t != SET_TOOL);
        let sets = Some(names("toolsets")?).filter(|s| !s.is_empty()).map(|s| Toolsets::parse(&s)).transpose()?;
        if named == 0 && sets.is_none() {
            return Err(format!("name at least one of `tools` and `toolsets` (toolsets: {})", Toolsets::names()));
        }
        let enabled = match &args["enabled"] {
            Value::Null => true,
            Value::Bool(b) => *b,
            _ => return Err("`enabled` must be true or false".into()),
        };
        Ok(Ask { skipped: tools.len() < named, tools, sets, enabled })
    }
}

/// The tools a client with this policy is listed out of `sets`, in the table's order.
pub(crate) fn listed(policy: &ClientPolicy, sets: &Toolsets) -> Vec<&'static str> {
    let sets = policy.toolsets(sets);
    tools::all_tools()
        .filter(|t| sets.contains(t) && !(policy.read_only && !tools::read_only(t)) && !policy.tools_disabled.contains(*t))
        .collect()
}

impl Selections {
    /// The tools `client` picked, or `served`, the server's.
    pub fn of(&self, client: &str, served: &Toolsets) -> Toolsets {
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(at) = kept.iter().position(|(c, _)| c == client) else { return served.clone() };
        kept[at..].rotate_left(1);
        kept.last().map_or_else(|| served.clone(), |(_, sets)| sets.clone())
    }

    /// Answers a `set_tool_enabled` call, and says whether the client's list changed. All or
    /// nothing: a name that can't be turned on refuses the call before anything changes.
    pub fn set(&self, client: &str, policy: &ClientPolicy, served: &Toolsets, args: &Value) -> Result<(Value, bool), String> {
        let ask = Ask::parse(args)?;
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        let at = kept.iter().position(|(c, _)| c == client);
        let was = at.map_or(served, |i| &kept[i].1);
        let mut now = was.clone();
        now.turn(&ask.tools, ask.sets.as_ref(), ask.enabled);
        let (before, after) = (listed(policy, was), listed(policy, &now));
        if ask.enabled
            && let Some(tool) = ask.tools.iter().find(|t| !after.contains(t))
        {
            let sets = policy.toolsets(&now);
            return Err(if sets.contains(tool) {
                format!("Tool `{tool}` changes something, and this client may only read (docs/mcp-safety.md)")
            } else {
                tools::not_enabled(tool, &sets).message
            });
        }
        let missing = |from: &[&'static str], of: &[&'static str]| of.iter().copied().filter(|t| !from.contains(t)).collect::<Vec<_>>();
        let (added, removed) = (missing(&before, &after), missing(&after, &before));
        let mut result = json!({"added": added, "removed": removed, "toolsets": policy.toolsets(&now).label()});
        if let Some(sets) = ask.sets.as_ref().filter(|_| ask.enabled) {
            let blocked: Vec<&str> = tools::all_tools().filter(|t| sets.contains(t) && !after.contains(t)).collect();
            if !blocked.is_empty() {
                result["blocked"] = json!(blocked);
            }
        }
        if ask.skipped {
            result["skipped"] = json!([SET_TOOL]);
        }
        if now != *was {
            if let Some(i) = at {
                kept.remove(i);
            } else if kept.len() >= KEPT {
                kept.remove(0);
            }
            kept.push((client.to_owned(), now));
        }
        Ok((result, before != after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::{DISABLED_TOOLS_ENV, TOOLS_ENV};

    fn names(v: &Value) -> Vec<&str> {
        v.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
    }

    #[test]
    fn tools_and_toolsets_go_on_and_off_for_one_client() {
        let (all, core, any) = (Selections::default(), Toolsets::default(), ClientPolicy::default());
        let (r, changed) = all.set("a", &any, &core, &json!({"toolsets": ["debug"], "tools": ["fold"]})).expect("on");
        assert!(changed && names(&r["added"]).contains(&"exec") && names(&r["added"]).contains(&"fold"), "{r}");
        assert!(r["removed"] == json!([]) && r.get("blocked").is_none() && r["toolsets"] == "core,debug", "{r}");
        assert!(all.of("a", &core).contains("exec") && all.of("b", &core) == core, "the other client keeps the server's");
        // `logs` is in `core` and in `debug`: it stays while `core` serves it.
        let (r, _) = all.set("a", &any, &core, &json!({"toolsets": ["debug"], "enabled": false})).expect("off");
        assert!(names(&r["removed"]).contains(&"exec") && !names(&r["removed"]).contains(&"logs"), "{r}");
        // One tool of a set, off and on again; then the same once more changes nothing.
        let (r, _) = all.set("a", &any, &core, &json!({"tools": ["swipe", "fold"], "enabled": false})).expect("off");
        assert_eq!(r["removed"].as_array().map(Vec::len), Some(2), "{r}");
        assert_eq!(all.set("a", &any, &core, &json!({"tools": ["swipe"]})).expect("on").0["added"], json!(["swipe"]));
        assert!(!all.set("a", &any, &core, &json!({"tools": ["swipe"]})).expect("again").1);
        assert_eq!(all.of("a", &core), core, "back where it began");
    }

    #[test]
    fn everything_can_go_off_but_the_way_back() {
        let (all, core, any) = (Selections::default(), Toolsets::default(), ClientPolicy::default());
        all.set("a", &any, &core, &json!({"toolsets": ["all"], "enabled": false})).expect("off");
        assert_eq!(listed(&any, &all.of("a", &core)), [SET_TOOL]);
        let (r, changed) = all.set("a", &any, &core, &json!({"tools": [SET_TOOL], "enabled": false})).expect("skipped");
        assert!(!changed && r["skipped"] == json!([SET_TOOL]), "{r}");
        all.set("a", &any, &core, &json!({"toolsets": ["all"]})).expect("on");
        assert_eq!(listed(&any, &all.of("a", &core)).len(), tools::all_tools().count());
    }

    #[test]
    fn what_the_operator_left_out_stays_out() {
        let all = Selections::default();
        let served = Toolsets::default().with_tools("", TOOLS_ENV, "exec", DISABLED_TOOLS_ENV).expect("names");
        let any = ClientPolicy::default();
        let e = all.set("a", &any, &served, &json!({"tools": ["fold", "exec"]})).expect_err("removed");
        assert!(e.contains(DISABLED_TOOLS_ENV) && all.of("a", &served) == served, "nothing changed: {e}");
        let (r, _) = all.set("a", &any, &served, &json!({"toolsets": ["debug"]})).expect("the rest of the set");
        assert_eq!(r["blocked"], json!(["exec"]));
        // A client's policy: its toolsets, and reading only.
        let narrow = ClientPolicy { toolsets: Some(Toolsets::parse("core,prefs").expect("sets")), ..ClientPolicy::default() };
        let e = all.set("b", &narrow, &Toolsets::default(), &json!({"tools": ["exec"]})).expect_err("policy");
        assert!(e.contains("isn't allowed for this client"), "{e}");
        assert!(all.set("b", &narrow, &Toolsets::default(), &json!({"toolsets": ["prefs"]})).expect("within it").1);
        let reader = ClientPolicy { read_only: true, ..ClientPolicy::default() };
        let e = all.set("c", &reader, &Toolsets::default(), &json!({"tools": ["exec"]})).expect_err("reads only");
        assert!(e.contains("may only read"), "{e}");
        let (r, _) = all.set("c", &reader, &Toolsets::default(), &json!({"toolsets": ["debug"]})).expect("its reads");
        assert!(names(&r["added"]).contains(&"processes") && names(&r["blocked"]).contains(&"exec"), "{r}");
    }

    #[test]
    fn a_call_that_makes_no_sense_says_why() {
        let (all, any) = (Selections::default(), ClientPolicy::default());
        for (args, want) in [
            (json!({}), "at least one of"),
            (json!({"tools": []}), "at least one of"),
            (json!({"tools": "exec"}), "list of names"),
            (json!({"tools": [1]}), "list of names"),
            (json!({"tools": ["exce"]}), "did you mean exec"),
            (json!({"toolsets": ["nope"]}), "unknown toolset `nope`"),
            (json!({"tools": ["exec"], "enabled": "yes"}), "true or false"),
            (json!({"tool": "exec"}), "unknown argument `tool`"),
        ] {
            let e = all.set("a", &any, &Toolsets::default(), &args).expect_err("refused");
            assert!(e.contains(want), "{args}: {e}");
        }
    }

    #[test]
    fn the_table_of_clients_is_bounded() {
        let (all, core, any) = (Selections::default(), Toolsets::default(), ClientPolicy::default());
        for i in 0..KEPT {
            all.set(&format!("c{i}"), &any, &core, &json!({"tools": ["exec"]})).expect("on");
        }
        assert!(all.of("c0", &core).contains("exec"), "used again, so it isn't the one to go");
        all.set("late", &any, &core, &json!({"tools": ["exec"]})).expect("on");
        assert!(all.of("c0", &core).contains("exec") && !all.of("c1", &core).contains("exec") && all.of("c2", &core).contains("exec"));
    }
}
