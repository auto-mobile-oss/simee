#![allow(clippy::unwrap_used)]

use super::*;

// AutoMobile's AAOS 34 userdebug captures (testdata/car-state/provenance.jsonc).
const DRIVING_PARKED: &str = include_str!("../../testdata/car-state/cap-drivingstate-parked.txt");
const DRIVING_MOVING: &str = include_str!("../../testdata/car-state/cap-drivingstate-moving.txt");
const UXR_PARKED: &str = include_str!("../../testdata/car-state/cap-uxr-parked.txt");
const UXR_MOVING: &str = include_str!("../../testdata/car-state/cap-uxr-moving.txt");
const UXR_DRIVING: &str = include_str!("../../testdata/car-state/cap-uxr-driving.txt");
const DO_CAR_SETTINGS: &str = include_str!("../../testdata/car-state/cap-do-activities-car-settings.txt");
const DO_ANDROID_SETTINGS: &str = include_str!("../../testdata/car-state/cap-do-activities-android-settings.txt");

#[test]
fn parked_and_moving_driving_states() {
    assert_eq!(driving_state(DRIVING_PARKED), Some(DrivingState::Parked));
    assert_eq!(driving_state(DRIVING_MOVING), Some(DrivingState::Moving));
    assert_eq!(driving_state("Current Driving State: 1"), Some(DrivingState::Idling));
    assert_eq!(driving_state("Current Driving State: 3"), None);
    assert_eq!(driving_state("permission denied"), None);
    assert_eq!(DrivingState::Idling.as_str(), "idling");
}

#[test]
fn selects_the_observed_display_never_the_last() {
    let ux = |do_required, mask| Some(UxRestrictions { do_required, mask });
    assert_eq!(ux_restrictions(UXR_PARKED, 0), ux(false, 0));
    assert_eq!(ux_restrictions(UXR_MOVING, 0), ux(true, 255));
    assert_eq!(ux_restrictions(UXR_DRIVING, 0), ux(true, 16));
    assert_eq!(ux_restrictions(UXR_PARKED, 3).unwrap().mask, 511);
    assert_eq!(ux_restrictions(UXR_MOVING, 9), None);
    assert_eq!(ux_restrictions("", 0), None);
}

#[test]
fn malformed_ux_lines_are_none() {
    for text in [
        "Display id: 0 UXR: DO: maybe UxR: 1 time: 5",
        "Display id: 0 UXR: DO: true UxR: -1 time: 5",
        "Display id: 0 UXR: DO: true UxR: 99999999999 time: 5",
        "Display id: x UXR: DO: true UxR: 1 time: 5",
        "Display id: 0 UXR: DO: true UxR: 1",
    ] {
        assert_eq!(ux_restrictions(text, 0), None, "{text}");
    }
}

#[test]
fn do_list_needs_its_header_and_keeps_full_class_names() {
    let activities = do_activities(DO_CAR_SETTINGS, "com.android.car.settings").unwrap();
    assert!(activities.contains("com.android.car.settings.common.CarSettingActivities$HomepageActivity"));
    assert!(!activities.contains("com.android.car.settings.MissingActivity"));
    assert_eq!(do_activities(DO_ANDROID_SETTINGS, "com.android.settings"), Some(BTreeSet::new()));
    assert_eq!(do_activities(DO_CAR_SETTINGS, "com.android.settings"), None);
    assert_eq!(do_activities("permission denied", "com.android.settings"), None);
    assert_eq!(do_activities("", "com.android.settings"), None);
    assert_eq!(do_activities("DO Activities for a.b\nnot a class!", "a.b"), None);
}
