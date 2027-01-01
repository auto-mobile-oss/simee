//! `simee-api-engine`'s `db/tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    #[cfg(test)]
    pub(super) use crate::containers::METADATA;
    pub(super) use crate::containers::{find_container, groups_of};
    pub(super) use crate::params::{need_str, opt_bool, opt_u64, str_param};
    pub(super) use crate::session::Session;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::db::*;
    pub(super) use sim_core::db_stamp::{self, DbStamp};
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_ios_guest::core_data;
    pub(super) use std::io::Read;
    pub(super) use std::path::{Component, Path, PathBuf};
    pub(super) use std::process::{Command, Stdio};
    pub(super) use std::time::{Duration, Instant};
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use crate::prefs::plist::{Plist, encode};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_core::platform::Platform;
    pub(super) use std::path::Path;
}
use of_file::*;

#[test]
fn help_lists_both_platforms_for_the_database_methods() {
    let help = crate::methods::call(&mut crate::methods::Session::default(), "help", &json!({"full": true})).expect("help");
    for method in METHODS {
        let row = help.as_array().and_then(|a| a.iter().find(|x| x["method"] == *method)).expect(method);
        assert_eq!(row["platforms"], json!(["android", "ios"]), "{method}");
    }
}
