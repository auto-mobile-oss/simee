//! What the file system under one of simee's directories can do, and what the missing part means
//! there (#5614): `doctor`'s `volume` findings, pure over [`Volume`]. `emu_avd::volume` measures it.

use serde::Serialize;

use crate::doctor::{Finding, Fix, Level};

/// What a directory is for: each needs other things of its file system.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Use {
    /// Android virtual devices: disk images, locks, sockets.
    Avd,
    /// The Android SDK: programs and libraries.
    Sdk,
    /// simee's state: tokens, records, locks.
    State,
    /// simee's cache: helpers it builds and runs.
    Cache,
}

impl Use {
    fn words(self) -> &'static str {
        match self {
            Use::Avd => "Android virtual devices",
            Use::Sdk => "the Android SDK",
            Use::State => "simee's state",
            Use::Cache => "simee's cache",
        }
    }
}

/// How file locks behave.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Locks {
    /// A held lock keeps others out.
    Work,
    /// The file system refuses to lock.
    Refused,
    /// Two holders at once: worse than a refusal, since nothing says so.
    Shared,
}

/// One directory's file system, as measured. `None`: it couldn't be tried.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Volume {
    /// The directory it was tried in: the one asked about, or its nearest parent that exists.
    pub path: String,
    /// `apfs`, `ext4`, `exfat`, `nfs`, where the host names it.
    pub kind: Option<String>,
    /// Another machine may write there too.
    pub network: Option<bool>,
    pub free_bytes: Option<u64>,
    pub clones: Option<bool>,
    pub holes: Option<bool>,
    /// A written range can be given back.
    pub punch: Option<bool>,
    pub locks: Option<Locks>,
    pub sockets: Option<bool>,
    /// Programs there may run (no `noexec` mount).
    pub exec: Option<bool>,
    /// A file made private (0600) is private.
    pub modes: Option<bool>,
    pub case_sensitive: Option<bool>,
    /// A rename replaces a file.
    pub rename: Option<bool>,
    pub fsync: Option<bool>,
    /// How fast it took a few megabytes, written to the drive. Tried only where it can't clone.
    pub write_bytes_per_s: Option<u64>,
    /// The device there that takes the most space, where it can't clone: what one more copy may take.
    pub largest_device: Option<DeviceSize>,
    /// Why nothing could be tried, if nothing could.
    pub problem: Option<String>,
}

/// A device and the space its files take.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DeviceSize {
    pub name: String,
    pub bytes: u64,
}

/// What one more device costs where its disks are copied: the size of the largest one there, and the time at the
/// speed just tried. A drive's own cache can make a few megabytes look faster than gigabytes are.
fn copy_cost(v: &Volume) -> String {
    let Some(d) = v.largest_device.as_ref().filter(|d| d.bytes > 0) else { return String::new() };
    let time = match v.write_bytes_per_s.filter(|s| *s > 0).map(|s| d.bytes.div_ceil(s)) {
        Some(0..=1) => ", about a second".to_owned(),
        Some(s @ 2..=119) => format!(", about {s} s"),
        Some(s) => format!(", about {} min", s.div_ceil(60)),
        None => String::new(),
    };
    format!(": {:.1} GB for one like `{}`{time}", d.bytes as f64 / 1e9, d.name)
}

/// What `v` lacks that `for_what` needs, one finding each; none when it lacks nothing.
pub fn findings(for_what: Use, v: &Volume) -> Vec<Finding> {
    let place = match &v.kind {
        Some(k) => format!("{} ({}, {k})", for_what.words(), v.path),
        None => format!("{} ({})", for_what.words(), v.path),
    };
    let mut out = Vec::new();
    let mut add = |id: &'static str, status: Level, what: &str| {
        // A warning says what to do; docs/storage.md has the options that move each directory.
        let fix = (status >= Level::Warn).then(|| Fix::Doc { doc: "docs/storage.md#file-systems".into() });
        out.push(Finding { area: "volume", id, status, finding: format!("{place}: {what}"), fix });
    };
    if let Some(why) = &v.problem {
        add("volume_untried", Level::Info, &format!("its file system couldn't be tried: {why}"));
        return out;
    }
    let no = |x: Option<bool>| x == Some(false);
    let (avd, state) = (for_what == Use::Avd, for_what == Use::State);
    if avd || state {
        match v.locks {
            Some(Locks::Refused) => {
                let what = if avd {
                    "file locks don't work there, so simee starts no device there: two emulators could corrupt its disks"
                } else {
                    "file locks don't work there: two simee processes could overwrite each other's records"
                };
                add("volume_locks", Level::Fail, what);
            }
            Some(Locks::Shared) => {
                add("volume_locks", Level::Fail, "a file lock there keeps nobody out, so two writers could corrupt a file");
            }
            _ => {}
        }
        if no(v.rename) {
            add("volume_rename", Level::Fail, "a rename there doesn't replace a file, so files can't be saved safely");
        }
        if no(v.fsync) {
            add("volume_fsync", Level::Warn, "it can't be told to write to the disk now, so a crash can lose the last changes");
        }
        if no(v.modes) {
            let what = if avd {
                "files there can't be made private: other users of this machine can read the devices' data"
            } else {
                "files there can't be made private: other users of this machine can read simee's tokens"
            };
            add("volume_modes", Level::Warn, what);
        }
    }
    if avd {
        if v.network == Some(true) {
            add("volume_network", Level::Warn, "it is on the network: run its devices from one machine only");
        }
        if no(v.sockets) {
            let what = "Unix sockets can't be made there: a device's screen is served from simee's run directory instead, and a camera can't show another device's screen";
            add("volume_sockets", Level::Warn, what);
        }
        if no(v.holes) {
            add("volume_holes", Level::Warn, "it keeps no holes, so every disk takes its full size at once");
        } else if no(v.punch) {
            add("volume_punch", Level::Info, "space a device frees isn't given back there");
        }
        if no(v.clones) {
            let what = format!("it can't clone files, so a device made from another copies its disks{}", copy_cost(v));
            add("volume_clones", Level::Info, &what);
        }
    }
    if matches!(for_what, Use::Sdk | Use::Cache) && no(v.exec) {
        add("volume_exec", Level::Fail, "it is mounted `noexec`, so no program there can run: mount it without that option");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn good() -> Volume {
        let yes = Some(true);
        Volume {
            path: "/v".into(),
            kind: Some("apfs".into()),
            network: Some(false),
            free_bytes: Some(1),
            clones: yes,
            holes: yes,
            punch: yes,
            locks: Some(Locks::Work),
            sockets: yes,
            exec: yes,
            modes: yes,
            case_sensitive: yes,
            rename: yes,
            fsync: yes,
            write_bytes_per_s: None,
            largest_device: None,
            problem: None,
        }
    }

    #[test]
    fn a_file_system_with_everything_or_that_could_not_be_tried_has_no_complaint() {
        for u in [Use::Avd, Use::Sdk, Use::State, Use::Cache] {
            assert_eq!(findings(u, &good()), []);
            assert_eq!(findings(u, &Volume { path: "/v".into(), ..Volume::default() }), [], "what wasn't measured isn't missing");
        }
        let v = Volume { problem: Some("permission denied".into()), ..good() };
        let f = findings(Use::Avd, &v);
        assert_eq!((f.len(), f[0].id, f[0].status), (1, "volume_untried", Level::Info));
    }

    #[test]
    fn a_copied_device_has_its_size_and_time_where_they_are_known() {
        let text = |bytes, speed| {
            let largest_device = Some(DeviceSize { name: "Pixel".into(), bytes });
            let v = Volume { clones: Some(false), largest_device, write_bytes_per_s: speed, ..good() };
            findings(Use::Avd, &v).remove(0).finding
        };
        let ends = |t: String, end: &str| assert!(t.ends_with(end), "{t}");
        ends(text(5_230_000_000, Some(100_000_000)), "copies its disks: 5.2 GB for one like `Pixel`, about 53 s");
        ends(text(5_230_000_000, Some(20_000_000)), "about 5 min");
        ends(text(100_000_000, Some(500_000_000)), "0.1 GB for one like `Pixel`, about a second");
        ends(text(5_230_000_000, None), "5.2 GB for one like `Pixel`");
        ends(text(0, Some(1)), "copies its disks");
    }

    #[test]
    fn each_missing_part_is_named_where_it_matters() {
        let no = Some(false);
        let v = good();
        let rows = [
            (Volume { locks: Some(Locks::Refused), ..v.clone() }, "volume_locks", vec![(Use::Avd, Level::Fail), (Use::State, Level::Fail)]),
            (Volume { locks: Some(Locks::Shared), ..v.clone() }, "volume_locks", vec![(Use::Avd, Level::Fail), (Use::State, Level::Fail)]),
            (Volume { rename: no, ..v.clone() }, "volume_rename", vec![(Use::Avd, Level::Fail), (Use::State, Level::Fail)]),
            (Volume { fsync: no, ..v.clone() }, "volume_fsync", vec![(Use::Avd, Level::Warn), (Use::State, Level::Warn)]),
            (Volume { sockets: no, ..v.clone() }, "volume_sockets", vec![(Use::Avd, Level::Warn)]),
            (Volume { modes: no, ..v.clone() }, "volume_modes", vec![(Use::Avd, Level::Warn), (Use::State, Level::Warn)]),
            (Volume { network: Some(true), ..v.clone() }, "volume_network", vec![(Use::Avd, Level::Warn)]),
            (Volume { holes: no, punch: no, ..v.clone() }, "volume_holes", vec![(Use::Avd, Level::Warn)]),
            (Volume { punch: no, ..v.clone() }, "volume_punch", vec![(Use::Avd, Level::Info)]),
            (Volume { clones: no, ..v.clone() }, "volume_clones", vec![(Use::Avd, Level::Info)]),
            (Volume { exec: no, ..v }, "volume_exec", vec![(Use::Sdk, Level::Fail), (Use::Cache, Level::Fail)]),
        ];
        for (v, id, wanted) in rows {
            let mut got = Vec::new();
            for u in [Use::Avd, Use::Sdk, Use::State, Use::Cache] {
                for f in findings(u, &v) {
                    assert_eq!((f.area, f.id), ("volume", id));
                    assert_eq!(f.fix.is_some(), f.status >= Level::Warn, "{f:?}");
                    assert!(f.finding.contains("(/v, apfs): "), "{f:?}");
                    got.push((u, f.status));
                }
            }
            assert_eq!(got, wanted, "{id}");
        }
    }
}
