//! The headless Chromium the playback tests drive: `simee-api-core`'s `browser` with the flags a
//! player needs, and its console and stderr printed when a test panics.
//!
//! Chromium is found through `$CHROME_BIN` or well-known names on `PATH`; nothing is downloaded
//! here (`scripts/chrome-fetch.sh` fetches the pinned Chrome for Testing build CI uses).

use std::ops::Deref;
use std::path::{Path, PathBuf};

use sim_api::browser::Browser;
pub use sim_api::browser::{Page, cdp};

/// - `--no-sandbox`: the sandbox needs user namespaces, which a container (and root) lacks and
///   recent Ubuntu denies to an unconfined browser. The pages are the tests' own and talk to a
///   server on loopback.
/// - `--autoplay-policy=no-user-gesture-required`, `--mute-audio`: the player starts by itself.
/// - `WebRtcHideLocalIpsWithMdns` off: the browser's host candidates are plain loopback
///   addresses, not `<uuid>.local` names the media server can't resolve.
/// - the three `--disable-*` timers and backgrounding flags: a window nobody looks at keeps
///   decoding and drawing at full rate.
const FLAGS: [&str; 8] = [
    "--no-sandbox",
    "--autoplay-policy=no-user-gesture-required",
    "--mute-audio",
    "--disable-features=WebRtcHideLocalIpsWithMdns",
    "--disable-background-timer-throttling",
    "--disable-renderer-backgrounding",
    "--disable-backgrounding-occluded-windows",
    "--window-size=1280,720",
];

/// The Chromium to run, or `None` where there is none.
///
/// # Panics
/// When `$CHROME_BIN` names no file: a mistake, not a reason to skip.
pub fn find() -> Option<PathBuf> {
    match sim_api::browser::find() {
        Ok(bin) => Some(bin),
        Err(why) => {
            assert!(std::env::var_os("CHROME_BIN").is_none(), "{why}");
            None
        }
    }
}

/// A running headless browser.
pub struct Chrome(Browser);

impl Chrome {
    /// Starts `bin` and connects to it.
    pub fn launch(bin: &Path) -> Result<Chrome, String> {
        Browser::launch(bin, &FLAGS).map(Chrome)
    }
}

impl Deref for Chrome {
    type Target = Browser;

    fn deref(&self) -> &Browser {
        &self.0
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        if std::thread::panicking() {
            eprintln!(
                "--- chromium console ---\n{}\n--- chromium stderr ({}) ---\n{}\n--- end chromium ---",
                self.console().join("\n"),
                self.profile().display(),
                self.stderr()
            );
        }
    }
}
