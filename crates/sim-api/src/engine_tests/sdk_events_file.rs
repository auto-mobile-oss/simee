//! `simee-api-engine`'s `sdk_events/tests.rs`: what calls through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use crate::sdk_host::SdkHost;
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_api_engine::sdk_events::*;
    pub(super) use sim_core::platform::Platform;
    pub(super) use sim_core::sdk_channel::feed::{self, Cursor, MAX_PAGE};
    pub(super) use std::time::{Duration, Instant};
}
mod of_file {
    #![allow(unused_imports)]
    pub(super) use super::of_source::*;
    pub(super) use sim_core::net::UnixStream;
    pub(super) use sim_core::scratch::Scratch;
    pub(super) use std::io::{BufRead, BufReader, Write};
    pub(super) use std::path::Path;
    pub(super) use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
}
use of_file::*;

#[test]
fn the_dispatcher_serves_the_method_with_its_row() {
    let row = crate::METHODS.iter().find(|(m, ..)| *m == "sdk_events").expect("a METHODS row");
    assert!(row.1.contains("bundle_id?") && row.1.contains("wait_ms?") && row.1.contains("kinds?"));
    assert_eq!(crate::methods::platforms("sdk_events"), [Platform::Android, Platform::Ios]);
}
