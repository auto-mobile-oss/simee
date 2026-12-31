//! `simee-api-engine`'s `ios::shake::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::ios::shake::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::debug;
    pub(super) use sim_core::device::DeviceState;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_coresim::Device;
    pub(super) use sim_api_engine::ios::{Session, booted_with_simctl, simctl_for, stock_read};
    pub(super) use crate::params::err;
}
use of_source::*;


#[test]
fn androids_swing_parameters_are_refused() {
    assert_eq!(refuse_android_params(&json!({"device": "x", "backend": "stock", "set": null})), Ok(()));
    // A null is a parameter left out.
    assert_eq!(refuse_android_params(&json!({"device": "x", "intensity": null})), Ok(()));
    let why = refuse_android_params(&json!({"device": "x", "duration_ms": 500})).expect_err("refused");
    assert!(why.contains("`duration_ms` is Android's"), "{why}");
}

#[test]
fn shake_has_both_paths_on_ios_and_android_keeps_one() {
    assert_eq!(crate::methods::platforms("shake"), &Platform::ALL);
    assert_eq!(crate::backend::help("shake"), Some(json!({"ios": {"native": "all", "stock": "all"}})));
}
