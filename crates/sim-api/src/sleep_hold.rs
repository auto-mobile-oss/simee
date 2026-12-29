//! The host stays awake while a device is in use (#5563): the thread of each long-lived process
//! (`simee serve`, `simee mcp`, the desktop) that counts the uses for [`sim_host::sleep_hold`], and
//! what `farm_status` says of the hold. A use is a device leased by anyone on this host (a session or
//! an `owner`), or a stream or recording of this process.
//!
//! A one-shot process (the CLI) takes no hold: it exits before the device is done with.

use std::sync::Once;
use std::time::Duration;

use serde_json::{Value, json};
use sim_host::farm::{Farm, now_ms};
use sim_host::sleep_hold::{self, Keeper, Tool};

/// The pause between two looks while something is in use.
const LOOK: Duration = Duration::from_secs(5);
/// And while nothing is: a use in another process is seen this late at most, well inside the
/// shortest idle time a host can be set to sleep after (a minute).
const REST: Duration = Duration::from_secs(30);

/// Starts this process's looks, once.
pub(crate) fn start() {
    static STARTED: Once = Once::new();
    if cfg!(test) {
        return;
    }
    STARTED.call_once(|| {
        if let Err(e) = std::thread::Builder::new().name("simee-sleep-hold".into()).spawn(run) {
            sim_core::serve_log::warn("sim_api", &format!("simee: nothing keeps the host awake: {e}"));
        }
    });
}

fn uses() -> usize {
    // A lease table that can't be read is no reason to keep a host awake.
    crate::lease::active().unwrap_or(0) + crate::stream::running() + crate::record::running()
}

fn run() {
    let Some(state) = crate::state_dir() else { return };
    let mut keeper = Keeper::new(Farm::at(state.join("farm")), Box::new(Tool));
    let mut said = String::new();
    loop {
        let uses = uses();
        let failed = keeper.look(uses, now_ms()).err().map(|e| e.to_string()).unwrap_or_default();
        if !failed.is_empty() && failed != said {
            sim_core::serve_log::warn("sim_api", &format!("simee: can't keep the host awake while its devices are in use: {failed}"));
        }
        said = failed;
        std::thread::sleep(if uses == 0 { REST } else { LOOK });
    }
}

/// `farm_status`'s `sleep_hold`; null without a state directory.
pub(crate) fn report(farm: Option<&Farm>) -> Value {
    let Some(farm) = farm else { return Value::Null };
    let (status, unread) = match sleep_hold::status(farm) {
        Ok(status) => (status.unwrap_or_default(), None),
        Err(e) => (sleep_hold::Status::default(), Some(e.to_string())),
    };
    let mut out = json!({"setting": sleep_hold::setting(farm).as_str(), "held": status.since_ms.is_some()});
    if let Some(at) = status.since_ms {
        (out["since"], out["pid"]) = (json!(at / 1000), json!(status.pid));
    }
    if let Some(e) = status.error.or(unread) {
        out["error"] = json!(e);
    }
    out
}

#[cfg(test)]
mod tests {
    use sim_host::sleep_hold::{Assertion, Backend};

    use super::*;

    struct Fake(Option<&'static str>);

    impl Assertion for Fake {
        fn ended(&mut self) -> Option<String> {
            None
        }
    }

    impl Backend for Fake {
        fn take(&mut self) -> Result<Box<dyn Assertion>, String> {
            self.0.map_or_else(|| Ok(Box::new(Fake(None)) as Box<dyn Assertion>), |why| Err(why.to_owned()))
        }
    }

    #[test]
    fn farm_status_says_who_keeps_the_host_awake() {
        let dir = sim_core::scratch::Scratch::new("simee-sleep-hold-report");
        let farm = Farm::at(dir.join("farm"));
        assert_eq!(report(None), Value::Null);
        assert_eq!(report(Some(&farm)), json!({"setting": "auto", "held": false}));
        let mut keeper = Keeper::new(farm.clone(), Box::new(Fake(None)));
        assert!(keeper.look(1, 12_000).expect("look"));
        assert_eq!(report(Some(&farm)), json!({"setting": "auto", "held": true, "since": 12, "pid": std::process::id()}));
        drop(keeper);
        let mut fails = Keeper::new(farm.clone(), Box::new(Fake(Some("no tool"))));
        assert!(!fails.look(1, 0).expect("look"));
        assert_eq!(report(Some(&farm)), json!({"setting": "auto", "held": false, "error": "no tool"}));
        sleep_hold::set_setting(&farm, sleep_hold::Setting::Never).expect("never");
        assert!(!fails.look(1, 1).expect("look"));
        assert_eq!(report(Some(&farm)), json!({"setting": "never", "held": false}));
    }
}
