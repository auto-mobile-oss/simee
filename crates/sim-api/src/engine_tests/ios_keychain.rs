//! `simee-api-engine`'s `ios::keychain::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::ios::keychain::*;
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::time::Duration;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::device::DeviceState;
    pub(super) use sim_core::keychain::{self, Call, Item, MISSING_ENTITLEMENT};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_coresim::Device;
    pub(super) use sim_api_engine::ios::{Session, booted_with_simctl, stock_settings};
    pub(super) use crate::params::{err, need_str};
}
use of_source::*;


#[test]
fn keychain_items_is_ios_only_with_two_paths() {
    assert_eq!(crate::methods::platforms("keychain_items"), &[Platform::Ios]);
    assert_eq!(crate::backend::help("keychain_items"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
}

#[test]
fn the_tool_never_asks_for_a_secret() {
    let code: String = SOURCE.lines().filter(|l| !l.trim_start().starts_with("//")).collect();
    assert!(code.contains("kSecReturnAttributes") && code.contains("kSecReturnPersistentRef"));
    assert!(!code.contains("kSecReturnData") && !code.contains("kSecReturnRef"));
}
