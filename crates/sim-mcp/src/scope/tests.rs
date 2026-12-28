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
        serves: Toolsets::all(),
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

fn ask(value: Value) -> Ask {
    Ask::parse(&value).expect("a valid ask")
}

/// #5506: whatever is asked, a later token's rules are the first one's or fewer.
#[test]
fn a_later_token_starts_from_the_first_ones_rules_and_only_narrows() {
    let scopes = Scopes::default();
    let first = mint(&scopes, "s-1", "phone", &ask(json!({"toolsets": ["core"], "tools_disabled": ["tap"]}))).expect("mint");
    let served = |scope: &Scope, tool: &str| {
        let policy = scope.safety().default_policy();
        !policy.tools_disabled.contains(tool) && policy.toolsets.as_ref().is_none_or(|t| Toolsets::all().intersect(t).contains(tool))
    };
    assert!(served(&first, "screenshot") && !served(&first, "tap") && !served(&first, "logcat_clear") && !served(&first, "db_query"));
    for wider in [json!({}), json!({"toolsets": ["all"]}), json!({"toolsets": ["core", "network"], "tools_disabled": []})] {
        let (later, _) = scopes.narrow("s-1", &ask(wider.clone()), None, None, None).expect("mint");
        let (a, b) = (first.safety().default_policy(), later.safety().default_policy());
        for tool in tools::all_tools() {
            assert!(served(&first, tool) || !served(&later, tool), "{wider} added {tool}");
        }
        assert_eq!((&a.devices, &a.default_device, &a.owner), (&b.devices, &b.default_device, &b.owner), "{wider}");
        assert!(b.tools_disabled.is_superset(&a.tools_disabled));
    }
    // From the first token, not from the last one made: narrowing one doesn't narrow the next.
    let (less, _) = scopes.narrow("s-1", &ask(json!({"tools_disabled": ["screenshot"]})), None, None, None).expect("mint");
    assert!(!served(&less, "screenshot"));
    let (same, _) = scopes.narrow("s-1", &Ask::default(), None, None, None).expect("mint");
    assert!(served(&same, "screenshot"));
}

#[test]
fn every_token_of_a_session_ends_with_it_and_its_file_goes() {
    let scratch = Scratch::new("narrow-files");
    let dir = scratch.0.join("tokens");
    let scopes = Scopes::default();
    let refused = scopes.narrow("s-1", &Ask::default(), None, None, Some(&dir)).expect_err("no session");
    assert!(refused.starts_with("invalid_requirement: "), "{refused}");
    let (first, one) = scopes.mint(target("s-1", "phone"), &Ask::default(), &Safety::default(), Some(&dir)).expect("mint");
    let (later, two) = scopes.narrow("s-1", &Ask::default(), None, None, Some(&dir)).expect("mint");
    let (one, two) = (one.expect("a file"), two.expect("a file"));
    assert!(one != two && one.exists() && two.exists());
    #[cfg(unix)]
    assert_eq!(std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(&two).expect("meta").permissions()) & 0o777, 0o600);
    scopes.revoke("s-1", ENDED);
    for scope in [&first, &later] {
        assert!(scope.ended() && scopes.check(Some(&token_of(scope))).is_none());
        assert_eq!(scopes.why_ended(Some(&token_of(scope))).as_deref(), Some(ENDED));
    }
    assert!(!one.exists() && !two.exists());
    assert!(scopes.narrow("s-1", &Ask::default(), None, None, Some(&dir)).is_err(), "an ended session gets no more");
    // Opening it again ends the tokens of before, the later ones too.
    scopes.mint(target("s-1", "phone"), &Ask::default(), &Safety::default(), Some(&dir)).expect("mint");
    let (later, two) = scopes.narrow("s-1", &Ask::default(), None, None, Some(&dir)).expect("mint");
    scopes.mint(target("s-1", "phone"), &Ask::default(), &Safety::default(), Some(&dir)).expect("mint");
    assert!(later.ended() && !two.expect("a file").exists() && scopes.live() == 1);
}

#[test]
fn a_token_with_a_ttl_ends_before_its_session_and_says_so() {
    let scopes = Scopes::default();
    let first = mint(&scopes, "s-1", "phone", &Ask::default()).expect("mint");
    let (short, _) = scopes.narrow("s-1", &Ask::default(), None, Some(Duration::from_secs(60)), None).expect("mint");
    let now = Instant::now();
    assert!(scopes.check_at(short.token(), now).is_some());
    let later = now + Duration::from_secs(61);
    assert!(short.expired(later) && scopes.check_at(short.token(), later).is_none(), "its MCP sessions end too");
    let why = scopes.why_ended(Some(&token_of(&short))).expect("remembered");
    assert!(why.starts_with("token_expired: ") && !why.contains(short.token()), "{why}");
    assert!(scopes.check_at(first.token(), later).is_some(), "the session's first token goes on");
    let refused = scopes.narrow("s-1", &Ask::default(), None, Some(Duration::MAX), None).expect_err("too long");
    assert!(refused.starts_with("bad_request: "), "{refused}");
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
        serves: Toolsets::all(),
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

    fake.answer("session_heartbeat", Ok(json!({})));
    // Another token of the session (#5506), and where its file is.
    let another = || {
        let ask = json!({"session": "s-1", "tools_disabled": ["tap"], "inline_token": true});
        let mcp = Backend::call(&scoping, "session_token", &ask).expect("a token")["mcp"].clone();
        (mcp["token"].clone(), PathBuf::from(mcp["token_file"].as_str().expect("a file")))
    };
    let (agents, file) = another();
    assert!(live(&first).is_some() && live(&agents).is_some() && file.exists());

    fake.answer("session_open", Ok(replayed));
    let second = open(json!({"requirements": {}, "mcp": ask})).expect("replays")["mcp"]["token"].clone();
    assert!(live(&first).is_none() && live(&second).is_some(), "rotated");
    assert!(live(&agents).is_none() && !file.exists(), "and the session's other tokens ended");
    let (agents, file) = another();
    // Another `mcp`, or none, is another request.
    for other in [json!({"requirements": {}, "mcp": {"toolsets": ["core", "debug"]}}), json!({"requirements": {}})] {
        assert!(open(other).expect_err("conflicts").starts_with("request_id_conflict:"));
    }
    assert!(live(&second).is_some() && live(&agents).is_some(), "a refused retry ends none");
    // A reissue gives the first token it had, new: not what a later one was narrowed to.
    let third = open(json!({"reissue": true})).expect("reissues")["mcp"]["token"].clone();
    assert!(live(&second).is_none() && live(&agents).is_none() && !file.exists());
    assert!(!live(&third).expect("live").safety().default_policy().tools_disabled.contains("tap") && scopes.live() == 1);
    // With no token before it, there is none to give.
    scopes.revoke("s-1", "closed");
    assert!(open(json!({"reissue": true})).expect("reissues").get("mcp").is_none());
    assert!(fake.called("session_close").is_empty());
}

/// A client whose rules leave the session's device out gets no token by its `request_id`, and ends none.
#[test]
fn a_replay_refused_for_its_device_leaves_the_sessions_tokens_alone() {
    let policy = r#"{"clients": {"ops": {}, "desk": {"devices": ["desk"]}}}"#;
    let safety = Arc::new(Safety::new(crate::policy::Policy::parse(policy).expect("policy"), None));
    let scratch = Scratch::new("refused-replay");
    let fake = Arc::new(Fake::default());
    fake.answer("devices", Ok(json!([{"udid": "U-1", "name": "ci-1"}])));
    fake.answer("info", Ok(json!({"device": {"udid": "U-1", "name": "ci-1", "state": "Booted"}})));
    fake.answer("session_heartbeat", Ok(json!({})));
    let mut opened = json!({"session": "s-1", "device": "U-1", "owner": "nightly", "lease": {"owner": "session:s-1"}});
    fake.answer("session_open", Ok(opened.clone()));
    let scopes = Arc::new(Scopes::default());
    let scoping: Arc<dyn Backend> = Arc::new(Scoping {
        inner: fake.clone(),
        scopes: scopes.clone(),
        base: safety.clone(),
        serves: Toolsets::all(),
        url: "http://127.0.0.1:1/mcp".into(),
        dir: Some(scratch.0.join("tokens")),
        authenticated: true,
        keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
    });
    let call = |client: &str, method: &str, params: Value| safety.guard(scoping.clone(), client).call(method, &params);
    call("ops", "session_open", json!({"requirements": {}, "request_id": "an-id", "mcp": {}})).expect("opens");
    call("ops", "session_token", json!({"session": "s-1"})).expect("another");
    let tokens = || lock(&scopes.entries).iter().map(|s| s.token().to_owned()).collect::<Vec<_>>();
    let before = tokens();
    assert_eq!(before.len(), 2);

    opened["replayed"] = json!(true);
    fake.answer("session_open", Ok(opened));
    for ask in [
        json!({"requirements": {}, "request_id": "an-id", "mcp": {}}),
        json!({"request_id": "an-id", "reissue": true}),
        json!({"request_id": "an-id", "reissue": true, "mcp": {"inline_token": true}}),
    ] {
        call("desk", "session_open", ask.clone()).expect_err("another's device");
        assert_eq!(tokens(), before, "{ask}");
        assert!(lock(&scopes.entries).iter().all(|s| !s.ended() && s.file.as_ref().is_some_and(|f| f.exists())), "{ask}");
    }
    assert!(fake.called("session_close").is_empty(), "nor the session");
    call("ops", "session_open", json!({"request_id": "an-id", "reissue": true})).expect("its own");
    assert!(tokens().len() == 1 && !before.contains(&tokens()[0]));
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
            serves: Toolsets::all(),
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

/// #5506: a client that asks for a token of a session another client opened gets no more than its own rules allow.
#[test]
fn a_later_token_is_within_the_rules_of_the_client_that_asks_for_it() {
    let policy = r#"{"clients": {
        "ops": {"admission": "ignore"},
        "ci": {"devices": ["ci-*"], "toolsets": ["core"], "confirm": ["tap"]},
        "desk": {"devices": ["desk"]}
    }}"#;
    let safety = Arc::new(Safety::new(crate::policy::Policy::parse(policy).expect("policy"), None));
    let scratch = Scratch::new("asker-rules");
    let fake = Arc::new(Fake::default());
    fake.answer("devices", Ok(json!([{"udid": "U-1", "name": "ci-1"}])));
    fake.answer("info", Ok(json!({"device": {"udid": "U-1", "name": "ci-1", "state": "Booted"}})));
    fake.answer("sessions", Ok(json!({"sessions": [{"session": "s-1", "device": "U-1"}]})));
    fake.answer("session_open", Ok(json!({"session": "s-1", "device": "U-1", "owner": "nightly", "lease": {"owner": "session:s-1"}})));
    fake.answer("session_heartbeat", Ok(json!({})));
    let scopes = Arc::new(Scopes::default());
    let scoping: Arc<dyn Backend> = Arc::new(Scoping {
        inner: fake.clone(),
        scopes: scopes.clone(),
        base: safety.clone(),
        serves: Toolsets::all(),
        url: "http://127.0.0.1:1/mcp".into(),
        dir: Some(scratch.0.join("tokens")),
        authenticated: true,
        keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
    });
    let call = |client: &str, method: &str, params: Value| safety.guard(scoping.clone(), client).call(method, &params);
    let last = || lock(&scopes.entries).last().expect("a token").safety().default_policy();
    call("ops", "session_open", json!({"requirements": {}, "mcp": {}})).expect("opens");
    assert_eq!(last().owner.as_deref(), Some("session:s-1"), "the lease's owner, not the session's name");
    let answer = call("ops", "session_token", json!({"session": "s-1"})).expect("its own");
    assert!(answer["tools"].as_array().is_some_and(|t| t.iter().any(|t| t == "exec")));
    assert!(last().confirm_also.is_empty() && last().admission == crate::policy::AdmissionMode::Ignore);
    let answer = call("ci", "session_token", json!({"session": "s-1", "toolsets": ["all"]})).expect("its device");
    assert!(answer["tools"].as_array().is_some_and(|t| t.iter().any(|t| t == "tap") && !t.iter().any(|t| t == "exec")));
    assert!(last().confirm_also.contains("tap") && last().admission == crate::policy::AdmissionMode::Refuse);
    assert!(call("desk", "session_token", json!({"session": "s-1"})).expect_err("another's device").starts_with(crate::safety::REFUSED));
}

/// #5506: the audit log names the grant on each preauthorized call, and never a token.
#[test]
fn the_audit_log_names_the_grant() {
    let scratch = Scratch::new("grant-audit");
    let log_path = scratch.0.join("audit.log");
    let log = crate::audit::AuditLog::open(crate::audit::Config::new(log_path.clone())).expect("audit log");
    let confirms = crate::policy::Policy::default().with_default(|p| {
        let _ = p.confirm_also.insert("kill".into());
    });
    let base = Safety::new(confirms, Some(log));
    let scopes = Scopes::default();
    let refused = scopes.mint(target("s-1", "phone"), &ask(json!({"preauthorized": ["kill"]})), &base, None).expect_err("the policy asks");
    assert!(refused.contains("policy asks to confirm `kill`"), "{refused}");
    let (scope, _) = scopes.mint(target("s-1", "phone"), &ask(json!({"preauthorized": ["clear_container"]})), &base, None).expect("mint");
    let fake = Arc::new(Fake::with_devices());
    fake.answer("info", Ok(json!({"device": {"udid": "phone", "name": "phone", "state": "Booted"}})));
    let (tx, rx) = channel::<String>();
    let tx = Mutex::new(tx);
    let sink: crate::tasks::Sink = Arc::new(move |line| drop(lock(&tx).send(line)));
    let server = Server::with_safety(fake.clone(), sink, Timing::default(), Toolsets::all(), scope.safety().clone());
    for tool in ["clear_container", "uninstall", "screenshot"] {
        let params = json!({"name": tool, "arguments": {"bundle_id": "a"}, "_meta": {META_VERSION: MODERN, META_CLIENT_CAPS: {}}});
        server.handle_line(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": params}).to_string());
        rx.recv_timeout(Duration::from_secs(10)).expect("a reply");
    }
    assert_eq!((fake.called("clear_container").len(), fake.called("uninstall").len()), (1, 0));
    let log = std::fs::read_to_string(&log_path).expect("audit log");
    let lines: Vec<Value> = log.lines().map(|l| serde_json::from_str(l).expect("json")).collect();
    let grant = |tool: &str| lines.iter().find(|l| l["tool"] == tool).expect("logged")["preauthorized"].clone();
    assert_eq!(grant("clear_container"), json!({"session": "s-1", "tool": "clear_container"}));
    assert!(grant("uninstall").is_null() && grant("screenshot").is_null());
    assert!(!log.contains(scope.token()));
}

/// #5506: the server's policy and tools bound what a session's opener can agree to.
#[test]
fn a_tool_the_servers_policy_refuses_cant_be_preauthorized() {
    let open = |change: fn(&mut ClientPolicy), serves: Toolsets| {
        let scratch = Scratch::new("grant-policy");
        let fake = Arc::new(Fake::with_devices());
        fake.answer("session_open", Ok(json!({"session": "s-1", "device": "phone", "owner": "session:s-1"})));
        let scoping = Scoping {
            inner: fake.clone(),
            scopes: Arc::new(Scopes::default()),
            base: Arc::new(Safety::default().scoped(change)),
            serves,
            url: "http://127.0.0.1:1/mcp".into(),
            dir: Some(scratch.0.join("tokens")),
            authenticated: true,
            keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
        };
        let params = json!({"requirements": {}, "mcp": {"preauthorized": ["clear_container"]}});
        let opened = McpFront::call(&scoping, "session_open", &params, &mut |m, p| fake.call(m, p));
        assert_eq!(opened.is_err(), fake.called("session_open").is_empty(), "a refusal takes no device: {opened:?}");
        opened
    };
    assert!(open(|_| (), Toolsets::all()).is_ok());
    let refusals = [
        open(|p| p.read_only = true, Toolsets::all()),
        open(|p| p.toolsets = Some(Toolsets::parse("host").expect("a toolset")), Toolsets::all()),
        open(|_| (), Toolsets::parse("host").expect("a toolset")),
        open(
            |p| {
                let _ = p.confirm_also.insert("clear_container".into());
            },
            Toolsets::all(),
        ),
    ];
    for refused in refusals {
        assert!(refused.expect_err("refused").contains("can't be preauthorized"));
    }
}

/// #5506: a grant is the token's. An MCP client limited to some devices, the session's among them, gets nothing by it.
#[test]
fn a_limited_client_gains_nothing_by_a_sessions_grant() {
    const WIPE: &str = "clear_container";
    let policy = r#"{"clients": {"ci": {"devices": ["ci-*"]}, "desk": {"devices": ["desk"]}}}"#;
    let safety = Arc::new(Safety::new(crate::policy::Policy::parse(policy).expect("policy"), None));
    let scratch = Scratch::new("grant-limited");
    let fake = Arc::new(Fake::default());
    fake.answer("devices", Ok(json!([{"udid": "U-1", "name": "ci-1"}])));
    fake.answer("info", Ok(json!({"device": {"udid": "U-1", "name": "ci-1", "state": "Booted"}})));
    fake.answer("sessions", Ok(json!({"sessions": [{"session": "s-1", "device": "U-1"}]})));
    // The session's name is the client's to choose: naming it, or its owner, proves nothing.
    fake.answer("session_open", Ok(json!({"session": "s-1", "device": "U-1", "owner": "ci", "lease": {"owner": "session:s-1"}})));
    fake.answer("session_heartbeat", Ok(json!({})));
    let scopes = Arc::new(Scopes::default());
    let scoping = Arc::new(Scoping {
        inner: fake.clone(),
        scopes: scopes.clone(),
        base: safety.clone(),
        serves: Toolsets::all(),
        url: "http://127.0.0.1:1/mcp".into(),
        dir: Some(scratch.0.join("tokens")),
        authenticated: true,
        keeper: Keeper::new(fake.clone(), Duration::from_secs(60)),
    });
    let ask = json!({"requirements": {}, "mcp": {"preauthorized": [WIPE]}});
    McpFront::call(&*scoping, "session_open", &ask, &mut |m, p| fake.call(m, p)).expect("opens over the socket");
    let last = || lock(&scopes.entries).last().expect("a token").safety().default_policy();
    assert!(last().preauthorized.as_ref().is_some_and(|g| g.tools.contains(WIPE)), "the opener's token has it");

    for client in ["ci", "desk", "someone"] {
        let mcp = safety.guard(scoping.clone(), client);
        let opens = fake.called("session_open").len();
        assert!(mcp.call("session_open", &ask).is_err_and(|e| e.contains("never over MCP")), "{client}");
        assert_eq!(fake.called("session_open").len(), opens, "{client} took no device");
        assert!(mcp.call("session_token", &json!({"session": "s-1", "preauthorized": [WIPE]})).is_err(), "{client}");
        for args in [json!({"device": "U-1"}), json!({"device": "U-1", "owner": "ci"}), json!({"device": "U-1", "owner": "session:s-1"})] {
            assert!(!matches!(safety.check(&*fake, client, WIPE, &args), crate::safety::Verdict::Go(_)), "{client} {args}");
        }
    }
    safety.guard(scoping.clone(), "ci").call("session_token", &json!({"session": "s-1"})).expect("its device");
    assert!(last().preauthorized.is_none(), "a token without the grant");
    assert!(safety.guard(scoping.clone(), "desk").call("session_token", &json!({"session": "s-1"})).is_err(), "another's device");

    // Nor by asking for the session's token again (#5478).
    let replayed = json!({"session": "s-1", "device": "U-1", "owner": "ci", "lease": {"owner": "session:s-1"}, "replayed": true});
    fake.answer("session_open", Ok(replayed));
    let reissue = json!({"request_id": "an-id", "reissue": true});
    let ci = safety.guard(scoping.clone(), "ci");
    let retry = json!({"request_id": "an-id", "requirements": {}, "mcp": {}});
    assert!(ci.call("session_open", &retry).is_err_and(|e| e.contains("request_id_conflict:")));
    ci.call("session_open", &reissue).expect("its device");
    assert!(last().preauthorized.is_none() && scopes.live() == 1, "a reissued token without the grant");
    // Over the socket too, only a reissue that names the tool has it.
    let socket = |params: &Value| McpFront::call(&*scoping, "session_open", params, &mut |m, p| fake.call(m, p));
    let mut named = reissue.clone();
    named["mcp"] = json!({"preauthorized": [WIPE]});
    socket(&named).expect("reissues");
    assert!(last().preauthorized.as_ref().is_some_and(|g| g.tools.contains(WIPE)));
    socket(&reissue).expect("reissues");
    assert!(last().preauthorized.is_none() && scopes.live() == 1);
}
