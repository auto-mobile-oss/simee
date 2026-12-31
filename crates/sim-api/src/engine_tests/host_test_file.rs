//! `simee-api-engine`'s `host_test_tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::params::{opt_bool, opt_u64, str_param};
    pub(super) use crate::work_dir::WorkDir;
    pub(super) use emu_hostart::run::{self, Job};
    pub(super) use emu_hostart::{launch, runtime::Runtime};
    pub(super) use emu_sdk::hostart::{self as provision, Pinned};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::host_test::*;
    pub(super) use sim_core::host_art::{self, ApiProfile, Build, Framework};
    pub(super) use sim_core::host_test::{self, Ending, Run, Status, Test};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::{bazel_test, gradle_test, junit_xml};
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use std::time::Duration;
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use serde_json::json;
    pub(super) use sim_core::backend::parity_diff;
}
use of_file::*;

#[test]
fn the_catalog_classes_it_as_code_run_on_the_host_for_android_only() {
    assert_eq!(crate::catalog::effect("host_test"), Some(crate::catalog::Effect::Danger));
    assert!(crate::methods::platforms("host_test") == [Platform::Android]);
}
