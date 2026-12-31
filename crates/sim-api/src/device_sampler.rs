//! Sampling one device on demand (#4022): the desktop's Performance pane holds a
//! [`DeviceSampler`] while it shows, so its charts fill without `SIMEE_PERF_SAMPLE` sampling every
//! device (#1248). Dropping the handle stops it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use sim_trace::frames::SeriesSink;

use crate::perf::{StoreSink, host_store};

/// How often a pass reads the device: the 1 Hz of the other samplers.
const EVERY: Duration = Duration::from_secs(1);
/// A pass is skipped when the device's newest sample is younger than this: another sampler
/// (`simee serve` with `SIMEE_PERF_SAMPLE`) writes the same store.
const FRESH_MS: i64 = 1500;

/// A running sampler of one device's frames into the host's perf store. Dropping it stops the
/// thread within a second, and no sample written after the drop reaches the store.
#[must_use = "the sampler stops when this is dropped"]
pub struct DeviceSampler {
    device: String,
    stop: Arc<AtomicBool>,
}

impl DeviceSampler {
    /// The device it samples.
    pub fn device(&self) -> &str {
        &self.device
    }
}

impl Drop for DeviceSampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Drops the samples of a sampler that was stopped while its pass was reading.
struct Live<'a>(&'a AtomicBool, &'a dyn SeriesSink);

impl SeriesSink for Live<'_> {
    fn append(&self, device: &str, unix_ms: u64, samples: &[(&'static str, f64)]) {
        if !self.0.load(Ordering::Relaxed) {
            self.1.append(device, unix_ms, samples);
        }
    }

    fn append_named(&self, device: &str, unix_ms: u64, samples: &[(String, f64)]) {
        if !self.0.load(Ordering::Relaxed) {
            self.1.append_named(device, unix_ms, samples);
        }
    }
}

/// Whether another sampler wrote the device a moment before `now`: its newest stored sample is
/// under [`FRESH_MS`] old and later than this sampler's own last pass (`wrote`), which must not
/// hold back the next one.
fn another_writes(newest: Option<i64>, wrote: Option<i64>, now: i64) -> bool {
    newest.is_some_and(|to| wrote.is_none_or(|w| to > w) && now - to < FRESH_MS)
}

/// Starts sampling `device` (its frames, CPU and memory with the host's load, and its apps', once a second)
/// into the host's store, on a thread of its own: nothing here waits, so the UI thread may call it. No store (no `HOME`) means the thread
/// ends at once and nothing is recorded.
pub fn sample_device(device: &str) -> DeviceSampler {
    sample_device_in(device, crate::default_device_set())
}

/// [`sample_device`] for a simulator in the iOS device set `set` (`Ok(None)`: the default one): it is found
/// only there (#6350).
pub(crate) fn sample_device_in(device: &str, set: Result<Option<String>, String>) -> DeviceSampler {
    let stop = Arc::new(AtomicBool::new(false));
    let (id, flag) = (device.to_owned(), stop.clone());
    let spawned = std::thread::Builder::new().name("simee-perf-device".into()).spawn(move || {
        let Ok(store) = host_store() else { return };
        let sink = StoreSink::new(store.clone());
        let only = [id.clone()];
        let mut session = crate::Session::default();
        session.ios.use_set(set);
        let mut apps = crate::app_series::Sampler::default();
        let mut wrote = None;
        while !flag.load(Ordering::Relaxed) {
            let now = store.now();
            let newest = store.metrics(&id).ok().and_then(|m| m.values().flatten().map(|s| s.to).max());
            if !another_writes(newest, wrote, now) {
                let (at, live) = (now.max(0) as u64, Live(&flag, &sink));
                crate::frames::record_device(&mut session, at, EVERY.as_secs_f64(), &only, &live);
                apps.record(&mut session, at, Some(&only), &live);
                wrote = Some(now);
            }
            std::thread::sleep(EVERY);
        }
    });
    drop(spawned);
    DeviceSampler { device: device.to_owned(), stop }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_the_handle_stops_the_sampler_and_its_late_samples() {
        let s = sample_device("some-device");
        assert_eq!(s.device(), "some-device");
        let flag = s.stop.clone();
        assert!(!flag.load(Ordering::Relaxed));
        drop(s);
        assert!(flag.load(Ordering::Relaxed));
        struct Count(std::sync::atomic::AtomicUsize);
        impl SeriesSink for Count {
            fn append(&self, _: &str, _: u64, _: &[(&'static str, f64)]) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
            fn append_named(&self, _: &str, _: u64, _: &[(String, f64)]) {
                self.0.fetch_add(1, Ordering::Relaxed);
            }
        }
        let c = Count(Default::default());
        Live(&flag, &c).append("d", 1, &[("frames.fps", 60.0)]);
        Live(&flag, &c).append_named("d", 1, &[("app.a.cpu.pct".into(), 1.0)]);
        assert_eq!(c.0.load(Ordering::Relaxed), 0, "a stopped sampler writes nothing");
        let on = AtomicBool::new(false);
        Live(&on, &c).append("d", 1, &[("frames.fps", 60.0)]);
        Live(&on, &c).append_named("d", 1, &[("app.a.cpu.pct".into(), 1.0)]);
        assert_eq!(c.0.load(Ordering::Relaxed), 2, "a device's samples and its apps'");
    }

    /// The store writes a sampler's samples out every 10 s; reading its own back a second later it
    /// took them for another sampler's and skipped the pass.
    #[test]
    fn only_another_samplers_fresh_samples_hold_a_pass_back() {
        assert!(!another_writes(None, None, 10_000), "an empty store");
        assert!(another_writes(Some(9_500), None, 10_000), "another sampler wrote half a second ago");
        assert!(!another_writes(Some(8_000), None, 10_000), "the other one stopped");
        assert!(!another_writes(Some(9_000), Some(9_000), 10_000), "our own last pass");
        assert!(another_writes(Some(9_600), Some(9_000), 10_000), "another one since our last pass");
    }
}
