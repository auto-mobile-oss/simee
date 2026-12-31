//! `simee-api-engine`'s `ios::siri::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::ios::siri::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::debug::{self, SiriReply};
    pub(super) use sim_core::device::DeviceState;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_coresim::Device;
    pub(super) use sim_api_engine::ios::Session;
    pub(super) use crate::params::{err, need_str};
}
use of_source::*;


#[test]
fn siri_is_ios_only_with_a_native_path() {
    assert_eq!(crate::methods::platforms("siri"), &[Platform::Ios]);
    assert_eq!(crate::backend::help("siri"), Some(json!({"ios": {"native": "all", "stock": "missing"}})));
}

#[test]
fn stock_is_unsupported_and_says_why() {
    let why = no_stock();
    assert!(why.starts_with("unsupported: "), "{why}");
    assert!(why.contains("simctl"), "{why}");
}

#[test]
fn the_tool_carries_the_entitlement_assistantd_checks() {
    assert!(ENTITLEMENTS.contains("<key>com.apple.assistant.settings</key>"));
    assert!(SOURCE.contains("startUIRequestWithText:") && SOURCE.contains("respondsToSelector"));
}
