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

fn meta_of(client: &str) -> Value {
    json!({META_VERSION: MODERN, META_CLIENT_CAPS: {}, META_CLIENT_INFO: {"name": client, "version": "1"}})
}

#[test]
fn a_client_turns_a_toolset_on_is_told_its_list_changed_and_calls_the_tool() {
    let rig = Rig::serving(Toolsets::default());
    let filter = json!({"toolsListChanged": true, "resourcesListChanged": true});
    let mine = rig.send_raw("subscriptions/listen", json!({"_meta": meta_of("a"), "notifications": filter}));
    assert_eq!(rig.notification("notifications/subscriptions/acknowledged")["params"]["notifications"], filter);
    rig.send_raw("subscriptions/listen", json!({"_meta": meta_of("b"), "notifications": {"toolsListChanged": true}}));
    rig.notification("notifications/subscriptions/acknowledged");

    let exec = json!({"device": "phone", "program": "/bin/ls"});
    let refused = call_as(&rig, "a", "exec", exec.clone());
    assert!(refused["error"]["message"].as_str().is_some_and(|m| m.contains("Turn it on here with `set_tool_enabled`")), "{refused}");
    let set = call_as(&rig, "a", "set_tool_enabled", json!({"toolsets": ["debug"]}));
    let added = set["result"]["structuredContent"]["added"].to_string();
    assert!(added.contains("\"exec\"") && set["result"]["isError"] != true, "{set}");
    // Told once on its own subscription, about both lists; the other client isn't.
    for list in ["notifications/tools/list_changed", "notifications/resources/list_changed"] {
        assert_eq!(rig.notification(list)["params"]["_meta"][META_SUBSCRIPTION], mine);
    }
    assert!(rig.quiet(), "{:?}", rig.notes.borrow());
    assert!(listed(&rig, "a").iter().any(|n| n == "exec") && !listed(&rig, "b").iter().any(|n| n == "exec"));
    assert!(call_as(&rig, "a", "exec", exec.clone())["result"].is_object());
    assert_eq!(rig.fake.called("exec").len(), 1);
    assert!(call_as(&rig, "b", "exec", exec)["error"].is_object());

    // The same again changes nothing, so nobody is told; a wrong name is the tool's error.
    call_as(&rig, "a", "set_tool_enabled", json!({"toolsets": ["debug"]}));
    let wrong = call_as(&rig, "a", "set_tool_enabled", json!({"tools": ["exce"]}));
    assert_eq!(wrong["result"]["isError"], true, "{wrong}");
    assert!(rig.quiet());
}

#[test]
fn an_older_client_is_told_without_asking() {
    let rig = Rig::serving(Toolsets::default());
    let id = rig.send_raw("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "old"}}));
    assert_eq!(rig.response(id)["result"]["capabilities"]["tools"], json!({"listChanged": true}));
    let id = rig.send_raw("tools/call", json!({"name": "set_tool_enabled", "arguments": {"tools": ["swipe"], "enabled": false}}));
    assert_eq!(rig.response(id)["result"]["structuredContent"]["removed"], json!(["swipe"]));
    assert_eq!(rig.notification("notifications/tools/list_changed")["params"], json!({}));
    let id = rig.send_raw("tools/call", json!({"name": "swipe", "arguments": {}}));
    assert!(rig.response(id)["error"].is_object());
}

#[test]
fn a_client_that_listens_for_resources_alone_is_told_only_of_those() {
    let rig = Rig::serving(Toolsets::default());
    let mine = rig.send_raw("subscriptions/listen", json!({"_meta": meta_of("a"), "notifications": {"resourcesListChanged": true}}));
    rig.notification("notifications/subscriptions/acknowledged");
    call_as(&rig, "a", "set_tool_enabled", json!({"tools": ["logs"], "enabled": false}));
    assert_eq!(rig.notification("notifications/resources/list_changed")["params"]["_meta"][META_SUBSCRIPTION], mine);
    assert!(rig.quiet(), "{:?}", rig.notes.borrow());
}

#[test]
fn an_older_client_unsubscribes_from_what_it_has_since_turned_off() {
    let rig = Rig::serving(Toolsets::default());
    let id = rig.send_raw("initialize", json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "old"}}));
    rig.response(id);
    let uri = json!({"uri": "simee://devices/phone/logs"});
    let id = rig.send_raw("resources/subscribe", uri.clone());
    assert_eq!(rig.response(id)["result"], json!({}));
    let id = rig.send_raw("tools/call", json!({"name": "set_tool_enabled", "arguments": {"tools": ["logs"], "enabled": false}}));
    rig.response(id);
    let id = rig.send_raw("resources/unsubscribe", uri.clone());
    assert_eq!(rig.response(id)["result"], json!({}));
    let id = rig.send_raw("resources/subscribe", uri);
    assert!(rig.response(id)["error"].is_object(), "but not subscribed to again");
}

#[test]
fn an_operator_who_removes_the_tool_keeps_the_list_fixed() {
    let sets = Toolsets::default().with_tools("", TOOLS_ENV, "set_tool_enabled", DISABLED_TOOLS_ENV).expect("names");
    let rig = Rig::serving(sets);
    let found = rig.modern("server/discover", json!({}))["result"].clone();
    assert_eq!(found["capabilities"]["tools"], json!({}));
    assert!(found["instructions"].as_str().is_some_and(|i| !i.contains("set_tool_enabled")), "{found}");
    assert!(!listed(&rig, "a").iter().any(|n| n == "set_tool_enabled"));
    let refused = call_as(&rig, "a", "set_tool_enabled", json!({"tools": ["exec"]}));
    assert!(refused["error"]["message"].as_str().is_some_and(|m| m.contains("disabled on this server")), "{refused}");
    let exec = call_as(&rig, "a", "exec", json!({"device": "phone", "program": "/bin/ls"}));
    assert!(exec["error"]["message"].as_str().is_some_and(|m| !m.contains("set_tool_enabled")), "{exec}");
    rig.send_raw("subscriptions/listen", json!({"_meta": meta_of("a"), "notifications": {"toolsListChanged": true}}));
    assert_eq!(rig.notification("notifications/subscriptions/acknowledged")["params"]["notifications"], json!({}));
}
