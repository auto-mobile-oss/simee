//! Where a device's highlight shapes are kept (#2525) and how a frame path reads them cheaply.
//! The `highlight` method writes `<state dir>/highlight/<device>.json` (a private file with the
//! shapes and the moment they end); the desktop, screenshots, recordings and streams read it with
//! a [`Watcher`] and draw the shapes with [`crate::highlight::draw`].

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use crate::highlight::{self, Canvas, Shape};
use crate::hostfs::OpenOptionsExt as _;

/// The shapes a device shows and when they end, in milliseconds since the Unix epoch (a clock
/// every process that reads the file shares).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Active {
    pub shapes: Vec<Shape>,
    pub expires_at_ms: u64,
}

impl Active {
    /// The shapes still showing at `now_ms`: none once they have expired.
    pub fn live(self, now_ms: u64) -> Active {
        if self.expires_at_ms > now_ms { self } else { Active::default() }
    }

    pub fn expires_in_ms(&self, now_ms: u64) -> u64 {
        self.expires_at_ms.saturating_sub(now_ms)
    }
}

/// The wall clock in milliseconds since the Unix epoch, as the file's expiry is kept.
pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Where a device's shapes are kept: `<dir>/<device>.json`, one private file each, read by the
/// desktop and the capture paths and written by the API.
#[derive(Clone, Debug)]
pub struct Store {
    dir: PathBuf,
}

impl Store {
    pub fn at(dir: impl Into<PathBuf>) -> Store {
        Store { dir: dir.into() }
    }

    /// The store under simee's state directory, when there is one.
    pub fn in_state_dir() -> Option<Store> {
        crate::state_dir::state_dir().map(|d| Store::at(d.join("highlight")))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The file a device's shapes are in.
    pub fn file(&self, device: &str) -> Result<PathBuf, String> {
        let ok = !device.is_empty()
            && device.len() <= 128
            && !device.starts_with('.')
            && device.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        if !ok {
            return Err(format!("`{device}` is not a device id: name an AVD or a simulator's UDID"));
        }
        Ok(self.dir.join(format!("{device}.json")))
    }

    /// The shapes still showing at `now_ms` (none when there is no file or they ended).
    pub fn read(&self, device: &str, now_ms: u64) -> Result<Active, String> {
        let path = self.file(device)?;
        match std::fs::read(&path) {
            Ok(bytes) => {
                let kept = parse(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                let live = kept.clone().live(now_ms);
                // An ended highlight's file goes at the first read that finds it ended.
                if live.shapes.is_empty() && !kept.shapes.is_empty() {
                    let _ = std::fs::remove_file(&path);
                }
                Ok(live)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Active::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes a private file by renaming a temporary one over it; no shapes removes it.
    pub fn write(&self, device: &str, active: &Active) -> Result<(), String> {
        self.write_with_ttl(device, active, None)
    }

    /// The `ttl_ms` the shapes were set with, kept in the file so a read says it; `None` when the
    /// device shows nothing or its file predates it.
    pub fn ttl_ms(&self, device: &str) -> Option<u64> {
        let v: Value = serde_json::from_slice(&std::fs::read(self.file(device).ok()?).ok()?).ok()?;
        v["ttl_ms"].as_u64()
    }

    /// [`Store::write`], also keeping the `ttl_ms` the shapes were set with.
    pub fn write_with_ttl(&self, device: &str, active: &Active, ttl_ms: Option<u64>) -> Result<(), String> {
        let path = self.file(device)?;
        if active.shapes.is_empty() {
            return match std::fs::remove_file(&path) {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(format!("{}: {e}", path.display())),
                _ => Ok(()),
            };
        }
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        static WRITES: AtomicU64 = AtomicU64::new(0);
        let tmp = self.dir.join(format!(".{device}.{}.{}.tmp", std::process::id(), WRITES.fetch_add(1, Ordering::Relaxed)));
        let json = serde_json::to_vec_pretty(&json!({"shapes": active.shapes, "expires_at_ms": active.expires_at_ms, "ttl_ms": ttl_ms}))
            .map_err(|e| e.to_string())?;
        let mut f = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| format!("{}: {e}", tmp.display()))?;
        f.write_all(&json).map_err(|e| format!("{}: {e}", tmp.display()))?;
        drop(f);
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }
}

fn parse(bytes: &[u8]) -> Result<Active, String> {
    let v: Value = serde_json::from_slice(bytes).map_err(|e| e.to_string())?;
    let shapes = serde_json::from_value(v["shapes"].clone()).map_err(|e| e.to_string())?;
    Ok(Active { shapes, expires_at_ms: v["expires_at_ms"].as_u64().unwrap_or(0) })
}

/// How long a [`Watcher`] trusts its last look at the file: a call per frame costs no syscall
/// inside it, and a new highlight shows within it.
pub const RECHECK_MS: u64 = 50;

/// A device's shapes, read per frame: the file is looked at (one `stat`) at most every
/// [`RECHECK_MS`] and parsed only when its modification time or size changed; shapes past their
/// end are not returned. It never deletes the file (the API's read does).
#[derive(Debug)]
pub struct Watcher {
    store: Store,
    device: String,
    stamp: Option<(SystemTime, u64)>,
    checked_at_ms: Option<u64>,
    active: Active,
    /// How many times the file was parsed (the tests' proof that an unchanged file isn't).
    parses: u64,
}

impl Watcher {
    pub fn new(store: Store, device: &str) -> Watcher {
        Watcher { store, device: device.to_owned(), stamp: None, checked_at_ms: None, active: Active::default(), parses: 0 }
    }

    /// A watcher on `device` in simee's state directory; `None` when there is none.
    pub fn for_device(device: &str) -> Option<Watcher> {
        Store::in_state_dir().map(|s| Watcher::new(s, device))
    }

    pub fn parses(&self) -> u64 {
        self.parses
    }

    /// The shapes showing at `now_ms`: none when there is no file, it is unreadable, or they ended.
    pub fn shapes(&mut self, now_ms: u64) -> &[Shape] {
        self.refresh(now_ms);
        if self.active.expires_at_ms > now_ms { &self.active.shapes } else { &[] }
    }

    /// Milliseconds until the shapes [`Watcher::shapes`] last returned end; `None` when none show
    /// (call it after `shapes`, which reads the file).
    pub fn expires_in_ms(&self, now_ms: u64) -> Option<u64> {
        (self.active.expires_at_ms > now_ms).then(|| self.active.expires_in_ms(now_ms))
    }

    fn refresh(&mut self, now_ms: u64) {
        if self.checked_at_ms.is_some_and(|t| now_ms >= t && now_ms - t < RECHECK_MS) {
            return;
        }
        self.checked_at_ms = Some(now_ms);
        let Ok(path) = self.store.file(&self.device) else { return };
        let Ok(meta) = std::fs::metadata(&path) else {
            self.stamp = None;
            self.active = Active::default();
            return;
        };
        let stamp = (meta.modified().unwrap_or(UNIX_EPOCH), meta.len());
        if self.stamp == Some(stamp) {
            return;
        }
        self.stamp = Some(stamp);
        self.parses += 1;
        self.active = std::fs::read(&path).ok().and_then(|b| parse(&b).ok()).unwrap_or_default();
    }

    /// Draws what shows at `now_ms` over `canvas`, which shows a screen of `device` pixels when
    /// that is known (a downscaled frame); whether anything was drawn.
    pub fn draw(&mut self, canvas: &mut Canvas, now_ms: u64, device: Option<(u32, u32)>) -> bool {
        let shapes = self.shapes(now_ms);
        if shapes.is_empty() {
            return false;
        }
        match device {
            Some(device) => highlight::draw_on_device(canvas, shapes, 1.0, device),
            None => highlight::draw(canvas, shapes, 1.0),
        }
        .is_ok()
    }
}

#[cfg(test)]
mod tests;
