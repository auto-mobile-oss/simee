//! `simee-api-engine`'s `apk_check::tests`: they call through the table (#2633).

mod of_source {
    #![allow(unused_imports)]
    pub(super) use sim_api_engine::apk_check::*;
    pub(super) use std::path::{Path, PathBuf};
    pub(super) use serde_json::{Value, json};
    pub(super) use sim_android::apps::Adb;
    pub(super) use sim_core::apk_check::{self as core, Apk, DeviceFacts, Report};
}
use of_source::*;

use sim_core::apk_check::testing::apk;
use sim_core::axml::testing::{Element, Value as Attr};


/// #6015: the version name beside the code, in the answer the schema describes.
#[test]
fn the_answer_has_the_version_name_or_says_why_not() {
    let dir = sim_core::scratch::Scratch::new("simee-6015");
    let write = |file: &str, more: &[(&str, Attr<'_>)]| {
        let attrs = [&[("package", Attr::Text("com.example.app")), ("android:versionCode", Attr::Int(7))], more].concat();
        let manifest: [Element<'_>; 1] = [("manifest", &attrs)];
        std::fs::write(dir.join(file), apk(&manifest, &[], Some(b"certificate"))).expect("writes");
        dir.join(file)
    };
    let ask = |p: Value| {
        let answer = call(&p, None).expect("answers");
        assert!(crate::outputs::conforms(&crate::output_schema("apk_check").expect("schema"), &answer), "{answer}");
        let said = answer["not_checked"].as_array().expect("a list").iter().any(|n| n["check"] == "version_name");
        (answer["version_code"].clone(), answer["version_name"].clone(), said)
    };
    let plain = write("base.apk", &[("android:versionName", Attr::Text("1.2.3"))]);
    assert_eq!(ask(json!({"path": plain})), (json!(7), json!("1.2.3"), false));
    let split = write("config.en.apk", &[("split", Attr::Text("config.en"))]);
    assert_eq!(ask(json!({"path": split, "paths": [plain]})), (json!(7), json!("1.2.3"), false), "the base's");
    let resource = write("resource.apk", &[("android:versionName", Attr::Resource(0x7f01_0001))]);
    assert_eq!(ask(json!({"path": resource})), (json!(7), Value::Null, true));
    assert_eq!(ask(json!({"path": write("none.apk", &[])})), (json!(7), Value::Null, false));
}
