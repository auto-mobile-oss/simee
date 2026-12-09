//! Read-only advice on the simulator runtimes `storage` lists (#2752): runtimes no device uses, a
//! universal runtime on an arm64 host (the x86_64 slices it carries), mounted runtime images
//! `simctl runtime list` doesn't show, and dyld caches left by a macOS build that is no longer
//! running. Pure: the caller reads `simctl runtime list -j`, `mount`, `df -k` and the cache
//! directory (`simctl runtime list -j` parses in [`crate::apple_runtime`]), and this decides. It suggests and never deletes.

use std::collections::{BTreeMap, BTreeSet};

use crate::apple_runtime::Runtime;
use crate::platform::AppleOs;
use serde::Serialize;

/// Share of a universal iOS image the x86_64 slices take: 2.6 of 10.6 GB, measured on iOS 26.5
/// (5315 fat binaries, 5.79 GB of x86_64 slices in 22.8 GB mounted, at the image's 0.445 ratio).
/// An estimate for other runtimes, and said to be one.
pub const X86_64_SHARE: f64 = 2.6 / 10.6;

/// A mounted runtime image: where, and what the mounted filesystem holds (`df -k`'s used column:
/// the expanded filesystem, not the image on disk, which is about 0.445 of it for a sealed volume).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub path: String,
    pub bytes: Option<u64>,
}

impl Mount {
    /// A bundle's own mount (`Cryptex/Images/bundle/*`): its used bytes are about the image on disk.
    fn bundle(&self) -> bool {
        self.path.starts_with(BUNDLES)
    }

    /// A volume mounted out of a bundle.
    fn volume(&self) -> bool {
        self.path.starts_with(VOLUMES)
    }
}

const VOLUMES: &str = "/Library/Developer/CoreSimulator/Volumes/";
const BUNDLES: &str = "/Library/Developer/CoreSimulator/Cryptex/Images/bundle/";

/// Whether a mount point is a simulator runtime's: CoreSimulator's volumes and image bundles, or
/// a cryptex of a `SimulatorRuntime` asset.
fn runtime_mount(path: &str) -> bool {
    path.starts_with(VOLUMES)
        || path.starts_with(BUNDLES)
        || (path.contains("/com.apple.security.cryptexd/mnt/") && path.contains("SimulatorRuntime"))
}

/// The runtime mounts in `mount`'s listing (`<device> on <path> (<options>)`).
pub fn parse_mounts(mount_output: &str) -> Vec<String> {
    mount_output
        .lines()
        .filter_map(|l| l.split_once(" on ").map(|(_, rest)| rest))
        .filter_map(|rest| rest.rsplit_once(" (").map(|(path, _)| path.trim()))
        .filter(|p| runtime_mount(p))
        .map(str::to_owned)
        .collect()
}

/// `df -k`: used bytes by mount point (the last columns are capacity, `Mounted on`; the mount
/// point may hold spaces, so it is everything after the capacity percentage).
pub fn parse_df(df_output: &str) -> BTreeMap<String, u64> {
    let mut out = BTreeMap::new();
    for line in df_output.lines().skip(1) {
        let fields: Vec<&str> = line.split_whitespace().collect();
        // Filesystem, 1024-blocks, Used, Available, Capacity, [iused, ifree, %iused,] Mounted on.
        let Some(pct) = fields.iter().position(|f| f.ends_with('%') && f.len() > 1 && f[..f.len() - 1].bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        // Used is two columns before Capacity, whatever the filesystem's name holds (`map auto_home`).
        let Some(used) = pct.checked_sub(2).and_then(|i| fields.get(i)).and_then(|u| u.parse::<u64>().ok()) else { continue };
        let point = fields.get(pct + 4..).map(|p| p.join(" ")).filter(|p| !p.is_empty());
        let Some(point) = point else { continue };
        out.insert(point, used * 1024);
    }
    out
}

/// A runtime mount with its used bytes, from `mount` and `df -k`.
pub fn mounts(mount_output: &str, df_output: &str) -> Vec<Mount> {
    let used = parse_df(df_output);
    parse_mounts(mount_output).into_iter().map(|path| Mount { bytes: used.get(&path).copied(), path }).collect()
}

/// A directory under `Caches/dyld`, named for the macOS build whose cache it holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DyldCache {
    pub build: String,
    pub bytes: Option<u64>,
}

/// What the host reports, all read-only.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub images: Vec<Runtime>,
    pub mounts: Vec<Mount>,
    /// Devices per runtime identifier, over every device set.
    pub devices: BTreeMap<String, usize>,
    /// A device set couldn't be listed, so a runtime with no counted device may still have one:
    /// `no_devices` is then not said.
    pub devices_unknown: bool,
    pub dyld_caches: Vec<DyldCache>,
    /// `sw_vers -buildVersion`; `None`: not read, so no cache is called stale.
    pub macos_build: Option<String>,
    /// Whether the host is arm64.
    pub arm64_host: bool,
}

/// One suggestion. `how` is a command the user may run; nothing here runs it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Advice {
    /// `no_devices`, `universal`, `unlisted_mount` or `stale_dyld_cache`.
    pub kind: &'static str,
    pub title: String,
    /// What it takes on disk (an estimate for `universal`: see `estimate`; for `unlisted_mount`
    /// only the bundles' own, see `mounted_bytes`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    /// What the mounted filesystems hold (`unlisted_mount`): larger than the image on disk, so not
    /// what removing it frees.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mounted_bytes: Option<u64>,
    pub estimate: bool,
    /// Another kind of advice naming the same runtimes: their bytes are not additive.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overlaps: Option<&'static str>,
    /// The images, mount points or cache builds it is about.
    pub ids: Vec<String>,
    pub how: String,
}

/// A GB figure for a title.
fn gb(b: u64) -> String {
    format!("{:.1} GB", b as f64 / 1e9)
}

fn sum(it: impl Iterator<Item = Option<u64>>) -> Option<u64> {
    it.fold(None, |acc, b| match (acc, b) {
        (a, None) => a,
        (a, Some(b)) => Some(a.unwrap_or(0) + b),
    })
}

/// The advice for `facts`, most bytes first within each kind; empty when there is none.
pub fn advise(facts: &Facts) -> Vec<Advice> {
    let mut out = Vec::new();
    let no_devices: Vec<&Runtime> = if facts.devices_unknown {
        Vec::new()
    } else {
        facts.images.iter().filter(|i| facts.devices.get(&i.runtime_id).copied().unwrap_or(0) == 0).collect()
    };
    if !no_devices.is_empty() {
        let bytes = sum(no_devices.iter().map(|i| i.bytes));
        out.push(Advice {
            kind: "no_devices",
            title: format!(
                "{} runtime{} no device uses{}",
                no_devices.len(),
                if no_devices.len() == 1 { "" } else { "s" },
                bytes.map_or(String::new(), |b| format!(" ({})", gb(b)))
            ),
            bytes,
            mounted_bytes: None,
            estimate: false,
            overlaps: None,
            ids: no_devices.iter().map(|i| i.label()).collect(),
            how: "`reclaim {orphaned: true, kinds: [runtime]}` plans their removal; lanes may still create devices on them, so it is a policy choice".into(),
        });
    }
    if facts.arm64_host {
        for i in facts.images.iter().filter(|i| i.universal()) {
            let Some(total) = i.bytes else { continue };
            let slices = (total as f64 * X86_64_SHARE) as u64;
            let label = i.label();
            let platform = i.os.map_or("iOS", AppleOs::label);
            out.push(Advice {
                kind: "universal",
                title: format!("{label} is universal: about {} of its {} image is x86_64 an arm64 host never runs (estimate)", gb(slices), gb(total)),
                bytes: Some(slices),
                mounted_bytes: None,
                estimate: true,
                overlaps: no_devices.iter().any(|n| n.image_id == i.image_id).then_some("no_devices"),
                ids: vec![label],
                how: format!(
                    "an arm64 variant, if Apple publishes one for this build: `xcodebuild -downloadPlatform {platform} -buildVersion <version> -architectureVariant arm64`"
                ),
            });
        }
    }
    let known: BTreeSet<&str> =
        facts.images.iter().flat_map(|i| [i.mount_path.as_deref(), i.parent_mount_path.as_deref()]).flatten().collect();
    let mut unlisted: Vec<&Mount> = facts.mounts.iter().filter(|m| !known.contains(m.path.as_str())).collect();
    // A bundle's volume is mounted from the bundle: counting both counts one image twice (and the
    // volume's used bytes are the expanded filesystem). The bundle's own mount stands for it.
    if unlisted.iter().any(|m| m.bundle()) {
        unlisted.retain(|m| !m.volume());
    }
    if !unlisted.is_empty() {
        let on_disk = sum(unlisted.iter().filter(|m| m.bundle()).map(|m| m.bytes));
        let mounted = sum(unlisted.iter().filter(|m| !m.bundle()).map(|m| m.bytes));
        let size = match (on_disk, mounted) {
            (Some(d), Some(m)) => format!(" ({}, and {} mounted)", gb(d), gb(m)),
            (Some(d), None) => format!(" ({})", gb(d)),
            (None, Some(m)) => format!(" ({} mounted)", gb(m)),
            (None, None) => String::new(),
        };
        out.push(Advice {
            kind: "unlisted_mount",
            title: format!(
                "{} mounted runtime image{} `simctl runtime list` doesn't show{size}",
                unlisted.len(),
                if unlisted.len() == 1 { "" } else { "s" },
            ),
            bytes: on_disk,
            mounted_bytes: mounted,
            estimate: false,
            overlaps: None,
            ids: unlisted.iter().map(|m| m.path.clone()).collect(),
            how: "their assets live under SIP-protected /System/Library/AssetsV2, outside `simctl runtime delete` and this tool".into(),
        });
    }
    if let Some(running) = &facts.macos_build {
        let stale: Vec<&DyldCache> = facts.dyld_caches.iter().filter(|c| &c.build != running).collect();
        if !stale.is_empty() {
            let bytes = sum(stale.iter().map(|c| c.bytes));
            out.push(Advice {
                kind: "stale_dyld_cache",
                title: format!(
                    "dyld cache{} for macOS build{} no longer running{}",
                    if stale.len() == 1 { "" } else { "s" },
                    if stale.len() == 1 { "" } else { "s" },
                    bytes.map_or(String::new(), |b| format!(" ({})", gb(b)))
                ),
                bytes,
                mounted_bytes: None,
                estimate: false,
                overlaps: None,
                ids: stale.iter().map(|c| c.build.clone()).collect(),
                how: format!("/Library/Developer/CoreSimulator/Caches/dyld/<build> is keyed by macOS build; this host runs {running}"),
            });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apple_runtime::parse_runtimes;

    const RUNTIMES: &str = r#"{
      "A": {"build":"22G86","identifier":"A","mountPath":"/Library/Developer/CoreSimulator/Volumes/iOS_22G86",
            "parentMountPath":"/Library/Developer/CoreSimulator/Cryptex/Images/bundle/SimRuntimeBundle-2CED",
            "platformIdentifier":"com.apple.platform.iphonesimulator","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.iOS-18-6",
            "sizeBytes":8838255185,"supportedArchitectures":["x86_64","arm64"],"version":"18.6"},
      "B": {"build":"24S118","identifier":"B","mountPath":"/private/var/run/com.apple.security.cryptexd/mnt/com.apple.WatchOS.SimulatorRuntime-v24.19.118.0.AxHUBg",
            "platformIdentifier":"com.apple.platform.watchsimulator","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.watchOS-27-2",
            "sizeBytes":3856669156,"supportedArchitectures":["arm64"],"version":"27.2"}
    }"#;

    const MOUNT: &str = "\
/dev/disk1s1 on / (apfs, sealed, local, read-only, journaled)
/dev/disk19s1 on /Library/Developer/CoreSimulator/Volumes/iOS_22G86 (apfs, sealed, local, nodev, nosuid, read-only)
/dev/disk9s1 on /Library/Developer/CoreSimulator/Cryptex/Images/bundle/SimRuntimeBundle-2CED (apfs, local, nodev)
/dev/disk15s1 on /private/var/run/com.apple.security.cryptexd/mnt/com.apple.WatchOS.SimulatorRuntime-v24.19.118.0.AxHUBg (apfs, sealed)
/dev/disk13s1 on /private/var/run/com.apple.security.cryptexd/mnt/com.apple.iPhoneOS.SimulatorRuntime-v24.2.91016.19.xSIzsJ (apfs, sealed)
/dev/disk17s1 on /private/var/run/com.apple.security.cryptexd/mnt/com.apple.XROS.SimulatorRuntime-v24.14.120.0.rxZSkJ (apfs, sealed)
";

    const DF: &str = "\
Filesystem     1024-blocks      Used Available Capacity iused ifree %iused  Mounted on
/dev/disk1s1     994662584  11000000 400000000     3%  1 2 0%   /
/dev/disk13s1     12000000   5800000         0   100%  1 2 0%   /private/var/run/com.apple.security.cryptexd/mnt/com.apple.iPhoneOS.SimulatorRuntime-v24.2.91016.19.xSIzsJ
/dev/disk17s1      6000000   5800000         0   100%  1 2 0%   /private/var/run/com.apple.security.cryptexd/mnt/com.apple.XROS.SimulatorRuntime-v24.14.120.0.rxZSkJ
";

    fn facts() -> Facts {
        Facts {
            images: parse_runtimes(RUNTIMES).expect("fixture"),
            mounts: mounts(MOUNT, DF),
            devices: BTreeMap::from([("com.apple.CoreSimulator.SimRuntime.watchOS-27-2".to_owned(), 2)]),
            devices_unknown: false,
            dyld_caches: vec![
                DyldCache { build: "25G83".into(), bytes: Some(3_000_000_000) },
                DyldCache { build: "25F71".into(), bytes: Some(2_900_000_000) },
            ],
            macos_build: Some("25G83".into()),
            arm64_host: true,
        }
    }

    fn of<'a>(advice: &'a [Advice], kind: &str) -> Option<&'a Advice> {
        advice.iter().find(|a| a.kind == kind)
    }

    #[test]
    fn the_list_and_the_mounts_parse() {
        let images = parse_runtimes(RUNTIMES).expect("fixture");
        assert_eq!(images.len(), 2);
        let ios = images.iter().find(|i| i.build == "22G86").expect("iOS");
        assert_eq!(ios.label(), "iOS 18.6 (22G86)");
        assert!(ios.universal() && !images.iter().find(|i| i.build == "24S118").expect("watch").universal());
        let m = mounts(MOUNT, DF);
        assert_eq!(m.len(), 5, "the root volume is not a runtime mount: {m:?}");
        assert_eq!(m.iter().find(|m| m.path.contains("XROS")).and_then(|m| m.bytes), Some(5_800_000 * 1024));
    }

    #[test]
    fn a_universal_runtime_on_arm64_costs_its_x86_64_share() {
        let a = advise(&facts());
        let u = of(&a, "universal").expect("universal");
        assert_eq!(u.ids, ["iOS 18.6 (22G86)"]);
        assert!(u.estimate);
        let b = u.bytes.expect("bytes");
        assert!((2_000_000_000..2_300_000_000).contains(&b), "{b}");
        let mut x86 = facts();
        x86.arm64_host = false;
        assert!(of(&advise(&x86), "universal").is_none(), "an Intel host runs those slices");
    }

    #[test]
    fn mounts_the_list_omits_are_named_with_their_bytes() {
        let a = advise(&facts());
        let m = of(&a, "unlisted_mount").expect("unlisted");
        assert_eq!(m.ids.len(), 2, "{:?}", m.ids);
        assert!(m.ids.iter().any(|p| p.contains("iPhoneOS")) && m.ids.iter().any(|p| p.contains("XROS")));
        // Cryptex mounts hold the expanded filesystem: said as mounted bytes, never as disk bytes.
        assert_eq!((m.bytes, m.mounted_bytes), (None, Some(2 * 5_800_000 * 1024)));
        assert!(m.title.contains("mounted)"), "{}", m.title);
        // The listed image's own volume and its bundle parent are not unlisted.
        assert!(!m.ids.iter().any(|p| p.contains("iOS_22G86") || p.contains("SimRuntimeBundle") || p.contains("WatchOS")));
    }

    #[test]
    fn an_unlisted_bundle_counts_once_and_its_volume_is_dropped() {
        let mount = "\
/dev/disk9s1 on /Library/Developer/CoreSimulator/Cryptex/Images/bundle/SimRuntimeBundle-AAAA (apfs, local, nodev)
/dev/disk19s1 on /Library/Developer/CoreSimulator/Volumes/iOS_23F77 (apfs, sealed, local, nodev, nosuid, read-only)
";
        let df = "\
Filesystem     1024-blocks      Used Available Capacity iused ifree %iused  Mounted on
/dev/disk9s1      9000000   8400000         0   100%  1 2 0%   /Library/Developer/CoreSimulator/Cryptex/Images/bundle/SimRuntimeBundle-AAAA
/dev/disk19s1    23000000  22400000         0   100%  1 2 0%   /Library/Developer/CoreSimulator/Volumes/iOS_23F77
";
        let f = Facts { mounts: mounts(mount, df), arm64_host: true, ..Facts::default() };
        let a = advise(&f);
        let m = of(&a, "unlisted_mount").expect("unlisted");
        assert_eq!(m.ids, ["/Library/Developer/CoreSimulator/Cryptex/Images/bundle/SimRuntimeBundle-AAAA"]);
        assert_eq!((m.bytes, m.mounted_bytes), (Some(8_400_000 * 1024), None));
        assert!(m.title.starts_with("1 mounted runtime image "), "{}", m.title);
        // A volume on its own is only known by what it holds mounted.
        let lone = Facts { mounts: mounts(mount.lines().nth(1).expect("volume"), df), ..Facts::default() };
        let a = advise(&lone);
        let m = of(&a, "unlisted_mount").expect("unlisted");
        assert_eq!((m.bytes, m.mounted_bytes), (None, Some(22_400_000 * 1024)));
        assert!(m.title.contains("22.9 GB mounted"), "{}", m.title);
    }

    #[test]
    fn a_filesystem_name_with_a_space_does_not_shift_used() {
        let df = "\
Filesystem     1024-blocks      Used Available Capacity iused ifree %iused  Mounted on
map auto_home            0         0         0   100%  0 0 100%   /System/Volumes/Data/home
/dev/disk19s1     23000000  22400000         0   100%  1 2 0%   /Library/Developer/CoreSimulator/Volumes/iOS_23F77
";
        let used = parse_df(df);
        assert_eq!(used["/System/Volumes/Data/home"], 0);
        assert_eq!(used["/Library/Developer/CoreSimulator/Volumes/iOS_23F77"], 22_400_000 * 1024);
    }

    #[test]
    fn the_real_list_parses_into_advice_with_each_runtimes_platform() {
        let images = parse_runtimes(include_str!("../testdata/simctl-runtime-list-xcode27.2.json")).expect("fixture");
        let mut f = Facts { images, arm64_host: true, ..Facts::default() };
        let a = advise(&f);
        let none = of(&a, "no_devices").expect("no devices");
        assert_eq!(none.ids.len(), 12, "{:?}", none.ids);
        assert!(none.ids.iter().any(|l| l.starts_with("tvOS 27.0 (24J360)")), "{:?}", none.ids);
        let u: Vec<&Advice> = a.iter().filter(|x| x.kind == "universal").collect();
        assert!(!u.is_empty());
        for x in &u {
            let platform = x.ids[0].split(' ').next().expect("platform");
            assert!(x.how.contains(&format!("-downloadPlatform {platform} ")), "{}", x.how);
            assert_eq!(x.overlaps, Some("no_devices"), "no device uses it here: the bytes are not additive");
        }
        f.devices_unknown = true;
        assert!(of(&advise(&f), "no_devices").is_none(), "a device set that couldn't be listed makes no_devices a guess");
        assert!(of(&advise(&f), "universal").is_some_and(|x| x.overlaps.is_none()));
    }

    #[test]
    fn runtimes_with_no_device_are_listed_and_the_ones_in_use_are_not() {
        let a = advise(&facts());
        let n = of(&a, "no_devices").expect("no devices");
        assert_eq!(n.ids, ["iOS 18.6 (22G86)"]);
        assert_eq!(n.bytes, Some(8_838_255_185));
        assert!(n.title.starts_with("1 runtime no device uses"), "{}", n.title);
    }

    #[test]
    fn only_a_cache_of_another_macos_build_is_stale() {
        let a = advise(&facts());
        let c = of(&a, "stale_dyld_cache").expect("stale");
        assert_eq!(c.ids, ["25F71"]);
        assert_eq!(c.bytes, Some(2_900_000_000));
        let mut unknown = facts();
        unknown.macos_build = None;
        assert!(of(&advise(&unknown), "stale_dyld_cache").is_none(), "an unread macOS build calls nothing stale");
    }

    #[test]
    fn a_host_with_nothing_to_say_says_nothing() {
        assert!(advise(&Facts { arm64_host: true, ..Facts::default() }).is_empty());
    }
}
