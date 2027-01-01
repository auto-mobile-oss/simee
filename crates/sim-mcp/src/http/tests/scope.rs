//! Session-scoped tokens (#4282) over real loopback sockets: two sessions, each token confined to
//! its own device, and dead after `session_close` or the session's end.

use super::*;
use crate::backend::Backend;

/// What `session_open` answers.
fn opened(session: &str, device: &str) -> Value {
    let owner = format!("session:{session}");
    json!({"session": session, "device": device, "owner": owner, "lease": {"owner": owner}})
}

/// The fake, plus `info`: a device's own name resolves to itself, as the real one resolves it.
struct Resolving(Arc<Fake>);

impl Backend for Resolving {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        if method == "info" {
            let device = params["device"].as_str().unwrap_or_default();
            return match device {
                "phone-a" | "phone-b" => Ok(json!({"device": {"udid": device, "name": device, "state": "Booted"}})),
                other => Err(format!("no device `{other}`")),
            };
        }
        self.0.call(method, params)
    }

    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<sim_api::ReadableFile>, String> {
        self.0.recording_file(id, path, reveal)
    }
}

struct Farm {
    running: Running,
    fake: Arc<Fake>,
    scratch: Scratch,
    admin: Client,
}

impl Farm {
    fn new(tag: &str) -> Farm {
        let scratch = Scratch::new(tag);
        let (token_file, dir) = (scratch.0.join("state/mcp-token"), scratch.0.join("state/mcp-sessions"));
        let fake = Arc::new(Fake::with_devices());
        let mut config = Config::new("127.0.0.1:0".parse().expect("addr"));
        config.toolsets = Toolsets::all();
        config.limits = limits();
        config.timing = timing();
        config.token_file = Some(token_file.clone());
        config.scope_dir = Some(dir);
        let running = start(Arc::new(Resolving(fake.clone())), config).expect("the server starts");
        fake.answer(
            "devices",
            Ok(json!([
                {"udid": "phone-a", "name": "phone-a", "state": "Booted", "platform": "android", "form_factor": "phone"},
                {"udid": "phone-b", "name": "phone-b", "state": "Booted", "platform": "android", "form_factor": "phone"},
            ])),
        );
        let mut admin = Client::connect(running.addr());
        admin.token = Some(std::fs::read_to_string(&token_file).expect("token").trim().to_owned());
        admin.initialize("2025-11-25");
        Farm { running, fake, scratch, admin }
    }

    /// Opens a session on `device` through the admin token; the scoped token's value.
    fn open(&mut self, session: &str, device: &str, mcp: Value) -> (Value, String) {
        self.fake.answer("session_open", Ok(opened(session, device)));
        let call = json!({"name": "session_open", "arguments": {"requirements": {"platform": "android"}, "mcp": mcp}});
        let reply = self.admin.call("tools/call", call);
        assert_ne!(reply["result"]["isError"], json!(true), "{reply}");
        let result = reply["result"]["structuredContent"].clone();
        let file = result["mcp"]["token_file"].as_str().unwrap_or_else(|| panic!("a token file: {reply}"));
        let token = std::fs::read_to_string(file).expect("token file").trim().to_owned();
        assert!(!reply.to_string().contains(&token), "the token is only in its file: {reply}");
        (result, token)
    }

    fn scoped(&self, token: &str) -> Client {
        let mut client = Client::connect(self.running.addr());
        client.token = Some(token.to_owned());
        client.initialize("2025-11-25");
        client
    }
}

fn names(listed: &Value) -> Vec<String> {
    listed["result"]["tools"].as_array().expect("tools").iter().map(|t| t["name"].as_str().expect("name").to_owned()).collect()
}

/// The 401 of a token whose session ended.
fn assert_ended(reply: &Reply, session: &str, why: &str) {
    assert_eq!(reply.status, 401, "{reply:?}");
    let error = &reply.json()["error"];
    let detail = &error["data"]["error_detail"];
    assert_eq!((&detail["code"], &detail["class"], &detail["retryable"]), (&json!("session_ended"), &json!("ownership"), &json!(false)));
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains(session) && message.contains(why), "{message}");
    let challenge = reply.header("www-authenticate").expect("a challenge");
    assert!(challenge.contains("error_description=\"session_ended: ") && challenge.contains(why), "{challenge}");
}

fn is_error(reply: &Value) -> bool {
    reply["error"].is_object() || reply["result"]["isError"] == json!(true)
}

#[test]
fn each_token_is_refused_on_the_others_device_and_on_fleet_tools() {
    let mut farm = Farm::new("scope-two");
    let (one, token_one) = farm.open("s-one", "phone-a", json!({"toolsets": ["core"]}));
    let (_, token_two) = farm.open("s-two", "phone-b", json!({"toolsets": ["core"]}));
    assert_ne!(token_one, token_two);
    assert_eq!(one["mcp"]["url"], format!("http://{}/mcp", farm.running.addr()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(one["mcp"]["token_file"].as_str().expect("file")).expect("meta").permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let mut a = farm.scoped(&token_one);
    let mut b = farm.scoped(&token_two);
    for (client, other) in [(&mut a, "phone-b"), (&mut b, "phone-a")] {
        // Fleet and lifecycle tools aren't listed, and calling one is refused.
        let listed = names(&client.call("tools/list", json!({})));
        for tool in ["create", "delete", "clone", "pool_run", "pool_set", "farm_status", "session_open", "session_close", "sessions"] {
            assert!(!listed.iter().any(|t| t == tool), "{tool} is listed to a scoped token");
            let reply = client.call("tools/call", json!({"name": tool, "arguments": {"device": "x", "session": "s-one"}}));
            assert!(is_error(&reply), "{tool}: {reply}");
        }
        assert!(listed.iter().any(|t| t == "screenshot"), "the session's device tools remain: {listed:?}");
        // Another session's device is refused, and so is a list of them.
        let calls = farm.fake.called("screenshot").len();
        let reply = client.call("tools/call", json!({"name": "screenshot", "arguments": {"device": other}}));
        assert!(is_error(&reply), "{reply}");
        assert_eq!(farm.fake.called("screenshot").len(), calls, "the refused call never reached the backend");
        let devices = client.call("tools/call", json!({"name": "devices", "arguments": {}}));
        let text = devices.to_string();
        assert!(!text.contains(other), "{other} is hidden: {text}");
    }
    // A call with no `device` goes to the session's device.
    a.call("tools/call", json!({"name": "screenshot", "arguments": {}}));
    b.call("tools/call", json!({"name": "screenshot", "arguments": {}}));
    let shots = farm.fake.called("screenshot");
    let devices: Vec<&str> = shots.iter().filter_map(|p| p["device"].as_str()).collect();
    assert_eq!(devices, ["phone-a", "phone-b"], "{shots:?}");
    // And carries the session's owner: it is a call in the session, which keeps it (#5119).
    let owners: Vec<&str> = shots.iter().filter_map(|p| p["owner"].as_str()).collect();
    assert_eq!(owners, ["session:s-one", "session:s-two"], "{shots:?}");
    // The admin token still reaches every device and the fleet tools.
    assert!(names(&farm.admin.call("tools/list", json!({}))).iter().any(|t| t == "pool_run"));
}

#[test]
fn a_scoped_token_without_a_session_is_confined_too() {
    let mut farm = Farm::new("scope-stateless");
    let (_, token) = farm.open("s-one", "phone-a", json!({}));
    let mut client = Client::connect(farm.running.addr());
    client.token = Some(token);
    let (reply, _) = client.request("tools/call", modern(json!({"name": "screenshot", "arguments": {"device": "phone-b"}}), false));
    assert_eq!(reply.status, 200, "{reply:?}");
    assert!(is_error(&reply.json()), "{reply:?}");
    let (reply, _) = client.request("tools/call", modern(json!({"name": "pool_run", "arguments": {"name": "x"}}), false));
    assert!(is_error(&reply.json()), "{reply:?}");
    client.call("tools/call", modern(json!({"name": "screenshot", "arguments": {}}), false));
    assert_eq!(farm.fake.called("screenshot").last().expect("a call")["device"], "phone-a");
}

#[test]
fn a_scoped_token_keeps_the_toolsets_it_was_opened_with() {
    let mut farm = Farm::new("scope-choosing");
    let (_, token) = farm.open("s-one", "phone-a", json!({"toolsets": ["core"]}));
    let mut client = Client::connect(farm.running.addr());
    client.token = Some(token.clone());
    let found = client.call("server/discover", modern(json!({}), false))["result"].clone();
    assert_eq!(found["capabilities"]["tools"], json!({}), "{found}");
    assert!(found["instructions"].as_str().is_some_and(|i| !i.contains("set_tool_enabled")), "{found}");
    assert!(!names(&client.call("tools/list", modern(json!({}), false))).iter().any(|t| t == "set_tool_enabled"));
    let call = json!({"name": "set_tool_enabled", "arguments": {"toolsets": ["debug"]}});
    let (reply, _) = client.request("tools/call", modern(call.clone(), false));
    assert!(is_error(&reply.json()), "{reply:?}");
    // The same over an older client's session.
    let mut older = farm.scoped(&token);
    let (reply, _) = older.request("tools/call", call);
    assert!(is_error(&reply.json()), "{reply:?}");
}

#[test]
fn the_toolsets_asked_for_are_the_only_ones_served() {
    let mut farm = Farm::new("scope-toolsets");
    let (_, token) = farm.open("s-one", "phone-a", json!({"toolsets": ["core"], "tools_disabled": ["screenshot"]}));
    let mut client = farm.scoped(&token);
    let listed = names(&client.call("tools/list", json!({})));
    assert!(!listed.iter().any(|t| t == "screenshot"), "`tools_disabled` removes it: {listed:?}");
    assert!(is_error(&client.call("tools/call", json!({"name": "screenshot", "arguments": {}}))));
    let admin = names(&farm.admin.call("tools/list", json!({})));
    assert!(listed.len() < admin.len(), "{} of {}", listed.len(), admin.len());
}

#[test]
fn session_close_revokes_the_token_before_the_device_is_reset() {
    let mut farm = Farm::new("scope-close");
    let (one, token) = farm.open("s-one", "phone-a", json!({}));
    let (_, other) = farm.open("s-two", "phone-b", json!({}));
    let file = PathBuf::from(one["mcp"]["token_file"].as_str().expect("file"));
    let mut client = farm.scoped(&token);
    assert!(!names(&client.call("tools/list", json!({}))).is_empty());
    assert_eq!(farm.running.sessions(), 2, "the admin's and the scoped client's");
    farm.fake.answer("session_close", Ok(json!({"session": "s-one", "closed": true})));
    farm.admin.call("tools/call", json!({"name": "session_close", "arguments": {"session": "s-one"}}));
    assert!(!file.exists(), "the token file is removed");
    // Dead: 401 on its open session and on a fresh connection, nothing listed, and told why (#5465).
    let (reply, _) = client.request("tools/list", json!({}));
    assert_ended(&reply, "s-one", "closed");
    assert!(!reply.body.contains("screenshot"), "{reply:?}");
    let mut fresh = Client::connect(farm.running.addr());
    fresh.token = Some(token);
    let (reply, _) = fresh.request("tools/call", modern(json!({"name": "screenshot", "arguments": {}}), false));
    assert_eq!(reply.status, 401, "{reply:?}");
    // The session the token opened ends with it.
    let deadline = Instant::now() + WAIT;
    while farm.running.sessions() > 1 {
        assert!(Instant::now() < deadline, "the revoked token's session stays open");
        std::thread::sleep(Duration::from_millis(10));
    }
    // The other session's token is untouched.
    assert!(!names(&farm.scoped(&other).call("tools/list", json!({}))).is_empty());
}

/// The server heartbeats a session whose client can't, and learns from that when and why it ended.
#[test]
fn the_token_dies_when_the_session_ends_and_says_why() {
    for why in ["idle_timeout", "device_lost"] {
        let mut farm = Farm::new("scope-ended");
        farm.fake.answer("session_heartbeat", Ok(json!({"session": "s-one"})));
        let (_, token) = farm.open("s-one", "phone-a", json!({}));
        let mut client = farm.scoped(&token);
        assert!(!names(&client.call("tools/list", json!({}))).is_empty());
        let ended = format!("session_ended: session `s-one` was released ({why}): open another with `session_open`");
        farm.fake.answer("session_heartbeat", Err(ended));
        let deadline = Instant::now() + WAIT;
        while farm.scratch.0.join("state/mcp-sessions/s-one.token").exists() {
            assert!(Instant::now() < deadline, "the ended session's token stays");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (reply, _) = client.request("tools/list", json!({}));
        assert_ended(&reply, "s-one", why);
        assert!(!reply.body.contains(&token) && !format!("{:?}", reply.headers).contains(&token), "{reply:?}");
        // A token that never was is answered as before, with no hint of either.
        let mut stranger = Client::connect(farm.running.addr());
        stranger.token = Some("f".repeat(64));
        let (reply, _) = stranger.request("tools/list", json!({}));
        assert_eq!(reply.status, 401, "{reply:?}");
        assert_eq!(reply.json()["error"], json!({"code": INVALID_REQUEST, "message": "a valid bearer token is required"}));
        assert_eq!(reply.header("www-authenticate"), Some("Bearer realm=\"simee\""));
    }
}

#[test]
fn a_scoped_endpoint_needs_an_authenticated_server_and_a_valid_ask() {
    // No authentication: a token would protect nothing, so none is made, and no session stays open.
    let rig = Rig::new();
    rig.fake.answer("session_open", Ok(opened("s-one", "phone")));
    rig.fake.answer("session_close", Ok(json!({})));
    let mut client = rig.client();
    client.initialize("2025-11-25");
    let reply =
        client.call("tools/call", json!({"name": "session_open", "arguments": {"requirements": {"platform": "android"}, "mcp": {}}}));
    assert!(is_error(&reply), "{reply}");
    assert!(reply.to_string().contains("authenticated"), "{reply}");
    assert!(rig.fake.called("session_open").is_empty(), "refused before a device is taken");
    // A malformed ask is refused before a device is taken too.
    let mut farm = Farm::new("scope-bad");
    let reply =
        farm.admin.call("tools/call", json!({"name": "session_open", "arguments": {"requirements": {}, "mcp": {"toolsets": ["nope"]}}}));
    assert!(is_error(&reply), "{reply}");
    assert!(farm.fake.called("session_open").is_empty());
    // Without `mcp`, session_open is untouched.
    farm.fake.answer("session_open", Ok(opened("s-plain", "phone-a")));
    let reply = farm.admin.call("tools/call", json!({"name": "session_open", "arguments": {"requirements": {"platform": "android"}}}));
    assert!(!is_error(&reply), "{reply}");
    assert!(reply["result"]["structuredContent"]["mcp"].is_null(), "{reply}");
}

/// #5456: a client that can't read the token file connects with the value from the reply.
#[test]
fn the_token_asked_for_inline_works_on_its_device_until_the_session_closes() {
    let mut farm = Farm::new("scope-inline");
    farm.fake.answer("session_open", Ok(opened("s-one", "phone-a")));
    let call = json!({"name": "session_open", "arguments": {"requirements": {"platform": "android"}, "mcp": {"inline_token": true}}});
    let reply = farm.admin.call("tools/call", call);
    let mcp = &reply["result"]["structuredContent"]["mcp"];
    assert_eq!(mcp["url"], format!("http://{}/mcp", farm.running.addr()));
    let token = mcp["token"].as_str().unwrap_or_else(|| panic!("a token: {reply}")).to_owned();
    let mut client = farm.scoped(&token);
    let shot = |device: &str| json!({"name": "screenshot", "arguments": {"device": device}});
    client.call("tools/call", shot("phone-a"));
    assert_eq!(farm.fake.called("screenshot").len(), 1, "its own device is reached");
    let refused = client.call("tools/call", shot("phone-b"));
    assert!(is_error(&refused) && farm.fake.called("screenshot").len() == 1, "{refused}");
    farm.fake.answer("session_close", Ok(json!({"session": "s-one", "closed": true})));
    farm.admin.call("tools/call", json!({"name": "session_close", "arguments": {"session": "s-one"}}));
    let mut fresh = Client::connect(farm.running.addr());
    fresh.token = Some(token);
    let (reply, _) = fresh.request("tools/call", modern(shot("phone-a"), false));
    assert_eq!(reply.status, 401, "{reply:?}");
}

/// #5460: the socket of the same process opens and closes sessions through the listener's front.
mod one_process {
    use super::*;

    /// `session_open` as the socket runs it: the fake stands for the socket's own call.
    fn open(farm: &Farm, params: &Value) -> Result<Value, String> {
        farm.fake.answer("session_open", Ok(opened("s-one", "phone-a")));
        farm.running.front().call("session_open", params, &mut |method, params| farm.fake.call(method, params))
    }

    fn token_of(answer: &Value) -> String {
        std::fs::read_to_string(answer["mcp"]["token_file"].as_str().expect("a file")).expect("token file").trim().to_owned()
    }

    #[test]
    fn a_session_opened_beside_the_listener_gets_its_endpoint_and_its_close_ends_it() {
        let farm = Farm::new("front");
        let answer = open(&farm, &json!({"requirements": {"platform": "android"}, "one_shot": true, "mcp": {}})).expect("opens");
        assert_eq!(answer["mcp"]["url"], format!("http://{}/mcp", farm.running.addr()));
        let sent = farm.fake.called("session_open").pop().expect("opened");
        assert_eq!(sent, json!({"requirements": {"platform": "android"}, "one_shot": true}), "the rest is the socket's own");
        let token = token_of(&answer);
        assert!(!answer.to_string().contains(&token), "{answer}");
        let mut client = farm.scoped(&token);
        client.call("tools/call", json!({"name": "screenshot", "arguments": {}}));
        assert_eq!(farm.fake.called("screenshot")[0]["owner"], "session:s-one");
        assert!(is_error(&client.call("tools/call", json!({"name": "screenshot", "arguments": {"device": "phone-b"}}))));

        farm.fake.answer("session_close", Err("reset failed".into()));
        let failed = farm.running.front().call("session_close", &json!({"session": "s-one"}), &mut |m, p| farm.fake.call(m, p));
        assert_eq!(failed, Err("reset failed".into()));
        let (reply, _) = client.request("tools/list", json!({}));
        assert_ended(&reply, "s-one", "closed");
    }

    /// The token's calls carry the lease's owner, not a name the client gave the session.
    #[test]
    fn a_token_acts_as_the_owner_of_the_sessions_lease() {
        let farm = Farm::new("front-owner");
        let mut named = opened("s-one", "phone-a");
        named["owner"] = json!("nightly");
        named["lease"] = json!({"owner": "session:s-one"});
        farm.fake.answer("session_open", Ok(named));
        let answer = farm.running.front().call("session_open", &json!({"mcp": {}}), &mut |m, p| farm.fake.call(m, p)).expect("opens");
        farm.scoped(&token_of(&answer)).call("tools/call", json!({"name": "screenshot", "arguments": {}}));
        assert_eq!(farm.fake.called("screenshot")[0]["owner"], "session:s-one");
    }

    #[test]
    fn a_bad_ask_takes_no_device_and_no_ask_makes_no_token() {
        let farm = Farm::new("front-bad");
        for mcp in [json!({"toolsets": ["nope"]}), json!({"devices": ["*"]}), json!("core")] {
            assert!(open(&farm, &json!({"mcp": mcp})).is_err(), "{mcp}");
        }
        assert!(farm.fake.called("session_open").is_empty());
        for params in [json!({}), json!({"mcp": null})] {
            assert_eq!(open(&farm, &params).expect("opens")["mcp"], Value::Null);
        }
        assert!(!farm.scratch.0.join("state/mcp-sessions").exists());
    }

    /// The real socket: a close there ends the token, and an open's `mcp` reaches the listener.
    #[cfg(unix)]
    #[test]
    fn the_socket_reaches_the_front() {
        // The test chooses its own state directory; `simee-api` is built for tests here (#2633).
        sim_api::use_real_host();
        let farm = Farm::new("front-socket");
        let state = sim_api::private_state_dir("mcp-front").expect("a state directory");
        sim_api::use_state_dir(state.path().to_owned()).expect("the test's own state");
        let token = token_of(&open(&farm, &json!({"mcp": {}})).expect("opens"));
        let mut client = farm.scoped(&token);
        assert!(!names(&client.call("tools/list", json!({}))).is_empty());

        sim_api::set_mcp_front(farm.running.front());
        let socket = state.path().join("s.sock");
        sim_api::serve_in_background_with(socket.clone(), sim_api::Session::default).expect("serves");
        let mut api = sim_api::Client::connect(&socket).expect("connects");
        let refused = api.call("session_open", &json!({"requirements": {}, "mcp": {"toolsets": ["nope"]}})).expect_err("refused");
        assert!(refused.contains("mcp.toolsets"), "{refused}");
        // This session is the listener's alone, so the socket's own close knows none; its token is dead all the same.
        assert!(api.call("session_close", &json!({"session": "s-one"})).is_err());
        let (reply, _) = client.request("tools/list", json!({}));
        assert_ended(&reply, "s-one", "closed");
    }
}

/// #5506: a session's later tokens, over the same endpoint.
mod later_tokens {
    use super::*;

    /// `session_token` through the admin's MCP connection.
    fn token(farm: &mut Farm, params: Value) -> Value {
        farm.admin.call("tools/call", json!({"name": "session_token", "arguments": params}))
    }

    fn value_of(reply: &Value) -> String {
        let file = reply["result"]["structuredContent"]["mcp"]["token_file"].as_str().unwrap_or_else(|| panic!("a token file: {reply}"));
        let token = std::fs::read_to_string(file).expect("token file").trim().to_owned();
        assert!(!reply.to_string().contains(&token), "only in its file: {reply}");
        token
    }

    fn shot(client: &mut Client, args: Value) -> Value {
        client.call("tools/call", json!({"name": "screenshot", "arguments": args}))
    }

    #[test]
    fn a_narrow_token_lists_and_runs_fewer_tools_and_both_die_at_the_close() {
        let mut farm = Farm::new("later-two");
        let (_, wide) = farm.open("s-one", "phone-a", json!({"toolsets": ["core"]}));
        let narrow = value_of(&token(&mut farm, json!({"session": "s-one", "tools_disabled": ["tap"]})));
        let (mut supervisor, mut agent) = (farm.scoped(&wide), farm.scoped(&narrow));
        let all = names(&supervisor.call("tools/list", json!({})));
        let fewer = names(&agent.call("tools/list", json!({})));
        assert!(all.contains(&"tap".to_owned()) && !fewer.contains(&"tap".to_owned()) && fewer.iter().all(|t| all.contains(t)));
        let tap = json!({"name": "tap", "arguments": {"x": 1, "y": 1}});
        assert!(!is_error(&supervisor.call("tools/call", tap.clone())));
        assert!(is_error(&agent.call("tools/call", tap)));
        assert_eq!(farm.fake.called("tap").len(), 1);
        assert!(!is_error(&shot(&mut agent, json!({}))));
        let sent = farm.fake.called("screenshot").pop().expect("reached the device");
        assert_eq!((&sent["device"], &sent["owner"]), (&json!("phone-a"), &json!("session:s-one")));

        farm.fake.answer("session_close", Err("reset failed".into()));
        farm.admin.call("tools/call", json!({"name": "session_close", "arguments": {"session": "s-one"}}));
        for client in [&mut supervisor, &mut agent] {
            let (reply, _) = client.request("tools/list", json!({}));
            assert_ended(&reply, "s-one", "closed");
        }
        assert_eq!(std::fs::read_dir(farm.scratch.0.join("state/mcp-sessions")).expect("dir").count(), 0);
    }

    /// A caller that asks for more than the first token has is told what it didn't get.
    #[test]
    fn the_answer_says_which_tools_the_token_has_and_which_were_dropped() {
        let mut farm = Farm::new("later-says");
        farm.open("s-one", "phone-a", json!({"toolsets": ["core"], "tools_disabled": ["swipe"]}));
        let has = |answer: &Value, key: &str, tool: &str| answer[key].as_array().expect("a list").contains(&json!(tool));
        for (asked, dropped_any) in [
            (json!({}), false),
            (json!({"tools_disabled": ["tap"]}), false),
            (json!({"toolsets": ["all"], "tools_disabled": ["tap"]}), true),
        ] {
            let mut params = asked.clone();
            (params["session"], params["ttl_s"]) = (json!("s-one"), json!(60));
            let reply = token(&mut farm, params);
            let answer = &reply["result"]["structuredContent"];
            let listed = names(&farm.scoped(&value_of(&reply)).call("tools/list", json!({})));
            let mut tools: Vec<String> = serde_json::from_value(answer["tools"].clone()).expect("names");
            let mut offered = listed.clone();
            tools.sort();
            offered.sort();
            assert_eq!(tools, offered, "{asked}: what the token's client is offered");
            assert_eq!(answer["ttl_s"], 60);
            assert_eq!(answer["dropped"].as_array().expect("a list").is_empty(), !dropped_any, "{asked}: {}", answer["dropped"]);
            if dropped_any {
                // Beyond the first token's toolsets, a tool it was refused, and a fleet tool; not what this ask itself left out.
                assert!(has(answer, "dropped", "db_query") && has(answer, "dropped", "swipe") && has(answer, "dropped", "session_open"));
                assert!(!has(answer, "dropped", "tap") && !has(answer, "tools", "tap"));
            }
        }
    }

    /// Ways a narrow token's holder could try to get more than it was given.
    #[test]
    fn a_narrow_token_gets_no_wider() {
        let mut farm = Farm::new("later-wider");
        let (_, wide) = farm.open("s-one", "phone-a", json!({"toolsets": ["core"]}));
        let narrow = value_of(&token(&mut farm, json!({"session": "s-one", "tools_disabled": ["tap"]})));
        let (supervisor, mut agent) = (farm.scoped(&wide), farm.scoped(&narrow));
        let taps = |farm: &Farm| farm.fake.called("tap").len();
        let tap = json!({"name": "tap", "arguments": {"x": 1, "y": 1}});
        // Asking for another token, with its own or with the wider one: neither is served the tool.
        for bearer in [&narrow, &wide] {
            let reply = farm.scoped(bearer).call("tools/call", json!({"name": "session_token", "arguments": {"session": "s-one"}}));
            assert!(is_error(&reply), "{reply}");
        }
        // Enabling the tool for itself.
        agent
            .call("tools/call", json!({"name": "set_tool_enabled", "arguments": {"tools": ["tap"], "toolsets": ["all"], "enabled": true}}));
        assert!(is_error(&agent.call("tools/call", tap.clone())));
        // Another device, or another owner.
        assert!(is_error(&shot(&mut agent, json!({"device": "phone-b"}))));
        assert!(is_error(&shot(&mut agent, json!({"owner": "session:s-two"}))));
        // The wider token's MCP session, whose server has the wider rules.
        let mut thief = Client::connect(farm.running.addr());
        (thief.token, thief.session) = (Some(narrow.clone()), supervisor.session.clone());
        let (reply, _) = thief.request("tools/call", tap);
        assert_eq!(reply.status, 404, "{reply:?}");
        // Its rules don't depend on the name a client declares or on opening an MCP session.
        assert_eq!((taps(&farm), farm.fake.called("screenshot").len()), (0, 0));
    }

    #[test]
    fn what_session_token_asks_is_checked_and_answered_only_for_an_open_session() {
        let mut farm = Farm::new("later-bad");
        farm.open("s-one", "phone-a", json!({}));
        for (params, says) in [
            (json!({}), "session"),
            (json!({"session": "s-one", "device": "phone-b"}), "device"),
            (json!({"session": "s-one", "mcp": {}}), "mcp"),
            (json!({"session": "s-one", "toolsets": ["nope"]}), "toolsets"),
            (json!({"session": "s-one", "tools_disabled": ["nope"]}), "nope"),
            (json!({"session": "s-one", "ttl_s": 0}), "ttl_s"),
            (json!({"session": "s-one", "ttl_s": -5}), "ttl_s"),
            (json!({"session": "s-two"}), "no MCP token here"),
        ] {
            let reply = farm.running.front().call("session_token", &params, &mut |m, p| farm.fake.call(m, p));
            let refused = reply.expect_err("refused");
            assert!(refused.contains(says), "{params}: {refused}");
        }
        // Over but not noticed yet: the session's own answer, and no token.
        farm.fake.answer("session_heartbeat", Err("session_ended: session `s-one` was released (idle_timeout)".into()));
        let reply = farm.running.front().call("session_token", &json!({"session": "s-one"}), &mut |m, p| farm.fake.call(m, p));
        assert!(reply.expect_err("refused").contains("idle_timeout"));
        assert!(farm.fake.called("session_token").is_empty(), "`sim-api` is never told of a token");
        // Nulls are nothing asked for, as front ends send them. The heartbeat's answer comes first: the
        // server asks every 20 ms, and one that says "ended" removes the token's file before `open` read it.
        farm.fake.answer("session_heartbeat", Ok(json!({"session": "s-three"})));
        farm.open("s-three", "phone-a", json!({}));
        let params = json!({"session": "s-three", "toolsets": null, "ttl_s": null, "inline_token": true, "owner": "ci"});
        let reply = farm.running.front().call("session_token", &params, &mut |m, p| farm.fake.call(m, p)).expect("a token");
        assert_eq!(reply["mcp"]["token"].as_str().map(str::len), Some(64), "{reply}");
    }
}

/// #5506: destructive tools the session's opener agreed to ahead of time.
mod preauthorized {
    use super::*;

    const WIPE: &str = "clear_container";

    /// `session_open` on `phone-a` over the socket's front.
    fn open(farm: &Farm, session: &str, mcp: Value) -> Result<String, String> {
        farm.fake.answer("session_open", Ok(opened(session, "phone-a")));
        socket(farm, "session_open", json!({"requirements": {}, "mcp": mcp}))
    }

    /// A call over the socket's front that answers a token: its value.
    fn socket(farm: &Farm, method: &str, params: Value) -> Result<String, String> {
        let answer = farm.running.front().call(method, &params, &mut |m, p| farm.fake.call(m, p))?;
        let file = answer["mcp"]["token_file"].as_str().expect("a token file").to_owned();
        Ok(std::fs::read_to_string(file).expect("token file").trim().to_owned())
    }

    /// Whether `tool` ran for the token's client, which can't be asked and passed no `confirm`.
    fn runs(farm: &Farm, token: &str, tool: &str, args: Value) -> bool {
        let before = farm.fake.called(tool).len();
        let reply = farm.scoped(token).call("tools/call", json!({"name": tool, "arguments": args}));
        let ran = farm.fake.called(tool).len() > before;
        assert_eq!(ran, !is_error(&reply), "{reply}");
        if !ran {
            assert!(reply.to_string().contains("refused: "), "{reply}");
        }
        ran
    }

    fn wipe() -> Value {
        json!({"bundle_id": "com.example"})
    }

    #[test]
    fn a_named_tool_runs_unasked_on_the_sessions_device_and_nothing_else_does() {
        let farm = Farm::new("grant");
        let token = open(&farm, "s-one", json!({"toolsets": ["all"], "preauthorized": [WIPE]})).expect("opens");
        assert!(runs(&farm, &token, WIPE, wipe()));
        assert_eq!(farm.fake.called(WIPE)[0]["device"], "phone-a");
        assert!(runs(&farm, &token, WIPE, json!({"bundle_id": "com.example", "device": "phone-a"})));
        // Another device, another set's device of that name, and a tool that wasn't named.
        assert!(!runs(&farm, &token, WIPE, json!({"bundle_id": "com.example", "device": "phone-b"})));
        assert!(!runs(&farm, &token, WIPE, json!({"bundle_id": "com.example", "set": "other"})));
        assert!(!runs(&farm, &token, "uninstall", wipe()));
        // Without the grant, as ever.
        let plain = open(&farm, "s-two", json!({"toolsets": ["all"]})).expect("opens");
        assert!(!runs(&farm, &plain, WIPE, wipe()));
        // It dies with the session.
        farm.fake.answer("session_close", Ok(json!({})));
        farm.running.front().call("session_close", &json!({"session": "s-one"}), &mut |m, p| farm.fake.call(m, p)).expect("closes");
        let mut late = Client::connect(farm.running.addr());
        late.token = Some(token);
        let (reply, _) = late.request("tools/call", json!({"name": WIPE, "arguments": wipe()}));
        assert_ended(&reply, "s-one", "closed");
    }

    /// Over MCP nobody can preauthorize, not even a client with the server's own token.
    #[test]
    fn no_mcp_client_can_grant_it() {
        let mut farm = Farm::new("grant-mcp");
        farm.fake.answer("session_open", Ok(opened("s-one", "phone-a")));
        for names in [json!([WIPE]), json!([]), json!("all")] {
            let ask = json!({"name": "session_open", "arguments": {"requirements": {}, "mcp": {"preauthorized": names}}});
            let reply = farm.admin.call("tools/call", ask);
            assert!(is_error(&reply) && reply.to_string().contains("never over MCP"), "{reply}");
        }
        assert!(farm.fake.called("session_open").is_empty(), "refused before a device is taken");
        // Nor pass on what the opener granted, or take it with the token that has it.
        let token = open(&farm, "s-one", json!({"toolsets": ["all"], "preauthorized": [WIPE]})).expect("opens");
        let ask = json!({"name": "session_token", "arguments": {"session": "s-one", "preauthorized": [WIPE]}});
        let reply = farm.admin.call("tools/call", ask.clone());
        assert!(is_error(&reply) && reply.to_string().contains("never over MCP"), "{reply}");
        assert!(is_error(&farm.scoped(&token).call("tools/call", ask)));
        // A token it may ask for has no grant.
        let reply =
            farm.admin.call("tools/call", json!({"name": "session_token", "arguments": {"session": "s-one", "inline_token": true}}));
        let plain = reply["result"]["structuredContent"]["mcp"]["token"].as_str().expect("a token").to_owned();
        assert!(!runs(&farm, &plain, WIPE, wipe()) && runs(&farm, &token, WIPE, wipe()));
    }

    #[test]
    fn a_later_token_has_only_what_it_names_of_what_the_session_was_opened_with() {
        let farm = Farm::new("grant-later");
        open(&farm, "s-one", json!({"toolsets": ["all"], "preauthorized": [WIPE, "kill"]})).expect("opens");
        let later = |ask: Value| {
            let mut params = json!({"session": "s-one"});
            params["preauthorized"] = ask;
            socket(&farm, "session_token", params)
        };
        let none = later(Value::Null).expect("a token");
        assert!(!runs(&farm, &none, WIPE, wipe()));
        let some = later(json!([WIPE])).expect("a token");
        assert!(runs(&farm, &some, WIPE, wipe()) && !runs(&farm, &some, "kill", json!({"pid": 5})));
        let refused = later(json!([WIPE, "uninstall"])).expect_err("not named at the open");
        assert!(refused.contains("uninstall") && refused.contains("wasn't preauthorized"), "{refused}");
    }

    #[test]
    fn only_a_tool_that_always_confirms_about_its_one_device_can_be_named() {
        let farm = Farm::new("grant-names");
        // The fleet's, the host's, one that deletes only for some arguments, one that never asks, a pattern, no tool.
        for name in [
            "erase",
            "delete",
            "pool_drain",
            "reclaim",
            "tooling_setup",
            "recording_delete",
            "console",
            "network_flows",
            "tap",
            "*",
            "all",
            "nope",
        ] {
            let refused = open(&farm, "s-one", json!({"preauthorized": [name]})).expect_err(name);
            assert!(refused.contains("mcp.preauthorized") && refused.contains(WIPE), "{refused}");
        }
        assert!(farm.fake.called("session_open").is_empty(), "refused before a device is taken");
    }

    /// The token's own rules come first: a tool they refuse can't be named, at the open or later.
    #[test]
    fn a_tool_the_tokens_own_rules_refuse_cant_be_named() {
        let farm = Farm::new("grant-refused");
        for rules in [json!({"tools_disabled": [WIPE]}), json!({"toolsets": ["host"]})] {
            let mut ask = rules.clone();
            ask["preauthorized"] = json!([WIPE]);
            let refused = open(&farm, "s-one", ask).expect_err("its own rules refuse it");
            assert!(refused.contains(WIPE) && refused.contains("own rules refuse it"), "{refused}");
        }
        assert!(farm.fake.called("session_open").is_empty(), "refused before a device is taken");
        open(&farm, "s-one", json!({"toolsets": ["all"], "preauthorized": [WIPE]})).expect("opens");
        let later = json!({"session": "s-one", "tools_disabled": [WIPE], "preauthorized": [WIPE]});
        let refused = socket(&farm, "session_token", later).expect_err("disabled for this token");
        assert!(refused.contains("own rules refuse it"), "{refused}");
    }
}

/// #5461: the sessions are a resource too, and a token for one of them reads no other's.
#[test]
fn a_token_reads_only_its_own_session_in_the_sessions_resource() {
    let mut farm = Farm::new("scope-sessions");
    let (_, token) = farm.open("s-one", "phone-a", json!({}));
    let mut client = farm.scoped(&token);
    let row = |session: &str, device: &str| json!({"session": session, "device": device, "owner": format!("session:{session}")});
    farm.fake.answer("sessions", Ok(json!({"sessions": [row("s-one", "phone-a"), row("s-two", "phone-b")]})));
    let read = client.call("resources/read", json!({"uri": "simee://sessions"})).to_string();
    assert!(read.contains("s-one") && !read.contains("s-two") && !read.contains("phone-b"), "{read}");
}

/// A client that may touch one device gets no ticket for another's recording, and its own ticket ends with
/// its session.
#[test]
fn a_scoped_token_gets_a_ticket_for_its_own_devices_recordings_only() {
    use sim_recording::recording::{Clock as RecordingClock, Device, Origin, RecordingStore, State};
    let mut farm = Farm::new("scope-recording");
    let (_, token) = farm.open("s-one", "phone-a", json!({"toolsets": ["all"]}));
    let store = RecordingStore::new(farm.scratch.0.join("recordings"));
    *farm.fake.recordings.lock().expect("recordings") = Some(store.clone());
    let recorded = |device: &str| {
        let device = Device { id: device.into(), ..Device::default() };
        let made = store.create(device, Origin::default(), RecordingClock::start("CLOCK_MONOTONIC", 0, 1)).expect("create");
        store.update(&made.manifest.device.id, &made.manifest.id, |m| m.state = State::Complete).expect("update");
        made.manifest.id
    };
    let mut client = farm.scoped(&token);
    let mut ask = |device: &str| {
        let id = recorded(device);
        farm.fake.answer("recording", Ok(json!({"id": id, "device": {"id": device}})));
        farm.fake.answer("recording_files", Ok(json!({"id": id, "files": []})));
        client.call("tools/call", json!({"name": "recording_files", "arguments": {"id": id}}))
    };
    let refused = ask("phone-b");
    assert!(is_error(&refused) && !refused.to_string().contains("/recording/"), "{refused}");
    let own = ask("phone-a");
    let id = own["result"]["structuredContent"]["id"].as_str().expect("id").to_owned();
    let url = own["result"]["structuredContent"]["url"].as_str().unwrap_or_else(|| panic!("no url: {own}")).to_owned();
    let manifest = format!("{}manifest.json", &url[url.find("/recording/").expect("path")..]);
    let addr = farm.running.addr();
    let get = || raw_exchange(addr, format!("GET {manifest} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n").as_bytes(), WAIT);
    let got = get();
    assert!(got.starts_with("HTTP/1.1 200"), "{got}");
    // The policy is asked again for every file.
    farm.fake.answer("recording", Ok(json!({"device": {"id": "phone-b"}})));
    let got = get();
    assert!(got.starts_with("HTTP/1.1 403") && !got.contains("phone-b"), "{got}");
    // Deleted: gone, and not to be asked for again soon.
    farm.fake.answer("recording", Err(sim_api::no_recording(&id)));
    let got = get();
    assert!(got.starts_with("HTTP/1.1 404"), "{got}");
    farm.fake.answer("recording", Ok(json!({"device": {"id": "phone-a"}})));
    farm.fake.answer("session_close", Ok(json!({"session": "s-one"})));
    farm.admin.call("tools/call", json!({"name": "session_close", "arguments": {"session": "s-one", "confirm": true}}));
    let got = get();
    assert!(got.starts_with("HTTP/1.1 403"), "the session's end ends its ticket: {got}");
}
