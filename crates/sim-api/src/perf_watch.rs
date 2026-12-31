//! `perf_watch` (#2469): a device's recorded samples as a feed, a long poll by cursor over the
//! performance store (`sim_core::perf::feed`), beside `failures_watch` and `logs_watch`. A device
//! being watched is sampled (`crate::sample_device`), so the feed moves without
//! `SIMEE_PERF_SAMPLE`; the sampling ends [`KEEP`] after the last call for the device.

use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sim_core::perf::feed::Cursor;
use sim_core::perf::store::{Store, Window};
use sim_core::perf::{METRICS, valid_metric};

use crate::device_sampler::{DeviceSampler, sample_device_in};
use crate::params::{err, need_str, opt_whole, str_param, strings};

/// The longest one call waits, as for the other feeds.
const MAX_WAIT: Duration = crate::ios_logs::WATCH_MAX_WAIT;
/// How often a waiting call reads the store again.
const POLL: Duration = Duration::from_millis(500);
/// The most times one answer holds samples of; a full answer says `more`.
const MAX_SAMPLES: usize = 2000;
/// How long a device stays sampled after its last call: past the longest wait, so a caller that
/// reads an answer and calls again finds it still running.
const KEEP: Duration = Duration::from_secs(90);

/// What an app's series are recorded for.
const APP_METRICS: &[&str] = &[sim_core::app_usage::CPU, sim_core::app_usage::MEM, sim_core::app_usage::ENERGY];

struct Ask<'a> {
    device: &'a str,
    app: Option<&'a str>,
    metrics: Vec<String>,
    cursor: Option<Cursor>,
    wait: Duration,
}

impl Ask<'_> {
    fn parse(p: &Value) -> Result<Ask<'_>, String> {
        let app = str_param(p, "app");
        let mut metrics = strings(p, "metrics");
        if let Some(bad) = metrics.iter().find(|m| !valid_metric(m)) {
            return Err(format!("`{bad}` isn't a metric name"));
        }
        if metrics.is_empty() {
            metrics = match app {
                Some(_) => APP_METRICS.iter().map(|m| (*m).to_owned()).collect(),
                None => METRICS.iter().map(|(m, _)| (*m).to_owned()).collect(),
            };
        }
        Ok(Ask {
            device: need_str(p, "device")?,
            app,
            metrics,
            cursor: str_param(p, "cursor").map(Cursor::parse).transpose()?,
            wait: Duration::from_millis(opt_whole(p, "wait_ms")?.unwrap_or(0)).min(MAX_WAIT),
        })
    }
}

/// The iOS device set a call works in (`None`: the default one), or why it can't be used.
type CallSet = Result<Option<String>, String>;

/// `perf_watch` on the host's store.
pub(crate) fn call(store: &Store, p: &Value) -> Result<Value, String> {
    call_sampling(store, p, &keep_sampling)
}

/// [`call`], with `sample` to keep the device sampled in the iOS device set the call works in.
fn call_sampling(store: &Store, p: &Value, sample: &dyn Fn(&str, CallSet)) -> Result<Value, String> {
    let ask = Ask::parse(p)?;
    sample(ask.device, crate::params::device_set(p));
    watch(store, &ask, POLL)
}

fn watch(store: &Store, ask: &Ask, poll: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + ask.wait;
    let Some(from) = &ask.cursor else {
        // Where the feed stands: `perf_series` has the past.
        return Ok(json!({"device": ask.device, "cursor": Cursor::start(store.now()).encode(), "samples": []}));
    };
    loop {
        let now = store.now();
        let oldest = now - i64::from(store.retention().raw_h) * 3_600_000;
        let mut missed = false;
        let mut series = Vec::new();
        for m in &ask.metrics {
            let stored = ask.app.map_or_else(|| m.clone(), |a| sim_core::app_usage::metric(a, m));
            let after = from.after(m);
            missed |= after < oldest;
            // Raw samples only: a step of 1 ms, within what the raw tier keeps.
            let window = Window { from: (after + 1).max(oldest), to: now, step_ms: 1 };
            let points = store.query(ask.device, &stored, window, now, &[]).map_err(err)?.points;
            series.push((m.clone(), points.iter().map(|a| (a.t, a.mean)).collect()));
        }
        let page = from.page(&series, MAX_SAMPLES, now);
        let at = Instant::now();
        if !page.samples.is_empty() || at >= deadline || crate::progress::call_canceled() {
            let mut out = json!({"device": ask.device, "cursor": page.cursor.encode(), "samples": page.samples});
            if page.more {
                out["more"] = json!(true);
            }
            if missed {
                out["missed_possible"] = json!(true);
            }
            return Ok(out);
        }
        std::thread::sleep(poll.min(deadline - at));
    }
}

/// The devices sampled for a watcher, and when each was last asked for.
static SAMPLED: Mutex<Option<HashMap<String, (DeviceSampler, Instant)>>> = Mutex::new(None);

fn sampled() -> MutexGuard<'static, Option<HashMap<String, (DeviceSampler, Instant)>>> {
    SAMPLED.lock().unwrap_or_else(|e| e.into_inner())
}

/// Samples `device`, in the iOS device set `set`, until [`KEEP`] after the last call for it.
fn keep_sampling(device: &str, set: CallSet) {
    let mut held = sampled();
    let held = held.get_or_insert_default();
    if let Some((_, used)) = held.get_mut(device) {
        *used = Instant::now();
        return;
    }
    let id = device.to_owned();
    let spawned = std::thread::Builder::new().name("simee-perf-watch".into()).spawn(move || {
        loop {
            std::thread::sleep(KEEP / 10);
            let mut held = sampled();
            let Some(held) = held.as_mut() else { return };
            if held.get(&id).is_none_or(|(_, used)| used.elapsed() >= KEEP) {
                held.remove(&id);
                return;
            }
        }
    });
    // Without the thread nothing would end the sampling, so none starts.
    if spawned.is_ok() {
        held.insert(device.to_owned(), (sample_device_in(device, set), Instant::now()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use super::*;

    const T0: i64 = 1_700_000_000_000;
    const TICK: Duration = Duration::from_millis(2);

    /// A store whose clock the test sets.
    fn store(tag: &str) -> (crate::TestStore<Store>, Arc<AtomicI64>) {
        let clock = Arc::new(AtomicI64::new(T0));
        let read = clock.clone();
        (crate::TestStore::new(tag, |dir| Store::with_clock(dir, Arc::new(move || read.load(Ordering::Relaxed)))), clock)
    }

    fn poll(store: &Store, p: Value) -> Value {
        watch(store, &Ask::parse(&p).expect("params"), TICK).expect("watch")
    }

    /// #6350: the sampler looked for a simulator in the process's device set, whatever set the call named.
    #[cfg(unix)]
    #[test]
    fn a_watched_device_is_sampled_in_the_device_set_the_call_names() {
        let (t, _) = store("perf-watch-set");
        let asked = std::cell::RefCell::new(Vec::new());
        let sample = |device: &str, set| asked.borrow_mut().push((device.to_owned(), set));
        for p in
            [json!({"device": "phone", "set": "/nonexistent/private"}), json!({"device": "phone", "set": ""}), json!({"device": "phone"})]
        {
            call_sampling(&t, &p, &sample).expect("watch");
        }
        let sets = [Ok(Some("/nonexistent/private".to_owned())), Ok(None), crate::default_device_set()];
        assert_eq!(asked.into_inner(), sets.map(|set| ("phone".to_owned(), set)));
    }

    #[test]
    fn the_feed_answers_each_sample_once_from_where_it_was_started() {
        let (t, clock) = store("perf-watch");
        let s = &*t;
        let mut w = s.writer("pixel").expect("writer");
        w.push("cpu.pct", T0 - 1000, 5.0).expect("before the feed");
        let first = poll(s, json!({"device": "pixel", "wait_ms": 60_000}));
        assert_eq!(first["samples"], json!([]), "no wait without a cursor");
        w.push("cpu.pct", T0 + 1000, 10.0).expect("push");
        w.push("mem.footprint", T0 + 1000, 7.0).expect("push");
        w.push(&sim_core::app_usage::metric("com.example", "cpu.pct"), T0 + 1000, 3.0).expect("push");
        clock.store(T0 + 2000, Ordering::Relaxed);
        let ask = |cursor: &Value, extra: Value| {
            let mut p = json!({"device": "pixel", "cursor": cursor});
            p.as_object_mut().expect("params").extend(extra.as_object().expect("extra").clone());
            poll(s, p)
        };
        let got = ask(&first["cursor"], json!({}));
        assert_eq!(got["samples"], json!([{"t": T0 + 1000, "values": {"cpu.pct": 10.0, "mem.footprint": 7.0}}]));
        assert_eq!(got.get("missed_possible"), None);
        assert_eq!(ask(&got["cursor"], json!({"wait_ms": 20}))["samples"], json!([]), "a wait that times out");
        let app = ask(&first["cursor"], json!({"app": "com.example"}));
        assert_eq!(app["samples"], json!([{"t": T0 + 1000, "values": {"cpu.pct": 3.0}}]));
        let one = ask(&first["cursor"], json!({"metrics": ["mem.footprint"]}));
        assert_eq!(one["samples"], json!([{"t": T0 + 1000, "values": {"mem.footprint": 7.0}}]));
    }

    #[test]
    fn a_wait_ends_when_a_sample_comes() {
        let (t, clock) = store("perf-watch-wait");
        let s = &*t;
        let mut w = s.writer("pixel").expect("writer");
        let cursor = poll(s, json!({"device": "pixel"}))["cursor"].clone();
        clock.store(T0 + 5000, Ordering::Relaxed);
        let got = std::thread::scope(|scope| {
            let waiting = scope.spawn(|| poll(s, json!({"device": "pixel", "cursor": cursor, "wait_ms": 60_000})));
            std::thread::sleep(TICK * 5);
            w.push("cpu.pct", T0 + 1000, 1.0).expect("push");
            waiting.join().expect("the waiting call")
        });
        assert_eq!(got["samples"][0]["t"], T0 + 1000);
    }

    #[test]
    fn a_cursor_older_than_the_raw_samples_says_so() {
        let (t, clock) = store("perf-watch-old");
        let s = &*t;
        let cursor = poll(s, json!({"device": "pixel"}))["cursor"].clone();
        clock.store(T0 + 25 * 3_600_000, Ordering::Relaxed);
        let got = poll(s, json!({"device": "pixel", "cursor": cursor}));
        assert_eq!(got["missed_possible"], true);
        assert_eq!(poll(s, json!({"device": "pixel", "cursor": got["cursor"]})).get("missed_possible"), None);
    }

    #[test]
    fn bad_parameters_are_refused() {
        for (p, says) in [
            (json!({}), "device"),
            (json!({"device": "pixel", "cursor": "f2|x|"}), "perf_watch"),
            (json!({"device": "pixel", "metrics": ["CPU"]}), "metric name"),
            (json!({"device": "pixel", "wait_ms": -1}), "wait_ms"),
        ] {
            let e = Ask::parse(&p).err().expect("refused");
            assert!(e.contains(says), "{p}: {e}");
        }
    }
}
