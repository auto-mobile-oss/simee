//! Per-device and per-app CPU, memory and energy for the perf store (#666), written beside the
//! frame samples by the sampler `simee serve` runs under `SIMEE_PERF_SAMPLE` (off by default,
//! #1248; nothing here makes recording default-on).
//!
//! - **Devices** (`cpu.pct`, `mem.footprint`, `energy.w`): the host sampler's row for each running
//!   simulator and `emu` (`sim_host::usage`, the pass `devices_usage` reads), so the pass costs
//!   nothing more. A row that isn't a store device id (`<avd> #2`, `launchd_sim pid 7`) is skipped.
//! - **iOS apps**: the rows under each simulator's `apps`, from the same pass, under
//!   `app.<bundle id>.<metric>` ([`sim_core::app_usage::metric`]; `perf_series {app}` reads them).
//! - **Android apps**: one adb call per device ([`sim_android::Adb::app_snapshot`]), at most every
//!   [`ANDROID_EVERY`] and over the time it spans: `cpu.pct` from the guest's CPU ticks and
//!   `mem.footprint` as the guest's resident memory (shared pages counted in each process that
//!   maps them: it is not PSS). A call that fails (the device is shutting down, adb is missing)
//!   skips the device until the next pass.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use sim_core::app_usage::{self, AppSample, Tracker};
use sim_core::device::DeviceState;
use sim_core::perf::valid_device;
use sim_host::usage::{Kind, Report, Usage};
use sim_trace::frames::SeriesSink;

use crate::methods::Session;

/// How often a device's guest is asked for its apps: 0.2 Hz, about 0.16% of one guest core (the
/// `/proc` pass is ~8 ms of guest time over 364 processes).
pub(crate) const ANDROID_EVERY: Duration = Duration::from_secs(5);

/// The samplers' state: each Android device's tracker and when it was last read.
#[derive(Default)]
pub(crate) struct Sampler {
    android: HashMap<String, (Instant, Tracker)>,
}

impl Sampler {
    /// One pass at `unix_ms` into `sink`; the number of series rows written.
    pub(crate) fn record(&mut self, s: &mut Session, unix_ms: u64, sink: &dyn SeriesSink) -> usize {
        write_host(&sim_host::global().usage(), unix_ms, sink) + self.record_android(s, unix_ms, Instant::now(), sink)
    }

    fn record_android(&mut self, s: &mut Session, unix_ms: u64, now: Instant, sink: &dyn SeriesSink) -> usize {
        let backend = s.android.backend().clone();
        let booted: Vec<String> =
            backend.devices().into_iter().filter(|d| d.state == DeviceState::Booted).map(|d| d.udid).filter(|u| valid_device(u)).collect();
        self.android.retain(|udid, _| booted.contains(udid));
        let mut written = 0;
        for udid in booted {
            if self.android.get(&udid).is_some_and(|(at, _)| now.duration_since(*at) < ANDROID_EVERY) {
                continue;
            }
            let Ok(snapshot) = backend.device(&udid).and_then(|d| d.adb(&backend)).and_then(|adb| adb.app_snapshot()) else { continue };
            let (at, tracker) = self.android.entry(udid.clone()).or_insert_with(|| (now, Tracker::default()));
            *at = now;
            written += write_apps(&udid, unix_ms, &tracker.update(&snapshot), sink);
        }
        written
    }
}

fn write_apps(device: &str, unix_ms: u64, apps: &[AppSample], sink: &dyn SeriesSink) -> usize {
    let samples: Vec<(String, f64)> = apps.iter().flat_map(AppSample::samples).collect();
    if !samples.is_empty() {
        sink.append_named(device, unix_ms, &samples);
    }
    apps.len()
}

/// The device-level metrics of one host row: its CPU over the last interval, footprint and energy.
fn device_samples(u: &Usage) -> Vec<(&'static str, f64)> {
    let mut out = Vec::new();
    out.extend(u.cpu_pct.s1.map(|v| (app_usage::CPU, v)));
    out.push((app_usage::MEM, u.footprint_bytes as f64));
    out.extend(u.energy_w.and_then(|e| e.s1).map(|v| (app_usage::ENERGY, v)));
    out
}

/// An app row's samples under its store names.
fn app_row_samples(u: &Usage) -> Vec<(String, f64)> {
    device_samples(u).into_iter().map(|(m, v)| (app_usage::metric(&u.id, m), v)).collect()
}

/// A host report's rows: each running simulator and `emu`, and a simulator's apps. Returns the
/// devices written.
fn write_host(report: &Report, unix_ms: u64, sink: &dyn SeriesSink) -> usize {
    let mut written = 0;
    for d in report.devices.iter().filter(|d| matches!(d.kind, Some(Kind::Simulator | Kind::Emu)) && valid_device(&d.id)) {
        // The first pass has no interval to rate yet: its footprint is still a sample.
        sink.append(&d.id, unix_ms, &device_samples(d));
        let apps: Vec<(String, f64)> = d.apps.iter().flat_map(app_row_samples).collect();
        if !apps.is_empty() {
            sink.append_named(&d.id, unix_ms, &apps);
        }
        written += 1;
    }
    written
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use sim_host::usage::{AppGroup, Attribution, Counters, Group, Observation, Tracker as HostTracker};

    use super::*;

    type Rows = Mutex<Vec<(String, u64, Vec<(String, f64)>)>>;

    #[derive(Default)]
    struct Fake {
        fixed: Rows,
        named: Rows,
    }

    impl SeriesSink for Fake {
        fn append(&self, device: &str, ms: u64, samples: &[(&'static str, f64)]) {
            let v = samples.iter().map(|(m, v)| (m.to_string(), *v)).collect();
            self.fixed.lock().expect("lock").push((device.into(), ms, v));
        }

        fn append_named(&self, device: &str, ms: u64, samples: &[(String, f64)]) {
            self.named.lock().expect("lock").push((device.into(), ms, samples.to_vec()));
        }
    }

    const S1: u64 = 1_000_000_000;
    const UDID: &str = "8B529975-BB5F-4ED5-8309-0FF04764BAE6";

    fn counters(start: u64, cpu: u64, footprint: u64) -> Counters {
        Counters { start_ns: start, cpu_ns: cpu, footprint_bytes: footprint, energy_nj: Some(cpu / 2), ..Counters::default() }
    }

    fn report() -> Report {
        let group = |kind, id: &str, root, pids: Vec<i32>, apps| Group { kind, id: id.into(), root, pids, apps };
        let apps = vec![AppGroup { bundle_id: "Dev.Simee.Leaky".into(), root: 3, pids: vec![3] }];
        let devices = vec![
            group(Kind::Simulator, UDID, 1, vec![1, 2, 3], apps),
            group(Kind::Emu, "Pixel_9", 10, vec![10], vec![]),
            group(Kind::Emulator, "stock", 20, vec![20], vec![]),
            group(Kind::Simulator, "launchd_sim pid 30", 30, vec![30], vec![]),
        ];
        let at = |t: u64, cpu: u64, foot: u64| Observation {
            at_ns: t * S1,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: [
                (1, counters(1, cpu, 1 << 20)),
                (2, counters(2, 0, 1 << 20)),
                (3, counters(3, cpu / 2, foot)),
                (10, counters(10, cpu, 5 << 20)),
                (20, counters(20, cpu, 5 << 20)),
                (30, counters(30, 0, 1 << 20)),
            ]
            .into_iter()
            .collect(),
            host_ticks: None,
        };
        let mut t = HostTracker::new(8);
        t.update(at(10, 0, 13 << 20));
        t.update(at(11, S1, 18 << 20));
        t.report()
    }

    #[test]
    fn a_host_pass_writes_each_simulator_and_emu_and_the_apps_under_a_simulator() {
        let sink = Fake::default();
        assert_eq!(write_host(&report(), 5_000, &sink), 2, "the stock emulator and an unnamed launchd_sim are not store devices");
        let fixed = sink.fixed.lock().expect("lock");
        let sim = fixed.iter().find(|r| r.0 == UDID).expect("simulator");
        let get = |rows: &[(String, f64)], m: &str| rows.iter().find(|r| r.0 == m).map(|r| r.1);
        assert_eq!(get(&sim.2, "cpu.pct"), Some(150.0), "pid 1 a core, the app half of one");
        assert_eq!(get(&sim.2, "mem.footprint"), Some(f64::from(1 << 20) * 2.0 + f64::from(18 << 20)));
        assert_eq!(get(&sim.2, "energy.w"), Some(0.75));
        assert!(fixed.iter().any(|r| r.0 == "Pixel_9") && fixed.len() == 2, "{fixed:?}");
        let named = sink.named.lock().expect("lock");
        assert_eq!(named.len(), 1, "only the simulator has apps");
        assert_eq!(named[0].0, UDID);
        let rows = &named[0].2;
        assert_eq!(get(rows, "app.dev.simee.leaky.cpu.pct"), Some(50.0));
        assert_eq!(get(rows, "app.dev.simee.leaky.mem.footprint"), Some(f64::from(18 << 20)));
        assert_eq!(get(rows, "app.dev.simee.leaky.energy.w"), Some(0.25));
    }

    #[test]
    fn android_apps_write_nothing_for_an_empty_guest() {
        let sink = Fake::default();
        assert_eq!(write_apps("pixel", 1, &[], &sink), 0);
        assert!(sink.named.lock().expect("lock").is_empty());
        let one = AppSample { app: "com.example.app".into(), pids: 1, cpu_pct: None, mem_bytes: 4096 };
        assert_eq!(write_apps("pixel", 1, &[one], &sink), 1);
        assert_eq!(sink.named.lock().expect("lock")[0].2, [("app.com.example.app.mem.footprint".to_owned(), 4096.0)]);
    }
}
