//! `simee-api-engine`'s `system_alert_tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::system_alert::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_a11y::act::Act;
    pub(super) use sim_a11y::wire::ObserveFrame;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::system_alert::{self as alerts, Alert, Button, Press};
    pub(super) use crate::observe::{Automation, Reader, code, coded};
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_a11y::act::{Act, Acted};
    pub(super) use crate::observe::{Automation, Reader, Stream};
}
use of_file::*;

#[test]
fn the_method_table_names_the_platforms_and_their_backends() {
    let row = crate::METHODS.iter().find(|(n, ..)| *n == "system_alert").expect("system_alert is a method");
    assert!(row.1.contains("press?"), "{}", row.1);
    assert_eq!(crate::platforms("system_alert"), [Platform::Android, Platform::Ios]);
    let d = crate::backend::declared("system_alert", Platform::Android).expect("declared");
    assert!(d.mutating, "a call with press changes the device");
}
