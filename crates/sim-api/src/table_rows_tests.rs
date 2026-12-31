//! The method table's rows for methods whose code is in `simee-api-base`, which can't see the table.

use serde_json::json;

use sim_core::platform::Platform;

use crate::METHODS;

#[test]
fn the_method_table_describes_both_methods_for_both_platforms() {
    for name in ["a11y_tree", "a11y_element"] {
        let row = METHODS.iter().find(|(n, ..)| *n == name).unwrap_or_else(|| panic!("{name} is a method"));
        assert!(row.1.starts_with("device"), "{name}: {}", row.1);
    }
}

#[test]
fn appearance_is_current_or_both_in_the_method_table() {
    let (_, params, doc) = METHODS.iter().find(|(name, ..)| *name == "contrast_check").expect("contrast_check is a method");
    assert!(params.contains("appearance?(current|both)"), "{params}");
    assert!(doc.contains("appearance both"), "{doc}");
}

#[test]
fn the_calls_named_are_methods() {
    let names: Vec<&str> = METHODS.iter().map(|m| m.0).collect();
    for m in crate::drives::ALWAYS.iter().chain(crate::drives::MAKES) {
        assert!(names.contains(m), "{m}");
    }
}

#[test]
fn the_method_table_says_where_each_platform_reads() {
    let row = METHODS.iter().find(|(n, ..)| *n == "a11y_audit").expect("a11y_audit is a method");
    assert!(row.1.starts_with("device") && row.1.contains("backend?(auto|native|stock); Android:"), "{}", row.1);
    assert!(
        row.2.contains("with backend stock `uiautomator dump`") && row.2.contains("simee's UI server") && row.2.contains("#2114"),
        "{}",
        row.2
    );
    assert_eq!(
        crate::backend::help("a11y_audit"),
        Some(json!({"android": {"native": "all", "stock": "all"}, "ios": {"native": "all", "stock": "all"}}))
    );
}

#[test]
fn the_settings_methods_work_on_both_platforms_and_display_density_on_android() {
    for m in ["appearance", "privacy", "content_size"] {
        assert_eq!(crate::platforms(m), Platform::ALL, "{m}");
    }
    assert_eq!(crate::platforms("display_density"), [Platform::Android]);
}

/// iOS has no fault methods: the dispatcher answers that they work on Android devices only.
#[test]
fn the_fault_methods_are_android_only() {
    for m in ["fault", "fault_state"] {
        assert_eq!(crate::platforms(m), [Platform::Android], "{m}");
    }
}

#[test]
fn the_android_crates_rows_say_what_the_catalog_says_they_change() {
    let wrong: Vec<&str> = sim_api_android::backend::DECLARED
        .iter()
        .filter(|(method, _, _, mutating)| *mutating != crate::backend::mutating(method))
        .map(|(method, ..)| *method)
        .collect();
    assert_eq!(wrong, [""; 0], "rows whose `mutating` isn't the catalog's");
}

#[test]
fn the_methods_the_android_crate_refuses_backend_for_are_declared() {
    for method in sim_api_android::backend::BYPASSED {
        assert!(crate::backend::is_declared(method), "{method}");
    }
}

#[test]
fn locale_and_add_media_are_on_both_platforms() {
    for m in ["locale", "add_media"] {
        assert_eq!(crate::platforms(m), Platform::ALL, "{m}");
    }
}
