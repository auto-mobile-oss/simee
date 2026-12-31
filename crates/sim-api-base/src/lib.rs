//! The parts of `simee-api` that name neither its method table, its sessions nor a platform backend
//! (#2633): parsers, runners and file stores the methods call. `simee-api` re-exports each under its
//! old path. A module's tests that need the method table stay in `simee-api`.

use sim_api_core::{params, progress};

pub mod a11y;
pub mod a11y_audit;
pub mod app_state;
pub mod audio_permission;
pub mod build_app;
pub mod call_spans;
pub mod call_trace;
pub mod contrast;
pub mod device_queue;
pub mod devtools;
pub mod drives;
pub mod host_codecs;
pub mod ime_typing;
pub mod in_set;
pub mod install_guard;
// Which iOS methods connect to the simulator service: test lists every host checks (#1612).
pub mod ios_failures;
// Reads the main thread through macOS's libproc; its watcher and its tests build on every host.
pub mod ios_hang;
pub mod ios_logs;
// Only the iOS backend measures; the files and the runner are tested on every host.
pub mod ios_memory;
pub mod manufacturer_profile;
pub mod mcp_front;
pub mod memtools;
pub mod mic_source;
pub mod parity;
pub mod places;
pub mod pointer_mark;
pub mod sdk_arm_ios;
pub mod sdk_host;
pub mod settle;
pub mod shrink;
pub mod startup;
pub mod swipe_edge;
pub mod synthesize;
pub mod text_file;
pub mod ui_symbols;
pub mod wear;
pub mod work_dir;
