//! An iOS simulator's memory per device (#1101).
//!
//! The metric (decided from the 2026-12-04 measurement on the issue): a device's memory for
//! admission is the sum of its processes' `phys_footprint` (dirty, compressed and swapped pages),
//! which `footprint` reports as `total footprint` and `devices_usage` already reads from libproc.
//! It is additive across devices: two devices' footprints sum to the footprint of both trees read
//! together. The dyld shared cache and the runtime's frameworks every process maps are *clean*
//! file-backed pages: `footprint -j` lists them in its top-level `shared` array, not in the total,
//! and the kernel can drop them. They dedupe across devices on one runtime (about 0.25 GB for
//! two), so they are reported beside the footprint, never added to it.
//!
//! The sampler reads, for each process, its footprint and the clean shared regions it has
//! resident. This module is the arithmetic only: a region counts once in a device however many of
//! its processes map it, once on the host, and is split equally among the devices that use it.

use std::collections::BTreeMap;

/// A shared region a process has resident, named by what the sampler can tell apart (the dyld
/// shared cache's UUID, a framework's path).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Region {
    pub id: String,
    /// The bytes of it this process has resident.
    pub bytes: u64,
}

/// One process of a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProcSample {
    /// The device it belongs to (a UDID): `launchd_sim` or one of its descendants.
    pub device: String,
    /// Its `phys_footprint`: its own dirty and compressed memory, without the clean shared regions.
    pub private_bytes: u64,
    pub shared: Vec<Region>,
}

/// One device's memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceMemory {
    /// What its processes own, summed.
    pub private_bytes: u64,
    /// Its shared regions counted once each, the device's whole use of them.
    pub shared_bytes: u64,
    /// Its share of the shared regions: each split equally among the devices that use it.
    pub shared_share_bytes: u64,
    /// The figure admission uses: `private_bytes`, the device's `phys_footprint`. The shared
    /// clean regions are not in it.
    pub footprint_bytes: u64,
}

/// Every device's memory and the host's total.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Accounting {
    pub devices: BTreeMap<String, DeviceMemory>,
    /// The devices' footprints summed: what admission charges the host.
    pub host_bytes: u64,
    /// The clean shared regions of all devices, each counted once (informational).
    pub host_shared_bytes: u64,
}

/// Whether `os` (a `std::env::consts::OS` name) has the iOS simulator at all: only macOS does.
pub fn counts_ios_shared(os: &str) -> bool {
    os == "macos"
}

/// Counts `samples`. A region's size is the largest any process reports for it (two processes
/// mapping the same cache have the same pages resident, not twice as many); a region shared by
/// several devices is one cost to the host and splits among them, the remainder going to the
/// device that sorts first so the sum stays exact.
pub fn account(samples: &[ProcSample]) -> Accounting {
    let mut devices: BTreeMap<String, DeviceMemory> = BTreeMap::new();
    // Per region: its size on the host, and the devices using it with their own size of it.
    let mut regions: BTreeMap<&str, (u64, BTreeMap<&str, u64>)> = BTreeMap::new();
    for s in samples {
        let d = devices.entry(s.device.clone()).or_default();
        d.private_bytes += s.private_bytes;
        for r in &s.shared {
            let (host, by_device) = regions.entry(&r.id).or_default();
            *host = (*host).max(r.bytes);
            let own = by_device.entry(&s.device).or_default();
            *own = (*own).max(r.bytes);
        }
    }
    let mut host_shared = 0;
    for (host, by_device) in regions.values() {
        host_shared += host;
        let users = by_device.len() as u64;
        let (each, rest) = (host / users, host % users);
        for (i, (device, own)) in by_device.iter().enumerate() {
            let d = devices.get_mut(*device).expect("a region's device has a sample");
            d.shared_bytes += own;
            d.shared_share_bytes += each + u64::from((i as u64) < rest);
        }
    }
    let mut host_bytes = 0;
    for d in devices.values_mut() {
        d.footprint_bytes = d.private_bytes;
        host_bytes += d.private_bytes;
    }
    Accounting { devices, host_bytes, host_shared_bytes: host_shared }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CACHE: &str = "dyld-cache-A";

    fn proc(device: &str, private: u64, shared: &[(&str, u64)]) -> ProcSample {
        ProcSample {
            device: device.into(),
            private_bytes: private,
            shared: shared.iter().map(|(id, bytes)| Region { id: (*id).into(), bytes: *bytes }).collect(),
        }
    }

    #[test]
    fn a_region_counts_once_in_a_device_however_many_processes_map_it() {
        let a = account(&[proc("A", 100, &[(CACHE, 800)]), proc("A", 50, &[(CACHE, 800)]), proc("A", 10, &[(CACHE, 600)])]);
        let d = &a.devices["A"];
        assert_eq!((d.private_bytes, d.shared_bytes, d.footprint_bytes), (160, 800, 160));
        assert_eq!((a.host_bytes, a.host_shared_bytes), (160, 800));
    }

    #[test]
    fn footprints_are_additive_and_the_shared_cache_dedupes_beside_them() {
        let a = account(&[proc("A", 100, &[(CACHE, 800)]), proc("B", 300, &[(CACHE, 800)])]);
        assert_eq!(a.host_bytes, 400, "the footprints add up, the clean cache is not in them");
        assert_eq!((a.devices["A"].footprint_bytes, a.devices["B"].footprint_bytes), (100, 300));
        assert_eq!(a.host_shared_bytes, 800, "800 once, not twice");
        assert_eq!(a.devices["A"].shared_bytes, 800, "a device's whole use is still reported");
        let share: u64 = a.devices.values().map(|d| d.shared_share_bytes).sum();
        assert_eq!(share, a.host_shared_bytes, "the shares add up to the host's");
    }

    #[test]
    fn an_odd_split_loses_no_bytes() {
        let a = account(&[proc("A", 0, &[(CACHE, 10)]), proc("B", 0, &[(CACHE, 10)]), proc("C", 0, &[(CACHE, 10)])]);
        let got: Vec<u64> = a.devices.values().map(|d| d.shared_share_bytes).collect();
        assert_eq!(got, [4, 3, 3]);
        assert_eq!(a.host_shared_bytes, 10);
    }

    #[test]
    fn regions_split_by_who_uses_them() {
        let a = account(&[proc("A", 0, &[(CACHE, 800), ("UIKit", 200)]), proc("B", 0, &[(CACHE, 800)])]);
        assert_eq!((a.devices["A"].shared_share_bytes, a.devices["B"].shared_share_bytes), (600, 400));
        assert_eq!(a.host_shared_bytes, 1000);
    }

    #[test]
    fn nothing_sampled_is_nothing_counted() {
        assert_eq!(account(&[]), Accounting::default());
    }

    #[test]
    fn only_macos_has_the_simulator() {
        assert!(counts_ios_shared("macos"));
        assert!(!counts_ios_shared("linux"));
    }
}
