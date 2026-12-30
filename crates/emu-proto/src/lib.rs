//! The emulator side's protocols and formats, below `simee-core` (which re-exports each module, so
//! `sim_core::vhal` still names them). Nothing here uses anything in `simee-core`.

pub mod adb_wire;
pub mod disk_wait;
pub mod frame_trace;
pub mod grpc;
pub mod guest_time;
pub mod memory;
pub mod report_console;
#[cfg(all(unix, any(test, feature = "testing")))]
pub mod script;
pub mod segment;
pub mod vhal;
