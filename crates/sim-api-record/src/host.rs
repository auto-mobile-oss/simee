//! What the recordings ask of the process they run in ([`Host`]). They sit below `simee-api`'s method
//! table, so its session, its server and its catalog are a trait `simee-api` fills in.

use std::io;
use std::path::Path;

use serde_json::Value;
use sim_core::backend::Declared;
use sim_core::platform::Platform;
use sim_recording::recording::Screen;
use sim_trace::frames::SeriesSink;

use crate::stream::Target;
use crate::transport::Stream;

/// Reads the frame rollup of each device named, once: the time (Unix ms), the window in seconds, the
/// devices, the iOS device set they are in (`None`: the default one), and where their samples go.
pub type FrameSampler = dyn FnMut(u64, f64, &[String], Option<&str>, &dyn SeriesSink);

/// The process the recordings run in. It is `'static`: takes, rings and the owner's socket outlive
/// the call that started them.
pub trait Host: Send + Sync {
    /// Finds the device `p` names, in the iOS device set it names, with its screen when `screen` asks, for a
    /// request with no caller's session.
    fn lookup(&self, p: &Value, screen: bool) -> Result<Target, String>;

    /// The screen of `target` now, in the pixels `tap` takes; `None` where it or its scale can't be read. In
    /// a session of its own, on whatever thread asks.
    fn screen(&self, target: &Target) -> Option<Screen>;

    /// A sampler with a session of its own, made on the thread that calls it and kept there.
    fn frame_sampler(&self) -> Box<FrameSampler>;

    /// This build's identity: two processes share `owner.sock`'s protocol only within one build.
    fn build(&self) -> String;

    /// Connects to another process's recorder owner on its `socket`.
    fn connect(&self, socket: &Path) -> io::Result<Box<dyn Peer>>;

    /// Answers the request lines of a connection to this process's `owner.sock` with `answer`, until it closes.
    fn serve(&self, stream: Stream, answer: &mut dyn FnMut(&str, &Value) -> Result<Value, String>);

    /// Whether this process outlives a call (a server, the desktop, `simee mcp`), asked each time.
    fn holds_across_calls(&self) -> bool;

    /// Whether a call of `method` with `p` only reads: it is no event then.
    fn read_only(&self, method: &str, p: &Value) -> bool;

    /// The native and stock paths `method` has on `platform`.
    fn declared(&self, method: &str, platform: Platform) -> Declared;

    /// Whether this process is a unit test, whose recorders start no transcode worker and read no
    /// device's logs or guest clock unless the test gives them fakes.
    fn hermetic(&self) -> bool;
}

/// A connection to another process's recorder owner.
pub trait Peer {
    /// Calls one method; its result, or the owner's error as it said it.
    fn call(&mut self, method: &str, params: &Value) -> Result<Value, String>;
}
