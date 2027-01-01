//! `simee-api-engine`'s `add_files/tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::android_content::Agent;
    pub(super) use crate::android_fault::Shell;
    pub(super) use crate::android_locale::{Clock, HostClock};
    pub(super) use crate::android_media::Target;
    pub(super) use crate::params::str_param;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::{Android, Device};
    pub(super) use sim_api_engine::add_files::*;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_guest::content_provider::{self as cp, Request};
    pub(super) use sim_guest::documents::{self as docs, Location};
    pub(super) use sim_guest::media::{self, android as cmd};
    pub(super) use std::collections::HashSet;
    pub(super) use std::io::Read;
    pub(super) use std::path::{Path, PathBuf};
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use std::cell::RefCell;
    pub(super) use std::collections::BTreeMap;
    pub(super) use std::time::{Duration, Instant};
}
use of_file::*;

#[test]
fn add_files_is_on_both_platforms_with_its_backends() {
    assert_eq!(crate::platforms("add_files"), Platform::ALL);
    let help = crate::backend::help("add_files").expect("declared");
    assert_eq!(help["android"]["native"]["since"], 30);
    assert_eq!(help["ios"]["stock"], "missing");
}
