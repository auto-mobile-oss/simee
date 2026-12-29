//! Chromium WHEP playback tests (#268): a headless Chromium plays what simee publishes.
//!
//! The pieces, each testable alone:
//!
//! - `simee-android`'s `synthetic_display`: a synthetic device, an emulator's display socket serving a screen the test
//!   controls (a color that can change, a bar that can animate, or stillness).
//! - [`publish`]: the stream under test: that display through `AndroidSource`, the host's H.264
//!   encoder and `simee-rtc`'s WHIP publisher into MediaMTX, the loop `stream_start` runs, with
//!   its stages timed and a way to stall the network.
//! - [`mediamtx`]: the MediaMTX harness of `simee-rtc`'s tests (its source file, included).
//! - [`chrome`], [`cdp`]: Chromium on a temporary profile and a blocking DevTools client.
//! - [`viewer`]: a WHEP player page (`player.js`) and what it reports.
//! - [`timeline`]: stage percentiles, freeze detection and color comparison.
//! - [`mcp_view`]: the MCP App device view's own stream (#1175): the same display and encoder
//!   served by `simee-mcp`'s `/stream.avcc` and decoded by the view's page with WebCodecs, under a
//!   fake MCP Apps host. No MediaMTX.
//!
//! `docs/streaming.md` "Chromium playback tests" says how to run them and what they check. They
//! print `SKIP` where a piece is missing, unless the variable that asks for it is set, which turns
//! the skip into a failure: `SIMEE_REQUIRE_CHROME` for [`mcp_view`]'s (Chromium and the encoder),
//! `SIMEE_REQUIRE_MEDIAMTX` for the WHIP tests (those, MediaMTX and the DTLS backend).
#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

pub mod cdp;
pub mod chrome;
pub mod mcp_view;
pub mod publish;
pub mod timeline;
pub mod viewer;

/// `simee-rtc`'s MediaMTX harness, from its test directory: one copy of how MediaMTX is found,
/// started on free ports, waited for and cleaned up.
#[path = "../../sim-rtc/tests/common/mediamtx.rs"]
pub mod mediamtx;

use chrome::Chrome;
use mediamtx::MediaMtx;
use publish::{Options, Publishing};
use sim_android::synthetic_display::{self as display, FakeDisplay};

/// CI's word that Chromium and the encoder are there: [`mcp_view`]'s tests must run.
pub const REQUIRE_CHROME: &str = "SIMEE_REQUIRE_CHROME";
/// CI's word that MediaMTX and the DTLS backend are there too: the WHIP tests must run.
pub const REQUIRE_MEDIAMTX: &str = "SIMEE_REQUIRE_MEDIAMTX";

/// Prints why a test is skipped, or fails it when one of `required_by` is set (and not empty: a
/// workflow's expression can only leave a variable empty, not unset).
pub fn skip(required_by: &[&str], reason: &str) {
    for var in required_by {
        assert!(std::env::var_os(var).is_none_or(|v| v.is_empty()), "{var} is set, but: {reason}");
    }
    eprintln!("SKIP: {reason}");
}

/// One rig at a time per process: the tests measure timings, and several browsers decoding at
/// once would measure each other. (`cargo nextest` runs a test per process: `.config/nextest.toml`
/// puts these in a group of one.)
static SERIAL: Mutex<()> = Mutex::new(());

/// A running MediaMTX and Chromium, and where a test saves what it measured.
pub struct Rig {
    pub mediamtx: MediaMtx,
    pub chrome: Chrome,
    pub artifacts: Artifacts,
    _serial: MutexGuard<'static, ()>,
}

impl Rig {
    /// Starts both, or prints why the test can't run here and returns `None`: no encoder or DTLS
    /// backend in this build, no MediaMTX, no Chromium. `artifacts` is the directory results go
    /// under (`SIMEE_WHEP_ARTIFACTS` replaces it); `test` names the subdirectory.
    pub fn start(artifacts: &str, test: &str) -> Option<Rig> {
        if let Some(why) = publish::unavailable() {
            skip(&[REQUIRE_MEDIAMTX], &why);
            return None;
        }
        let mediamtx_bin = MediaMtx::find_or_skip()?;
        let Some(chrome_bin) = chrome::find() else {
            skip(
                &[REQUIRE_CHROME, REQUIRE_MEDIAMTX],
                "no Chromium (set CHROME_BIN, or put chrome or chromium on PATH; scripts/chrome-fetch.sh fetches the pinned build)",
            );
            return None;
        };
        let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let mediamtx = MediaMtx::start(&mediamtx_bin).unwrap_or_else(|e| panic!("MediaMTX: {e}"));
        let chrome = Chrome::launch(&chrome_bin).unwrap_or_else(|e| panic!("Chromium: {e}"));
        eprintln!("{} against MediaMTX (pid {})", chrome.version(), mediamtx.pid());
        let root = std::env::var_os("SIMEE_WHEP_ARTIFACTS").map_or_else(|| PathBuf::from(artifacts), PathBuf::from);
        Some(Rig { mediamtx, chrome, artifacts: Artifacts { dir: root.join(test) }, _serial: serial })
    }

    /// Publishes a synthetic device's screen to the path `name` and waits until MediaMTX has the
    /// stream ready to play.
    pub fn publish(&self, name: &str, size: (u32, u32), options: Options) -> Stream {
        let display = FakeDisplay::start(size.0, size.1, options.fps, display::BLUE);
        let publishing = Publishing::start(display.dir(), &self.mediamtx.whip_url(name), options);
        publishing.wait_connected(Duration::from_secs(30)).unwrap_or_else(|e| panic!("publishing {name}: {e}"));
        let path = self.mediamtx.wait_ready_path(name, Duration::from_secs(15));
        assert!(path.is_some(), "MediaMTX never made {name} ready: {:?}", publishing.marks());
        Stream { display, publishing, whep_url: self.mediamtx.whep_url(name) }
    }
}

/// One synthetic device being published.
pub struct Stream {
    pub display: FakeDisplay,
    pub publishing: Publishing,
    pub whep_url: String,
}

/// Where a test saves what it measured: JSON beside the test's name, for CI to upload.
pub struct Artifacts {
    dir: PathBuf,
}

impl Artifacts {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Writes `contents` to `<dir>/<name>`.
    pub fn save(&self, name: &str, contents: &str) {
        std::fs::create_dir_all(&self.dir).unwrap_or_else(|e| panic!("{}: {e}", self.dir.display()));
        let path = self.dir.join(name);
        std::fs::write(&path, contents).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        eprintln!("artifact: {}", path.display());
    }

    /// Writes `bytes` to `<dir>/<name>`.
    pub fn save_bytes(&self, name: &str, bytes: &[u8]) {
        std::fs::create_dir_all(&self.dir).unwrap_or_else(|e| panic!("{}: {e}", self.dir.display()));
        let path = self.dir.join(name);
        std::fs::write(&path, bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        eprintln!("artifact: {}", path.display());
    }

    /// Writes `value` as indented JSON.
    pub fn save_json(&self, name: &str, value: &serde_json::Value) {
        self.save(name, &serde_json::to_string_pretty(value).unwrap_or_default());
    }
}
