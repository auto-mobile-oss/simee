//! An installed simulator runtime as `xcrun simctl runtime list -j` prints it, parsed (#865):
//! what [`crate::runtime_why`] matches an unavailable runtime against and what
//! `simee-apple-tooling`'s inventory lists. Pure: the caller runs the command; the fixture from one
//! Mac (Xcode 27.2) in `testdata/` tests it on every host.

use serde_json::Value;

use crate::platform::AppleOs;
use crate::support::Version;

/// The OS a platform identifier names: a runtime's `platformIdentifier`
/// (`com.apple.platform.iphonesimulator`) or an SDK's `platform` (`com.apple.platform.iphoneos`).
pub fn os_of_platform(id: &str) -> Option<AppleOs> {
    Some(match id.strip_prefix("com.apple.platform.")? {
        "iphonesimulator" | "iphoneos" => AppleOs::Ios,
        "appletvsimulator" | "appletvos" => AppleOs::TvOs,
        "watchsimulator" | "watchos" => AppleOs::WatchOs,
        "xrsimulator" | "xros" => AppleOs::VisionOs,
        _ => return None,
    })
}

/// An ISO 8601 UTC time as simctl prints it (`2026-11-29T20:32:55Z`), in Unix seconds.
pub fn unix_time(iso: &str) -> Option<u64> {
    let (date, time) = iso.trim().strip_suffix('Z')?.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.split('.').next()?.split(':').map(|p| p.parse::<i64>().ok());
    let (h, min, s) = (t.next()??, t.next()??, t.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&day) || h > 23 || min > 59 || s > 60 {
        return None;
    }
    // Days from 1970-01-01 to the date (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + h * 3600 + min * 60 + s).ok()
}

/// A non-empty string field of a JSON object.
pub fn text(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// A dotted version, a missing part zero: `27.2` sorts before `27.2.1`, `26.10` after `26.9`.
pub fn version_of(text: &str) -> Option<Version> {
    Version::parse(text.splitn(4, '.').take(3).collect::<Vec<_>>().join(".").as_str())
}

/// One installed simulator runtime (`simctl runtime list -j`: disk images, not runtimes bundled in
/// an older Xcode).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Runtime {
    /// The disk image's identifier (a UUID), what `simctl runtime delete` takes.
    pub image_id: String,
    /// `com.apple.CoreSimulator.SimRuntime.iOS-27-2`: what devices name.
    pub runtime_id: String,
    pub os: Option<AppleOs>,
    pub version: String,
    pub build: String,
    /// `Ready`, or what simctl says instead (`Unusable`, ...).
    pub state: String,
    pub deletable: bool,
    pub bytes: Option<u64>,
    pub last_used_unix: Option<u64>,
    /// `arm64`, `x86_64`: the slices the image's binaries carry.
    pub supported_architectures: Vec<String>,
    /// Where the image is mounted.
    pub mount_path: Option<String>,
    /// Where a bundle-backed image's parent is mounted.
    pub parent_mount_path: Option<String>,
    /// `Disk Image`, `Patchable Cryptex Disk Image`, ...
    pub kind: Option<String>,
    /// Where the image is: a `.dmg`, or a MobileAsset's `AssetData` folder.
    pub path: Option<String>,
}

impl Runtime {
    /// `iOS 18.6 (22G86)`.
    pub fn label(&self) -> String {
        format!("{} {} ({})", self.os.map_or("runtime", AppleOs::label), self.version, self.build)
    }

    /// Carries x86_64 next to arm64.
    pub fn universal(&self) -> bool {
        let has = |a: &str| self.supported_architectures.iter().any(|x| x == a);
        has("x86_64") && has("arm64")
    }

    /// Whether the runtime is built for one device model: its identifier carries the model after
    /// the version (`...SimRuntime.iOS-27-2-iPhone19-4`), where a general one ends at the version.
    pub fn device_specific(&self) -> bool {
        let name = self.runtime_id.rsplit('.').next().unwrap_or_default();
        name.split('-').skip(1).any(|part| part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()))
    }
}

/// `simctl runtime list -j`, ordered by OS, then version and build.
pub fn parse_runtimes(json: &str) -> Result<Vec<Runtime>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("simctl runtime list -j: {e}"))?;
    let map = v.as_object().ok_or("simctl runtime list -j: not an object")?;
    let mut out: Vec<Runtime> = map
        .iter()
        .map(|(key, r)| Runtime {
            image_id: text(r, "identifier").unwrap_or_else(|| key.clone()),
            runtime_id: text(r, "runtimeIdentifier").unwrap_or_default(),
            os: r.get("platformIdentifier").and_then(Value::as_str).and_then(os_of_platform),
            version: text(r, "version").unwrap_or_default(),
            build: text(r, "build").unwrap_or_default(),
            state: text(r, "state").unwrap_or_default(),
            deletable: r.get("deletable").and_then(Value::as_bool).unwrap_or(false),
            bytes: r.get("sizeBytes").and_then(Value::as_u64),
            last_used_unix: r.get("lastUsedAt").and_then(Value::as_str).and_then(unix_time),
            supported_architectures: r
                .get("supportedArchitectures")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned))
                .collect(),
            mount_path: text(r, "mountPath"),
            parent_mount_path: text(r, "parentMountPath"),
            kind: text(r, "kind"),
            path: text(r, "path"),
        })
        .collect();
    out.sort_by(|a, b| {
        let key = |r: &Runtime| (r.os.map(AppleOs::label), version_of(&r.version), r.build.clone());
        key(a).cmp(&key(b))
    });
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RUNTIMES: &str = include_str!("../testdata/simctl-runtime-list-xcode27.2.json");

    #[test]
    fn iso_times_read_as_unix_seconds() {
        assert_eq!(unix_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix_time("2026-11-29T20:32:55Z"), Some(1_795_984_375));
        assert_eq!(unix_time("2000-02-29T12:00:00.5Z"), Some(951_825_600));
        assert_eq!(unix_time("2026-13-01T00:00:00Z"), None);
        assert_eq!(unix_time("2026-11-29 20:32:55"), None);
    }

    #[test]
    fn runtimes_parse_from_this_macs_list() {
        let r = parse_runtimes(RUNTIMES).expect("fixture");
        assert_eq!(r.len(), 12);
        assert_eq!(r.iter().map(|r| r.bytes.unwrap_or(0)).sum::<u64>(), 77_045_772_687);
        let tv: Vec<(&str, &str)> =
            r.iter().filter(|r| r.os == Some(AppleOs::TvOs)).map(|r| (r.version.as_str(), r.build.as_str())).collect();
        assert_eq!(tv, [("26.5", "23L470"), ("27.0", "24J360"), ("27.2", "24K150")]);
        let ios: Vec<&str> = r.iter().filter(|r| r.os == Some(AppleOs::Ios)).map(|r| r.runtime_id.as_str()).collect();
        assert!(ios.contains(&"com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4"), "{ios:?}");
        assert!(r.iter().all(|r| r.state == "Ready" && r.deletable && r.last_used_unix.is_some()));
    }

    #[test]
    fn architectures_and_mounts_come_from_this_macs_list() {
        let r = parse_runtimes(RUNTIMES).expect("fixture");
        let universal: Vec<String> = r.iter().filter(|r| r.universal()).map(Runtime::label).collect();
        assert!(!universal.is_empty() && universal.iter().all(|l| l.contains('(')), "{universal:?}");
        assert!(r.iter().any(|r| !r.universal() && r.supported_architectures == ["arm64"]));
        assert!(r.iter().all(|r| r.mount_path.is_some()), "every image on this Mac is mounted");
        let watch = r.iter().find(|r| r.os == Some(AppleOs::WatchOs) && r.version == "27.2").expect("watchOS 27.2");
        assert_eq!(watch.label(), "watchOS 27.2 (24S118)");
        assert!(watch.mount_path.as_deref().is_some_and(|p| p.contains("WatchOS.SimulatorRuntime")));
    }
}
