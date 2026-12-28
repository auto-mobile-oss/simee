use super::*;

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/testdata/ctrlproxy/{name}", env!("CARGO_MANIFEST_DIR"))).expect("fixture")
}

fn list(entries: &[&str]) -> Vec<String> {
    entries.iter().map(|e| (*e).to_owned()).collect()
}

const TALKBACK: &str = "com.google.android.marvin.talkback/com.google.android.marvin.talkback.TalkBackService";

#[test]
fn the_service_belongs_to_the_driver_package() {
    assert_eq!(PACKAGE, AUTOMOBILE_DRIVER);
    assert_eq!(SERVICE, format!("{PACKAGE}/{PACKAGE}.CtrlProxy"));
}

#[test]
fn actions_default_to_status_and_name_the_ones_android_has() {
    assert_eq!(Action::parse(None), Ok(Action::Status));
    for a in [Action::Install, Action::Enable, Action::Status, Action::Remove] {
        assert_eq!(Action::parse(Some(a.name())), Ok(a));
    }
    // The iOS runner's verbs aren't Android's.
    let e = Action::parse(Some("start")).expect_err("start");
    assert!(e.contains("install, enable, status or remove"), "{e}");
}

#[test]
fn the_package_dump_gives_the_version_on_both_releases() {
    assert_eq!(parse_package(&fixture("package-api30-installed.txt")), (true, Some("0.4.2-debug".into()), Some(7)));
    assert_eq!(parse_package(&fixture("package-api36-installed.txt")), (true, Some("0.0.1".into()), Some(1)));
}

#[test]
fn a_missing_package_and_one_removed_with_its_data_kept_are_not_installed() {
    for name in ["package-api30-missing.txt", "package-api36-missing.txt"] {
        assert_eq!(parse_package(&fixture(name)), (false, None, None), "{name}");
    }
    let (installed, name, _) = parse_package(&fixture("package-api36-uninstalled-keep-data.txt"));
    assert!(!installed);
    assert_eq!(name.as_deref(), Some("0.0.1"));
}

#[test]
fn another_packages_version_isnt_read() {
    let dump = "Packages:\n  Package [com.other] (1):\n    versionName=9.9\n  Package [dev.jasonpearson.automobile.ctrlproxy] (2):\n    versionName=1.2\n\nShared users:\n  versionName=7\n";
    assert_eq!(parse_package(dump), (true, Some("1.2".into()), None));
}

#[test]
fn bound_means_the_bound_services_block_names_the_service() {
    assert!(parse_bound(&fixture("accessibility-api30-bound.txt")));
    assert!(parse_bound(&fixture("accessibility-api36-bound.txt")));
    // Installed and enabled but not bound: the service is named in other blocks only.
    assert!(!parse_bound(&fixture("accessibility-api36-enabled-unbound.txt")));
    assert!(!parse_bound(&fixture("accessibility-api30-disabled.txt")));
    assert!(!parse_bound(""));
    // The same image also names a bound service by its label alone (#2456).
    let by_label = "     Bound services:{Service[label=AutoMobile CtrlProxy, feedbackType[FEEDBACK_GENERIC], capabilities=161]}\n";
    assert!(parse_bound(by_label));
    assert!(!parse_bound(&by_label.replace("AutoMobile CtrlProxy", "Not AutoMobile CtrlProxy")));
}

#[test]
fn api27_lists_the_bound_service_by_label_in_the_user_state() {
    assert!(parse_bound(&fixture("accessibility-api27-bound.txt")));
    assert!(!parse_bound(&fixture("accessibility-api27-unbound.txt")));
    let other = "User state[attributes:{id=0}\n           services:{Service[label=Not AutoMobile CtrlProxy Helper, feedbackType[FEEDBACK_GENERIC]]}]\n";
    assert!(!parse_bound(other));
    let keyboard = "User state[attributes:{id=0}\n           services:{Service[label=AutoMobile CtrlProxy Keyboard, feedbackType[FEEDBACK_GENERIC]]}]\n";
    assert!(!parse_bound(keyboard));
}

#[test]
fn the_services_setting_parses_unset_empty_and_listed() {
    assert!(parse_services(&fixture("services-unset.txt")).is_empty());
    assert!(parse_services("").is_empty());
    assert_eq!(parse_services(&fixture("services-talkback.txt")), list(&[TALKBACK]));
    assert_eq!(parse_services(&fixture("services-talkback-and-ctrlproxy.txt")), list(&[TALKBACK, SERVICE]));
}

#[test]
fn enabling_adds_the_service_without_dropping_the_others() {
    let before = parse_services(&fixture("services-talkback.txt"));
    let after = with_service(&before).expect("added");
    assert_eq!(after, list(&[TALKBACK, SERVICE]));
    assert_eq!(join_services(&after), fixture("services-talkback-and-ctrlproxy.txt").trim());
    assert_eq!(with_service(&[]), Some(list(&[SERVICE])));
}

#[test]
fn enabling_twice_changes_nothing() {
    let once = with_service(&list(&[TALKBACK])).expect("added");
    assert_eq!(with_service(&once), None);
    // The short form the settings accept counts as the service.
    assert_eq!(with_service(&list(&[&format!("{PACKAGE}/.CtrlProxy")])), None);
}

#[test]
fn removing_restores_the_list_as_it_was() {
    for before in [list(&[]), list(&[TALKBACK]), list(&["a/.A", TALKBACK, "z/.Z"])] {
        let enabled = with_service(&before).expect("added");
        assert_eq!(without_service(&enabled), Some(before));
    }
    assert_eq!(without_service(&list(&[TALKBACK])), None, "nothing to take out");
}

#[test]
fn the_state_is_the_furthest_step_reached() {
    let mut s = Status::default();
    assert_eq!(s.state(None), State::Missing);
    s.installed = true;
    s.version_name = Some("0.0.1".into());
    assert_eq!(s.state(None), State::Installed);
    s.enabled = true;
    assert_eq!(s.state(None), State::Enabled);
    s.bound = true;
    assert_eq!(s.state(None), State::Bound);
    s.answering = true;
    assert_eq!(s.state(None), State::Answering);
    assert_eq!(s.state(Some("0.0.1")), State::Answering);
    assert_eq!(s.state(Some("0.0.2")), State::VersionMismatch);
    assert_eq!(State::VersionMismatch.name(), "version_mismatch");
}

#[test]
fn commands_are_the_settings_and_dumpsys_words() {
    assert_eq!(settings_get(SERVICES_KEY).join(" "), "settings get secure enabled_accessibility_services");
    assert_eq!(settings_put(ENABLED_KEY, "1").join(" "), "settings put secure accessibility_enabled 1");
    assert_eq!(settings_delete(SERVICES_KEY).join(" "), "settings delete secure enabled_accessibility_services");
    assert_eq!(dump_package().join(" "), "dumpsys package dev.jasonpearson.automobile.ctrlproxy");
    assert_eq!(dump_accessibility().join(" "), "dumpsys accessibility");
}
