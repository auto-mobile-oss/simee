//! Strings, links and widget checks with AutoMobile's paths and wording: string placeholders,
//! inbound links, linkify, bar scroll, lazy lists, scroll motion, shimmer, loops, keyframes,
//! charts and tooltips (`prototypeStrings.ts`, `prototypeInboundLinks.ts`, `prototypeLinkify.ts`,
//! `prototypeBarScroll.ts`, `prototypeLazyList.ts`, `prototypeScrollMotion.ts`,
//! `prototypeLoadingStates.ts`, `prototypeLoops.ts`, `prototypeKeyframes.ts`, `prototypeChart.ts`,
//! `prototypeTooltip.ts`).

use serde_json::{Value, json};
use simee_prototype::{ValidationOptions, validate_spec, validate_value};

fn spec(root: Value) -> Value {
    json!({"id": "widgets", "window": {"placement": {"type": "fullscreen"}}, "root": root})
}

fn with(mut spec: Value, key: &str, value: Value) -> Value {
    spec[key] = value;
    spec
}

fn refused(spec: &Value) -> (String, String) {
    let e = validate_value(spec, &ValidationOptions::default()).expect_err("refused");
    (e.path, e.message)
}

fn accepted(spec: &Value) {
    if let Err(e) = validate_value(spec, &ValidationOptions::default()) {
        panic!("refused at {}: {}", e.path, e.message);
    }
}

fn pair(path: &str, message: &str) -> (String, String) {
    (path.to_owned(), message.to_owned())
}

fn strings(root: Value) -> Value {
    with(spec(root), "strings", json!({"default": {"title": "Cart", "items": {"one": "{#} item", "other": "{#} items"}}}))
}

fn text(text: &str) -> Value {
    json!({"type": "text", "text": text})
}

#[test]
fn string_placeholders_name_default_keys() {
    accepted(&strings(text("{t:title} and {t:items|3} and {t:items|{data:/n}}")));
    assert_eq!(refused(&spec(text("{t:title}"))), pair("root.text", "String placeholders require strings"));
    assert_eq!(refused(&strings(text("{t:missing}"))), pair("root.text", "Unknown string key \"missing\""));
    assert_eq!(refused(&strings(text("{t:items}"))), pair("root.text", "String \"items\" is plural: write {t:items|count}"));
    for bad in ["{t:}", "{t:title|-1}", "{t:title|1234567890}", "{t:title", "{t:title|{data:x}}", "{t:1x}"] {
        assert_eq!(refused(&strings(text(bad))), pair("root.text", "Invalid string placeholder"), "{bad}");
    }
}

#[test]
fn the_first_string_placeholder_in_authored_order_is_reported() {
    // Members are visited as authored, not sorted: `text` precedes `semantics` in one node and
    // follows it in the other. Only spec text has an authored order; a decoded value is sorted.
    let first_error = |root: &str| {
        let text = format!(r#"{{"id": "strings", "window": {{"placement": {{"type": "fullscreen"}}}}, "root": {root}}}"#);
        let e = validate_spec(&text, &ValidationOptions::default()).expect_err("refused");
        (e.path, e.message)
    };
    let semantics = r#""semantics": {"heading": true, "label": "{t:title}", "hint": "{t:hint}"}"#;
    let required = "String placeholders require strings";
    assert_eq!(first_error(&format!(r#"{{"type": "text", "text": "{{t:title}}", {semantics}}}"#)), pair("root.text", required));
    assert_eq!(first_error(&format!(r#"{{"type": "text", {semantics}, "text": "{{t:title}}"}}"#)), pair("root.semantics.label", required));
    // Members nested in a screen are found by the same paths.
    let stack = format!(
        r#"{{"type": "stack", "id": "s", "start": "home", "screens": {{"home": {{"type": "text", "text": "{{t:a}}", {semantics}}}}}}}"#
    );
    assert_eq!(first_error(&stack), pair("root.screens[\"home\"].text", required));
    // A decoded value falls back to sorted members.
    let decoded: Value = serde_json::from_str(&format!(r#"{{"id": "strings", "window": {{"placement": {{"type": "fullscreen"}}}}, "root": {{"type": "text", "text": "{{t:title}}", {semantics}}}}}"#)).expect("JSON");
    assert_eq!(refused(&decoded), pair("root.semantics.hint", required));
}

#[test]
fn string_placeholders_stay_out_of_content_descriptions() {
    let root = json!({"type": "icon", "name": "close", "contentDescription": "{t:title}"});
    assert_eq!(refused(&strings(root)), pair("root.contentDescription", "Use semantics.label for string placeholders"));
    let root = json!({"type": "text", "text": "Cart", "contentDescription": "Cart", "semantics": {"label": "Cart"}});
    assert_eq!(refused(&spec(root)), pair("root.semantics.label", "semantics.label conflicts with contentDescription"));
    let root = json!({"type": "text", "text": "Cart", "semantics": {"label": "{t:missing}"}});
    assert_eq!(refused(&strings(root)), pair("root.semantics.label", "Unknown string key \"missing\""));
}

fn links(actions: Value, path: &str) -> Value {
    json!({"id": "links", "window": {"placement": {"type": "fullscreen"}}, "requires": ["prototype_links_v1"],
        "state": {"ref": ""},
        "root": {"type": "stack", "id": "main", "start": "feed",
            "screens": {"feed": text("Feed"), "post": text("Post {route.postId}")},
            "routes": {"feed": {}, "post": {"params": {"postId": "string"}}}},
        "links": [{"path": path, "query": {"ref": "string?"}, "actions": actions}]})
}

fn open_post(binding: &str) -> Value {
    json!([{"type": "setStack", "stack": "main", "path": [{"screen": "feed"}, {"screen": "post", "params": {"postId": {"link": binding}}}]}])
}

#[test]
fn link_tables_have_used_unique_patterns() {
    accepted(&links(open_post("postId"), "/post/{postId}"));
    let literal = json!([{"type": "setState", "key": "ref", "value": "x"}]);
    assert_eq!(refused(&links(literal, "/post/{postId}")), pair("links[0]", "Unused capture: postId"));
    assert_eq!(refused(&links(open_post("postId"), "/post/{postId}/{postId}")), pair("links[0]", "Duplicate capture: postId"));
    assert_eq!(refused(&links(open_post("postId"), "post/{postId}")), pair("links[0]", "Invalid link path pattern"));
    let mut twice = links(open_post("postId"), "/post/{postId}");
    let entry = twice["links"][0].clone();
    twice["links"].as_array_mut().expect("links").push(entry);
    assert_eq!(refused(&twice), pair("links[1]", "Duplicate link pattern shape"));
    let mut bare = links(open_post("postId"), "/post/{postId}");
    bare["requires"] = json!(["prototype_chart_v1"]);
    assert_eq!(refused(&bare), pair("requires", "links requires prototype_links_v1"));
}

#[test]
fn link_actions_read_known_bindings_of_the_right_type() {
    let mut actions = open_post("other");
    actions.as_array_mut().expect("actions").push(open_post("postId")[0].clone());
    assert_eq!(refused(&links(actions, "/post/{postId}")), pair("links[0].actions[0]", "Unknown link binding"));
    let mut typed = links(open_post("postId"), "/post/{postId}");
    typed["root"]["routes"]["post"]["params"]["postId"] = json!("number");
    assert_eq!(refused(&typed), pair("links[0].actions[0]", "Wrong type for route param \"postId\""));
    let mut actions = open_post("postId");
    actions.as_array_mut().expect("actions").push(json!({"type": "setState", "key": "ref", "value": {"link": "postId"}}));
    let mut state = links(actions, "/post/{postId}");
    state["state"]["ref"] = json!(0);
    assert_eq!(refused(&state), pair("links[0].actions[1]", "Wrong type for link state value"));
    let mut outside = links(open_post("postId"), "/post/{postId}");
    outside["root"]["screens"]["feed"]["onTap"] = open_post("postId");
    assert_eq!(refused(&outside), pair("root.screens[\"feed\"].onTap[0]", "Unknown link binding"));
}

#[test]
fn linkify_is_text_only_and_owns_match_bindings() {
    let tap = json!([{"type": "setState", "key": "handle", "value": {"match": "text"}}]);
    let linkified = json!({"type": "text", "text": "Hi @ana", "linkify": {"kinds": ["mention"], "onTap": tap}});
    accepted(&with(spec(linkified.clone()), "state", json!({"handle": ""})));
    let mut spans = linkified;
    spans["spans"] = json!([{"text": "Hi"}]);
    spans.as_object_mut().expect("node").remove("text");
    assert_eq!(refused(&with(spec(spans), "state", json!({"handle": ""}))), pair("root.linkify", "linkify applies to text, not spans"));
    let stray = json!({"type": "button", "label": "Go", "onTap": [{"type": "setState", "key": "handle", "value": {"match": "text"}}]});
    assert_eq!(
        refused(&with(spec(stray), "state", json!({"handle": ""}))),
        pair("root.onTap[0].value.match", "{match} is only available inside linkify.onTap")
    );
}

fn feed(bar: Value) -> Value {
    spec(json!({"type": "column", "children": [bar, {"type": "scroll", "id": "feed", "child": text("Feed")}]}))
}

#[test]
fn bars_scroll_with_one_scroll_in_their_screen() {
    accepted(&feed(json!({"type": "topAppBar", "title": "Feed", "onScroll": "exitUntilCollapsed", "scroll": "feed"})));
    accepted(&feed(json!({"type": "topAppBar", "title": "Feed", "onScroll": "pinned"})));
    let expected = pair("root.children[0].scroll", "Expected one scroll id in the same screen");
    assert_eq!(refused(&feed(json!({"type": "topAppBar", "title": "Feed", "onScroll": "exitUntilCollapsed"}))), expected);
    assert_eq!(refused(&feed(json!({"type": "topAppBar", "title": "Feed", "scroll": "missing"}))), expected);
}

fn list(extra: Value) -> Value {
    let mut node =
        json!({"type": "list", "repeat": {"items": {"path": "/items"}, "as": "row", "key": "id"}, "children": [text("{row.title}")]});
    for (k, v) in extra.as_object().expect("object") {
        node[k] = v.clone();
    }
    node
}

fn listed(root: Value) -> Value {
    with(spec(root), "data", json!({"items": [{"id": 1, "title": "One"}]}))
}

#[test]
fn lists_do_not_nest_on_one_axis() {
    accepted(&listed(list(json!({}))));
    let nested = list(json!({"header": {"type": "box", "children": [list(json!({}))]}}));
    assert_eq!(refused(&listed(nested)), pair("root.header.children[0]", "A list cannot sit inside another list"));
    let scrolled = json!({"type": "scroll", "child": list(json!({}))});
    assert_eq!(refused(&listed(scrolled)), pair("root.child", "A list cannot sit inside a scroll on the same axis"));
    let footer = list(json!({"footer": {"type": "scroll", "child": text("End")}}));
    assert_eq!(refused(&listed(footer)), pair("root.footer", "A scroll cannot sit inside a list on the same axis"));
}

#[test]
fn list_end_triggers_need_their_action() {
    let more = json!([{"type": "setState", "key": "more", "value": true}]);
    let state = |s: Value| with(s, "state", json!({"more": false}));
    accepted(&state(listed(list(json!({"endThreshold": 2, "maxItems": 3, "onEndReached": more})))));
    assert_eq!(refused(&listed(list(json!({"endThreshold": 2})))), pair("root.endThreshold", "endThreshold needs onEndReached"));
    assert_eq!(
        refused(&state(listed(list(json!({"maxItems": 3, "onEndReached": more}))))),
        pair("root.maxItems", "maxItems must be greater than endThreshold")
    );
}

fn linked(scroll_linked: Value) -> Value {
    spec(json!({"type": "scroll", "id": "feed", "child": {"type": "column", "children": [
        {"type": "text", "text": "x", "scrollLinked": scroll_linked}]}}))
}

#[test]
fn scroll_linked_motion_reads_a_scroll_in_its_screen() {
    accepted(&linked(json!({"source": "feed", "range": [0, 160], "alpha": [1, 0]})));
    let at = "root.child.children[0].scrollLinked";
    assert_eq!(
        refused(&linked(json!({"source": "feed", "range": [160, 160], "alpha": [1, 0]}))),
        pair(&format!("{at}.range"), "Expected two increasing numbers")
    );
    assert_eq!(refused(&linked(json!({"source": "feed", "range": [0, 160]}))), pair(at, "Expected at least one scroll output"));
    assert_eq!(
        refused(&linked(json!({"source": "other", "range": [0, 160], "alpha": [1, 0]}))),
        pair(&format!("{at}.source"), "Expected a scroll id in the same screen")
    );
}

#[test]
fn scroll_bindings_are_counted_per_repeat_row() {
    let rows: Vec<Value> = (0..17).map(|_| json!({"name": "x"})).collect();
    let root = json!({"type": "scroll", "id": "feed", "child": {"type": "column", "repeat": {"items": rows, "as": "row"}, "children": [
        {"type": "text", "text": "x", "scrollLinked": {"source": "feed", "range": [0, 160], "alpha": [1, 0]}}]}});
    assert_eq!(refused(&spec(root)), pair("root.child.children[0]", "Scroll binding limit exceeded"));
    let root = json!({"type": "text", "text": "x", "scrollTransition": {"axis": "vertical", "edge": {"alpha": 0.5}}});
    assert_eq!(refused(&spec(root)), pair("root.scrollTransition", "Expected a scroll, pager, carousel or repeat ancestor"));
}

#[test]
fn shimmer_and_loops_keep_to_their_nodes() {
    accepted(&spec(json!({"type": "box", "children": [], "style": {"shimmer": true}})));
    assert_eq!(
        refused(&spec(json!({"type": "text", "text": "x", "style": {"shimmer": true}}))),
        pair("root.style.shimmer", "shimmer applies only to box, row, column and card")
    );
    let pulse = json!({"type": "text", "text": "x", "attentionLoop": {"effect": "pulse", "periodMs": 800}, "style": {"scale": 1.1}});
    assert_eq!(refused(&spec(pulse)), pair("root.attentionLoop", "pulse loop cannot set style.scale"));
    let spin = json!({"type": "text", "text": "x", "attentionLoop": {"effect": "spin", "periodMs": 800},
        "styleWhen": [{"when": {"key": "on", "equals": true}, "style": {"rotation": 10}}]});
    assert_eq!(
        refused(&with(spec(spin), "state", json!({"on": false}))),
        pair("root.attentionLoop", "spin loop cannot set style.rotation")
    );
}

fn keyframed(trigger: Value) -> Value {
    let node = json!({"type": "icon", "name": "favorite", "keyframes": {"trigger": trigger, "durationMs": 600,
        "tracks": {"scale": [[0, 1], [0.5, 1.3], [1, 1]]}}});
    with(with(spec(node), "state", json!({"liked": false})), "data", json!({"liked": false}))
}

#[test]
fn keyframe_triggers_name_declared_values() {
    accepted(&keyframed(json!({"key": "liked"})));
    accepted(&keyframed(json!({"data": "/liked"})));
    assert_eq!(refused(&keyframed(json!({"key": "other"}))), pair("root.keyframes.trigger.key", "Unknown state key"));
    assert_eq!(refused(&keyframed(json!({"data": "/other"}))), pair("root.keyframes.trigger.data", "Data pointer does not resolve"));
}

fn chart(extra: Value, points: Value) -> Value {
    let mut node = json!({"type": "chart", "variant": "line", "series": [{"path": "/points", "y": "v", "label": "V"}]});
    for (k, v) in extra.as_object().expect("object") {
        node[k] = v.clone();
    }
    with(spec(node), "data", json!({"points": points}))
}

#[test]
fn charts_read_numeric_points() {
    accepted(&chart(json!({}), json!([{"v": 1}, {"v": 2}])));
    accepted(&chart(json!({"variant": "ring", "goal": 10}), json!([{"v": 1}])));
    let ring = |extra: Value| chart(extra, json!([{"v": 1}]));
    assert_eq!(refused(&ring(json!({"variant": "ring"}))), pair("root.goal", "A ring chart needs a goal"));
    assert_eq!(refused(&ring(json!({"variant": "ring", "goal": 0}))), pair("root.goal", "A ring chart goal must be positive"));
    let two = json!({"variant": "ring", "goal": 10, "series": [{"path": "/points", "y": "v", "label": "V"}, {"path": "/points", "y": "v", "label": "V"}]});
    assert_eq!(refused(&ring(two)), pair("root.series", "A ring chart takes exactly one series"));
    assert_eq!(refused(&ring(json!({"yRange": {"min": 5, "max": 5}}))), pair("root.yRange.max", "Chart yRange max must be above min"));
    assert_eq!(refused(&chart(json!({}), json!({"v": 1}))), pair("root.series[0].path", "Chart series path does not resolve to an array"));
    assert_eq!(refused(&chart(json!({}), json!([{"v": 1}, 2]))), pair("root.series[0].path", "Chart series point 1 is not an object"));
    assert_eq!(
        refused(&chart(json!({}), json!([{"v": 1}, {"v": "2"}]))),
        pair("root.series[0].y", "Chart series point 1 y is not a number")
    );
}

fn tooltip(children: Value, rows: Value) -> Value {
    let mut all = children.as_array().expect("children").clone();
    all.push(json!({"type": "tooltip", "text": "Hint", "openWhen": {"key": "open", "equals": true}, "anchorTo": "target"}));
    with(with(spec(json!({"type": "column", "children": all})), "state", json!({"open": true})), "data", json!({"rows": rows}))
}

#[test]
fn tooltips_anchor_to_exactly_one_node() {
    let button = json!({"type": "button", "id": "target", "label": "Help"});
    accepted(&tooltip(json!([button.clone()]), json!([])));
    assert_eq!(refused(&tooltip(json!([]), json!([]))), pair("root.children[0].anchorTo", "Unknown anchorTo id \"target\""));
    assert_eq!(
        refused(&tooltip(json!([button.clone(), button.clone()]), json!([]))),
        pair("root.children[2].anchorTo", "Duplicate anchorTo id \"target\"")
    );
    let repeated = |rows: Value| {
        tooltip(json!([{"type": "column", "repeat": {"as": "item", "items": {"path": "/rows"}}, "children": [button.clone()]}]), rows)
    };
    accepted(&repeated(json!([{"a": 1}])));
    assert_eq!(refused(&repeated(json!([]))), pair("root.children[1].anchorTo", "Unknown anchorTo id \"target\""));
    assert_eq!(refused(&repeated(json!([{"a": 1}, {"a": 2}]))), pair("root.children[1].anchorTo", "Duplicate anchorTo id \"target\""));
}

/// Wide trees, long texts and deep values finish quickly and never panic.
#[test]
fn hostile_inputs_are_bounded() {
    let many = "{t:title}".repeat(200);
    accepted(&strings(text(&many)));
    let broken = format!("{}{{t:title|", "{t:".repeat(600));
    assert_eq!(refused(&strings(text(&broken))).1, "Invalid string placeholder");
    let wide: Vec<Value> = (0..600).map(|i| json!({"type": "scroll", "id": format!("s{i}"), "child": text("x")})).collect();
    let started = std::time::Instant::now();
    accepted(&spec(json!({"type": "column", "children": wide})));
    let tooltips: Vec<Value> = (0..1500)
        .map(|i| json!({"type": "tooltip", "text": "Hint", "openWhen": {"key": "open", "equals": true}, "anchorTo": format!("t{i}")}))
        .collect();
    let e = validate_value(
        &with(spec(json!({"type": "column", "children": tooltips})), "state", json!({"open": true})),
        &ValidationOptions::default(),
    )
    .expect_err("refused");
    assert_eq!(e.path, "root.children[0].anchorTo");
    assert!(started.elapsed() < std::time::Duration::from_secs(20), "took {:?}", started.elapsed());
    let mut deep = json!({"match": "text"});
    for _ in 0..100 {
        deep = json!({"nested": deep, "other": 1});
    }
    let stray = json!({"type": "button", "label": "Go", "onTap": [{"type": "emit", "name": "x", "context": {"a": deep}}]});
    assert!(validate_value(&spec(stray), &ValidationOptions::default()).is_err());
}

// Each check runs where AutoMobile runs it, so a spec with two errors reports AutoMobile's first.

/// A root block error (location without its platform module): the start of the platform checks.
fn with_root_block_error(mut spec: Value) -> Value {
    spec["requires"] = json!({"platform": ["battery"], "permissions": [{"name": "location", "purpose": "Show rides near you"}]});
    spec["location"] = json!({"accuracy": "approximate", "minIntervalMs": 5000, "minDistanceM": 25});
    spec
}

const ROOT_BLOCK: &str = "location";

#[test]
fn inbound_links_report_before_routes() {
    let mut spec = links(json!([{"type": "setState", "key": "ref", "value": "x"}]), "/post/{postId}");
    spec["root"]["screens"]["post"] = text("Post {route.other}");
    assert_eq!(refused(&spec), pair("links[0]", "Unused capture: postId"));
    spec["links"][0]["actions"] = open_post("postId");
    assert_eq!(refused(&spec).1, "Undeclared route param \"other\"");
}

#[test]
fn bar_scroll_reports_before_grid_spans() {
    let spec = spec(json!({"type": "column", "children": [
        {"type": "text", "text": "x", "span": 1},
        {"type": "topAppBar", "title": "Feed", "onScroll": "exitUntilCollapsed"},
        {"type": "scroll", "id": "feed", "child": text("Feed")}]}));
    assert_eq!(refused(&spec), pair("root.children[1].scroll", "Expected one scroll id in the same screen"));
    let mut scrolled = spec.clone();
    scrolled["root"]["children"][1]["scroll"] = json!("feed");
    assert_eq!(refused(&scrolled), pair("root.children[0].span", "span requires a direct grid parent"));
}

#[test]
fn lazy_lists_report_after_swipe_actions_and_before_pager_keys() {
    let pager = |id: &str| json!({"type": "pager", "id": id, "stateKey": "page", "children": [text("First"), text("Second")]});
    let root = json!({"type": "column", "children": [pager("deck"), pager("other"), list(json!({"endThreshold": 2}))]});
    let spec = with(listed(root), "state", json!({"page": 0}));
    assert_eq!(refused(&spec), pair("root.children[2].endThreshold", "endThreshold needs onEndReached"));
    let mut swiped = spec.clone();
    swiped["root"]["children"][0]["children"][0] = json!({"type": "listItem", "headline": "Order", "swipeActions": {"end": [{"label": "Delete", "onTap": [{"type": "emit", "name": "delete"}]}]}});
    assert_eq!(
        refused(&swiped),
        pair("root.children[0].children[0].swipeActions", "swipeActions cannot appear inside a horizontal pager or carousel")
    );
}

#[test]
fn scroll_motion_reports_after_layout_and_before_strings() {
    let mut spec = linked(json!({"source": "other", "range": [0, 160], "alpha": [1, 0]}));
    spec["root"]["child"]["children"].as_array_mut().expect("children").push(text("{t:missing}"));
    let spec = with(spec, "strings", json!({"default": {"title": "Cart"}}));
    assert_eq!(refused(&spec), pair("root.child.children[0].scrollLinked.source", "Expected a scroll id in the same screen"));
    let mut spanned = spec.clone();
    spanned["root"]["child"]["children"][1]["span"] = json!(1);
    assert_eq!(refused(&spanned), pair("root.child.children[1].span", "span requires a direct grid parent"));
}

#[test]
fn strings_report_before_the_platform_checks() {
    let spec = with_root_block_error(strings(text("{t:missing}")));
    assert_eq!(refused(&spec), pair("root.text", "Unknown string key \"missing\""));
    assert_eq!(refused(&with_root_block_error(strings(text("{t:title}")))).0, ROOT_BLOCK);
}

#[test]
fn shimmer_reports_after_the_platform_checks() {
    let spec = with_root_block_error(spec(json!({"type": "text", "text": "x", "style": {"shimmer": true}})));
    assert_eq!(refused(&spec).0, ROOT_BLOCK);
}

#[test]
fn loops_report_after_the_platform_checks() {
    let pulse = json!({"type": "text", "text": "x", "attentionLoop": {"effect": "pulse", "periodMs": 800}, "style": {"scale": 1.1}});
    assert_eq!(refused(&with_root_block_error(spec(pulse))).0, ROOT_BLOCK);
}

#[test]
fn keyframes_report_after_the_platform_checks() {
    assert_eq!(refused(&with_root_block_error(keyframed(json!({"key": "other"})))).0, ROOT_BLOCK);
}

#[test]
fn charts_report_after_the_platform_checks() {
    assert_eq!(refused(&with_root_block_error(chart(json!({"variant": "ring"}), json!([{"v": 1}])))).0, ROOT_BLOCK);
}

#[test]
fn linkify_reports_after_the_platform_checks() {
    let stray = json!({"type": "button", "label": "Go", "onTap": [{"type": "setState", "key": "handle", "value": {"match": "text"}}]});
    assert_eq!(refused(&with_root_block_error(with(spec(stray), "state", json!({"handle": ""})))).0, ROOT_BLOCK);
}

#[test]
fn tooltips_report_after_the_behavior_checks_and_before_pagers() {
    let shimmer = json!({"type": "text", "text": "x", "style": {"shimmer": true}});
    let spec = tooltip(
        json!([shimmer, {"type": "pager", "id": "deck", "children": [text("A")]}, {"type": "pager", "id": "deck", "children": [text("B")]}]),
        json!([]),
    );
    assert_eq!(refused(&spec), pair("root.children[0].style.shimmer", "shimmer applies only to box, row, column and card"));
    let mut anchored = spec.clone();
    anchored["root"]["children"][0]["style"] = json!({});
    assert_eq!(refused(&anchored), pair("root.children[3].anchorTo", "Unknown anchorTo id \"target\""));
}

#[test]
fn hostile_nesting_and_key_names_cost_no_order_table() {
    use std::time::Instant;
    // ~127 nested objects with 32 KiB key names: the walk refuses the unknown keys first.
    let key = "k".repeat(32 * 1024);
    let mut deep = String::from(r#""x""#);
    for _ in 0..120 {
        deep = format!(r#"{{"{key}": {deep}}}"#);
    }
    let attack = format!(
        r#"{{"id": "a", "window": {{"placement": {{"type": "fullscreen"}}}}, "root": {{"type": "text", "text": "{{t:a}}", "semantics": {{"label": "{{t:b}}"}}, "{key}": {deep}}}}}"#
    );
    let start = Instant::now();
    let large = ValidationOptions { large_budget: true, ..ValidationOptions::default() };
    let e = validate_spec(&attack, &large).expect_err("refused");
    assert!(e.message.starts_with("Unknown") || e.message.contains("key"), "{}", e.message);
    // Opaque data with long keys is valid; the table never enters it.
    let mut shallow = String::from(r#""x""#);
    for _ in 0..6 {
        shallow = format!(r#"{{"{key}": {shallow}}}"#);
    }
    let data = format!(
        r#"{{"id": "a", "window": {{"placement": {{"type": "fullscreen"}}}}, "data": {shallow}, "root": {{"type": "text", "text": "{{t:a}}", "semantics": {{"label": "{{t:b}}"}}}}}}"#
    );
    let e = validate_spec(&data, &large).expect_err("refused");
    assert_eq!(e.message, "String placeholders require strings");
    assert!(start.elapsed().as_secs() < 5, "took {:?}", start.elapsed());
}
