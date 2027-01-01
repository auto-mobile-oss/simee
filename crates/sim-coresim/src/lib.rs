//! Safe API over the host simulator service.
//!
//! The service's frameworks are private and loaded at runtime; every call goes through the
//! Objective-C runtime by selector, so a missing class or method surfaces as `Error::Unavailable`
//! instead of a link failure. All types here are main-thread-agnostic but not `Send`: keep a
//! `Context` and everything derived from it on one thread.
//!
//! The service exists only on macOS, so elsewhere this crate is empty (like `emu-hvf`): callers
//! gate their iOS backend on `target_os = "macos"` and the shared core still builds and tests.
#![cfg(target_os = "macos")]

mod ax;
pub mod axserver;
pub mod axwatch;
mod bundle;
mod carplay;
pub mod coalition;
mod display;
mod dtuhid;
mod error;
mod external;
mod hid;
mod hid_builders;
mod hinge;
pub mod host;
pub mod launchctl;
mod line_program;
pub mod nstat;
mod pair;
mod pasteboard;
mod pencil;
pub mod procs;
mod rt;
mod service;
pub mod surface_port;
#[cfg(feature = "videotoolbox")]
pub mod videotoolbox;
mod watch;

pub use axserver::{AXSERVER_ENTITLEMENTS, AXSERVER_SOURCE, AutomationMode, AxServer, Prefs, PrefsError, Triggers, TurnReader};
pub use axwatch::{Change, Watch};
pub use bundle::Bundles;
pub use display::{Display, FrameWatch, ScreenWatch, Surface};
pub use error::{Error, Result};
pub use external::ExternalScreen;
pub use hid::{Hid, Refusal, track_sends, wait_sent};
pub use hinge::{HingeRelay, RELAY_ENTITLEMENTS, RELAY_SOURCE};
pub use launchctl::{LAUNCHCTL_SOURCE, LaunchctlHelper};
pub use pasteboard::{Contents as PasteboardContents, Pasteboard};
pub use pencil::{PENCIL_ENTITLEMENTS, PENCIL_SOURCE, Pencil};
pub use service::{
    Appearance, BootOptions, CONNECT_WITHIN, Context, Device, ExecOutput, Running, SendDevice, SimCall, StateWatch, connect_within,
    developer_dir,
};
pub use sim_core::frame::Frame;
pub use sim_core::hid::{Direction, Orientation, WatchGesture};
pub use sim_core::ios_status_bar::StatusBar;
pub use surface_port::{SurfaceInbox, SurfaceOutbox, SurfaceRing};
pub use watch::FileWatch;

/// Runs `f` in an autorelease pool. Long-lived threads that call the service (API input workers,
/// the desktop's capture) wrap each unit of work, so objects the service autoreleases are freed as
/// they go instead of when the thread exits.
pub fn autoreleasepool<R>(f: impl FnOnce() -> R) -> R {
    objc2::rc::autoreleasepool(|_| f())
}
