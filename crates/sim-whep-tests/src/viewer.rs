//! A WHEP viewer in a Chromium tab: [`Viewer`] installs `player.js`, starts a session and reads
//! what the page reports as typed snapshots. Every snapshot is kept, so a test can save the whole
//! `inbound-rtp` series it saw as an artifact.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::chrome::{Chrome, Page};
use crate::timeline::rate_bps;

const PLAYER: &str = include_str!("player.js");

/// How often [`Viewer::wait_until`] looks.
const POLL: Duration = Duration::from_millis(50);

/// One look at the page.
#[derive(Clone, Debug)]
pub struct Snapshot {
    pub raw: Value,
}

impl Snapshot {
    /// Epoch milliseconds, on the page's clock.
    pub fn at(&self) -> f64 {
        self.raw["at"].as_f64().unwrap_or(0.0)
    }

    /// When the page reached a stage (`whep_requested`, `whep_answered`, `whep_connected`,
    /// `first_decoded_frame`), in epoch milliseconds.
    pub fn mark(&self, name: &str) -> Option<f64> {
        self.raw["marks"][name].as_f64()
    }

    /// `new`, `connecting`, `connected`, `disconnected`, `failed`, `closed`.
    pub fn connection(&self) -> &str {
        self.raw["connection"].as_str().unwrap_or("unknown")
    }

    /// The video element's `totalVideoFrames`: frames the page has decoded and handed to the
    /// compositor.
    pub fn total_frames(&self) -> u64 {
        self.raw["video"]["totalVideoFrames"].as_u64().unwrap_or(0)
    }

    pub fn dropped_frames(&self) -> u64 {
        self.raw["video"]["droppedVideoFrames"].as_u64().unwrap_or(0)
    }

    pub fn corrupted_frames(&self) -> u64 {
        self.raw["video"]["corruptedVideoFrames"].as_u64().unwrap_or(0)
    }

    /// The decoded picture's size, `(0, 0)` before the first frame.
    pub fn video_size(&self) -> (u64, u64) {
        (self.raw["video"]["width"].as_u64().unwrap_or(0), self.raw["video"]["height"].as_u64().unwrap_or(0))
    }

    /// A number from the `inbound-rtp` report (`framesDecoded`, `keyFramesDecoded`,
    /// `bytesReceived`, `packetsLost`, `jitter`, `framesPerSecond`, `pliCount`, ...).
    pub fn inbound(&self, key: &str) -> Option<f64> {
        self.raw["inbound"][key].as_f64()
    }
}

/// An 8x8 sample of the picture.
#[derive(Clone, Debug)]
pub struct Sample {
    /// When it was taken, epoch milliseconds on the page's clock.
    pub at: f64,
    /// The mean colour of the frame, `[r, g, b]` in 0..=255.
    pub mean: [f64; 3],
    /// Each cell's mean, row-major.
    pub cells: Vec<[f64; 3]>,
}

/// A tab playing one WHEP stream.
pub struct Viewer {
    page: Page,
    url: String,
    history: Vec<Snapshot>,
}

impl Viewer {
    /// Opens a tab and starts a session on `url`. MediaMTX answers `404` until a publisher's path
    /// is ready: wait for it first.
    pub fn open(chrome: &Chrome, url: &str) -> Result<Viewer, String> {
        let page = chrome.new_page("about:blank").map_err(|e| e.to_string())?;
        page.eval(PLAYER).map_err(|e| format!("installing the player: {e}"))?;
        let mut viewer = Viewer { page, url: url.to_owned(), history: Vec::new() };
        viewer.reconnect()?;
        Ok(viewer)
    }

    /// Ends the session and starts a new one on the same URL: what a player does when it sees a
    /// freeze. The marks start over; the history of snapshots does not.
    pub fn reconnect(&mut self) -> Result<(), String> {
        let url = serde_json::to_string(&self.url).map_err(|e| e.to_string())?;
        self.page.eval(&format!("simeeWhep.start({url})")).map(drop).map_err(|e| format!("WHEP session on {}: {e}", self.url))
    }

    /// Ends the session (the WHEP DELETE), leaving the tab open.
    pub fn stop(&self) -> Result<(), String> {
        self.page.eval("simeeWhep.stop()").map(drop).map_err(|e| e.to_string())
    }

    /// Looks at the page now, and keeps what it saw.
    pub fn snapshot(&mut self) -> Result<Snapshot, String> {
        let raw = self.page.eval("simeeWhep.snapshot()").map_err(|e| format!("snapshot: {e}"))?;
        let snapshot = Snapshot { raw };
        self.history.push(snapshot.clone());
        Ok(snapshot)
    }

    /// The picture, sampled; `None` before the video has a frame.
    pub fn sample(&self) -> Result<Option<Sample>, String> {
        let raw = self.page.eval("simeeWhep.sample()").map_err(|e| format!("sample: {e}"))?;
        if raw.is_null() {
            return Ok(None);
        }
        let colour = |v: &Value| -> [f64; 3] { std::array::from_fn(|i| v[i].as_f64().unwrap_or(0.0)) };
        Ok(Some(Sample {
            at: raw["at"].as_f64().unwrap_or(0.0),
            mean: colour(&raw["mean"]),
            cells: raw["cells"].as_array().map(|c| c.iter().map(colour).collect()).unwrap_or_default(),
        }))
    }

    /// Snapshots every 50 ms until `done` holds of one, which is returned; an error describing
    /// `what` and the last snapshot after `timeout`.
    pub fn wait_until(&mut self, timeout: Duration, what: &str, mut done: impl FnMut(&Snapshot) -> bool) -> Result<Snapshot, String> {
        let end = Instant::now() + timeout;
        loop {
            let snapshot = self.snapshot()?;
            if done(&snapshot) {
                return Ok(snapshot);
            }
            if Instant::now() > end {
                return Err(format!("no {what} within {timeout:?}; the page showed {}", snapshot.raw));
            }
            std::thread::sleep(POLL);
        }
    }

    /// Waits for the first decoded frame; the snapshot that shows it.
    pub fn wait_first_frame(&mut self, timeout: Duration) -> Result<Snapshot, String> {
        self.wait_until(timeout, "first decoded frame", |s| s.mark("first_decoded_frame").is_some() && s.total_frames() > 0)
    }

    /// Snapshots until the frame counter has stood still for `at_least` since `since` (epoch ms);
    /// how long it had (milliseconds).
    pub fn wait_frozen(&mut self, since: f64, at_least: Duration, timeout: Duration) -> Result<f64, String> {
        let want = at_least.as_secs_f64() * 1e3;
        let end = Instant::now() + timeout;
        loop {
            let snapshot = self.snapshot()?;
            let frozen = self.frozen_for_ms(since);
            if frozen >= want {
                return Ok(frozen);
            }
            if Instant::now() > end {
                return Err(format!(
                    "not frozen for {at_least:?} within {timeout:?} (frozen {frozen:.0} ms); the page showed {}",
                    snapshot.raw
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    /// The time since the frame counter last rose, over the snapshots taken since `since`
    /// (epoch ms), as [`crate::timeline::frozen_for_ms`] counts it.
    pub fn frozen_for_ms(&self, since: f64) -> f64 {
        let samples: Vec<(f64, u64)> = self.history.iter().filter(|s| s.at() >= since).map(|s| (s.at(), s.total_frames())).collect();
        crate::timeline::frozen_for_ms(&samples)
    }

    /// Every snapshot's `inbound-rtp` report, with the bitrate between neighbours added: the
    /// artifact a test saves.
    pub fn inbound_series(&self) -> Value {
        let mut series = Vec::new();
        let mut previous: Option<(f64, f64)> = None;
        for s in &self.history {
            let bytes = s.inbound("bytesReceived");
            let bitrate = previous.zip(bytes).and_then(|(prev, bytes)| rate_bps(prev, (s.at(), bytes)));
            if let Some(bytes) = bytes {
                previous = Some((s.at(), bytes));
            }
            series.push(json!({
                "at_ms": s.at(),
                "connection": s.connection(),
                "video": s.raw["video"],
                "inbound_rtp": s.raw["inbound"],
                "bitrate_bps": bitrate,
            }));
        }
        Value::Array(series)
    }

    pub fn close(&self) {
        let _ = self.stop();
        let _ = self.page.close();
    }
}
