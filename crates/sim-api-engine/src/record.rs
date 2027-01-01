//! Recordings (`simee-api-record`, #4336), as this crate's process: its [`Host`], and the crate's
//! functions with that host given. The record methods sit below this crate, so what they need of its
//! session, server and catalog is filled in here.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};
use sim_api_core::transport::Stream;
use sim_api_record::{FrameSampler, Host, Peer};
use sim_core::backend::Declared;
use sim_core::platform::Platform;
use sim_recording::recording::Screen;
use sim_trace::frames::SeriesSink;

use crate::session::Session;
use crate::stream::Target;

pub use sim_api_record::CLIENT_TRACK_METHODS;
#[cfg(all(any(test, feature = "testing"), unix))]
pub use sim_api_record::FEED;
#[cfg(all(any(test, feature = "testing"), unix))]
pub use sim_api_record::hold_live_for_test;
pub use sim_api_record::{Body, ReadableFile, is_plain_file, no_recording, open_file_in};
pub use sim_api_record::{Codec, FfmpegPipe, LogFormat, LogSource, LogSources, RecordingDecoder, VideoStream, as_source, host_codec};
pub use sim_api_record::{
    OWNER_ROUTED, audio, auto_attach, has_live_owner, host_usage, is_method, offer_transcode_worker, ring_usage, run_transcode_worker,
    running, spawn_transcode_worker, startup_scan, stop_all,
};
pub use sim_api_record::{UNCOUNTED, check_once, client_rows};
#[cfg(any(test, feature = "testing"))]
pub use sim_api_record::{hold_ttl_s, motion_tolerance, options};

/// This process, as the recordings see it.
pub struct ApiHost;

/// The one [`ApiHost`]: takes, rings and the owner's socket outlive a call.
pub static HOST: ApiHost = ApiHost;

/// A session for a request no dispatcher ran, on the iOS device set `p` names (else this process's), as the
/// dispatcher sets it: a new session's is the default set (#6350).
pub fn session_for(p: &Value) -> Session {
    let mut s = Session::default();
    let set = crate::methods::device_set(&s, p);
    s.ios.use_set(set);
    s
}

impl Host for ApiHost {
    fn lookup(&self, p: &Value, screen: bool) -> Result<Target, String> {
        crate::stream::lookup(&mut session_for(p), p, screen)
    }

    fn screen(&self, target: &Target) -> Option<Screen> {
        if crate::under_test() {
            return None;
        }
        // `""` is the default set, and not whichever this process has.
        let p = json!({"device": target.udid, "platform": target.platform.as_str(), "set": target.set.as_deref().unwrap_or_default()});
        let mut s = session_for(&p);
        let screen = crate::table::call(&mut s, "screen", &p).ok()?;
        let side = |k: &str| screen[k].as_f64().filter(|n| *n >= 1.0).map(|n| n as u32);
        let scale = match target.platform {
            Platform::Ios => crate::ios::screen_scale(&mut s.ios, &p)?,
            Platform::Android => match s.android.backend().device(&target.udid).and_then(|d| d.profile()) {
                Ok(profile) => profile.density.scale(),
                // A physical device has no profile.
                Err(_) => crate::table::call(&mut s, "display_density", &p).ok()?["dpi"].as_f64().filter(|d| *d > 0.0)? / 160.0,
            },
        };
        Some(Screen { width: side("width")?, height: side("height")?, scale, extra: Default::default() })
    }

    fn frame_sampler(&self) -> Box<FrameSampler> {
        let mut session = Session::default();
        Box::new(move |unix_ms: u64, window_s: f64, devices: &[String], set: Option<&str>, sink: &dyn SeriesSink| {
            session.ios.use_set(Ok(set.map(str::to_owned)));
            crate::frames::record_devices(&mut session, unix_ms, window_s, devices, sink);
        })
    }

    fn build(&self) -> String {
        crate::forward::build()
    }

    fn connect(&self, socket: &Path) -> std::io::Result<Box<dyn Peer>> {
        Ok(Box::new(Owner(crate::Client::connect(socket)?)))
    }

    fn serve(&self, stream: Stream, answer: &mut dyn FnMut(&str, &Value) -> Result<Value, String>) {
        crate::table::serve_stream(stream, false, answer);
    }

    fn holds_across_calls(&self) -> bool {
        crate::holds_across_calls()
    }

    fn read_only(&self, method: &str, p: &Value) -> bool {
        crate::catalog::call_effect(method, p).is_some_and(crate::catalog::Effect::read_only)
    }

    fn declared(&self, method: &str, platform: Platform) -> Declared {
        crate::backend::paths(method, platform)
    }

    fn hermetic(&self) -> bool {
        crate::under_test()
    }
}

/// A connection to another process's recorder owner.
struct Owner(crate::Client);

impl Peer for Owner {
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String> {
        self.0.call(method, params)
    }
}

/// Runs one record method on this process's recordings.
pub fn call(s: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
    sim_api_record::call(&HOST, s, method, p)
}

/// Hands a line this process saw to whoever records `device` ([`sim_api_record::feed_line`]).
pub fn feed_line(device: &str, track: &str, mono_ns: u64, body: Value) -> bool {
    sim_api_record::feed_line(&HOST, device, track, mono_ns, body)
}

/// A recording's directory and manifest, for a reader in this process that opens its files itself:
/// the desktop's player builds its frame index there (#1054). A recording whose writer died is
/// marked `partial` first, as `recording` does.
pub fn open_recording(id: &str) -> Result<(std::path::PathBuf, sim_recording::recording::Manifest), String> {
    sim_api_record::open_recording(&HOST, id)
}

/// One of the files that `recording_files` lists of recording `id`, open: `None` when there is no such
/// recording or it doesn't list `path` now. While it records, only sealed ones; without `reveal`, only what holds no
/// secrets ([`is_plain_file`]), and the manifest redacted.
pub fn open_recording_file(id: &str, path: &str, reveal: bool) -> Result<Option<ReadableFile>, String> {
    sim_api_record::open_recording_file(&HOST, id, path, reveal)
}

/// Gives this process's recorders what starts a device's log sources for a recording that wants
/// its logs (`record_start {logs}`, the default), in place of simee's own (Android's `adb logcat`,
/// iOS's `log stream`; #1043): a host process that reads a device's logs itself hands them over
/// this way.
pub fn set_log_sources(sources: Arc<LogSources>) -> Result<(), String> {
    sim_api_record::set_log_sources(&HOST, sources)
}

/// Records input a front end sent without the API: `kind` (`tap`, `swipe`, `key`...) on
/// `device`, begun at `t_ns` on the host's monotonic clock (`sim_hostclock::mono_ns`) and lasting
/// `d_ns`. A no-op when nobody records the device; delivered to its owner, here or in another
/// process, when someone does. Returns whether a recorder exists.
pub fn note_input(device: &str, kind: &str, args: Value, t_ns: u64, d_ns: u64) -> bool {
    crate::others::note_input(device, kind, &args);
    sim_api_record::events::note_input(&HOST, device, kind, args, t_ns, d_ns)
}

/// The events track's hook in the dispatcher.
pub mod events {
    use super::{HOST, Session, Value};

    pub use sim_api_record::events::track_of;

    /// What the dispatcher holds across a call: the host-clock start, or nothing.
    pub fn begin(method: &str) -> Option<u64> {
        sim_api_record::events::begin(&HOST, method)
    }

    /// Writes the event of a call [`begin`] stamped.
    pub fn end(s: &mut Session, method: &str, p: &Value, started: u64, ok: bool) {
        sim_api_record::events::end(&HOST, s, method, p, started, ok);
    }
}

/// The capture proxy's tap on a recording.
#[cfg(feature = "inspect")]
pub mod network {
    /// The tap for `device`'s proxy, feeding the process's recorders.
    pub fn tap(device: &str) -> std::sync::Arc<dyn sim_netshape::proxy::FlowObserver> {
        sim_api_record::network::tap(&super::HOST, device)
    }
}
