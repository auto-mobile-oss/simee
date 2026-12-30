//! A project's `.simee/tooling.toml` (#3663): the Xcode, simulator runtimes and Android system
//! images the project needs, found by walking up from the working directory.
//!
//! ```toml
//! xcode = "27.2"
//! xcode_xip_sha256 = "<64 hex digits>"
//! runtimes = ["ios 27.2", "ios 18.6"]
//! android = ["36 google_apis"]
//! ```
//!
//! `xcode` also selects the Xcode simee uses in the project ([`crate::project_xcode`]), and
//! `xcode_xip_sha256` is the digest the pinned release's `.xip` must have when simee installs it there,
//! whichever release the project uses ([`crate::project_xcode::find_digest`]).
//!
//! Pure parsing plus a walk over a caller-supplied reader; `read_up` is the one file read. A
//! runtime a pin names is never offered to `tooling_cleanup` or `reclaim` ([`ProjectPins::keeps`]).
//! `.xcode-version` (#3662) stays supported: the file's `xcode` key is read with its parser.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use sim_core::platform::AppleOs;
use sim_core::support::Version;

use crate::xcode_version::{self, XcodePin};

/// The file's directory and name under a project root.
pub const DIR_NAME: &str = ".simee";
pub const FILE_NAME: &str = "tooling.toml";

/// One `runtimes` entry: an OS and either a release (`ios 18.6`) or a build (`ios 22G86`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimePin {
    /// The entry as written, trimmed.
    pub raw: String,
    pub os: AppleOs,
    pub target: RuntimeTarget,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeTarget {
    /// `18.6` names the 18.6 release and its patch builds (`18.6.1`); `18.6.1` names that one.
    Release(Version, usize),
    /// A build such as `22G86`, upper-cased.
    Build(String),
}

/// One `android` entry: an API level and optionally the image variant (`36 google_apis`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AndroidPin {
    pub raw: String,
    pub api: String,
    pub variant: Option<String>,
}

/// What a `tooling.toml` pins.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectPins {
    pub xcode: Option<XcodePin>,
    /// The SHA-256 of the pinned Xcode's `.xip`, 64 lower-case hex digits: of `xcode`, or without
    /// that of the `.xcode-version` beside the file.
    pub xcode_xip_sha256: Option<String>,
    pub runtimes: Vec<RuntimePin>,
    pub android: Vec<AndroidPin>,
    /// Keys this version doesn't know: kept, not an error, so a newer file still reads.
    pub unknown: Vec<String>,
}

/// Why a `tooling.toml` could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PinsError(pub String);

impl std::fmt::Display for PinsError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{DIR_NAME}/{FILE_NAME}: {}", self.0)
    }
}

impl std::error::Error for PinsError {}

const OSES: [AppleOs; 4] = [AppleOs::Ios, AppleOs::TvOs, AppleOs::WatchOs, AppleOs::VisionOs];

fn os_named(word: &str) -> Option<AppleOs> {
    Some(match word.to_ascii_lowercase().as_str() {
        // An iPad simulator runs the iOS runtime: the inventory reports it as "ios".
        "ios" | "ipados" => AppleOs::Ios,
        "tvos" => AppleOs::TvOs,
        "watchos" => AppleOs::WatchOs,
        "visionos" | "xros" => AppleOs::VisionOs,
        _ => return None,
    })
}

/// `ios 18.6`, `ios:18.6`, `iOS 22G86`.
fn runtime_pin(entry: &str) -> Result<RuntimePin, PinsError> {
    let raw = entry.trim();
    let bad = |why: &str| PinsError(format!("runtimes entry {raw:?} {why}: write it like \"ios 18.6\" or \"ios 22G86\""));
    let spaced = raw.replacen(':', " ", 1);
    let mut words = spaced.split_whitespace();
    let (Some(os), Some(rest), None) = (words.next(), words.next(), words.next()) else { return Err(bad("isn't an OS and a version")) };
    let os = os_named(os).ok_or_else(|| bad("names an OS simee doesn't know"))?;
    let target = match Version::parse(rest) {
        Some(v) => RuntimeTarget::Release(v, rest.split('.').count()),
        None if rest.len() >= 4
            && rest.as_bytes()[0].is_ascii_digit()
            && rest.bytes().all(|b| b.is_ascii_alphanumeric())
            && rest.bytes().any(|b| b.is_ascii_alphabetic()) =>
        {
            RuntimeTarget::Build(rest.to_ascii_uppercase())
        }
        None => return Err(bad("has neither a release nor a build")),
    };
    Ok(RuntimePin { raw: raw.to_owned(), os, target })
}

fn android_pin(entry: &str) -> Result<AndroidPin, PinsError> {
    let raw = entry.trim();
    let mut words = raw.split_whitespace();
    let api = words.next().filter(|a| a.bytes().all(|b| b.is_ascii_digit() || b == b'.') && !a.is_empty());
    let (Some(api), variant) = (api, words.next()) else {
        return Err(PinsError(format!("android entry {raw:?} doesn't start with an API level: write it like \"36 google_apis\"")));
    };
    if words.next().is_some() {
        return Err(PinsError(format!("android entry {raw:?} has more than an API level and a variant")));
    }
    Ok(AndroidPin { raw: raw.to_owned(), api: api.to_owned(), variant: variant.map(str::to_owned) })
}

fn strings(item: &toml_edit::Item, key: &str) -> Result<Vec<String>, PinsError> {
    let list = item.as_array().ok_or_else(|| PinsError(format!("{key} must be a list of strings")))?;
    list.iter().map(|v| v.as_str().map(str::to_owned).ok_or_else(|| PinsError(format!("{key} must be a list of strings")))).collect()
}

/// Parse the file's text. A bad entry fails the whole file: a pin read halfway would keep less
/// than the project asked for.
pub fn parse(text: &str) -> Result<ProjectPins, PinsError> {
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| PinsError(format!("isn't valid TOML: {e}")))?;
    let mut pins = ProjectPins::default();
    for (key, item) in doc.iter() {
        match key {
            "xcode" => {
                let s = item.as_str().ok_or_else(|| PinsError("xcode must be a string like \"27.2\"".into()))?;
                pins.xcode = Some(xcode_version::parse(s).map_err(|e| PinsError(format!("xcode: {e}")))?);
            }
            "xcode_xip_sha256" => {
                let s = item.as_str().map(str::trim).filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()));
                let s = s.ok_or_else(|| PinsError("xcode_xip_sha256 must be a string of 64 hex digits, a SHA-256".into()))?;
                pins.xcode_xip_sha256 = Some(s.to_ascii_lowercase());
            }
            "runtimes" => pins.runtimes = strings(item, key)?.iter().map(|e| runtime_pin(e)).collect::<Result<_, _>>()?,
            "android" => pins.android = strings(item, key)?.iter().map(|e| android_pin(e)).collect::<Result<_, _>>()?,
            other => pins.unknown.push(other.to_owned()),
        }
    }
    Ok(pins)
}

/// A pin file and where it was found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundPins {
    pub file: PathBuf,
    pub pins: Result<ProjectPins, PinsError>,
}

/// The nearest `.simee/tooling.toml` at or above `start`, up to the filesystem root; `read` gives
/// a file's text. `NotFound` goes on to the parent. A file that exists but can't be read or doesn't
/// parse stops the walk: it is the project's, and a parent's pins would protect the wrong runtimes.
pub fn find(start: &Path, read: impl Fn(&Path) -> std::io::Result<String>) -> Option<FoundPins> {
    start.ancestors().find_map(|dir| {
        let file = dir.join(DIR_NAME).join(FILE_NAME);
        match read(&file) {
            Ok(text) => Some(FoundPins { file, pins: parse(&text) }),
            Err(e) if xcode_version::is_absent(&e) => None,
            Err(e) => Some(FoundPins { file, pins: Err(PinsError(format!("couldn't be read: {e}"))) }),
        }
    })
}

/// [`find`] over the real filesystem.
pub fn read_up(start: &Path) -> Option<FoundPins> {
    find(start, xcode_version::read_small)
}

impl RuntimePin {
    /// Whether the pin names a runtime of `os`, `version` (`18.6`, `18.6.1`) and `build`.
    pub fn matches(&self, os: AppleOs, version: &str, build: &str) -> bool {
        if self.os != os {
            return false;
        }
        match &self.target {
            RuntimeTarget::Build(b) => b.eq_ignore_ascii_case(build),
            RuntimeTarget::Release(want, parts) => Version::parse(version).is_some_and(|have| {
                // `18.6` also names 18.6.1 (a patch build of the release); `18` names 18.x.
                match parts {
                    1 => have.major == want.major,
                    2 => (have.major, have.minor) == (want.major, want.minor),
                    _ => have == *want,
                }
            }),
        }
    }
}

impl ProjectPins {
    /// Why a cleanup must keep an inventory `sim_runtime` item (its `platform`, `version` and
    /// `revision`), or `None` when no pin names it.
    pub fn keeps(&self, item: &Value) -> Option<String> {
        let os = OSES.into_iter().find(|o| item["platform"].as_str() == Some(o.as_str()))?;
        let (version, build) = (item["version"].as_str().unwrap_or_default(), item["revision"].as_str().unwrap_or_default());
        self.runtimes
            .iter()
            .find(|p| p.matches(os, version, build))
            .map(|p| format!("pinned by the project's {DIR_NAME}/{FILE_NAME} ({:?}): remove the entry to release it", p.raw))
    }
}

impl ProjectPins {
    /// Where the host stands against the pins, from `tooling_inventory`'s items (`xcode` items'
    /// `revision`, `sim_runtime` items' `platform`, `version` and `revision`): per pinned runtime
    /// `installed` or `missing` (with the `simee tooling stage` that fetches it), the pinned Xcode
    /// `match` or `missing`, and `drift`, how many pins are unmet. Android pins are listed as
    /// `unchecked`: their images are the Android inventory's, not read here. `named` says whether the
    /// command has to name the OS in `--os`, because the host limits itself to others (#6185).
    pub fn drift(&self, items: &[Value], named: &dyn Fn(AppleOs) -> bool) -> Value {
        let mut unmet = 0usize;
        let runtimes: Vec<Value> = self
            .runtimes
            .iter()
            .map(|p| {
                let have: Vec<String> = items
                    .iter()
                    .filter(|i| i["kind"] == "sim_runtime")
                    .filter(|i| {
                        OSES.into_iter().find(|o| i["platform"].as_str() == Some(o.as_str())).is_some_and(|os| {
                            p.matches(os, i["version"].as_str().unwrap_or_default(), i["revision"].as_str().unwrap_or_default())
                        })
                    })
                    .map(|i| format!("{} ({})", i["version"].as_str().unwrap_or("?"), i["revision"].as_str().unwrap_or("?")))
                    .collect();
                if have.is_empty() {
                    unmet += 1;
                    let target = match &p.target {
                        RuntimeTarget::Release(v, 1) => v.major.to_string(),
                        RuntimeTarget::Release(v, 2) => format!("{}.{}", v.major, v.minor),
                        RuntimeTarget::Release(v, _) => format!("{}.{}.{}", v.major, v.minor, v.patch),
                        RuntimeTarget::Build(b) => b.clone(),
                    };
                    let os = p.os.as_str();
                    let limit = if named(p.os) { format!(" --os {os}") } else { String::new() };
                    json!({"pin": p.raw, "status": "missing", "fix": format!("simee tooling stage --platform ios{limit} {os}:{target}")})
                } else {
                    json!({"pin": p.raw, "status": "installed", "installed": have})
                }
            })
            .collect();
        let xcode = self.xcode.as_ref().map(|pin| {
            let have: Vec<String> = items
                .iter()
                .filter(|i| i["kind"] == "xcode")
                .filter_map(|i| i["revision"].as_str())
                .filter(|r| {
                    Version::parse(r).is_some_and(|v| {
                        (v.major, v.minor) == (pin.version.major, pin.version.minor)
                            && (pin.version.patch == 0 || v.patch == pin.version.patch)
                    })
                })
                .map(str::to_owned)
                .collect();
            if have.is_empty() {
                unmet += 1;
                json!({"pin": pin.raw, "status": "missing", "fix": format!("xcodes install {}", pin.raw)})
            } else {
                json!({"pin": pin.raw, "status": "match", "installed": have})
            }
        });
        json!({
            "xcode": xcode,
            "runtimes": runtimes,
            "unchecked": (!self.android.is_empty()).then(|| self.android.iter().map(|a| a.raw.clone()).collect::<Vec<_>>()),
            "drift": unmet,
        })
    }
}

impl FoundPins {
    /// One sentence saying where the pins came from.
    pub fn explain(&self) -> String {
        match &self.pins {
            Ok(_) => self.file.display().to_string(),
            Err(e) => format!("{} ({})", self.file.display(), e.0),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::*;

    const FULL: &str =
        "xcode = \"27.2\"\nruntimes = [\"ios 27.2\", \"iOS:18.6\", \"tvos 22J5\"]\nandroid = [\"36 google_apis\", \"34\"]\nfuture = 1\n";

    #[test]
    fn a_full_file() {
        let p = parse(FULL).unwrap();
        assert_eq!(p.xcode.unwrap().version, Version::new(27, 2, 0));
        assert_eq!(p.runtimes.len(), 3);
        assert_eq!(p.runtimes[1].os, AppleOs::Ios);
        assert_eq!(p.runtimes[1].target, RuntimeTarget::Release(Version::new(18, 6, 0), 2));
        assert_eq!(p.runtimes[2].target, RuntimeTarget::Build("22J5".into()));
        assert_eq!(p.android[0], AndroidPin { raw: "36 google_apis".into(), api: "36".into(), variant: Some("google_apis".into()) });
        assert_eq!(p.android[1].variant, None);
        assert_eq!(p.unknown, ["future"]);
    }

    #[test]
    fn a_xip_digest_is_64_hex_digits_in_any_case() {
        let digest = |s: &str| parse(&format!("xcode = \"27.2\"\nxcode_xip_sha256 = {s}\n"));
        let p = digest(&format!("\"{}\"", "Ab".repeat(32))).unwrap();
        assert_eq!(p.xcode_xip_sha256, Some("ab".repeat(32)));
        assert!(p.xcode.is_some() && p.unknown.is_empty());
        for bad in ["\"\"".to_owned(), format!("\"{}\"", "a".repeat(63)), format!("\"{}\"", "g".repeat(64)), "12".to_owned()] {
            assert!(digest(&bad).unwrap_err().0.contains("64 hex digits"), "{bad}");
        }
    }

    #[test]
    fn an_empty_file_pins_nothing() {
        assert_eq!(parse("# nothing yet\n").unwrap(), ProjectPins::default());
    }

    #[test]
    fn bad_entries_fail_the_file_and_say_why() {
        let err = |t: &str| parse(t).unwrap_err().0;
        assert!(err("runtimes = [\"ios\"]").contains("isn't an OS and a version"));
        assert!(err("runtimes = [\"symbian 9\"]").contains("OS simee doesn't know"));
        assert!(err("runtimes = [\"ios latest\"]").contains("neither a release nor a build"));
        assert!(err("runtimes = \"ios 18\"").contains("list of strings"));
        assert!(err("runtimes = [1]").contains("list of strings"));
        assert!(err("android = [\"google_apis\"]").contains("API level"));
        assert!(err("android = [\"36 a b\"]").contains("more than"));
        assert!(err("xcode = 27").contains("string"));
        assert!(err("xcode = \"latest\"").contains("not a version"));
        assert!(err("xcode = [").contains("valid TOML"));
    }

    fn files<'a>(list: &'a [(&'a str, &'a str)]) -> impl Fn(&Path) -> std::io::Result<String> + 'a {
        move |p| list.iter().find(|(f, _)| Path::new(f) == p).map(|(_, t)| t.to_string()).ok_or_else(|| std::io::ErrorKind::NotFound.into())
    }

    #[test]
    fn the_nearest_file_wins_and_a_broken_one_stops_the_walk() {
        let read = files(&[("/w/.simee/tooling.toml", "xcode = \"15.4\""), ("/w/app/.simee/tooling.toml", "runtimes = [\"ios 18\"]")]);
        let f = find(Path::new("/w/app/src"), &read).unwrap();
        assert_eq!(f.file, Path::new("/w/app/.simee/tooling.toml"));
        assert_eq!(f.pins.unwrap().runtimes.len(), 1);
        assert!(find(Path::new("/elsewhere"), &read).is_none());
        let denied = |p: &Path| -> std::io::Result<String> {
            if p == Path::new("/w/app/.simee/tooling.toml") { Err(std::io::ErrorKind::PermissionDenied.into()) } else { read(p) }
        };
        let f = find(Path::new("/w/app"), denied).unwrap();
        assert!(f.pins.unwrap_err().0.contains("couldn't be read"), "an unreadable file isn't an absent one");
        let broken = files(&[("/w/.simee/tooling.toml", "xcode = \"15.4\""), ("/w/app/.simee/tooling.toml", "runtimes = [")]);
        let f = find(Path::new("/w/app"), &broken).unwrap();
        assert!(f.pins.is_err());
        assert!(f.explain().contains(&f.file.display().to_string()));
        assert_eq!(f.file, Path::new("/w/app").join(".simee").join("tooling.toml"));
    }

    fn runtime(os: &str, version: &str, build: &str) -> Value {
        json!({"kind": "sim_runtime", "platform": os, "version": version, "revision": build})
    }

    #[test]
    fn a_pinned_runtime_is_kept() {
        let p = parse("runtimes = [\"ios 18.6\", \"ios 27\", \"tvos 22J5\", \"ios 26.2.1\"]").unwrap();
        assert!(p.keeps(&runtime("ios", "18.6", "22G86")).unwrap().contains("\"ios 18.6\""));
        assert!(p.keeps(&runtime("ios", "18.6.1", "22G90")).is_some(), "a patch build of the pinned release");
        assert!(p.keeps(&runtime("ios", "27.4", "24A1")).is_some(), "a major pin names every 27.x");
        assert!(p.keeps(&runtime("tvos", "26.0", "22j5")).is_some(), "a build, any case");
        assert!(p.keeps(&runtime("ios", "26.2.1", "x")).is_some());
    }

    #[test]
    fn an_ipad_pin_names_the_ios_runtime() {
        let p = parse("runtimes = [\"ipados 18.6\"]").unwrap();
        assert_eq!(p.runtimes[0].os, AppleOs::Ios);
        assert!(p.keeps(&runtime("ios", "18.6", "22G86")).is_some());
    }

    #[test]
    fn what_no_pin_names_may_go() {
        let p = parse("runtimes = [\"ios 18.6\", \"ios 26.2.1\", \"tvos 22J5\"]").unwrap();
        assert_eq!(p.keeps(&runtime("ios", "18.5", "22F77")), None);
        assert_eq!(p.keeps(&runtime("watchos", "18.6", "22G86")), None, "another OS");
        assert_eq!(p.keeps(&runtime("ios", "26.2", "23C1")), None, "a patch pin names only that patch");
        assert_eq!(p.keeps(&runtime("tvos", "26.0", "22J6")), None);
        assert_eq!(p.keeps(&json!({"kind": "sim_runtime"})), None);
        assert_eq!(ProjectPins::default().keeps(&runtime("ios", "18.6", "22G86")), None);
    }

    #[test]
    fn drift_names_the_pins_the_host_does_not_meet() {
        let items = [
            json!({"kind": "xcode", "revision": "27.2.0"}),
            json!({"kind": "sim_runtime", "platform": "ios", "version": "27.2", "revision": "24C100"}),
            json!({"kind": "sim_runtime", "platform": "tvos", "version": "18.6", "revision": "22J5"}),
        ];
        let p =
            parse("xcode = \"27.2\"\nruntimes = [\"ios 27.2\", \"iOS:18.6\", \"tvos 22J5\", \"ios 22G86\"]\nandroid = [\"36\"]\n").unwrap();
        let d = p.drift(&items, &|_| false);
        assert_eq!(d["xcode"]["status"], "match");
        let statuses: Vec<&str> = d["runtimes"].as_array().unwrap().iter().map(|r| r["status"].as_str().unwrap()).collect();
        assert_eq!(statuses, ["installed", "missing", "installed", "missing"], "an iOS pin isn't met by a tvOS runtime");
        assert_eq!(d["runtimes"][1]["fix"], "simee tooling stage --platform ios ios:18.6");
        assert_eq!(d["runtimes"][3]["fix"], "simee tooling stage --platform ios ios:22G86");
        assert_eq!(d["drift"], 2);
        assert_eq!(d["unchecked"], json!(["36"]));
    }

    #[test]
    fn a_fix_names_the_os_where_the_host_is_limited_to_others() {
        let p = parse("runtimes = [\"ios 18.6\", \"tvos 26.2\"]\n").unwrap();
        let d = p.drift(&[], &|os| os != AppleOs::Ios);
        assert_eq!(d["runtimes"][0]["fix"], "simee tooling stage --platform ios ios:18.6");
        assert_eq!(d["runtimes"][1]["fix"], "simee tooling stage --platform ios --os tvos tvos:26.2");
    }

    #[test]
    fn a_missing_xcode_is_drift_and_no_pins_is_none() {
        let p = parse("xcode = \"26.6\"\n").unwrap();
        let d = p.drift(&[json!({"kind": "xcode", "revision": "27.2.0"})], &|_| false);
        assert_eq!((d["xcode"]["status"].as_str(), d["drift"].as_u64()), (Some("missing"), Some(1)));
        assert_eq!(p.drift(&[json!({"kind": "xcode", "revision": "26.6.1"})], &|_| false)["xcode"]["status"], "match");
        assert_eq!(ProjectPins::default().drift(&[], &|_| false)["drift"], 0);
    }
}
