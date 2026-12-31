//! Calls about a device in an iOS device set other than the environment's (#6070). A namespace can
//! have two sets (#6026) and one list of sessions and pools, so a command that uses one ends a session,
//! or looks after a pool's member, whose device is in the other.

use std::path::Path;

use serde_json::{Value, json};
use sim_api_core::Methods;
use sim_core::platform::Platform;

enum Sets<'a> {
    /// The one set, when it is known.
    One(Option<&'a str>),
    /// Where each call's device is: this state directory's namespace says.
    ByDevice(&'a Path),
}

/// The method table, with `set` added to each call that names none.
pub struct InSet<'a> {
    t: &'a mut dyn Methods,
    sets: Sets<'a>,
}

impl<'a> InSet<'a> {
    /// Calls in `set`; without one, as `t` makes them.
    pub fn one(t: &'a mut dyn Methods, set: Option<&'a str>) -> Self {
        InSet { t, sets: Sets::One(set) }
    }

    /// Calls in the set their device is in ([`other_set`]). Those for several devices are for devices of one set.
    pub fn by_device(t: &'a mut dyn Methods, state: &'a Path) -> Self {
        InSet { t, sets: Sets::ByDevice(state) }
    }

    fn placed(&self, p: &Value) -> Option<Value> {
        if !p.is_object() || p.get("set").is_some_and(|s| !s.is_null()) {
            return None;
        }
        let set = match self.sets {
            Sets::One(set) => set.map(str::to_owned),
            Sets::ByDevice(state) => other_set(state, p["device"].as_str().or_else(|| p["devices"][0].as_str())?),
        }?;
        let mut p = p.clone();
        p["set"] = json!(set);
        Some(p)
    }
}

impl Methods for InSet<'_> {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        let placed = self.placed(params);
        self.t.call(method, placed.as_ref().unwrap_or(params))
    }

    fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String> {
        let placed = self.placed(params);
        self.t.resolve(placed.as_ref().unwrap_or(params))
    }
}

/// The namespace's device set that has `udid`, when it isn't the one a call naming none uses.
pub fn other_set(state: &Path, udid: &str) -> Option<String> {
    let dir = sim_core::namespace::set_of(state, udid)?;
    let set = crate::params::device_set_with(&json!({"set": dir.to_str()?}), None).ok()??;
    (crate::params::device_set(&serde_json::Value::Null).ok().flatten().as_ref() != Some(&set)).then_some(set)
}
