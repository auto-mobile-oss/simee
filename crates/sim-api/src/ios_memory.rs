//! iOS memory per device for `devices_usage`, admission and `memory_sample` (#1101, #3085): a
//! sampler reads each simulator's processes, and [`sim_core::ios_memory`] counts the regions they
//! share once.

use std::collections::BTreeMap;
use std::sync::{LazyLock, Mutex};

use serde_json::{Value, json};
use sim_core::ios_memory::{Accounting, ProcSample, account, counts_ios_shared};
use sim_host::usage::{Kind, Observation, Reader, Report};

/// The methods this module answers.
pub const METHODS: &[&str] = &["memory_sample"];

/// Whether `method` is one of [`METHODS`].
pub fn is_method(method: &str) -> bool {
    METHODS.contains(&method)
}

/// Where per-process samples come from.
///
/// What a sampler must read (the 2026-12-04 note on #1101): per process of a simulator's
/// `launchd_sim` tree (`ios/park.rs` finds it), `ri_phys_footprint` from `proc_pid_rusage`
/// (`private_bytes`; sim-host's `usage` already sums it into `footprint_bytes`, which equals
/// `footprint`'s total and adds up across devices) and, informationally, the clean shared regions
/// (the dyld cache, frameworks) read once per runtime build, never `footprint -j` over a whole
/// tree per sample (8 s for 295 pids).
pub trait Sampler {
    /// Samples for the processes of the simulators `udids` (uppercase), `None` when they can't
    /// be read.
    fn samples(&self, udids: &[String]) -> Option<Vec<ProcSample>>;
}

/// `devices_usage`'s sampler: reads nothing. Its report's footprint is already each tree's
/// `phys_footprint`, read in the same pass, and the shared regions aren't read yet (#1101), so a
/// second pass would add cost and no figure.
pub struct Unread;

impl Sampler for Unread {
    fn samples(&self, _udids: &[String]) -> Option<Vec<ProcSample>> {
        None
    }
}

/// The host's sampler (#3085): one pass over the process table (sim-host's [`Reader`], libproc,
/// no process spawned) and each process's `phys_footprint` in the named simulators' `launchd_sim`
/// trees; an empty list names every running simulator. The shared regions aren't read: a sample
/// is the footprint alone. `None` off macOS.
pub struct HostSampler;

/// The reader every [`HostSampler`] pass shares: it keeps each device process's arguments by pid
/// and start time, so a pass at 1 s doesn't read them again.
static READER: LazyLock<Mutex<Reader>> = LazyLock::new(|| Mutex::new(Reader::default()));

impl Sampler for HostSampler {
    fn samples(&self, udids: &[String]) -> Option<Vec<ProcSample>> {
        let o = READER.lock().unwrap_or_else(|e| e.into_inner()).observe()?;
        Some(samples_of(&o, udids))
    }
}

/// The samples of `o`'s simulators named in `udids` (uppercase; empty: every one), one per
/// process whose counters were read, each its `phys_footprint` with no shared regions.
pub fn samples_of(o: &Observation, udids: &[String]) -> Vec<ProcSample> {
    let mut out = Vec::new();
    for g in o.attribution.devices.iter().filter(|g| g.kind == Kind::Simulator) {
        let udid = g.id.to_uppercase();
        if !udids.is_empty() && !udids.contains(&udid) {
            continue;
        }
        for c in g.pids.iter().filter_map(|pid| o.counters.get(pid)) {
            out.push(ProcSample { device: udid.clone(), private_bytes: c.footprint_bytes, shared: Vec::new() });
        }
    }
    out
}

/// Runs `method`, one of [`METHODS`].
pub fn call(method: &str, p: &Value) -> Result<Value, String> {
    match method {
        "memory_sample" => sample(&HostSampler, p, std::env::consts::OS),
        _ => Err(format!("unknown method {method}")),
    }
}

/// `memory_sample`: one read of the simulators' footprints, per device and summed. `devices`
/// names UDIDs (any case); left out or empty, every running simulator. A named device that isn't
/// running isn't in `devices`; a `note` names those. A `devices` that isn't a list of strings is an error.
fn sample(sampler: &dyn Sampler, p: &Value, os: &str) -> Result<Value, String> {
    let named: Vec<String> = match p.get("devices") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| v.as_str().map(str::to_uppercase).ok_or_else(|| "`devices` is a list of simulator UDIDs".to_owned()))
            .collect::<Result<_, _>>()?,
        Some(other) => return Err(format!("`devices` is a list of simulator UDIDs, not {other}")),
    };
    if !counts_ios_shared(os) {
        return Ok(json!({"available": false, "reason": "the iOS simulator runs only on macOS", "devices": [], "host_bytes": 0}));
    }
    let udids = named;
    let Some(samples) = sampler.samples(&udids) else {
        return Ok(json!({"available": false, "reason": "the host's process table couldn't be read", "devices": [], "host_bytes": 0}));
    };
    let a = account(&samples);
    let mut processes: BTreeMap<&str, u64> = BTreeMap::new();
    for s in &samples {
        *processes.entry(s.device.as_str()).or_default() += 1;
    }
    let devices: Vec<Value> = a
        .devices
        .iter()
        .map(|(udid, d)| json!({"udid": udid, "footprint_bytes": d.footprint_bytes, "processes": processes.get(udid.as_str()).copied().unwrap_or(0)}))
        .collect();
    let mut out = json!({"available": true, "devices": devices, "host_bytes": a.host_bytes});
    let missing: Vec<&String> = udids.iter().filter(|u| !a.devices.contains_key(u.as_str())).collect();
    if !missing.is_empty() {
        let list = missing.iter().map(|u| u.as_str()).collect::<Vec<_>>().join(", ");
        out["note"] = json!(format!("not running, or no such simulator: {list}"));
    }
    Ok(out)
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
    use sim_host::usage::{Attribution, Counters, Group, Tracker};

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
        assert_eq!(accounting(&r, &Unread, "macos"), Accounting::default(), "devices_usage's reads nothing");
        assert_eq!(accounting(&report(&[(Kind::Emu, "fold")]), &fake, "macos"), Accounting::default(), "no simulator running");
    }

    /// A device's kind, id and processes as (pid, footprint).
    type Tree<'a> = (Kind, &'a str, &'a [(i32, u64)]);

    fn observation(groups: &[Tree<'_>]) -> Observation {
        let devices = groups
            .iter()
            .map(|(kind, id, procs)| Group {
                kind: *kind,
                id: (*id).into(),
                root: procs[0].0,
                pids: procs.iter().map(|p| p.0).collect(),
                apps: vec![],
            })
            .collect();
        let counters = groups
            .iter()
            .flat_map(|g| g.2.iter())
            .map(|&(pid, foot)| (pid, Counters { footprint_bytes: foot, ..Counters::default() }))
            .collect();
        Observation { at_ns: 0, attribution: Attribution { devices, simee: vec![] }, counters, host_ticks: None }
    }

    #[test]
    fn samples_are_each_named_simulators_processes_footprints() {
        let o = observation(&[
            (Kind::Simulator, "aa", &[(1, 100), (2, 50)]),
            (Kind::Simulator, "bb", &[(3, 70)]),
            (Kind::Emu, "fold", &[(4, 900)]),
        ]);
        let all = samples_of(&o, &[]);
        assert_eq!(all.len(), 3, "every simulator's processes, never an emulator's");
        assert_eq!(all[0], ProcSample { device: "AA".into(), private_bytes: 100, shared: vec![] });
        let one = samples_of(&o, &["BB".into()]);
        assert_eq!(one, vec![ProcSample { device: "BB".into(), private_bytes: 70, shared: vec![] }]);
        assert!(samples_of(&o, &["CC".into()]).is_empty(), "a device that isn't running has no samples");
    }

    #[test]
    fn memory_sample_sums_each_device_and_the_host() {
        let fake = Fake(Some(vec![proc("AA", 100), proc("AA", 50), proc("BB", 200)]));
        let v = sample(&fake, &json!({"devices": ["aa", "bb"]}), "macos").expect("sample");
        assert_eq!(
            v,
            json!({"available": true, "host_bytes": 350, "devices": [
                {"udid": "AA", "footprint_bytes": 150, "processes": 2},
                {"udid": "BB", "footprint_bytes": 200, "processes": 1},
            ]})
        );
        assert_eq!(sample(&fake, &json!({}), "linux").expect("sample")["available"], false);
        assert_eq!(sample(&Fake(None), &json!({}), "macos").expect("sample")["available"], false);
    }

    #[test]
    fn memory_sample_refuses_a_wrong_type_and_names_an_unknown_udid() {
        let fake = Fake(Some(vec![proc("AA", 100)]));
        assert!(sample(&fake, &json!({"devices": "abc"}), "macos").expect_err("refused").contains("list of simulator UDIDs"));
        assert!(sample(&fake, &json!({"devices": [1]}), "macos").is_err());
        let v = sample(&fake, &json!({"devices": ["aa", "bogus"]}), "macos").expect("sample");
        assert_eq!(v["note"], "not running, or no such simulator: BOGUS");
        assert!(sample(&fake, &json!({"devices": ["aa"]}), "macos").expect("sample").get("note").is_none());
    }
}
