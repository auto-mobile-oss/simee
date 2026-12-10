//! `highlight` (#2525): shapes drawn over a device's frames on the host, on both platforms. The
//! method only keeps them, per device under `<state dir>/highlight/<device>.json` (private files)
//! with the moment they expire; the desktop, screenshots (opt-in), recordings and streams read
//! the file and draw them with `sim_core::highlight` over the frames they already have. The
//! device, its windows and its observe tree never change, and no device call happens.
//!
//! One path, simee's own host drawing: no stock tool draws over a device's frames, so
//! `backend: stock` answers `unsupported` and says what is missing.

use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sim_core::highlight::{self, MAX_SHAPES, Shape};
use sim_core::hostfs::OpenOptionsExt as _;
use sim_core::platform::Platform;

use crate::methods::Session;
use crate::observe::{code, coded};
use crate::params::{opt_bool, opt_u64, str_param};

pub const METHODS: &[&str] = &["highlight"];

pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// How long shapes stay when a call gives no `ttl_ms`.
pub const DEFAULT_TTL_MS: u64 = 5_000;
/// The longest `ttl_ms`: an hour.
pub const MAX_TTL_MS: u64 = 3_600_000;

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

    fn expires_in_ms(&self, now_ms: u64) -> u64 {
        self.expires_at_ms.saturating_sub(now_ms)
    }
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

    fn file(&self, device: &str) -> Result<PathBuf, String> {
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
                let v: Value = serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
                let shapes = serde_json::from_value(v["shapes"].clone()).map_err(|e| format!("{}: {e}", path.display()))?;
                let kept = Active { shapes, expires_at_ms: v["expires_at_ms"].as_u64().unwrap_or(0) };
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
        let json = serde_json::to_vec_pretty(&json!({"shapes": active.shapes, "expires_at_ms": active.expires_at_ms}))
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

/// Drops a deleted device's shapes.
pub(crate) fn forget(device: &str) {
    if let Ok(store) = store() {
        let _ = store.write(device, &Active::default());
    }
}

pub(crate) fn store() -> Result<Store, String> {
    crate::state_dir()
        .map(|d| Store::at(d.join("highlight")))
        .ok_or_else(|| "no state directory: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR".to_owned())
}

fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// What the platform's stock tool lacks (`backend: stock`'s answer).
fn no_stock_path(platform: Platform) -> String {
    let tool = match platform {
        Platform::Ios => "`simctl`",
        Platform::Android => "`adb`",
    };
    format!(
        "highlight has no stock path on {}: {tool} can't draw over a device's frames, and the stock tools show nothing of the host's \
         overlay; only simee's host drawing (the desktop, screenshots, recordings and streams) does",
        platform.as_str()
    )
}

pub(crate) fn call(s: &mut Session, p: &Value) -> Result<Value, String> {
    let (platform, device) = crate::methods::resolve(s, p)?;
    let store = store()?;
    run(&store, platform, &device, p, now_ms())
}

/// One call against a store at `now_ms`; the dispatcher's body, apart from resolving the device.
///
/// With `shapes` it replaces what the device shows (`append: true` adds to it), every shape
/// ending `ttl_ms` from now; `clear: true` (or no shapes) removes them; with neither it reads.
pub(crate) fn run(store: &Store, platform: Platform, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    // One path (#2525): `backend: stock` is answered `unsupported` before anything is read or
    // kept; `auto` and `native` run it and say so (`backend_used`).
    if sim_core::backend::Requested::parse(str_param(p, "backend"))? == sim_core::backend::Requested::Stock {
        return Err(coded(code::UNSUPPORTED, no_stock_path(platform)));
    }
    let mut ctx = ();
    crate::backend::run(
        "highlight",
        platform,
        p,
        &mut ctx,
        |_| None,
        (|_| Ok(()), |_, ()| act(store, device, p, now_ms)),
        (|_| Err(no_stock_path(platform)), |_, ()| Err(no_stock_path(platform))),
    )
}

/// A call's switches: whether it clears, whether it adds to what shows, and how long shapes stay.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    clear: bool,
    append: bool,
    ttl_ms: u64,
}

pub(crate) fn options(p: &Value) -> Result<Options, String> {
    Ok(Options { clear: opt_bool(p, "clear")?.unwrap_or(false), append: opt_bool(p, "append")?.unwrap_or(false), ttl_ms: ttl_ms(p)? })
}

/// Held across a call's read and write, so two appends to a device in this process don't lose one.
static CALLS: Mutex<()> = Mutex::new(());

fn act(store: &Store, device: &str, p: &Value, now_ms: u64) -> Result<Value, String> {
    let _turn = CALLS.lock().unwrap_or_else(|e| e.into_inner());
    let Options { clear, append, ttl_ms: ttl } = options(p)?;
    let new: Option<Vec<Shape>> = match p.get("shapes").filter(|v| !v.is_null()) {
        Some(v) => Some(serde_json::from_value(v.clone()).map_err(|e| format!("shapes: {e}"))?),
        None => None,
    };
    if clear && new.as_ref().is_some_and(|s| !s.is_empty()) {
        return Err("`clear` removes the device's shapes: leave out `shapes`".to_owned());
    }
    let before = store.read(device, now_ms)?;
    let after = match new {
        // Nothing to change: read what shows.
        None if !clear => before,
        // `clear`, or an empty list.
        None => Active::default(),
        Some(shapes) => {
            let mut all = if append { before.shapes } else { Vec::new() };
            all.extend(shapes);
            highlight::check(&all)?;
            if all.len() > MAX_SHAPES {
                return Err(format!("at most {MAX_SHAPES} shapes, not {}", all.len()));
            }
            Active { shapes: all, expires_at_ms: now_ms.saturating_add(ttl) }
        }
    };
    if p.get("shapes").is_some_and(|v| !v.is_null()) || clear {
        store.write(device, &after)?;
    }
    Ok(json!({
        "device": device,
        "count": after.shapes.len(),
        "shapes": after.shapes,
        "ttl_ms": ttl,
        "expires_in_ms": after.expires_in_ms(now_ms),
    }))
}

/// `ttl_ms`: 1 to an hour, [`DEFAULT_TTL_MS`] when absent.
fn ttl_ms(p: &Value) -> Result<u64, String> {
    if p.get("ttl_ms").is_none_or(Value::is_null) {
        return Ok(DEFAULT_TTL_MS);
    }
    match opt_u64(p, "ttl_ms") {
        Some(t) if (1..=MAX_TTL_MS).contains(&t) => Ok(t),
        _ => Err(format!("ttl_ms must be a whole number of milliseconds from 1 to {MAX_TTL_MS}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use sim_core::hostfs::PermissionsExt as _;

    fn temp(name: &str) -> crate::TestStore<Store> {
        crate::TestStore::new(&format!("highlight-api-{name}"), Store::at)
    }

    fn rect(x: i32) -> Value {
        json!({"type": "rect", "bounds": {"x": x, "y": 10, "width": 100, "height": 50}})
    }

    fn go(st: &Store, p: Value, now: u64) -> Result<Value, String> {
        run(st, Platform::Android, "A1", &p, now)
    }

    #[test]
    fn stores_shapes_reads_them_back_and_they_end_at_their_ttl() {
        let st = temp("ttl");
        let set = go(&st, json!({"shapes": [rect(1), {"type": "label", "bounds": {"x": 5, "y": 5, "width": 90, "height": 20}, "text": "hi"}], "ttl_ms": 2000}), 1_000)
            .expect("set");
        assert_eq!((set["count"].as_u64(), set["ttl_ms"].as_u64(), set["expires_in_ms"].as_u64()), (Some(2), Some(2000), Some(2000)));
        assert_eq!(set["backend_used"], "native", "{set}");
        let read = go(&st, json!({}), 2_500).expect("read");
        assert_eq!((read["count"].as_u64(), read["expires_in_ms"].as_u64()), (Some(2), Some(500)));
        assert_eq!(read["shapes"], set["shapes"]);
        assert_eq!(go(&st, json!({}), 3_000).expect("ended")["count"], 0, "at its ttl the shapes are gone");
    }

    #[test]
    fn a_new_list_replaces_append_adds_and_clear_removes() {
        let st = temp("modes");
        go(&st, json!({"shapes": [rect(1)]}), 0).expect("first");
        assert_eq!(go(&st, json!({"shapes": [rect(2)]}), 0).expect("replace")["shapes"][0]["bounds"]["x"], 2);
        assert_eq!(go(&st, json!({"shapes": [rect(3)], "append": true}), 0).expect("append")["count"], 2);
        assert_eq!(go(&st, json!({"clear": true}), 0).expect("clear")["count"], 0);
        assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 0);
        go(&st, json!({"shapes": [rect(1)]}), 0).expect("again");
        assert_eq!(go(&st, json!({"shapes": []}), 0).expect("empty")["count"], 0, "an empty list clears");
        assert!(!st.dir.join("A1.json").exists(), "nothing is kept for no shapes");
    }

    #[test]
    fn an_ended_highlights_file_goes_at_the_next_read_and_appends_dont_lose_shapes() {
        let st = temp("gc");
        go(&st, json!({"shapes": [rect(1)], "ttl_ms": 10}), 0).expect("set");
        assert!(st.dir.join("A1.json").exists());
        assert_eq!(go(&st, json!({}), 10).expect("read")["count"], 0);
        assert!(!st.dir.join("A1.json").exists(), "removed by the read");
        let st = std::sync::Arc::new(st);
        let threads: Vec<_> = (0..8)
            .map(|i| {
                let st = st.clone();
                std::thread::spawn(move || go(&st, json!({"shapes": [rect(i)], "append": true}), 0).expect("append"))
            })
            .collect();
        threads.into_iter().for_each(|t| drop(t.join()));
        assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 8);
    }

    #[test]
    fn a_bad_request_is_refused_and_changes_nothing() {
        let st = temp("bad");
        go(&st, json!({"shapes": [rect(1)]}), 0).expect("set");
        for bad in [
            json!({"shapes": [{"type": "star", "bounds": {"x": 0, "y": 0, "width": 1, "height": 1}}]}),
            json!({"shapes": [{"type": "rect", "bounds": {"x": 0, "y": 0, "width": 0, "height": 1}}]}),
            json!({"shapes": [rect(1)], "ttl_ms": 0}),
            json!({"shapes": [rect(1)], "ttl_ms": MAX_TTL_MS + 1}),
            json!({"shapes": [rect(1)], "clear": true}),
            json!({"shapes": vec![rect(1); MAX_SHAPES + 1]}),
            json!({"shapes": [rect(1)], "append": "yes"}),
        ] {
            go(&st, bad.clone(), 0).expect_err(&bad.to_string());
        }
        let full = go(&st, json!({"shapes": vec![rect(1); MAX_SHAPES], "append": true}), 0).expect_err("33 with the one kept");
        assert!(full.contains("at most"), "{full}");
        assert_eq!(go(&st, json!({}), 0).expect("read")["count"], 1, "the first request is still there");
        assert!(
            go(&st, json!({"shapes": [{"type": "rect", "bounds": {"x": 0, "y": 0, "width": 0, "height": 1}}]}), 0)
                .expect_err("size")
                .contains("shapes[0]")
        );
    }

    /// No stock tool draws over frames: `stock` is `unsupported` on both platforms, naming what is
    /// missing, and nothing is read or kept; `native` and `auto` agree.
    #[test]
    fn backend_stock_answers_unsupported_and_keeps_nothing() {
        let st = temp("stock");
        for platform in Platform::ALL {
            let e = run(&st, platform, "A1", &json!({"shapes": [rect(1)], "backend": "stock"}), 0).expect_err("stock");
            assert!(e.starts_with("unsupported: highlight has no stock path"), "{e}");
            assert!(e.contains(if platform == Platform::Ios { "simctl" } else { "adb" }), "{e}");
            let native = run(&st, platform, "A1", &json!({"shapes": [rect(1)], "backend": "native"}), 0).expect("native");
            let auto = run(&st, platform, "A1", &json!({"shapes": [rect(1)]}), 0).expect("auto");
            assert_eq!((native["backend_used"].as_str(), auto["backend_used"].as_str()), (Some("native"), Some("native")));
            assert_eq!(native["shapes"], auto["shapes"]);
            run(&st, platform, "A1", &json!({"clear": true}), 0).expect("clear");
            let _ = run(&st, platform, "A1", &json!({"shapes": [rect(9)], "backend": "stock"}), 0);
            assert_eq!(run(&st, platform, "A1", &json!({}), 0).expect("read")["count"], 0, "a refused call keeps nothing");
        }
    }

    #[test]
    fn the_store_is_private_per_device_and_a_device_id_is_checked() {
        let dir = sim_core::scratch::Scratch::new("simee-highlight-store");
        let st = Store::at(&dir);
        assert_eq!(st.read("A1", 0).expect("none"), Active::default());
        let shapes: Vec<Shape> = serde_json::from_value(json!([rect(1)])).expect("shapes");
        st.write("A1", &Active { shapes: shapes.clone(), expires_at_ms: 100 }).expect("write");
        assert_eq!(st.read("A1", 99).expect("live").shapes, shapes);
        assert_eq!(st.read("A2", 99).expect("other device").shapes, []);
        #[cfg(unix)]
        assert_eq!(std::fs::metadata(dir.join("A1.json")).expect("meta").permissions().mode() & 0o777, 0o600);
        assert_eq!(st.read("A1", 100).expect("expired"), Active::default());
        assert!(st.read("../x", 0).is_err() && st.write("a b", &Active::default()).is_err());
    }
}
