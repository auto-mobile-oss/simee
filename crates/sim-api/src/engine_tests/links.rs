//! `simee-api-engine`'s `links::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::links::*;
    pub(super) use sim_prefs_links::links::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::link::{self, Pair, Record};
    pub(super) use sim_core::platform::Platform;
    pub(super) use crate::params::{str_param, strings};
    pub(super) use crate::session::Session;
    pub(super) use sim_prefs_links::links::records::{Dev, RecordHost};
}
use of_source::*;


#[test]
fn the_docs_and_schemas_agree_with_the_method_table() {
    for (method, params, _) in crate::METHODS.iter().filter(|(m, ..)| is_method(m)) {
        assert!(params.contains("set?"), "{method} takes the device set (#409)");
        assert!(crate::output_schema(method).is_some(), "{method} has no output schema");
        let schema = crate::input_schema(method).expect("input schema");
        for (name, prop) in schema["properties"].as_object().expect("properties") {
            assert!(prop.get("type").is_some(), "{method}'s `{name}` has no type in schema.rs");
        }
    }
    let schema = crate::input_schema("links").expect("links");
    assert_eq!(schema["properties"]["state"]["type"], "string", "a link state's name, not a number");
    assert_eq!(crate::input_schema("link").expect("link")["properties"]["active"]["type"], "boolean");
}

#[test]
fn the_methods_are_lifecycle_tools_with_their_effects() {
    use crate::catalog::{Effect, Group, effect, group};
    for m in METHODS {
        assert_eq!(group(m), Some(Group::Lifecycle), "{m}");
        assert_eq!(crate::platforms(m), Platform::ALL, "{m}: watch pairs on iOS, headset-phone links on both");
    }
    assert_eq!(effect("links"), Some(Effect::Read));
    assert_eq!(effect("link_status"), Some(Effect::Read));
    assert_eq!(effect("link"), Some(Effect::Set));
    // CoreSimulator's unpair may shut the watch down and erase it (docs/design/device-links.md,
    // open question 12): classed as what it may do until a device shows it doesn't.
    assert_eq!(effect("unlink"), Some(Effect::Destroy));
    // Not in `core` yet: the design puts `links` and `link_status` there, but their schemas
    // grow the default tools/list past the MCP evals' 10% budget (+21.7%).
    assert!(METHODS.iter().all(|m| !crate::catalog::CORE.contains(m)));
}
