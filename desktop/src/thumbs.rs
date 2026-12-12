//! The grid's thumbnails (#1351): each tile shows its device's last frame at low resolution.
//!
//! One capture worker serves every tile. The window tells it which devices are in view (the grid's
//! visible rows and one either side, [`sim_core::thumbnail::visible_rows`]) and whether each is
//! running; it asks the API's `thumbnail` for one device at a time, by the plan
//! [`sim_core::thumbnail::plan`] makes: a device that is off is read from disk once, a running one
//! is captured about once a second (slower with many in view, four captures a second in all). A
//! capture never boots or wakes a device (`thumbnail` refreshes only a running device, and the call
//! is passive, so a parked one stays parked). Nothing streams per tile.
//!
//! The worker decodes each thumbnail (at most 240 pixels on its long side) and hands its rows over;
//! the window moves them into the tile's [`Pixels`] with no copy, so the UI thread allocates
//! nothing per frame. The tiles live in a [`sim_core::thumbnail::Cache`] bounded by bytes: those
//! least recently in view go first, and are read from disk again when they come back.
//!
//! The kept frames are the API's files (`<avd>/simee/thumbnail.png`, iOS in simee's state
//! directory), so a device shut down shows what it last looked like, here and to any client.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rune::Pixels;
use serde_json::{Value, json};
use sim_api::Session;
use sim_core::device::DeviceState;
use sim_core::platform::Platform;
use sim_core::thumbnail::{self as thumb, Candidate, Plan};

use crate::State;
use crate::layouts::Layout;

/// The API, as the worker calls it (a stand-in in tests).
pub type Call = fn(&mut Session, &str, &Value) -> Result<Value, String>;

/// One tile's thumbnail.
pub struct Tile {
    pub pixels: Pixels,
    /// When it was captured, unix ms.
    pub captured_ms: u64,
}

/// A device in view, as the worker is told it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seen {
    pub candidate: Candidate,
    pub platform: Platform,
}

/// What the worker got for a device: its thumbnail's size, rows and capture time, or nothing.
#[derive(Debug, PartialEq)]
pub struct Found {
    pub id: String,
    pub kept: Option<(u32, u32, Vec<u8>, u64)>,
}

/// Where the grid is: scrolled `offset` points down a `viewport` points tall, `per_row` tiles
/// to a row. The view's scroll handler and layout write it; [`poll`] reads it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Geometry {
    pub offset: f32,
    pub viewport: f32,
    pub per_row: usize,
}

/// The window's thumbnails and its capture worker.
pub struct Thumbs {
    call: Call,
    waker: Option<rune::Waker>,
    pub cache: thumb::Cache<Tile>,
    worker: Option<(mpsc::Sender<Vec<Seen>>, mpsc::Receiver<Found>)>,
    /// The view last told to the worker, and what it was worked out from.
    told: Vec<Seen>,
    told_key: Option<u64>,
    told_at: Option<Instant>,
    pub geometry: Arc<Mutex<Geometry>>,
}

impl Default for Thumbs {
    fn default() -> Self {
        Self::with_call(sim_api::call_method)
    }
}

impl Thumbs {
    pub fn with_call(call: Call) -> Self {
        Thumbs {
            call,
            waker: None,
            cache: thumb::Cache::default(),
            worker: None,
            told: Vec::new(),
            told_key: None,
            told_at: None,
            geometry: Arc::default(),
        }
    }

    /// A live window: the worker may start (on the first device in view). Without it (headless
    /// scenes, tests) nothing is captured.
    pub fn connect(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    /// The thumbnail of `id`, if the window holds one.
    pub fn tile(&self, id: &str) -> Option<&Tile> {
        self.cache.get(id)
    }

    /// Puts a thumbnail in a tile: the tile's own [`Pixels`] take the rows (no copy).
    pub fn put(&mut self, id: &str, width: u32, height: u32, rgba: Vec<u8>, captured_ms: u64) {
        let bytes = rgba.len();
        let tile = match self.cache.remove(id) {
            Some(tile) => {
                // The rows it held go back to the allocator here, at most a few times a second.
                drop(tile.pixels.replace(width, height, rgba));
                Tile { captured_ms, ..tile }
            }
            None => {
                let pixels = Pixels::new();
                pixels.set(width, height, rgba);
                Tile { pixels, captured_ms }
            }
        };
        self.cache.put(id, tile, bytes);
    }

    /// Tells the worker what is in view, starting it first if it has to.
    fn tell(&mut self, view: Vec<Seen>) {
        if view == self.told {
            return;
        }
        if self.worker.is_none() && !view.is_empty() {
            self.worker = self.waker.clone().and_then(|w| start(self.call, w));
        }
        if let Some((tx, _)) = &self.worker
            && tx.send(view.clone()).is_err()
        {
            self.worker = None;
        }
        self.told = view;
    }

    /// Thumbnails the worker has found since the last call, into their tiles. Returns whether
    /// any landed.
    fn take(&mut self) -> bool {
        let mut landed = Vec::new();
        if let Some((_, rx)) = &self.worker {
            while let Ok(f) = rx.try_recv() {
                landed.push(f);
            }
        }
        let changed = landed.iter().any(|f| f.kept.is_some());
        for f in landed {
            if let Some((w, h, rgba, at)) = f.kept {
                self.put(&f.id, w, h, rgba, at);
            }
        }
        changed
    }
}

/// Starts the capture worker; `None` when no thread starts (the tiles then say "no frame yet").
fn start(call: Call, waker: rune::Waker) -> Option<(mpsc::Sender<Vec<Seen>>, mpsc::Receiver<Found>)> {
    let (view_tx, view_rx) = mpsc::channel();
    let (found_tx, found_rx) = mpsc::channel();
    std::thread::Builder::new().name("simee-thumbnails".into()).spawn(move || work(call, &view_rx, &found_tx, &waker)).ok()?;
    Some((view_tx, found_rx))
}

/// The worker's state between views: the view, when each device in it was looked at, and the
/// devices just shut down whose last frame is to be read again.
#[derive(Default)]
struct Worker {
    view: Vec<Seen>,
    attempted: HashMap<String, u64>,
    reload: Vec<String>,
}

impl Worker {
    /// A new view: a device that left it is forgotten (read again when it comes back), and one
    /// that stopped running has its last frame read again (`shutdown` kept a newer one).
    fn see(&mut self, view: Vec<Seen>) {
        for old in &self.view {
            match view.iter().find(|s| s.candidate.id == old.candidate.id) {
                None => {
                    self.attempted.remove(&old.candidate.id);
                }
                Some(new) if old.candidate.live && !new.candidate.live => self.reload.push(new.candidate.id.clone()),
                Some(_) => {}
            }
        }
        self.reload.retain(|id| view.iter().any(|s| &s.candidate.id == id));
        self.view = view;
    }

    /// What to do now, at `now_ms` on the worker's clock.
    fn next(&mut self, now_ms: u64) -> Plan {
        if let Some(id) = self.reload.pop() {
            return Plan::Load(id);
        }
        let candidates: Vec<Candidate> = self.view.iter().map(|s| s.candidate.clone()).collect();
        thumb::plan(&candidates, |id| self.attempted.get(id).copied(), now_ms)
    }
}

fn work(call: Call, views: &mpsc::Receiver<Vec<Seen>>, found: &mpsc::Sender<Found>, waker: &rune::Waker) {
    let started = Instant::now();
    let now = || started.elapsed().as_millis() as u64;
    let mut w = Worker::default();
    let mut session = Session::default();
    loop {
        // The newest view wins.
        loop {
            match views.try_recv() {
                Ok(v) => w.see(v),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return,
            }
        }
        let next = match w.next(now()) {
            Plan::Load(id) => Some((id, false)),
            Plan::Refresh(id) => Some((id, true)),
            Plan::Wait(ms) => {
                match views.recv_timeout(Duration::from_millis(ms)) {
                    Ok(v) => w.see(v),
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => return,
                }
                None
            }
            Plan::Idle => {
                match views.recv() {
                    Ok(v) => w.see(v),
                    Err(_) => return,
                }
                None
            }
        };
        let Some((id, refresh)) = next else { continue };
        w.attempted.insert(id.clone(), now());
        let platform = w.view.iter().find(|s| s.candidate.id == id).map(|s| s.platform);
        let kept = fetch(call, &mut session, &id, platform, refresh);
        if found.send(Found { id, kept }).is_err() {
            return;
        }
        waker();
    }
}

/// `thumbnail` for one device: its kept frame decoded, captured first with `refresh`. Passive, so
/// a parked device is never woken; nothing on any failure (the tile keeps what it had).
fn fetch(call: Call, session: &mut Session, id: &str, platform: Option<Platform>, refresh: bool) -> Option<(u32, u32, Vec<u8>, u64)> {
    let mut p = json!({"device": id, "refresh": refresh});
    p[sim_api::PASSIVE] = json!(true);
    if let Some(platform) = platform {
        p["platform"] = json!(platform);
    }
    let r = call(session, "thumbnail", &p).ok()?;
    let at = r["captured_ms"].as_u64()?;
    let png = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, r["png"].as_str()?).ok()?;
    let frame = sim_core::frame::decode_png(&png).ok()?;
    Some((frame.width, frame.height, frame.rgba, at))
}

/// Unix ms now, for age labels.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}

/// What the grid's tile says about its frame: "3 h ago", "no frame yet".
pub fn age(s: &State, id: &str) -> String {
    thumb::age_label(s.thumbs.tile(id).map(|t| t.captured_ms), now_ms())
}

/// The devices in the grid's visible rows (and one row either side), in view order.
pub fn in_view(s: &State, g: Geometry) -> Vec<Seen> {
    let order = crate::list::order(s);
    let per_row = g.per_row.max(1);
    let rows = thumb::visible_rows(g.offset, g.viewport, crate::layouts::ROW_H, order.len().div_ceil(per_row), 1);
    order[(rows.start * per_row).min(order.len())..(rows.end * per_row).min(order.len())]
        .iter()
        .map(|&i| {
            let d = &s.devices[i];
            Seen {
                candidate: Candidate { id: d.udid.clone(), live: d.state == DeviceState::Booted, have: s.thumbs.tile(&d.udid).is_some() },
                platform: d.platform,
            }
        })
        .collect()
}

/// What the view was worked out from, hashed: the geometry, the devices and their states, what
/// the window holds and the list's search. Hashing allocates nothing, so a poll that changes none
/// of it costs no allocation.
fn view_key(s: &State, g: Geometry) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (g.offset.to_bits(), g.viewport.to_bits(), g.per_row, s.layout == Layout::Grid, s.thumbs.cache.len()).hash(&mut h);
    for d in &s.devices {
        (&d.udid, d.state).hash(&mut h);
    }
    s.list.search.text.hash(&mut h);
    h.finish()
}

/// Every poll: tells the worker what the grid shows (nothing outside the grid layout, so it
/// rests), and puts the thumbnails it found in their tiles. Returns whether the window should
/// redraw. The view is worked out again only when what it depends on changed, or a second on (the
/// list's own settings, which the key doesn't follow).
pub fn poll(s: &mut State) -> bool {
    let g = *s.thumbs.geometry.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let key = view_key(s, g);
    let stale = s.thumbs.told_at.is_none_or(|at| at.elapsed() >= Duration::from_secs(1));
    if s.thumbs.told_key != Some(key) || stale {
        let view = if s.layout == Layout::Grid && g.per_row > 0 { in_view(s, g) } else { Vec::new() };
        for seen in &view {
            s.thumbs.cache.touch(&seen.candidate.id);
        }
        s.thumbs.tell(view);
        s.thumbs.told_key = Some(key);
        s.thumbs.told_at = Some(Instant::now());
    }
    s.thumbs.take()
}

/// A stand-in thumbnail for headless scenes: a screen-shaped gradient in a hue of its own, with a
/// band where a status bar would be.
pub fn fake_frame(seed: usize, width: u32, height: u32) -> Vec<u8> {
    let hue = (seed * 47 % 360) as f32;
    let (r, g, b) = hsv(hue, 0.55, 0.85);
    let mut rgba = Vec::with_capacity(width as usize * height as usize * 4);
    for y in 0..height {
        let k = 0.55 + 0.45 * (1.0 - y as f32 / height.max(1) as f32);
        for x in 0..width {
            let band = y < height / 14 || (y > height * 3 / 5 && y < height * 3 / 5 + height / 10 && x > width / 8 && x < width * 7 / 8);
            let v = |c: f32| if band { 245 } else { (c * k * 255.0) as u8 };
            rgba.extend_from_slice(&[v(r), v(g), v(b), 255]);
        }
    }
    rgba
}

fn hsv(h: f32, s: f32, v: f32) -> (f32, f32, f32) {
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + v - c, g + v - c, b + v - c)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(id: &str, live: bool) -> Seen {
        Seen { candidate: Candidate { id: id.into(), live, have: false }, platform: Platform::Android }
    }

    #[test]
    fn a_device_that_shuts_down_is_read_again() {
        let mut w = Worker::default();
        w.see(vec![seen("a", true), seen("b", false)]);
        assert_eq!(w.next(0), Plan::Load("b".into()));
        w.attempted.insert("b".into(), 0);
        assert_eq!(w.next(0), Plan::Refresh("a".into()));
        w.attempted.insert("a".into(), 0);
        // "a" shuts down: its last frame is read again, once.
        w.see(vec![seen("a", false), seen("b", false)]);
        assert_eq!(w.next(10), Plan::Load("a".into()));
        assert_eq!(w.next(10), Plan::Idle);
        // "b" leaves the view and comes back: read again.
        w.see(vec![seen("a", false)]);
        w.see(vec![seen("a", false), seen("b", false)]);
        assert_eq!(w.next(20), Plan::Load("b".into()));
    }

    /// A stand-in `thumbnail`: a 2x1 PNG for `on` (captured when refreshed, at 1000 otherwise),
    /// nothing kept for anything else; every call is recorded.
    fn fake(_: &mut Session, method: &str, p: &Value) -> Result<Value, String> {
        assert_eq!(method, "thumbnail");
        CALLS.lock().expect("calls").push(p.clone());
        if p["device"] != "on" {
            return Ok(json!({"captured_ms": null, "label": "no frame yet"}));
        }
        let png = sim_core::frame::encode_rgba(2, 1, &[1, 2, 3, 255, 4, 5, 6, 255]).expect("png");
        let at = if p["refresh"] == true { 2000 } else { 1000 };
        Ok(json!({"captured_ms": at, "png": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png)}))
    }

    static CALLS: Mutex<Vec<Value>> = Mutex::new(Vec::new());

    #[test]
    fn the_worker_fills_tiles_without_waking_anything() {
        let mut t = Thumbs::with_call(fake);
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        t.connect(Arc::new(move || {
            let _ = tx.lock().expect("tx").send(());
        }));
        t.tell(vec![seen("off", false), seen("on", true)]);
        // The load of "off" (nothing kept), then the capture of "on".
        let deadline = Instant::now() + Duration::from_secs(10);
        while t.tile("on").is_none() {
            let _ = rx.recv_timeout(Duration::from_millis(100));
            t.take();
            assert!(Instant::now() < deadline, "no thumbnail came");
        }
        let tile = t.tile("on").expect("tile");
        assert_eq!((tile.pixels.size(), tile.pixels.rgba(), tile.captured_ms), ((2, 1), vec![1, 2, 3, 255, 4, 5, 6, 255], 2000));
        assert!(t.tile("off").is_none(), "nothing kept: no frame yet");
        let calls = CALLS.lock().expect("calls").clone();
        assert!(calls.iter().all(|c| c[sim_api::PASSIVE] == true), "every call passive: {calls:?}");
        let off: Vec<&Value> = calls.iter().filter(|c| c["device"] == "off").collect();
        assert!(off.iter().all(|c| c["refresh"] == false), "a device that is off is never captured: {off:?}");
        assert_eq!(calls.iter().find(|c| c["device"] == "on").map(|c| &c["platform"]), Some(&json!("android")));
        // Out of the grid: the worker rests.
        t.tell(Vec::new());
    }

    #[test]
    fn a_tile_takes_new_rows_in_place() {
        let mut t = Thumbs::with_call(fake);
        t.put("a", 2, 1, vec![0; 8], 5);
        let pixels = t.tile("a").expect("tile").pixels.clone();
        t.put("a", 1, 1, vec![9, 9, 9, 255], 6);
        assert_eq!((pixels.size(), pixels.rgba()), ((1, 1), vec![9, 9, 9, 255]), "the same Pixels, new rows");
        assert_eq!((t.tile("a").map(|t| t.captured_ms), t.cache.used()), (Some(6), 4));
    }

    #[test]
    fn fake_frames_are_whole_and_differ() {
        let a = fake_frame(1, 20, 40);
        assert_eq!(a.len(), 20 * 40 * 4);
        assert_ne!(a, fake_frame(2, 20, 40));
    }
}
