//! `devices_usage`: the host sampler's per-device usage (`sim_host::usage`), each row labeled
//! with the device's name, platform and form factor from its backend's listing.

use serde_json::{Value, json};
use sim_core::device::DeviceInfo;
use sim_core::ios_memory::Accounting;
use sim_host::usage::{Kind, Report};

use crate::methods::Session;

/// Every running device's usage, costliest first, with simee's own and the host's totals.
pub fn devices_usage(s: &mut Session) -> Result<Value, String> {
    crate::table::register_table();
    let mut v = labeled(s, &sim_host::global().usage())?;
    if v["devices"].as_array().is_some_and(|rows| !rows.is_empty()) {
        put_link_ids(&mut v, &crate::links::device_links_of(s, None));
    }
    Ok(v)
}

/// `links` on each row of a `devices_usage` answer that names its platform: the ids of the links
/// its device is in, so a farm can sum a linked group's cost.
pub(crate) fn put_link_ids(v: &mut Value, by: &sim_core::link::DeviceLinks) {
    for row in v.get_mut("devices").and_then(Value::as_array_mut).into_iter().flatten() {
        if let Some(links) = crate::links::links_of(by, &row["platform"], &row["id"]) {
            row["links"] = links.iter().map(|l| json!(l.id)).collect();
        }
    }
}

/// `report` as `devices_usage` returns it: each row labeled from its backend's listing.
pub(crate) fn labeled(s: &mut Session, report: &Report) -> Result<Value, String> {
    // The simulator listing only when a simulator is running; an AVD's config only for AVDs running.
    let ios: Vec<DeviceInfo> = if report.devices.iter().any(|d| d.kind == Some(Kind::Simulator)) {
        crate::ios::call(&mut s.ios, "devices", &json!({"booted": true}))
            .ok()
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let android = s.android.backend();
    rows(
        report,
        &ios,
        |avd| android.running_info(avd),
        |avd| android.guest_ram_resident(avd),
        emu_proto::memory::double_counts_guest_ram(std::env::consts::OS),
        &host_ios_memory(report),
    )
}

/// The running simulators' memory as the host sampler reads it, shared regions counted once.
pub(crate) fn host_ios_memory(report: &Report) -> Accounting {
    crate::ios_memory::accounting(report, &crate::ios_memory::Unread, std::env::consts::OS)
}

/// `report` as JSON, each device labeled from `ios` (by UDID) or `android` (by AVD name); a
/// device neither knows (another device set, a stock emulator started without an AVD) keeps its
/// id as its name and has no form factor.
///
/// An `emu` row counts its guest RAM once (#1004): `guest_resident` (by AVD name) is what emu
/// measured over its own mapping, and where the host double-counts it (`double_counts`: macOS,
/// #1016; Linux samples are left alone) `footprint_bytes` loses that second count
/// ([`emu_proto::memory::single_count`]), the host's `devices_footprint_bytes` with it. The row
/// says what it took off in `guest_ram_resident_bytes` (null: unmeasured, footprint as read).
///
/// A simulator row's `resident_bytes` is null (#1101): RSS counts the shared dyld cache in every
/// process, so it exceeds the host's memory; `host.devices_resident_bytes` leaves it out. Its
/// `footprint_bytes` is the sum of its processes' `phys_footprint`, which already adds up across
/// devices. A row measured in `ios_memory` also reports `private_bytes` and `shared_bytes`, the
/// clean shared regions it maps (informational, not in the footprint); an unmeasured simulator
/// keeps the footprint as read.
pub(crate) fn rows(
    report: &Report,
    ios: &[DeviceInfo],
    android: impl Fn(&str) -> Option<DeviceInfo>,
    guest_resident: impl Fn(&str) -> Option<u64>,
    double_counts: bool,
    ios_memory: &Accounting,
) -> Result<Value, String> {
    let mut v = serde_json::to_value(report).map_err(|e| e.to_string())?;
    let Some(rows) = v.get_mut("devices").and_then(Value::as_array_mut) else { return Ok(v) };
    let mut devices_footprint = report.host.devices_footprint_bytes;
    let mut devices_resident = report.host.devices_resident_bytes;
    for (row, d) in rows.iter_mut().zip(&report.devices) {
        let Some(kind) = d.kind else { continue };
        let info = match kind {
            Kind::Simulator => ios.iter().find(|i| i.udid.eq_ignore_ascii_case(&d.id)).cloned(),
            Kind::Emu | Kind::Emulator => android(&d.id),
        };
        row["name"] = json!(info.as_ref().map_or(d.id.as_str(), |i| i.name.as_str()));
        row["platform"] = json!(kind.platform());
        row["form_factor"] = json!(info.as_ref().and_then(|i| i.form_factor));
        row["sub_platform"] = json!(info.as_ref().and_then(|i| i.sub_platform));
        if kind == Kind::Simulator {
            // A simulator's RSS counts the dyld shared cache once per process (43-47 GB for a
            // 3 GB device): not a measure of the device, so it is null and out of the host sum.
            devices_resident = devices_resident.saturating_sub(d.resident_bytes);
            row["resident_bytes"] = Value::Null;
        }
        if let Some(m) = (kind == Kind::Simulator).then(|| ios_memory.devices.get(&d.id.to_uppercase())).flatten() {
            devices_footprint = devices_footprint - d.footprint_bytes + m.footprint_bytes;
            row["footprint_bytes"] = json!(m.footprint_bytes);
            row["private_bytes"] = json!(m.private_bytes);
            row["shared_bytes"] = json!(m.shared_bytes);
        }
        if kind == Kind::Emu {
            let resident = guest_resident(&d.id);
            let single = emu_proto::memory::single_count(d.footprint_bytes, resident, double_counts);
            devices_footprint -= d.footprint_bytes - single;
            row["footprint_bytes"] = json!(single);
            row["guest_ram_resident_bytes"] = json!(resident);
        }
    }
    v["host"]["devices_footprint_bytes"] = json!(devices_footprint);
    v["host"]["devices_resident_bytes"] = json!(devices_resident);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_link_ids_gives_each_row_its_devices_link_ids() {
        use sim_core::link::{DeviceLinks, LinkState, LinkView, RecordMember};
        let m = |device: &str, role: &str| RecordMember { platform: "android".into(), device: device.into(), role: role.into() };
        let view = |id: &str, members| LinkView {
            id: id.into(),
            kind: "watch-phone".into(),
            mechanism: String::new(),
            state: LinkState::Active,
            members,
        };
        let by: DeviceLinks = sim_core::link::by_device(&[
            view("lnk-00000001", vec![m("pixel", "phone"), m("wear", "watch")]),
            view("lnk-00000002", vec![m("pixel", "phone"), m("wear2", "watch")]),
        ]);
        let mut v = json!({"devices": [
            {"id": "Pixel", "platform": "android"},
            {"id": "wear", "platform": "android"},
            {"id": "U", "platform": "ios"},
            {"id": "stray"},
        ]});
        put_link_ids(&mut v, &by);
        assert_eq!(v["devices"][0]["links"], json!(["lnk-00000001", "lnk-00000002"]), "ids in any case");
        assert_eq!(v["devices"][1]["links"], json!(["lnk-00000001"]));
        assert_eq!(v["devices"][2]["links"], json!([]), "in no link");
        assert!(v["devices"][3].get("links").is_none(), "a row with no platform is left as it was");
        let mut none = json!({"available": false});
        put_link_ids(&mut none, &by);
        assert_eq!(none, json!({"available": false}));
    }
    use sim_core::device::DeviceState;
    use sim_core::form_factor::FormFactor;
    use sim_core::platform::Platform;
    use sim_host::usage::{Attribution, Counters, Group, Observation, Tracker};

    fn info(udid: &str, name: &str, platform: Platform, form_factor: FormFactor) -> DeviceInfo {
        let kind = sim_core::form_factor::Kind::new(platform, form_factor).ok();
        DeviceInfo {
            udid: udid.into(),
            name: name.into(),
            state: DeviceState::Booted,
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: true,
            platform,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
        .with_kind(kind)
    }

    #[test]
    fn an_emu_row_counts_its_guest_ram_once() {
        let g = |kind, id: &str, pid| Group { kind, id: id.into(), root: pid, pids: vec![pid], apps: vec![] };
        let devices = vec![g(Kind::Emu, "fold", 1), g(Kind::Emu, "old", 2), g(Kind::Simulator, "SIM", 3)];
        let at = |s: u64| Observation {
            at_ns: s * 1_000_000_000,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: (1..=3).map(|pid| (pid, Counters { start_ns: 1, footprint_bytes: 4000, ..Counters::default() })).collect(),
            host_ticks: None,
        };
        let mut t = Tracker::new(4);
        t.update(at(0));
        t.update(at(1));
        let v = rows(&t.report(), &[], |_| None, |avd| (avd == "fold").then_some(1500), true, &Accounting::default()).expect("rows");
        let by = |id: &str| v["devices"].as_array().expect("devices").iter().find(|d| d["id"] == id).expect(id).clone();
        assert_eq!((by("fold")["footprint_bytes"].as_u64(), by("fold")["guest_ram_resident_bytes"].as_u64()), (Some(2500), Some(1500)));
        let old = by("old");
        assert_eq!((old["footprint_bytes"].as_u64(), old["guest_ram_resident_bytes"].clone()), (Some(4000), Value::Null), "unmeasured");
        let sim = by("SIM");
        assert_eq!((sim["footprint_bytes"].as_u64(), sim.get("guest_ram_resident_bytes")), (Some(4000), None), "not an emu");
        assert_eq!(v["host"]["devices_footprint_bytes"], 10_500, "the host total follows the rows");
    }

    #[test]
    fn a_linux_style_emu_row_is_not_reduced() {
        let devices = vec![Group { kind: Kind::Emu, id: "fold".into(), root: 1, pids: vec![1], apps: vec![] }];
        let at = |s: u64| Observation {
            at_ns: s * 1_000_000_000,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: [(1, Counters { start_ns: 1, footprint_bytes: 4000, ..Counters::default() })].into(),
            host_ticks: None,
        };
        let mut t = Tracker::new(4);
        t.update(at(0));
        t.update(at(1));
        let v = rows(&t.report(), &[], |_| None, |_| Some(1500), false, &Accounting::default()).expect("rows");
        assert_eq!(v["devices"][0]["footprint_bytes"], 4000, "KVM counts guest RAM once: nothing comes off");
        assert_eq!(v["host"]["devices_footprint_bytes"], 4000);
    }

    #[test]
    fn rows_are_labeled_and_sorted_by_cost() {
        const UDID: &str = "8B529975-BB5F-4ED5-8309-0FF04764BAE6";
        let g = |kind, id: &str, pid| Group { kind, id: id.into(), root: pid, pids: vec![pid], apps: vec![] };
        let devices = vec![g(Kind::Simulator, UDID, 1), g(Kind::Emu, "fold", 2), g(Kind::Emulator, "qemu-system-aar pid 3", 3)];
        let at = |s: u64, cpu: [u64; 3]| Observation {
            at_ns: s * 1_000_000_000,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: (1..=3).map(|pid| (pid, Counters { start_ns: 1, cpu_ns: cpu[pid as usize - 1], ..Counters::default() })).collect(),
            host_ticks: None,
        };
        let mut t = Tracker::new(4);
        t.update(at(0, [0, 0, 0]));
        t.update(at(1, [300_000_000, 900_000_000, 100_000_000]));
        let ios = [info(&UDID.to_lowercase(), "iPhone 17", Platform::Ios, FormFactor::Phone)];
        let v = rows(
            &t.report(),
            &ios,
            |avd| (avd == "fold").then(|| info("fold", "Pixel Fold", Platform::Android, FormFactor::Foldable)),
            |_| None,
            true,
            &Accounting::default(),
        )
        .expect("rows");
        let got: Vec<(&str, &str, &str, Value, f64)> = v["devices"]
            .as_array()
            .expect("devices")
            .iter()
            .map(|d| {
                (
                    d["name"].as_str().unwrap_or(""),
                    d["kind"].as_str().unwrap_or(""),
                    d["platform"].as_str().unwrap_or(""),
                    d["form_factor"].clone(),
                    d["cpu_pct"]["1s"].as_f64().unwrap_or(-1.0),
                )
            })
            .collect();
        assert_eq!(
            got,
            [
                ("Pixel Fold", "emu", "android", json!("foldable"), 90.0),
                ("iPhone 17", "simulator", "ios", json!("phone"), 30.0),
                ("qemu-system-aar pid 3", "emulator", "android", Value::Null, 10.0),
            ]
        );
        assert_eq!(v["simee"]["id"], "simee");
        assert_eq!(v["host"]["cpus"], 4);
        assert!(v["host"]["devices_cpu_pct"]["1m"].as_f64().is_some_and(|c| (c - 130.0).abs() < 1e-9), "{}", v["host"]);
    }

    #[test]
    fn a_measured_simulator_row_takes_its_counted_footprint() {
        use sim_core::ios_memory::{ProcSample, Region, account};
        let g = |kind, id: &str, pid| Group { kind, id: id.into(), root: pid, pids: vec![pid], apps: vec![] };
        let devices = vec![g(Kind::Simulator, "aa", 1), g(Kind::Simulator, "bb", 2), g(Kind::Simulator, "cc", 3)];
        let at = |s: u64| Observation {
            at_ns: s * 1_000_000_000,
            attribution: Attribution { devices: devices.clone(), simee: vec![] },
            counters: (1..=3).map(|pid| (pid, Counters { start_ns: 1, footprint_bytes: 1000, ..Counters::default() })).collect(),
            host_ticks: None,
        };
        let mut t = Tracker::new(4);
        t.update(at(0));
        t.update(at(1));
        let p = |d: &str, private| ProcSample {
            device: d.into(),
            private_bytes: private,
            shared: vec![Region { id: "cache".into(), bytes: 600 }],
        };
        let m = account(&[p("AA", 100), p("BB", 200)]);
        let v = rows(&t.report(), &[], |_| None, |_| None, false, &m).expect("rows");
        let by = |id: &str| v["devices"].as_array().expect("devices").iter().find(|d| d["id"] == id).expect(id).clone();
        assert_eq!(
            (by("aa")["footprint_bytes"].as_u64(), by("aa")["shared_bytes"].as_u64(), by("aa")["private_bytes"].as_u64()),
            (Some(100), Some(600), Some(100))
        );
        assert_eq!(by("bb")["footprint_bytes"], 200);
        assert!(by("aa")["resident_bytes"].is_null() && by("cc")["resident_bytes"].is_null(), "no RSS for a simulator");
        assert_eq!(by("cc")["footprint_bytes"], 1000, "unmeasured: as read");
        assert!(by("cc").get("shared_bytes").is_none());
        assert_eq!(v["host"]["devices_footprint_bytes"], 1300, "the host total follows the rows: 100 + 200 measured, 1000 as read");
    }
}
