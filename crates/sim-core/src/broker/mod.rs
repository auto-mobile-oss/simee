//! The session broker's pure logic (docs/design/session-broker.md): receipts and their stats, the
//! requirement model (#3325), the release disposition ladder (#3326), crash-recovery decisions
//! (#3340), the emulator-loss incident record and store (#3570) and its file (#2469), the device pool policy (#3328),
//! device loss over sweeps (#3569), admission (#3329), device providers (#4122), a session's
//! artifact directory and manifest (#4283), when a session is released (#5119), an
//! open's `request_id` (#5478), the
//! feed of `session_watch` (#5461).

pub mod admission;
pub mod artifacts;
pub mod automobile_config;
#[cfg(test)]
mod conformance;
pub mod disposition;
pub mod incident;
// Not on wasm: files on the host.
#[cfg(not(target_family = "wasm"))]
pub mod incident_store;
pub mod liveness;
pub mod loss;
pub mod pool;
pub mod pool_state;
pub mod provider;
pub mod receipt;
pub mod recovery;
pub mod request_id;
pub mod requirement;
pub mod restart_budget;
pub mod session_feed;
pub mod verdict;
