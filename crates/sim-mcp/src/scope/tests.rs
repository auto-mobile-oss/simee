use super::*;

fn mint(scopes: &Scopes, session: &str, device: &str, ask: &Ask, now: Instant) -> Result<Arc<Scope>, String> {
    scopes.mint(Target { session, device }, ask, &Safety::default(), Duration::from_secs(60), now, None).map(|(scope, _)| scope)
}

fn token_of(scope: &Scope) -> String {
    format!("Bearer {}", scope.token())
}

#[test]
fn a_token_belongs_to_one_session_until_it_is_revoked_or_its_lease_ends() {
    let (scopes, now) = (Scopes::default(), Instant::now());
    let one = mint(&scopes, "s-1", "phone-a", &Ask::default(), now).expect("mint");
    let two = mint(&scopes, "s-2", "phone-b", &Ask::default(), now).expect("mint");
    assert_ne!(one.token(), two.token());
    assert_eq!(one.token().len(), 64);
    let found = scopes.check(Some(&token_of(&one)), now).expect("live");
    assert_eq!((found.session.as_str(), found.device.as_str()), ("s-1", "phone-a"));
    assert_eq!(scopes.check(Some(&token_of(&two)), now).expect("live").device, "phone-b");
    assert!(scopes.check(Some("Bearer not-a-token"), now).is_none());
    assert!(scopes.check(None, now).is_none());
    // Revoked: refused from then on, and the sessions it opened are told it ended.
    assert_eq!(scopes.revoke("s-1").len(), 1);
    assert!(scopes.check(Some(&token_of(&one)), now).is_none());
    assert!(one.ended(now));
    assert!(scopes.check(Some(&token_of(&two)), now).is_some(), "another session's token is untouched");
    // The lease ends: the token dies with it.
    let later = now + Duration::from_secs(61);
    assert!(scopes.check(Some(&token_of(&two)), later).is_none());
    assert!(two.ended(later));
    assert_eq!(scopes.live(later), 0);
}

#[test]
fn opening_a_session_again_replaces_its_token() {
    let (scopes, now) = (Scopes::default(), Instant::now());
    let first = mint(&scopes, "s-1", "phone-a", &Ask::default(), now).expect("mint");
    let second = mint(&scopes, "s-1", "phone-a", &Ask::default(), now).expect("mint");
    assert!(scopes.check(Some(&token_of(&first)), now).is_none());
    assert!(scopes.check(Some(&token_of(&second)), now).is_some());
}

#[test]
fn a_device_or_session_that_could_name_more_is_refused() {
    let (scopes, now) = (Scopes::default(), Instant::now());
    for device in ["*", "ph?ne", "", "ci-*"] {
        let refused = mint(&scopes, "s-1", device, &Ask::default(), now).expect_err(device);
        assert!(refused.contains("can't be the only device"), "{refused}");
    }
    for session in ["../x", "a/b", "", "s 1"] {
        assert!(mint(&scopes, session, "phone", &Ask::default(), now).is_err(), "{session}");
    }
    assert_eq!(scopes.live(now), 0);
}

#[test]
fn the_server_policy_can_only_be_narrowed() {
    let now = Instant::now();
    let base = Safety::new(
        crate::policy::Policy::default().with_default(|p| {
            p.devices = Some(vec!["ci-*".into()]);
            p.read_only = true;
        }),
        None,
    );
    let scopes = Scopes::default();
    let mint = |device: &str| scopes.mint(Target { session: "s-1", device }, &Ask::default(), &base, Duration::from_secs(60), now, None);
    assert!(mint("prod-1").expect_err("outside the default").contains("device policy"));
    let (scope, _) = mint("ci-7").expect("inside");
    let policy = scope.safety().default_policy();
    assert_eq!(policy.devices.as_deref(), Some(&["ci-7".to_owned()][..]), "the one device, not the server's pattern");
    assert!(policy.read_only, "read-only stays");
    assert_eq!(policy.default_device.as_deref(), Some("ci-7"));
}

#[test]
fn toolsets_narrow_and_fleet_tools_are_always_disabled() {
    let (scopes, now) = (Scopes::default(), Instant::now());
    let ask = Ask::parse(&json!({"toolsets": ["core"], "tools_disabled": ["screenshot"]})).expect("ask");
    let scope = mint(&scopes, "s-1", "phone", &ask, now).expect("mint");
    let policy = scope.safety().default_policy();
    assert!(policy.tools_disabled.contains("screenshot"));
    for tool in [
        "create",
        "delete",
        "clone",
        "pool_run",
        "pool_set",
        "farm_status",
        "farm_ceiling",
        "session_open",
        "session_close",
        "sessions",
        "tooling_setup",
    ] {
        assert!(policy.tools_disabled.contains(tool), "{tool} is a fleet tool");
    }
    for tool in ["tap", "observe", "devices", "boot", "logs"] {
        assert!(!policy.tools_disabled.contains(tool), "{tool} works on the session's device");
    }
    let served = policy.toolsets.as_ref().expect("toolsets");
    assert_eq!(served.label(), "core");
}

#[test]
fn what_session_open_asks_is_checked_before_a_device_is_taken() {
    assert_eq!(Ask::parse(&json!({})), Ok(Ask::default()));
    for bad in [
        json!("core"),
        json!({"toolsets": "core"}),
        json!({"toolsets": ["nope"]}),
        json!({"tools_disabled": ["not_a_tool"]}),
        json!({"tools_disabled": [1]}),
        json!({"devices": ["*"]}),
    ] {
        assert!(Ask::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_scope_never_shows_its_token_in_debug_output() {
    let scopes = Scopes::default();
    let scope = mint(&scopes, "s-1", "phone", &Ask::default(), Instant::now()).expect("mint");
    assert!(!format!("{scope:?}").contains(scope.token()));
}

#[cfg(unix)]
#[test]
fn the_token_file_is_private_and_goes_when_the_token_does() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("simee-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (scopes, now) = (Scopes::default(), Instant::now());
    let dir = dir.join(DIR);
    let (scope, file) = scopes
        .mint(Target { session: "s-1", device: "phone" }, &Ask::default(), &Safety::default(), Duration::from_secs(60), now, Some(&dir))
        .expect("mint");
    let file = file.expect("a file");
    assert_eq!(file, dir.join("s-1.token"));
    assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&file).expect("read").trim(), scope.token());
    scopes.revoke("s-1");
    assert!(!file.exists(), "revoking removes the file");
    let (_, again) = scopes
        .mint(Target { session: "s-2", device: "phone" }, &Ask::default(), &Safety::default(), Duration::from_secs(1), now, Some(&dir))
        .expect("mint");
    let again = again.expect("file");
    assert!(again.exists());
    assert_eq!(scopes.live(now + Duration::from_secs(2)), 0);
    assert!(!again.exists(), "an ended lease removes the file");
    let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
}

#[test]
fn fleet_tools_are_named_by_prefix_and_by_name() {
    for tool in [
        "create",
        "delete",
        "pools",
        "pool_delete",
        "farm_status",
        "session_open",
        "sessions",
        "golden_ensure",
        "tooling_check",
        "storage",
        "reclaim",
        "device_lease",
        "link",
        "links",
    ] {
        assert!(is_fleet(tool), "{tool}");
    }
    for tool in ["tap", "type", "screenshot", "observe", "boot", "shutdown", "install", "launch", "devices", "logs", "network_flows"] {
        assert!(!is_fleet(tool), "{tool}");
    }
}
