//! Heartbeats for the broker sessions a client opened through this server (#5119): `session_heartbeat`
//! as often as the open's answer says (`liveness.heartbeat_s`, 2 s) from `session_open` until `session_close`, until the session ends some other way, or until
//! the client's server goes away. The model between two tool calls can't send one itself; a session
//! nobody calls is still released after its idle window.

use std::collections::HashMap;
use std::sync::mpsc::{RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use sim_api::ReadableFile;

use crate::backend::{Backend, Video};

/// How often a session's heartbeat is sent.
pub const HEARTBEAT: Duration = Duration::from_millis(sim_core::broker::liveness::HEARTBEAT_MS);

/// The sessions kept alive, by id: dropping a sender ends that session's heartbeats.
pub(crate) struct Keeper {
    backend: Arc<dyn Backend>,
    every: Duration,
    held: Mutex<HashMap<String, Sender<()>>>,
}

impl Keeper {
    pub fn new(backend: Arc<dyn Backend>, every: Duration) -> Keeper {
        Keeper { backend, every, held: Mutex::default() }
    }

    /// Heartbeats the session `opened` answered until [`Keeper::release`]; `ended` runs if the session
    /// ends before, with the `session_ended:` error that says why.
    pub fn hold(&self, session: &str, opened: &Value, ended: impl FnOnce(&str) + Send + 'static) {
        let (stop, stopped) = channel::<()>();
        let every = opened["liveness"]["heartbeat_s"].as_u64().map_or(self.every, |s| Duration::from_secs(s.max(1)));
        let (backend, params) = (self.backend.clone(), json!({"session": session}));
        let beat = move || {
            while stopped.recv_timeout(every) == Err(RecvTimeoutError::Timeout) {
                // Any other failure (a server starting again) may pass: the next one tries again.
                if let Err(e) = backend.call("session_heartbeat", &params)
                    && e.starts_with("session_ended:")
                {
                    return ended(&e);
                }
            }
        };
        match std::thread::Builder::new().name("simee-mcp-session".into()).spawn(beat) {
            Ok(_) => drop(self.held().insert(session.to_owned(), stop)),
            Err(e) => sim_core::serve_log::warn("sim_mcp", &format!("simee mcp: can't heartbeat session {session}: {e}")),
        }
    }

    pub fn release(&self, session: &str) {
        self.held().remove(session);
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<String, Sender<()>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A server's backend: the sessions opened through it are heartbeated while the server lives.
impl Backend for Keeper {
    fn call(&self, method: &str, params: &Value) -> Result<Value, String> {
        if method == "session_open" && !params["one_shot"].is_null() {
            return Err(
                "invalid_requirement: `one_shot` is only for the one-shot CLI (`simee session-open`): this server heartbeats the session, \
                 which is released when its idle window (`idle_s`) has passed since its last call"
                    .into(),
            );
        }
        let result = self.backend.call(method, params);
        match (method, &result) {
            ("session_open", Ok(opened)) => {
                if let Some(session) = opened["session"].as_str() {
                    self.hold(session, opened, |_| ());
                }
            }
            ("session_close", Ok(_)) => self.release(params["session"].as_str().unwrap_or_default()),
            _ => {}
        }
        result
    }

    fn permits(&self, method: &str, params: &Value) -> Result<(), String> {
        self.backend.permits(method, params)
    }

    fn video(&self, device: &str) -> Result<Box<dyn Video>, String> {
        self.backend.video(device)
    }

    fn recording_file(&self, id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
        self.backend.recording_file(id, path, reveal)
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::backend::fake::Fake;

    const EVERY: Duration = Duration::from_millis(5);

    fn wait_for(what: &str, mut done: impl FnMut() -> bool) {
        let asked = Instant::now();
        while !done() {
            assert!(asked.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn rig() -> (Arc<Fake>, Keeper) {
        let fake = Arc::new(Fake::default());
        fake.answer("session_open", Ok(json!({"session": "s1", "device": "d"})));
        fake.answer("session_close", Ok(json!({"session": "s1"})));
        fake.answer("session_heartbeat", Ok(json!({"session": "s1"})));
        (fake.clone(), Keeper::new(fake, EVERY))
    }

    /// The heartbeats have stopped: whatever was on its way is counted, and no more come.
    fn quiet(fake: &Fake) -> bool {
        std::thread::sleep(EVERY * 4);
        let sent = fake.called("session_heartbeat").len();
        std::thread::sleep(EVERY * 10);
        fake.called("session_heartbeat").len() == sent
    }

    #[test]
    fn a_session_is_heartbeated_from_open_to_close() {
        let (fake, keeper) = rig();
        assert!(fake.called("session_heartbeat").is_empty());
        keeper.call("session_open", &json!({"requirements": {}})).expect("opens");
        wait_for("three heartbeats", || fake.called("session_heartbeat").len() >= 3);
        assert_eq!(fake.called("session_heartbeat")[0], json!({"session": "s1"}));
        keeper.call("session_close", &json!({"session": "s1"})).expect("closes");
        assert!(quiet(&fake));
    }

    #[test]
    fn a_server_that_goes_away_stops_the_heartbeats() {
        let (fake, keeper) = rig();
        keeper.call("session_open", &json!({})).expect("opens");
        wait_for("a heartbeat", || !fake.called("session_heartbeat").is_empty());
        drop(keeper);
        assert!(quiet(&fake));
    }

    #[test]
    fn a_failed_heartbeat_is_tried_again_and_an_ended_session_is_let_go() {
        let (fake, keeper) = rig();
        let (tx, ended) = channel();
        fake.answer("session_heartbeat", Err("no server".into()));
        keeper.hold("s1", &Value::Null, move |why| {
            let _ = tx.send(why.to_owned());
        });
        wait_for("two tries", || fake.called("session_heartbeat").len() >= 2);
        assert!(ended.try_recv().is_err());
        fake.answer("session_heartbeat", Err("session_ended: session `s1` was released (idle_timeout)".into()));
        assert!(ended.recv_timeout(Duration::from_secs(10)).expect("told").contains("idle_timeout"));
        assert!(quiet(&fake));
    }

    #[test]
    fn only_the_one_shot_cli_may_ask_for_a_longer_window() {
        let (fake, keeper) = rig();
        for params in [json!({"one_shot": true, "idle_s": 600}), json!({"one_shot": true})] {
            let refused = keeper.call("session_open", &params).expect_err("refused");
            assert!(refused.contains("only for the one-shot CLI"), "{refused}");
        }
        assert!(fake.called("session_open").is_empty());
        keeper.call("session_open", &json!({"idle_s": null})).expect("a null asks for nothing");
    }
}
