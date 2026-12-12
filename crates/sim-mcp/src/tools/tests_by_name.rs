//! Exact tools on top of the toolsets: `SIMEE_MCP_TOOLS` adds, `SIMEE_MCP_DISABLED_TOOLS` removes (#3533).

use super::*;

fn modern() -> Ctx {
    Ctx { era: Era::Modern, version: crate::rpc::MODERN, caps: json!({}), progress_token: None }
}

fn names(toolsets: &Toolsets) -> Vec<String> {
    list(toolsets, &modern()).iter().filter_map(|t| t["name"].as_str().map(str::to_owned)).collect()
}

/// `core` plus `add`, less `remove`.
fn core_with(add: &str, remove: &str) -> Toolsets {
    Toolsets::default().with_tools(add, TOOLS_ENV, remove, DISABLED_TOOLS_ENV).expect("tool names")
}

#[test]
fn an_added_tool_is_served_beside_its_toolsets_and_nothing_else_of_its_set() {
    assert_eq!(toolset_of("exec"), "debug");
    let sets = core_with("exec", "");
    assert!(sets.contains("exec") && sets.contains("tap"));
    // Only the one tool: the rest of `debug` stays out.
    let debug_other = METHODS.iter().map(|(m, ..)| *m).find(|m| toolset_of(m) == "debug" && *m != "exec" && !in_core(m));
    let other = debug_other.expect("another debug tool");
    assert!(!sets.contains(other), "{other}");
    let listed = names(&sets);
    assert_eq!(listed.len(), names(&Toolsets::default()).len() + 1);
    assert!(listed.iter().any(|n| n == "exec"));
    assert!(parse_call(&json!({"name": "exec", "arguments": {}}), &sets).is_ok());
}

#[test]
fn a_removed_tool_is_not_listed_and_its_call_names_the_setting() {
    let sets = Toolsets::all().with_tools("", TOOLS_ENV, "exec, tap", DISABLED_TOOLS_ENV).expect("names");
    assert!(!sets.contains("exec") && !sets.contains("tap") && sets.contains("swipe"));
    let listed = names(&sets);
    assert!(!listed.iter().any(|n| n == "exec" || n == "tap"));
    assert_eq!(listed.len(), names(&Toolsets::all()).len() - 2);
    let error = parse_call(&json!({"name": "exec", "arguments": {}}), &sets).expect_err("refused").to_json();
    let message = error["message"].as_str().unwrap_or_default();
    assert!(message.contains(DISABLED_TOOLS_ENV) && message.contains("--disable-tools"), "{message}");
    assert_eq!(error["data"]["disabled"], true);
    // Removing wins over adding.
    assert!(!core_with("exec", "exec").contains("exec"));
}

#[test]
fn a_removed_core_tool_is_allowed_and_noted() {
    let sets = core_with("", "tap");
    assert!(!sets.contains("tap"));
    let notes = sets.notes();
    assert!(notes.len() == 1 && notes[0].contains("tap") && notes[0].contains(DISABLED_TOOLS_ENV), "{notes:?}");
    assert!(core_with("", "exec").notes().is_empty(), "a tool outside core needs no note");
    assert!(core_with("exec", "").notes().is_empty());
}

#[test]
fn an_unknown_name_is_refused_with_the_tools_close_to_it() {
    let error = Toolsets::default().with_tools("exce", "--tools", "", DISABLED_TOOLS_ENV).expect_err("unknown");
    assert!(error.contains("unknown tool `exce` in --tools") && error.contains("exec"), "{error}");
    let error = Toolsets::default().with_tools("", TOOLS_ENV, "tap,screen_shot", DISABLED_TOOLS_ENV).expect_err("unknown");
    assert!(error.contains(DISABLED_TOOLS_ENV) && error.contains("screenshot"), "{error}");
    let error = Toolsets::default().with_tools("zzzzzzzzzzzzzz", TOOLS_ENV, "", DISABLED_TOOLS_ENV).expect_err("unknown");
    assert!(!error.contains("did you mean"), "nothing is close: {error}");
    // The view is a tool too; empty settings change nothing.
    assert!(core_with(VIEW_TOOL, "").contains(VIEW_TOOL));
    assert_eq!(core_with(" , ", ""), Toolsets::default());
}

#[test]
fn close_tools_are_nearest_first() {
    assert_eq!(close_tools("tap").first(), Some(&"tap"));
    assert_eq!(edit_distance("kitten", "sitting"), 3);
    assert_eq!(edit_distance("", "abc"), 3);
    assert!(close_tools("screenshto").contains(&"screenshot"));
}

#[test]
fn a_client_policy_cannot_bring_back_a_removed_tool() {
    let served = Toolsets::all().with_tools("", TOOLS_ENV, "exec", DISABLED_TOOLS_ENV).expect("names");
    let client = served.intersect(&Toolsets::parse("core,debug").expect("sets"));
    assert!(!client.contains("exec") && client.contains("tap"));
    let error = parse_call(&json!({"name": "exec", "arguments": {}}), &client).expect_err("refused").to_json();
    assert!(error["message"].as_str().is_some_and(|m| m.contains("disabled on this server")), "{error}");
    // An added tool is still narrowed by the client's toolsets.
    let served = core_with("exec", "");
    assert!(!served.intersect(&Toolsets::parse("core").expect("core")).contains("exec"));
    assert!(served.intersect(&Toolsets::parse("debug").expect("debug")).contains("exec"));
}

#[test]
fn a_cached_list_keeps_the_tool_lists_apart_and_matches_a_built_one() {
    let sets = [
        core_with("exec", ""),
        core_with("", "tap"),
        core_with("exec", "tap"),
        Toolsets::all().with_tools("", TOOLS_ENV, "exec", DISABLED_TOOLS_ENV).expect("names"),
        core_with("exec", "").intersect(&Toolsets::parse("core,debug").expect("sets")),
    ];
    let ctx = modern();
    // The plain default first, so a key without the lists would hand it back for the rest.
    let _ = list(&Toolsets::default(), &ctx);
    for sets in &sets {
        let built = serde_json::to_string(&build(sets, &ctx)).expect("json");
        for _ in 0..2 {
            assert_eq!(serde_json::to_string(&list(sets, &ctx)).expect("json"), built, "{sets:?}");
        }
    }
}
