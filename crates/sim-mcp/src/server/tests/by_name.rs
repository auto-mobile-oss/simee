//! Exact tools on top of the toolsets through the protocol (#3533): an added tool is listed and
//! runs, a removed one is neither, and a client's policy narrows within what the server serves.

use super::*;
use crate::policy::Policy;
use crate::rpc::META_CLIENT_INFO;
use crate::tools::{DISABLED_TOOLS_ENV, TOOLS_ENV};

fn listed(rig: &Rig, client: &str) -> Vec<String> {
    let meta = json!({META_VERSION: MODERN, META_CLIENT_CAPS: {}, META_CLIENT_INFO: {"name": client, "version": "1"}});
    let id = rig.send_raw("tools/list", json!({"_meta": meta}));
    let tools = rig.response(id)["result"]["tools"].clone();
    tools.as_array().expect("tools").iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect()
}

fn call_as(rig: &Rig, client: &str, tool: &str, args: Value) -> Value {
    let meta = json!({META_VERSION: MODERN, META_CLIENT_CAPS: {}, META_CLIENT_INFO: {"name": client, "version": "1"}});
    let id = rig.send_raw("tools/call", json!({"name": tool, "arguments": args, "_meta": meta}));
    rig.response(id)
}

#[test]
fn an_added_tool_is_listed_and_called_and_a_removed_one_is_neither() {
    let sets = Toolsets::default().with_tools("exec", TOOLS_ENV, "swipe", DISABLED_TOOLS_ENV).expect("names");
    let rig = Rig::serving(sets);
    let names = listed(&rig, "agent");
    assert!(names.iter().any(|n| n == "exec") && names.iter().any(|n| n == "tap") && !names.iter().any(|n| n == "swipe"), "{names:?}");
    let ran = call_as(&rig, "agent", "exec", json!({"device": "phone", "program": "/bin/ls"}));
    assert!(ran["result"].is_object(), "{ran}");
    assert_eq!(rig.fake.called("exec").len(), 1);
    let refused = call_as(&rig, "agent", "swipe", json!({"device": "phone", "x1": 1, "y1": 2, "x2": 3, "y2": 4}));
    assert_eq!(refused["error"]["code"], rpc::INVALID_PARAMS);
    assert!(refused["error"]["message"].as_str().is_some_and(|m| m.contains(DISABLED_TOOLS_ENV)), "{refused}");
    assert!(rig.fake.called("swipe").is_empty(), "never reaches the API");
}

#[test]
fn a_client_policy_cannot_bring_back_a_tool_the_server_removed() {
    let policy =
        Policy::parse(r#"{"clients": {"wide": {"toolsets": ["all"]}, "debugger": {"toolsets": ["core", "debug"]}}}"#).expect("policy");
    let sets = Toolsets::all().with_tools("", TOOLS_ENV, "exec", DISABLED_TOOLS_ENV).expect("names");
    let rig = Rig::guarded(sets, |fake| fake, Arc::new(Safety::new(policy, None)));
    for client in ["wide", "debugger", "anyone"] {
        assert!(!listed(&rig, client).iter().any(|n| n == "exec"), "{client}");
        let refused = call_as(&rig, client, "exec", json!({"device": "phone", "program": "/bin/ls"}));
        assert!(refused["error"]["message"].as_str().is_some_and(|m| m.contains("disabled on this server")), "{client}: {refused}");
    }
    assert!(rig.fake.called("exec").is_empty());
}
