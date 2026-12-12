#![allow(clippy::unwrap_used)]

use super::*;

// AutoMobile's captures (testdata/lock-settings/provenance.jsonc), one file per image.
const NONE_AUTOMOTIVE_API34: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-automotive-api34.txt");
const NONE_PHONE_API30: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-phone-api30.txt");
const NONE_PHONE_API33: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-phone-api33.txt");
const NONE_PHONE_API34: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-phone-api34.txt");
const NONE_PHONE_API35: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-phone-api35.txt");
const NONE_PHONE_API37: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-phone-api37.txt");
const NONE_TV_API36: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-tv-api36.txt");
const NONE_WATCH_API37: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-none-watch-api37.txt");
const PIN_AUTOMOTIVE_API34: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-automotive-api34.txt");
const PIN_PHONE_API30: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-phone-api30.txt");
const PIN_PHONE_API33: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-phone-api33.txt");
const PIN_PHONE_API34: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-phone-api34.txt");
const PIN_PHONE_API35: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-phone-api35.txt");
const PIN_PHONE_API37: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-phone-api37.txt");
const PIN_TV_API36: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-tv-api36.txt");
const PIN_WATCH_API37: &str = include_str!("../../testdata/lock-settings/dumpsys-lock-settings-pin-watch-api37.txt");

const NO_LOCK: LockReading = LockReading { kind: CredentialType::None, secure: Some(false) };
const PIN: LockReading = LockReading { kind: CredentialType::Pin, secure: Some(true) };

#[test]
fn no_lock_reads_none_on_every_image() {
    // API 30 prints `None`; API 34 and later print `NONE`.
    let dumps = [
        NONE_PHONE_API30,
        NONE_PHONE_API33,
        NONE_PHONE_API34,
        NONE_PHONE_API35,
        NONE_PHONE_API37,
        NONE_TV_API36,
        NONE_WATCH_API37,
        NONE_AUTOMOTIVE_API34,
    ];
    for dump in dumps {
        assert_eq!(credential(dump, 0), Some(NO_LOCK));
    }
}

#[test]
fn a_pin_reads_pin_on_the_phones_and_the_watch() {
    let dumps = [PIN_PHONE_API30, PIN_PHONE_API33, PIN_PHONE_API34, PIN_PHONE_API35, PIN_PHONE_API37, PIN_WATCH_API37];
    for dump in dumps {
        assert_eq!(credential(dump, 0), Some(PIN));
    }
}

#[test]
fn the_tv_image_refuses_a_pin_so_its_capture_still_reads_none() {
    // `locksettings set-pin` says the TV has no secure lock screen (provenance.jsonc).
    assert_eq!(credential(PIN_TV_API36, 0), Some(NO_LOCK));
}

#[test]
fn automotive_keeps_user_0_at_none_while_the_driver_holds_the_pin() {
    let dump = PIN_AUTOMOTIVE_API34;
    assert_eq!(credential(dump, 0), Some(NO_LOCK));
    assert_eq!(credential(dump, 10), Some(PIN));
    assert_eq!(users(dump), vec![(0, NO_LOCK), (10, PIN)]);
}

#[test]
fn a_user_the_dump_lacks_is_not_read() {
    assert_eq!(credential(PIN_PHONE_API34, 10), None);
    assert_eq!(users(PIN_PHONE_API34), vec![(0, PIN)]);
}

#[test]
fn the_storage_section_is_not_a_user() {
    // `User 0 [/data/system_de/0/spblob]:` follows the user states and holds no type line.
    let dump = NONE_PHONE_API30;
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
    let dump = PIN_PHONE_API34.replace('\n', "\r\n");
    assert_eq!(credential(&dump, 0), Some(PIN));
}
