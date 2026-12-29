use std::sync::Mutex;
use std::time::Instant;

use super::*;
use crate::backend::fake::Fake;
use crate::policy::Policy;
use crate::rpc::{META_CLIENT_CAPS, META_CLIENT_INFO, META_VERSION, MODERN};
use crate::server::{Server, Timing};
use crate::tools::Toolsets;

const EVERY: Duration = Duration::from_millis(5);
const WAIT: Duration = Duration::from_secs(10);

/// The fake, plus `info`, which resolves the two devices by name.
struct Resolving(Arc<Fake>);

impl Backend for Resolving {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        match (method, params["device"].as_str()) {
            ("info", Some(d @ ("phone-a" | "phone-b"))) => Ok(json!({"device": {"udid": d, "name": d, "state": "Booted"}})),
            ("info", _) => Err("no device matches".into()),
            _ => self.0.call(method, params),
        }
    }
}

fn farm() -> Arc<Fake> {
    let fake = Arc::new(Fake::default());
    fake.answer("session_heartbeat", Ok(json!({"session": "s-1"})));
    fake.answer(
        "sessions",
        Ok(json!({"sessions": [
            {"session": "s-0", "device": "phone-b", "owner": "session:s-0"},
            {"session": "s-1", "device": "phone-a", "owner": "ci", "lease": {"owner": "session:s-1"}},
        ]})),
    );
    fake
}

fn bound(fake: &Arc<Fake>, base: &Safety) -> Result<Binding, String> {
    bind("s-1", Arc::new(Resolving(fake.clone())), base, EVERY)
}

/// A bound server over a fake, one reply per request.
struct Rig {
    server: Server,
    replies: Mutex<std::sync::mpsc::Receiver<String>>,
    _binding: Binding,
}

impl Rig {
    fn new(fake: &Arc<Fake>, base: &Safety) -> Rig {
        let binding = bound(fake, base).expect("binds");
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let sink: crate::tasks::Sink = Arc::new(move |line| drop(tx.lock().expect("sink").send(line)));
        let server = Server::with_safety(binding.backend.clone(), sink, Timing::default(), Toolsets::all(), binding.safety.clone());
        Rig { server, replies: Mutex::new(rx), _binding: binding }
    }

    fn ask(&self, client: &str, method: &str, mut params: Value) -> Value {
        params["_meta"] = json!({META_VERSION: MODERN, META_CLIENT_CAPS: {}, META_CLIENT_INFO: {"name": client, "version": "1"}});
        self.server.handle_line(&json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).to_string());
        let line = self.replies.lock().expect("replies").recv_timeout(WAIT).expect("a reply");
        serde_json::from_str(&line).expect("json")
    }

    fn call(&self, tool: &str, args: Value) -> Value {
        self.ask("agent", "tools/call", json!({"name": tool, "arguments": args}))
    }
}

fn error(reply: &Value) -> &str {
    reply["result"]["structuredContent"]["error"]
        .as_str()
        .or_else(|| reply["error"]["message"].as_str())
        .unwrap_or_else(|| panic!("{reply}"))
}

#[test]
fn a_bound_servers_calls_go_to_the_sessions_device_as_its_owner() {
    let fake = farm();
    let rig = Rig::new(&fake, &Safety::default());
    for args in [json!({}), json!({"device": null, "owner": null}), json!({"device": "phone-a", "owner": "session:s-1"})] {
        rig.call("screenshot", args);
        let sent = fake.called("screenshot").pop().expect("it ran");
        assert_eq!((&sent["device"], &sent["owner"]), (&json!("phone-a"), &json!("session:s-1")), "{sent}");
    }
    let listed = rig.ask("agent", "tools/list", json!({}))["result"]["tools"].to_string();
    assert!(listed.contains("\"screenshot\"") && !listed.contains("\"session_close\"") && !listed.contains("\"create\""));
    let asked = Instant::now();
    let before = fake.called("session_heartbeat").len();
    while fake.called("session_heartbeat").len() < before + 3 {
        assert!(asked.elapsed() < WAIT, "it isn't heartbeated between calls");
        std::thread::sleep(EVERY);
    }
}

#[test]
fn another_device_owner_or_a_fleet_tool_is_refused() {
    let fake = farm();
    let rig = Rig::new(&fake, &Safety::default());
    let refused = rig.call("screenshot", json!({"device": "phone-b"}));
    assert!(error(&refused).contains("may not touch"), "{refused}");
    for owner in [json!("session:s-0"), json!("me"), json!(""), json!(7)] {
        let refused = rig.call("screenshot", json!({"owner": owner}));
        assert!(error(&refused).starts_with(crate::safety::REFUSED) && error(&refused).contains("may not act as"), "{refused}");
    }
    let refused = rig.call("session_close", json!({"session": "s-1"}));
    assert!(error(&refused).contains("one session"), "{refused}");
    assert!(fake.called("screenshot").is_empty() && fake.called("session_close").is_empty());
}

#[test]
fn once_the_session_ended_every_call_says_so() {
    let fake = farm();
    let rig = Rig::new(&fake, &Safety::default());
    rig.call("screenshot", json!({}));
    fake.answer("session_heartbeat", Err("session_ended: session `s-1` was released (device_lost)".into()));
    let reply = rig.call("screenshot", json!({}));
    let detail = &reply["result"]["structuredContent"]["error_detail"];
    assert_eq!(detail["code"], "session_ended", "{reply}");
    assert_eq!(fake.called("screenshot").len(), 1, "it never reached the device");
    // It stays ended, whatever a session of that id does later.
    fake.answer("session_heartbeat", Ok(json!({"session": "s-1"})));
    assert!(error(&rig.call("screenshot", json!({}))).contains("device_lost"));
}

#[test]
fn a_session_that_is_not_open_or_not_allowed_is_refused_at_the_start() {
    let fake = farm();
    let limited = |devices: &[&str]| {
        let devices = devices.iter().map(|d| (*d).to_owned()).collect();
        Safety::new(Policy::default().with_default(|p| p.devices = Some(devices)), None)
    };
    assert!(bound(&fake, &limited(&["phone-b"])).err().expect("refused").contains("device policy"));
    assert!(bound(&fake, &limited(&["phone-*"])).is_ok());
    fake.answer("sessions", Ok(json!({"sessions": []})));
    assert!(bound(&fake, &Safety::default()).err().expect("refused").starts_with("session_ended:"));
    fake.answer("session_heartbeat", Err("session_ended: session `s-1` was released (idle_timeout)".into()));
    assert!(bound(&fake, &Safety::default()).err().expect("refused").contains("idle_timeout"));
}

#[test]
fn a_named_clients_stricter_rules_stay() {
    let fake = farm();
    let policy = Policy::parse(r#"{"clients": {"kept-out": {"devices": ["phone-b"]}, "looker": {"read_only": true}}}"#).expect("policy");
    let rig = Rig::new(&fake, &Safety::new(policy, None));
    let shot = |client: &str| rig.ask(client, "tools/call", json!({"name": "screenshot", "arguments": {}}));
    assert!(error(&shot("kept-out")).contains("may not touch"));
    shot("looker");
    assert_eq!(fake.called("screenshot").len(), 1);
    let tap = rig.ask("looker", "tools/call", json!({"name": "tap", "arguments": {"x": 1, "y": 1}}));
    assert!(error(&tap).contains("read-only"), "{tap}");
}
