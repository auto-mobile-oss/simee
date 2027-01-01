//! The method table as the drivers call it (#2633): `simee-api` is above this crate, so it
//! registers its functions here before the first call reaches a driver.

use std::sync::OnceLock;

use serde_json::Value;
use sim_core::device::DeviceInfo;
use sim_core::platform::Platform;
use sim_host::admission::{Admission, Item};

pub use crate::session::Session;
use crate::transport::Stream;

/// Answers one request of a stream.
pub type Answer<'a> = &'a mut dyn FnMut(&str, &Value) -> Result<Value, String>;

/// One method of the table, by name.
pub type Method = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// The device `params` name, and its platform.
pub type Resolve = fn(&mut Session, &Value) -> Result<(Platform, String), String>;

/// (name, parameters, help) of every method.
pub type Rows = &'static [(&'static str, &'static str, &'static str)];

/// How a stream's requests are answered.
pub type ServeStream = fn(Stream, bool, Answer<'_>);

/// What the drivers call of the table.
pub struct Table {
    pub call: Method,
    pub resolve: Resolve,
    pub dispatch: Method,
    pub apart: fn(&mut Session) -> Option<sim_api_core::Apart>,
    pub platforms: fn(&str) -> &'static [Platform],
    pub methods: Rows,
    pub ios_state_id: fn(&mut Session, Platform, &str) -> Result<String, String>,
    pub ios_device_exists: fn(&mut Session, Platform, &str) -> Result<(), String>,
    pub simulators: fn(&mut Session) -> Result<Vec<DeviceInfo>, String>,
    pub device_set: fn(&Session, &Value) -> Result<Option<String>, String>,
    pub environment_set: fn(&Session) -> Result<Option<String>, String>,
    pub host_admission: fn(&Session, &[Item], usize) -> Admission,
    /// Answers a stream's requests as the API's connections are answered.
    pub serve_stream: ServeStream,
    /// A broker session's `system_alert_policy` on a device (`session_broker::alerts`).
    pub alerts_of: fn(&str) -> Option<Option<Value>>,
    pub alerts_any: fn() -> bool,
    pub alerts_set: fn(&str, Option<Value>) -> Result<bool, String>,
}

static TABLE: OnceLock<Table> = OnceLock::new();

/// Gives the drivers the table. The first registration stays.
pub fn register(table: Table) {
    TABLE.get_or_init(|| table);
}

fn table() -> &'static Table {
    TABLE.get().expect("simee-api registers its table before a driver calls it")
}

pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    (table().call)(s, method, p)
}

pub fn resolve(s: &mut Session, p: &Value) -> Result<(Platform, String), String> {
    (table().resolve)(s, p)
}

pub fn dispatch(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    (table().dispatch)(s, method, p)
}

pub fn platforms(method: &str) -> &'static [Platform] {
    (table().platforms)(method)
}

pub fn methods() -> Rows {
    table().methods
}

pub fn ios_state_id(s: &mut Session, platform: Platform, id: &str) -> Result<String, String> {
    (table().ios_state_id)(s, platform, id)
}

pub fn ios_device_exists(s: &mut Session, platform: Platform, query: &str) -> Result<(), String> {
    (table().ios_device_exists)(s, platform, query)
}

pub fn simulators(s: &mut Session) -> Result<Vec<DeviceInfo>, String> {
    (table().simulators)(s)
}

pub fn device_set(s: &Session, p: &Value) -> Result<Option<String>, String> {
    (table().device_set)(s, p)
}

pub fn environment_set(s: &Session) -> Result<Option<String>, String> {
    (table().environment_set)(s)
}

pub fn host_admission(s: &Session, items: &[Item], concurrency: usize) -> Admission {
    (table().host_admission)(s, items, concurrency)
}

pub fn serve_stream(stream: Stream, canned: bool, mut call: impl FnMut(&str, &Value) -> Result<Value, String>) {
    (table().serve_stream)(stream, canned, &mut call);
}

/// The sessions' alert policies, as `session_broker::alerts` keeps them.
pub mod alerts {
    use serde_json::Value;

    pub fn of(device: &str) -> Option<Option<Value>> {
        (super::table().alerts_of)(device)
    }

    pub fn any() -> bool {
        (super::table().alerts_any)()
    }

    pub fn set(device: &str, policy: Option<Value>) -> Result<bool, String> {
        (super::table().alerts_set)(device, policy)
    }
}

/// The table as `simee-api-core` names it, for the methods that leave this crate (#3380).
impl sim_api_core::Methods for Session {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        call(self, method, params)
    }

    fn resolve(&mut self, params: &Value) -> Result<(Platform, String), String> {
        resolve(self, params)
    }

    fn apart(&mut self) -> Option<sim_api_core::Apart> {
        (table().apart)(self)
    }
}

/// The bytes under `path` (a file, or a directory's files; links not followed).
pub fn path_bytes(path: &std::path::Path) -> u64 {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => std::fs::read_dir(path).into_iter().flatten().flatten().map(|e| path_bytes(&e.path())).sum(),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// The UDID of the simulator `query` (a UDID, a name or `booted`) selects among `infos`.
pub fn pick_simulator(infos: &[DeviceInfo], query: &str) -> Result<String, String> {
    use sim_core::device::{Selection, select};
    match select(infos, query) {
        Selection::One(i) => Ok(infos[i].udid.clone()),
        Selection::None => Err(format!("no device matches `{query}`")),
        Selection::Ambiguous => Err(sim_core::device::ambiguous(infos, query, "a UDID or `platform`")),
    }
}
