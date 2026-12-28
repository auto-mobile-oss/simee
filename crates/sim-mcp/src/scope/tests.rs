use std::sync::mpsc::channel;
use std::time::Duration;

use super::*;
use crate::backend::fake::{Fake, Scratch};
use crate::rpc::{EXT_TASKS, META_CLIENT_CAPS, META_VERSION, MODERN};
use crate::server::Timing;

const ENDED: &str = "session_ended: session `s-1` was closed";

fn target<'a>(session: &'a str, device: &'a str) -> Target<'a> {
    Target { session, device, owner: "session:s-1" }
}

fn mint(scopes: &Scopes, session: &str, device: &str, ask: &Ask) -> Result<Arc<Scope>, String> {
    scopes.mint(target(session, device), ask, &Safety::default(), None).map(|(scope, _)| scope)
}

fn token_of(scope: &Scope) -> String {
    format!("Bearer {}", scope.token())
}

#[test]
fn a_token_belongs_to_one_session_until_it_is_revoked() {
    let scopes = Scopes::default();
    let one = mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint");
    let two = mint(&scopes, "s-2", "phone-b", &Ask::default()).expect("mint");
    assert_ne!(one.token(), two.token());
    assert_eq!(one.token().len(), 64);
    let found = scopes.check(Some(&token_of(&one))).expect("live");
    assert_eq!((found.session.as_str(), found.device.as_str()), ("s-1", "phone-a"));
    assert_eq!(scopes.check(Some(&token_of(&two))).expect("live").device, "phone-b");
    assert!(scopes.check(Some("Bearer not-a-token")).is_none());
    assert!(scopes.check(None).is_none());
    // Revoked: refused from then on, and the sessions it opened are told it ended.
    assert_eq!(scopes.revoke("s-1", ENDED).len(), 1);
    assert!(scopes.check(Some(&token_of(&one))).is_none());
    assert!(one.ended());
    assert!(scopes.check(Some(&token_of(&two))).is_some(), "another session's token is untouched");
    assert!(!two.ended());
    assert_eq!(scopes.live(), 1);
}

#[test]
fn an_ended_token_is_known_for_a_while_by_its_hash_alone() {
    let scopes = Scopes::default();
    let one = mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint");
    let header = token_of(&one);
    assert_eq!(scopes.why_ended(Some(&header)), None, "a live token hasn't ended");
    scopes.revoke("s-1", ENDED);
    assert_eq!(scopes.why_ended(Some(&header)).as_deref(), Some(ENDED));
    assert_eq!(scopes.why_ended(Some("Bearer never-issued")), None);
    assert_eq!(scopes.why_ended(None), None);
    // What is kept is not the token, and doesn't pass for it.
    let kept = lock(&scopes.ended)[0].hash.clone();
    assert_ne!(kept, one.token());
    let presented = format!("Bearer {kept}");
    assert!(scopes.check(Some(&presented)).is_none() && scopes.why_ended(Some(&presented)).is_none());
    assert_eq!(scopes.why_ended_at(Some(&header), Instant::now() + ENDED_KEPT), None, "then it is as unknown as any");
    assert!(lock(&scopes.ended).is_empty());
}

#[test]
fn only_so_many_ended_tokens_are_kept() {
    let scopes = Scopes::default();
    let first = token_of(&mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint"));
    scopes.revoke("s-1", ENDED);
    for _ in 0..MAX_ENDED {
        lock(&scopes.ended).push_back(Ended { hash: "x".into(), why: ENDED.into(), at: Instant::now() });
    }
    let last = token_of(&mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint"));
    scopes.revoke("s-1", ENDED);
    assert_eq!(lock(&scopes.ended).len(), MAX_ENDED);
    assert!(scopes.why_ended(Some(&first)).is_none() && scopes.why_ended(Some(&last)).is_some());
}

#[test]
fn opening_a_session_again_replaces_its_token() {
    let scopes = Scopes::default();
    let first = mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint");
    let second = mint(&scopes, "s-1", "phone-a", &Ask::default()).expect("mint");
    assert!(scopes.check(Some(&token_of(&first))).is_none() && first.ended());
    assert!(scopes.check(Some(&token_of(&second))).is_some());
}

#[test]
fn a_device_or_session_that_could_name_more_is_refused() {
    let scopes = Scopes::default();
    for device in ["*", "ph?ne", "", "ci-*"] {
        let refused = mint(&scopes, "s-1", device, &Ask::default()).expect_err(device);
        assert!(refused.contains("can't be the only device"), "{refused}");
    }
    for session in ["../x", "a/b", "", "s 1"] {
        assert!(mint(&scopes, session, "phone", &Ask::default()).is_err(), "{session}");
    }
    assert_eq!(scopes.live(), 0);
}

#[test]
fn the_server_policy_can_only_be_narrowed() {
    let base = Safety::new(
        crate::policy::Policy::default().with_default(|p| {
            p.devices = Some(vec!["ci-*".into()]);
            p.read_only = true;
        }),
        None,
    );
    let scopes = Scopes::default();
    let mint = |device: &str| scopes.mint(target("s-1", device), &Ask::default(), &base, None);
    assert!(mint("prod-1").expect_err("outside the default").contains("device policy"));
    let (scope, _) = mint("ci-7").expect("inside");
    let policy = scope.safety().default_policy();
    assert_eq!(policy.devices.as_deref(), Some(&["ci-7".to_owned()][..]), "the one device, not the server's pattern");
    assert!(policy.read_only, "read-only stays");
    assert_eq!((policy.default_device.as_deref(), policy.owner.as_deref()), (Some("ci-7"), Some("session:s-1")));
}

#[test]
fn toolsets_narrow_and_fleet_tools_are_always_disabled() {
    let scopes = Scopes::default();
    let ask = Ask::parse(&json!({"toolsets": ["core"], "tools_disabled": ["screenshot"]})).expect("ask");
    let scope = mint(&scopes, "s-1", "phone", &ask).expect("mint");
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
        "session_status",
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
        json!({"inline_token": "yes"}),
    ] {
        assert!(Ask::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn a_scope_never_shows_its_token_in_debug_output() {
    let scopes = Scopes::default();
    let scope = mint(&scopes, "s-1", "phone", &Ask::default()).expect("mint");
    assert!(!format!("{scope:?}").contains(scope.token()));
}

#[cfg(unix)]
#[test]
fn the_token_file_is_private_and_goes_when_the_token_does() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("simee-scope-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let scopes = Scopes::default();
    let dir = dir.join(DIR);
    let (scope, file) = scopes.mint(target("s-1", "phone"), &Ask::default(), &Safety::default(), Some(&dir)).expect("mint");
    let file = file.expect("a file");
    assert_eq!(file, dir.join("s-1.token"));
    assert_eq!(std::fs::metadata(&file).expect("meta").permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&file).expect("read").trim(), scope.token());
    scopes.revoke("s-1", ENDED);
    assert!(!file.exists() && !lock(&FILES).contains(&file), "revoking removes the file");
    let (_, file) = scopes.mint(target("s-2", "phone"), &Ask::default(), &Safety::default(), Some(&dir)).expect("mint");
    assert!(lock(&FILES).contains(&file.expect("a file")), "an exit without destructors removes it");
    let _ = std::fs::remove_dir_all(dir.parent().expect("parent"));
}

#[test]
fn fleet_tools_are_named_by_prefix_and_by_name() {
    for tool in [
        "create",
        "delete",
        "pools",
        "pool_drain",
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

/// The token asked for inline is in the live reply, or a task's first answer, and nowhere a call is
/// recorded: not the call `sim-api` sees (so no session record, receipt or trace), nor the audit log.
#[test]
fn an_inline_token_is_in_the_reply_alone() {
    let scratch = Scratch::new("inline-token");
    let log_path = scratch.0.join("audit.log");
    let log = crate::audit::AuditLog::open(crate::audit::Config::new(log_path.clone())).expect("audit log");
    let safety = Arc::new(Safety::new(crate::policy::Policy::default(), Some(log)));
    let fake = Arc::new(Fake::with_devices());
    fake.answer("session_open", Ok(json!({"session": "s-1", "device": "phone", "owner": "session:s-1"})));
    let scopes = Arc::new(Scopes::default());
    let scoping = Arc::new(Scoping {
        inner: fake.clone(),
        scopes: scopes.clone(),
        base: Arc::new(Safety::default()),
        url: "http://127.0.0.1:1/mcp".into(),
        dir: Some(scratch.0.join("tokens")),
        authenticated: true,
        keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
    });
    let (tx, rx) = channel::<String>();
    let tx = Mutex::new(tx);
    let sink: crate::tasks::Sink = Arc::new(move |line| drop(lock(&tx).send(line)));
    let server = Server::with_safety(scoping, sink, Timing::default(), Toolsets::all(), safety);
    let ask = |method: &str, mut params: Value, tasks: bool| {
        let caps = if tasks { json!({"extensions": {EXT_TASKS: {}}}) } else { json!({}) };
        params["_meta"] = json!({META_VERSION: MODERN, META_CLIENT_CAPS: caps});
        server.handle_line(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string());
        serde_json::from_str::<Value>(&rx.recv_timeout(Duration::from_secs(10)).expect("a reply")).expect("json")["result"].clone()
    };
    let open = |mcp: Value| json!({"name": "session_open", "arguments": {"requirements": {"platform": "android"}, "mcp": mcp}});
    let live = || lock(&scopes.entries)[0].token().to_owned();

    // Not asked for: the reply names the file alone.
    let plain = ask("tools/call", open(json!({})), false);
    assert!(plain["structuredContent"]["mcp"]["token_file"].is_string() && !plain.to_string().contains(&live()), "{plain}");

    let reply = ask("tools/call", open(json!({"inline_token": true})), false);
    let first = live();
    assert_eq!(reply["structuredContent"]["mcp"]["token"], json!(first), "{reply}");

    // A task hands it over once, then keeps the result without it.
    let task = ask("tools/call", open(json!({"inline_token": true})), true)["taskId"].clone();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let done = loop {
        let got = ask("tasks/get", json!({"taskId": task}), true);
        if got["status"] == "completed" {
            break got;
        }
        assert!(std::time::Instant::now() < deadline, "{got}");
        std::thread::sleep(Duration::from_millis(5));
    };
    let second = live();
    assert_eq!(done["result"]["structuredContent"]["mcp"]["token"], json!(second), "{done}");
    let again = ask("tasks/get", json!({"taskId": task}), true);
    assert_eq!(again["result"]["structuredContent"]["mcp"]["token"], "[redacted]", "{again}");
    assert!(!again.to_string().contains(&second), "{again}");

    assert!(fake.called("session_open").iter().all(|p| p.get("mcp").is_none()), "sim-api isn't told of the token");
    let log = std::fs::read_to_string(&log_path).expect("audit log");
    assert_eq!(log.lines().filter(|l| l.contains("session_open")).count(), 3, "{log}");
    assert!(!log.contains(&first) && !log.contains(&second), "{log}");
}

/// A retry of an open that asked for a token gets the same session with a new one (#5478).
#[test]
fn a_replayed_open_replaces_the_token_and_never_closes_the_session() {
    let scratch = Scratch::new("replayed-token");
    let fake = Arc::new(Fake::with_devices());
    let scopes = Arc::new(Scopes::default());
    let scoping = Scoping {
        inner: fake.clone(),
        scopes: scopes.clone(),
        base: Arc::new(Safety::default()),
        url: "http://127.0.0.1:1/mcp".into(),
        dir: Some(scratch.0.join("tokens")),
        authenticated: true,
        keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
    };
    let opened = json!({"session": "s-1", "device": "phone", "owner": "ci", "lease": {"owner": "session:s-1"}});
    let mut replayed = opened.clone();
    replayed["replayed"] = json!(true);
    let ask = json!({"toolsets": ["core"], "inline_token": true});
    let open = |extra: Value| {
        let mut p = json!({"request_id": "an-id"});
        p.as_object_mut().expect("object").extend(extra.as_object().expect("object").clone());
        Backend::call(&scoping, "session_open", &p)
    };
    let live = |token: &Value| scopes.check(Some(&format!("Bearer {}", token.as_str().expect("a token"))));

    fake.answer("session_open", Ok(opened));
    let first = open(json!({"requirements": {}, "mcp": ask})).expect("opens")["mcp"]["token"].clone();
    assert_eq!(live(&first).expect("live").safety().default_policy().owner.as_deref(), Some("session:s-1"), "the lease's owner");

    fake.answer("session_open", Ok(replayed));
    let second = open(json!({"requirements": {}, "mcp": ask})).expect("replays")["mcp"]["token"].clone();
    assert!(live(&first).is_none() && live(&second).is_some(), "rotated");
    // Another `mcp`, or none, is another request.
    for other in [json!({"requirements": {}, "mcp": {"toolsets": ["core", "debug"]}}), json!({"requirements": {}})] {
        assert!(open(other).expect_err("conflicts").starts_with("request_id_conflict:"));
    }
    assert!(live(&second).is_some());
    // A reissue gives the token it had, new.
    let third = open(json!({"reissue": true})).expect("reissues")["mcp"]["token"].clone();
    assert!(live(&second).is_none() && live(&third).is_some());
    // With no token before it, there is none to give.
    scopes.revoke("s-1", "closed");
    assert!(open(json!({"reissue": true})).expect("reissues").get("mcp").is_none());
    assert!(fake.called("session_close").is_empty());
}

/// A token starts from the rules of the client that opened the session, not from the server's default.
#[test]
fn a_token_has_the_rules_of_the_client_that_asked_for_it() {
    let policy = r#"{"default": {"devices": ["desk"]}, "clients": {
        "ci": {"devices": ["ci-*"], "toolsets": ["core"], "confirm": ["tap"], "admission": "ignore"},
        "farm": {"devices": ["@created"]},
        "ops": {"devices": ["*"]}
    }}"#;
    let safety = Arc::new(Safety::new(crate::policy::Policy::parse(policy).expect("policy"), None));
    let open = |client: &str, device: &str, created: bool| {
        let scratch = Scratch::new("client-rules");
        let fake = Arc::new(Fake::default());
        let name = if device == "U-1" { "ci-1" } else { "desk" };
        fake.answer("devices", Ok(json!([{"udid": device, "name": name}])));
        fake.answer("info", Ok(json!({"device": {"udid": device, "name": name, "state": "Booted"}})));
        fake.answer("session_open", Ok(json!({"session": "s-1", "device": device, "owner": "session:s-1", "created": created})));
        let scopes = Arc::new(Scopes::default());
        let scoping = Scoping {
            inner: fake.clone(),
            scopes: scopes.clone(),
            base: safety.clone(),
            url: "http://127.0.0.1:1/mcp".into(),
            dir: Some(scratch.0.join("tokens")),
            authenticated: true,
            keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
        };
        let ask = json!({"requirements": {"platform": "ios"}, "mcp": {"toolsets": ["core", "debug"]}});
        let opened = safety.guard(Arc::new(scoping), client).call("session_open", &ask);
        let rules = lock(&scopes.entries).first().map(|s| s.safety().default_policy());
        assert_eq!(opened.is_ok(), rules.is_some(), "{client} {device}: {opened:?}");
        assert_eq!(fake.called("session_close").len(), usize::from(opened.is_err()), "no session is left without its token");
        rules
    };
    let ci = open("ci", "U-1", false).expect("its device, by name");
    assert!(ci.toolsets.as_ref().is_some_and(|t| t.contains("tap") && !t.contains("exec")), "no toolset it doesn't have itself");
    assert!(ci.confirm_also.contains("tap") && ci.admission == crate::policy::AdmissionMode::Ignore);
    assert_eq!(ci.devices, Some(vec!["U-1".to_owned()]), "and the session's device alone");
    assert!(open("ci", "U-2", false).is_none(), "the default's device isn't its own");
    assert!(open("farm", "U-1", false).is_none(), "one it didn't make");
    assert!(open("farm", "U-1", true).is_some(), "one the session made for it");
    assert!(open("ops", "U-1", false).is_some(), "no limit, though the default has one");
    assert!(open("someone", "U-1", false).is_none(), "the default's rules");
    assert!(open("someone", "desk", false).is_some());
}
