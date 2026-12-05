//! iOS memory per device for `devices_usage` and admission (#1101): a sampler reads each
//! simulator's processes, and [`sim_core::ios_memory`] counts the regions they share once.

use sim_core::ios_memory::{Accounting, ProcSample, account, counts_ios_shared};
use sim_host::usage::{Kind, Report};

/// Where per-process samples come from.
///
/// What a sampler must read (the 2026-12-04 note on #1101): per process of a simulator's
/// `launchd_sim` tree (`ios/park.rs` finds it), `ri_phys_footprint` from `proc_pid_rusage`
/// (`private_bytes`; sim-host's `usage` already sums it into `footprint_bytes`, which equals
/// `footprint`'s total and adds up across devices) and, informationally, the clean shared regions
/// (the dyld cache, frameworks) read once per runtime build, never `footprint -j` over a whole
/// tree per sample (8 s for 295 pids). Admission needs only the footprint, so until the shared
/// regions are wanted [`HostSampler`] answers `None` and a simulator's row is its footprint as read.
pub trait Sampler {
    /// Samples for the processes of the simulators `udids` (uppercase), `None` when they can't
    /// be read.
    fn samples(&self, udids: &[String]) -> Option<Vec<ProcSample>>;
}

/// The host's sampler: the seam above, unimplemented.
pub struct HostSampler;

impl Sampler for HostSampler {
    fn samples(&self, _udids: &[String]) -> Option<Vec<ProcSample>> {
        None
    }
}

/// The running simulators' memory in `report`, shared regions counted once: empty off macOS or
/// where `sampler` can't read them.
pub fn accounting(report: &Report, sampler: &dyn Sampler, os: &str) -> Accounting {
    if !counts_ios_shared(os) {
        return Accounting::default();
    }
    let udids: Vec<String> = report.devices.iter().filter(|d| d.kind == Some(Kind::Simulator)).map(|d| d.id.to_uppercase()).collect();
    if udids.is_empty() {
        return Accounting::default();
    }
    sampler.samples(&udids).map(|s| account(&s)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::ios_memory::Region;
    use sim_host::usage::{Attribution, Counters, Group, Observation, Tracker};

    struct Fake(Option<Vec<ProcSample>>);

    impl Sampler for Fake {
        fn samples(&self, _: &[String]) -> Option<Vec<ProcSample>> {
            self.0.clone()
        }
    }

    pub(crate) fn report(ids: &[(Kind, &str)]) -> Report {
        let devices: Vec<Group> = ids
            .iter()
            .enumerate()
            .map(|(i, (kind, id))| Group { kind: *kind, id: (*id).into(), root: i as i32 + 1, pids: vec![i as i32 + 1], apps: vec![] })
            .collect();
        let at = |s: u64| Observation {
            at_ns: s * 1_000_000_000,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: (1..=devices.len() as i32)
                .map(|p| (p, Counters { start_ns: 1, footprint_bytes: 1000, ..Counters::default() }))
                .collect(),
            host_ticks: None,
        };
        let mut t = Tracker::new(4);
        t.update(at(0));
        t.update(at(1));
        t.report()
    }

    fn proc(device: &str, private: u64) -> ProcSample {
        ProcSample { device: device.into(), private_bytes: private, shared: vec![Region { id: "cache".into(), bytes: 600 }] }
    }

    #[test]
    fn the_sampler_is_read_for_simulators_on_macos_only() {
        let r = report(&[(Kind::Simulator, "aa"), (Kind::Simulator, "bb"), (Kind::Emu, "fold")]);
        let fake = Fake(Some(vec![proc("AA", 100), proc("BB", 200)]));
        let a = accounting(&r, &fake, "macos");
        assert_eq!((a.devices["AA"].footprint_bytes, a.devices["BB"].footprint_bytes, a.host_bytes), (100, 200, 300));
        assert_eq!(accounting(&r, &fake, "linux"), Accounting::default());
        assert_eq!(accounting(&r, &HostSampler, "macos"), Accounting::default(), "the seam reads nothing yet");
        assert_eq!(accounting(&report(&[(Kind::Emu, "fold")]), &fake, "macos"), Accounting::default(), "no simulator running");
    }
}
