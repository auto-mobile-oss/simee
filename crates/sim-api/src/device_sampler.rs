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
}

/// Starts sampling `device` (its frames, once a second) into the host's store, on a thread of its
/// own: nothing here waits, so the UI thread may call it. No store (no `HOME`) means the thread
/// ends at once and nothing is recorded.
pub fn sample_device(device: &str) -> DeviceSampler {
    let stop = Arc::new(AtomicBool::new(false));
    let (id, flag) = (device.to_owned(), stop.clone());
    let spawned = std::thread::Builder::new().name("simee-perf-device".into()).spawn(move || {
        let Ok(store) = host_store() else { return };
        let sink = StoreSink::new(store.clone());
        let only = [id.clone()];
        let mut session = crate::Session::default();
        while !flag.load(Ordering::Relaxed) {
            let now = store.now();
            let fresh = store.metrics(&id).is_ok_and(|m| m.values().flatten().any(|s| now - s.to < FRESH_MS));
            if !fresh {
                crate::frames::record_devices(&mut session, now.max(0) as u64, EVERY.as_secs_f64(), &only, &Live(&flag, &sink));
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
        }
        let c = Count(Default::default());
        Live(&flag, &c).append("d", 1, &[("frames.fps", 60.0)]);
        assert_eq!(c.0.load(Ordering::Relaxed), 0, "a stopped sampler writes nothing");
        let on = AtomicBool::new(false);
        Live(&on, &c).append("d", 1, &[("frames.fps", 60.0)]);
        assert_eq!(c.0.load(Ordering::Relaxed), 1);
    }
}
