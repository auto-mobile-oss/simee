#![allow(clippy::unwrap_used)]

use super::*;

// AutoMobile's captures (testdata/lock-settings/provenance.jsonc), one file per image.
macro_rules! capture {
    ($state:literal, $device:literal) => {
        include_str!(concat!("../../testdata/lock-settings/dumpsys-lock-settings-", $state, "-", $device, ".txt"))
    };
}

const NO_LOCK: LockReading = LockReading { kind: CredentialType::None, secure: Some(false) };
const PIN: LockReading = LockReading { kind: CredentialType::Pin, secure: Some(true) };

#[test]
fn no_lock_reads_none_on_every_image() {
    // API 30 prints `None`; API 34 and later print `NONE`.
    let dumps = [
        capture!("none", "phone-api30"),
        capture!("none", "phone-api33"),
        capture!("none", "phone-api34"),
        capture!("none", "phone-api35"),
        capture!("none", "phone-api37"),
        capture!("none", "tv-api36"),
        capture!("none", "watch-api37"),
        capture!("none", "automotive-api34"),
    ];
    for dump in dumps {
        assert_eq!(credential(dump, 0), Some(NO_LOCK));
    }
}

#[test]
fn a_pin_reads_pin_on_the_phones_and_the_watch() {
    let dumps = [
        capture!("pin", "phone-api30"),
        capture!("pin", "phone-api33"),
        capture!("pin", "phone-api34"),
        capture!("pin", "phone-api35"),
        capture!("pin", "phone-api37"),
        capture!("pin", "watch-api37"),
    ];
    for dump in dumps {
        assert_eq!(credential(dump, 0), Some(PIN));
    }
}

#[test]
fn the_tv_image_refuses_a_pin_so_its_capture_still_reads_none() {
    // `locksettings set-pin` says the TV has no secure lock screen (provenance.jsonc).
    assert_eq!(credential(capture!("pin", "tv-api36"), 0), Some(NO_LOCK));
}

#[test]
fn automotive_keeps_user_0_at_none_while_the_driver_holds_the_pin() {
    let dump = capture!("pin", "automotive-api34");
    assert_eq!(credential(dump, 0), Some(NO_LOCK));
    assert_eq!(credential(dump, 10), Some(PIN));
    assert_eq!(users(dump), vec![(0, NO_LOCK), (10, PIN)]);
}

#[test]
fn a_user_the_dump_lacks_is_not_read() {
    assert_eq!(credential(capture!("pin", "phone-api34"), 10), None);
    assert_eq!(users(capture!("pin", "phone-api34")), vec![(0, PIN)]);
}

#[test]
fn the_storage_section_is_not_a_user() {
    // `User 0 [/data/system_de/0/spblob]:` follows the user states and holds no type line.
    let dump = capture!("none", "phone-api30");
    assert_eq!(users(dump).len(), 1);
}

#[test]
fn android_10_integers() {
    let dump = |value: &str| format!("User State:\n  User 0\n    CredentialType: {value}\n");
    let kind = |value: &str| credential(&dump(value), 0).unwrap();
    // 2 is a PIN or a password: secure, kind unknown.
    assert_eq!(kind("2"), LockReading { kind: CredentialType::Unknown, secure: Some(true) });
    assert_eq!(kind("-1"), NO_LOCK);
    assert_eq!(kind("3"), PIN);
    assert_eq!(kind("4").kind, CredentialType::Password);
    assert_eq!(kind("1").kind, CredentialType::Pattern);
}

#[test]
fn names_fold_case_and_unknown_values_say_nothing() {
    let dump = |value: &str| format!("User State:\n  User 0\n    CredentialType: {value}\n");
    assert_eq!(credential(&dump("Pattern"), 0).unwrap().kind, CredentialType::Pattern);
    assert_eq!(credential(&dump("PASSWORD"), 0).unwrap().secure, Some(true));
    assert_eq!(credential(&dump("Biometric"), 0), Some(LockReading { kind: CredentialType::Unknown, secure: None }));
}

#[test]
fn a_dump_without_a_type_line_reads_nothing() {
    assert_eq!(credential("User State:\n  User 0\n    Quality: 0\n", 0), None);
    assert!(users("").is_empty());
    // A type line outside any user block is not a user's.
    assert!(users("CredentialType: PIN\n").is_empty());
}

#[test]
fn crlf_line_endings_read_the_same() {
    let dump = capture!("pin", "phone-api34").replace('\n', "\r\n");
    assert_eq!(credential(&dump, 0), Some(PIN));
}
