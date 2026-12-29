use super::*;

/// Sections a simulator wrote (`testdata/ios-notification-settings/`).
const RECORDED: &[u8] = include_bytes!("../testdata/ios-notification-settings/VersionedSectionInfo.plist");

fn recorded(app: &str) -> Authorization {
    read(RECORDED, &format!("com.example.{app}")).expect(app)
}

/// A store with one section, `com.a`, of these settings.
fn store(settings: &[(&str, i64)]) -> Vec<u8> {
    let object = |class: &str, fields| Obj::Object { class: class.into(), fields };
    let settings = settings.iter().map(|(k, v)| ((*k).to_owned(), Obj::Int(*v))).collect();
    let section = object("BBSectionInfo", vec![("sectionInfoSettings".into(), object("BBSectionInfoSettings", settings))]);
    store_of(Plist::Data(archive::encode_bytes(&section).expect("archive")))
}

fn store_of(section: Plist) -> Vec<u8> {
    let sections = Plist::Dict(vec![("com.a".into(), section)]);
    binary::write(&Plist::Dict(vec![("sectionInfo".into(), sections)])).expect("plist")
}

fn settings(authorization: i64, push: i64) -> [(&'static str, i64); 5] {
    [
        ("authorizationStatus", authorization),
        ("pushSettings", push),
        ("alertType", 1),
        ("lockScreenSetting", 2),
        ("notificationCenterSetting", 0),
    ]
}

#[test]
fn a_simulators_own_sections_read_as_the_app_was_told() {
    let all = Settings {
        alert: Some(true),
        badge: Some(true),
        sound: Some(true),
        lock_screen: Some(true),
        notification_center: Some(true),
        style: AlertStyle::Banner,
    };
    assert_eq!(recorded("allowed"), Authorization { state: PrivacyState::Granted, settings: Some(all) });
    assert_eq!(recorded("denied"), Authorization { state: PrivacyState::Denied, settings: Some(all) });
    assert_eq!(recorded("reset").state, PrivacyState::NotDetermined);
    let quiet = Settings {
        alert: Some(false),
        badge: Some(false),
        sound: Some(false),
        lock_screen: Some(false),
        notification_center: Some(true),
        style: AlertStyle::None,
    };
    assert_eq!(recorded("provisional"), Authorization { state: PrivacyState::Provisional, settings: Some(quiet) });
    assert_eq!(recorded("other"), Authorization::NEVER_ASKED);
}

#[test]
fn what_an_app_never_asked_for_is_null() {
    // Alert (4) and sound (2) asked for, sound (2 << 3) on.
    let got = read(&store(&settings(4, 4 | 2 | 16)), "com.a").expect("read");
    assert_eq!(
        got.to_json(),
        json!({"state": "ephemeral", "settings": {"alert": false, "badge": null, "sound": true, "lock_screen": true,
            "notification_center": null, "style": "banner"}})
    );
    assert_eq!(Authorization::NEVER_ASKED.to_json(), json!({"state": "not_determined", "settings": null}));
}

#[test]
fn another_format_is_an_error_and_not_a_guess() {
    let refused = |bytes: &[u8], says: &str| {
        let why = read(bytes, "com.a").expect_err(says);
        assert!(why.contains(says), "{why}");
    };
    refused(b"", "not a property list");
    refused(b"bplist00", "binary property list");
    let xml = |inner: &str| format!("<plist version=\"1.0\"><dict>{inner}</dict></plist>").into_bytes();
    refused(&xml(""), "no `sectionInfo`");
    refused(&xml("<key>sectionInfo</key><dict><key>com.a</key><true/></dict>"), "aren't an archive");
    // A new device's, before any app is in it.
    let empty = xml("<key>sectionInfo</key><dict/><key>sectionInfoVersionNumber</key><integer>3</integer>");
    assert_eq!(read(&empty, "com.a"), Ok(Authorization::NEVER_ASKED));
    refused(&binary::write(&Plist::Dict(vec![("sections".into(), Plist::Dict(vec![]))])).expect("plist"), "no `sectionInfo`");
    refused(&store_of(Plist::Int(2)), "aren't an archive");
    refused(&store_of(Plist::Data(b"bplist00".to_vec())), "`com.a`");
    refused(&store_of(Plist::Data(archive::encode_bytes(&Obj::string("x")).expect("archive"))), "no `BBSectionInfoSettings`");
    refused(&store(&settings(5, 63)), "`authorizationStatus` is 5");
    refused(&store(&settings(2, 63)[..1]), "no `pushSettings`");
    let mut odd = settings(2, 63);
    odd[2].1 = 9;
    refused(&store(&odd), "`alertType` is 9");
    // Another app's section, however odd, doesn't get in the way.
    assert_eq!(read(&store_of(Plist::Int(2)), "com.b"), Ok(Authorization::NEVER_ASKED));
}

#[test]
fn the_tools_last_line_is_its_answer() {
    assert_eq!(tool_answer("noise\nok\n", "warning"), Ok(()));
    let unavailable = "unavailable: this runtime has no BulletinBoard framework";
    assert_eq!(tool_answer(unavailable, ""), Err(unavailable.into()));
    assert_eq!(tool_answer("failed: too late\n", ""), Err("the notification settings tool: too late".into()));
    assert!(tool_answer("", "a\ncrashed\n").expect_err("none").ends_with("gave no answer: crashed"));
}
