//! The applied rotation, other displays and API 24-27's `SurfaceOrientation:`, against AutoMobile's
//! window and legacy rotation captures (`testdata/window-rotation/`, copied with its LICENSE; the
//! expected rotations are the ones its `parseWindowManagerRotation` tests assert).

use super::*;

const MIRROR_LANDSCAPE: &str = include_str!("../../testdata/window-rotation/windowDumps/dumpsys-window-displays-mirror-landscape.txt");
const MIRROR_PORTRAIT: &str = include_str!("../../testdata/window-rotation/windowDumps/dumpsys-window-displays-mirror-portrait.txt");
const NOMIRROR_LANDSCAPE: &str = include_str!("../../testdata/window-rotation/windowDumps/dumpsys-window-displays-nomirror-landscape.txt");
const NOMIRROR_PORTRAIT: &str = include_str!("../../testdata/window-rotation/windowDumps/dumpsys-window-displays-nomirror-portrait.txt");
const API24_INPUT: &str = include_str!("../../testdata/window-rotation/legacy/api24-dumpsys-input-surface-orientation-landscape.txt");
const API27_INPUT: &str = include_str!("../../testdata/window-rotation/legacy/api27-dumpsys-input-surface-orientation-landscape.txt");

/// `Surface.ROTATION_n` as the reader reports it.
fn surface(n: u32) -> Option<Rotation> {
    Rotation::from_surface(n)
}

#[test]
fn api_36_default_display_with_and_without_a_mirror() {
    for (dump, n) in [(MIRROR_LANDSCAPE, 1), (MIRROR_PORTRAIT, 0), (NOMIRROR_LANDSCAPE, 1), (NOMIRROR_PORTRAIT, 0)] {
        let state = WindowState::parse(dump);
        assert_eq!(state.applied, surface(n));
        assert_eq!(state.rotation, surface(n));
        assert_eq!(WindowState::parse_display(dump, 0), state);
    }
}

#[test]
fn a_mirror_display_is_read_by_its_id() {
    assert_eq!(WindowState::parse_display(MIRROR_LANDSCAPE, 3).rotation, surface(0));
    assert_eq!(WindowState::parse_display(MIRROR_LANDSCAPE, 3).applied, surface(0));
    assert_eq!(WindowState::parse_display(MIRROR_PORTRAIT, 4).rotation, surface(0));
}

#[test]
fn a_display_the_dump_lacks_reads_as_nothing() {
    assert_eq!(WindowState::parse_display(MIRROR_PORTRAIT, 3), WindowState::default());
    assert_eq!(WindowState::parse_display(NOMIRROR_LANDSCAPE, 99), WindowState::default());
}

#[test]
fn the_applied_rotation_wins_over_the_requested_one() {
    // AutoMobile #15024: only the first mDisplayRotation (line 7) changes; mRotation=1 stays.
    let dump = NOMIRROR_LANDSCAPE.replacen("mDisplayRotation=ROTATION_90", "mDisplayRotation=ROTATION_0", 1);
    let state = WindowState::parse(&dump);
    assert_eq!(state.applied, surface(0));
    assert_eq!(state.rotation, surface(0));
}

#[test]
fn the_requested_rotation_stands_when_none_is_applied() {
    let dump = NOMIRROR_LANDSCAPE.replacen("mDisplayRotation=ROTATION_90", "mDisplayRotation=undefined", 1);
    let state = WindowState::parse(&dump);
    assert_eq!(state.applied, None);
    assert_eq!(state.rotation, surface(1));
}

#[test]
fn an_undefined_first_value_does_not_fall_through_to_a_later_window() {
    let (head, tail) = NOMIRROR_LANDSCAPE.split_once("mDisplayRotation=ROTATION_90").expect("the applied rotation");
    let later = tail.replace("mDisplayRotation=undefined", "mDisplayRotation=ROTATION_270");
    assert_ne!(later, tail, "a later window has an undefined one to turn");
    let state = WindowState::parse(&format!("{head}mDisplayRotation=undefined{later}"));
    assert_eq!(state.applied, None);
    assert_eq!(state.rotation, surface(1));
}

#[test]
fn headerless_dumps_have_no_applied_rotation() {
    let state = WindowState::parse("  mRotation=1 mAltOrientation=false\n  mUserRotationMode=1\n");
    assert_eq!((state.applied, state.rotation), (None, surface(1)));
}

#[test]
fn every_api_25_to_36_capture_reads_as_autos_expectation() {
    const API25: &str = include_str!("../../testdata/window-rotation/windowDumps/api25-window-dump.log");
    const API26: &str = include_str!("../../testdata/window-rotation/windowDumps/api26-settings-window-dump.log");
    const API27: &str = include_str!("../../testdata/window-rotation/windowDumps/api27-settings-window-dump.log");
    const API28: &str = include_str!("../../testdata/window-rotation/windowDumps/api28-settings-window-dump.log");
    const API29: &str = include_str!("../../testdata/window-rotation/windowDumps/api29-settings-window-dump.log");
    const API30: &str = include_str!("../../testdata/window-rotation/windowDumps/api30-settings-window-dump.log");
    const API31: &str = include_str!("../../testdata/window-rotation/windowDumps/api31-settings-window-dump.log");
    const API32: &str = include_str!("../../testdata/window-rotation/windowDumps/api32-settings-window-dump.log");
    const API33: &str = include_str!("../../testdata/window-rotation/windowDumps/api33-settings-window-dump.log");
    const API34: &str = include_str!("../../testdata/window-rotation/windowDumps/api34-settings-window-dump.log");
    const API35: &str = include_str!("../../testdata/window-rotation/windowDumps/api35-settings-window-dump.log");
    const API36: &str = include_str!("../../testdata/window-rotation/windowDumps/api36-settings-window-dump.log");
    for (api, dump, requested) in [
        (26, API26, 0),
        (27, API27, 0),
        (28, API28, 3),
        (29, API29, 0),
        (30, API30, 0),
        (31, API31, 0),
        (32, API32, 0),
        (33, API33, 0),
        (34, API34, 0),
        (35, API35, 0),
        (36, API36, 0),
    ] {
        let state = WindowState::parse(dump);
        assert_eq!(state.rotation, surface(requested), "API {api}");
        // These captures have no `Display:` header, so no applied rotation is attributable.
        assert_eq!(state.applied, None, "API {api}");
    }
    // The API 25 capture has no mRotation= at all.
    assert_eq!(WindowState::parse(API25).rotation, None);
}

#[test]
fn api_24_and_27_have_the_rotation_in_dumpsys_input() {
    assert_eq!(input_surface_orientation(API24_INPUT), surface(1));
    assert_eq!(input_surface_orientation(API27_INPUT), surface(1));
    assert_eq!(input_surface_orientation("SurfaceOrientation: 4\n"), None);
    assert_eq!(input_surface_orientation("no such line"), None);
    assert_eq!(input_surface_orientation("  SurfaceOrientation: 3\n  SurfaceOrientation: 1\n"), surface(3));
}

#[test]
fn the_legacy_capture_has_no_window_rotation() {
    const LEGACY: &str = include_str!("../../testdata/window-rotation/legacy/api24-27-unset-user-rotation.txt");
    assert_eq!(WindowState::parse(LEGACY).rotation, None);
}
