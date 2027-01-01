//! Which CtrlProxy APK `install` puts on an Android device (#3332), and the checks a fetched one
//! passes. Pure, like `desktop_fetch` (#2082), whose `.sha256` parser and digest it reuses: the
//! caller (`sim-android`'s `ctrlproxy_apk`) looks at the disk and runs `curl`.
//!
//! The order is the APK the caller named, then `ondevice/out/android/` of a source checkout, then
//! one fetched earlier into `<state dir>/ctrlproxy/<version>/`, then a download of the release
//! asset [`asset_name`] with its `.sha256` from the `v<version>` release. A download goes through
//! the tooling approval policy's download class as the item [`ITEM`] at the revision `<version>`.
//! Every APK, wherever it came from, must declare `versionName` equal to simee's version
//! ([`check_version`]), so the handshake can compare versions.

use std::path::{Path, PathBuf};

use sim_core::desktop_fetch::Approval;
use sim_core::tooling_policy::Decision;

pub use sim_core::desktop_fetch::{RELEASES, parse_sha256, sha256_hex};

/// The policy's item id for the APK's download (pins and the lock file name it).
pub const ITEM: &str = "simee-ctrlproxy";
/// Under the state directory: one folder per version.
pub const DIR: &str = "ctrlproxy";
/// What `scripts/ondevice-build.sh android` names CtrlProxy's APK, under [`out_dir`].
pub const BUILT_NAME: &str = "control-proxy-debug.apk";

/// The release asset for `version` (no leading `v`).
pub fn asset_name(version: &str) -> String {
    format!("simee-ctrlproxy-v{version}.apk")
}

/// Where `asset` of release `version` is downloaded from, under the release base `releases`.
pub fn asset_url(releases: &str, version: &str, asset: &str) -> String {
    format!("{}/v{version}/{asset}", releases.trim_end_matches('/'))
}

/// `<state dir>/ctrlproxy/<version>/`: where a fetch keeps the APK.
pub fn fetched_dir(state_dir: &Path, version: &str) -> PathBuf {
    state_dir.join(DIR).join(version)
}

/// `<checkout>/ondevice/out/android`: where a source checkout's build leaves its APKs.
pub fn out_dir(checkout: &Path) -> PathBuf {
    checkout.join("ondevice").join("out").join("android")
}

/// Where an APK came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Named by the caller.
    Given,
    /// Built in a source checkout.
    Checkout,
    /// Fetched earlier into the state directory.
    Fetched,
}

impl Source {
    pub fn describe(self) -> &'static str {
        match self {
            Source::Given => "given",
            Source::Checkout => "built in a source checkout",
            Source::Fetched => "fetched from the release",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: Source,
}

/// Where an APK may be on a host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// The APK the caller named.
    pub apk: Option<PathBuf>,
    /// Source checkout roots (the working directory's ancestors, the running binary's).
    pub checkouts: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

/// Every place an APK may be, in order: the named one, each checkout's [`out_dir`] (duplicates
/// dropped), then the fetched copy of `version` under the state directory.
pub fn candidates(places: &Places, version: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Some(path) = &places.apk {
        out.push(Candidate { path: path.clone(), source: Source::Given });
    }
    for root in &places.checkouts {
        let path = out_dir(root).join(BUILT_NAME);
        if !out.iter().any(|c| c.path == path) {
            out.push(Candidate { path, source: Source::Checkout });
        }
    }
    if let Some(state) = places.state_dir.as_deref() {
        out.push(Candidate { path: fetched_dir(state, version).join(asset_name(version)), source: Source::Fetched });
    }
    out
}

/// What to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Use(Candidate),
    /// Download the release asset: nothing is on the disk.
    Fetch,
}

/// The first of `candidates` that `exists` says is there. An APK the caller named is used without
/// asking: if it is missing, reading it says so, and nothing else stands in for it.
pub fn plan(candidates: &[Candidate], exists: impl Fn(&Path) -> bool) -> Step {
    candidates.iter().find(|c| c.source == Source::Given || exists(&c.path)).map_or(Step::Fetch, |c| Step::Use(c.clone()))
}

/// Refuses an APK whose `versionName` (`found`, `None` when it can't be read) isn't simee's
/// `version`: the service and the host would speak different protocols.
pub fn check_version(path: &Path, found: Option<&str>, version: &str) -> Result<(), String> {
    match found {
        Some(v) if v == version => Ok(()),
        Some(v) => Err(format!("{} is CtrlProxy {v}, not this simee's {version}: build or fetch the matching APK", path.display())),
        None => Err(format!("{}'s versionName can't be read (this simee is {version}): not an APK, or damaged", path.display())),
    }
}

/// The policy's `decision` about the download, with `--yes` and whether a person can be asked.
/// The same rules as the desktop's: `yes` answers `ask` and never overrides `never` or a pin; with
/// nobody to ask, `ask` refuses.
pub fn approval(decision: Decision, yes: bool, interactive: bool) -> Approval {
    match decision {
        Decision::Allow => Approval::Go,
        Decision::Refuse(why) => Approval::Refuse(why),
        Decision::Ask(_) if yes => Approval::Go,
        Decision::Ask(why) if interactive => Approval::Ask(why),
        Decision::Ask(why) => {
            let note = why.map(|w| format!(" ({w})")).unwrap_or_default();
            Approval::Refuse(format!("downloading the CtrlProxy APK needs a yes and nobody can be asked here{note}: pass yes"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn places(apk: Option<&str>, checkouts: &[&str], state: Option<&str>) -> Places {
        Places {
            apk: apk.map(PathBuf::from),
            checkouts: checkouts.iter().map(PathBuf::from).collect(),
            state_dir: state.map(PathBuf::from),
        }
    }

    fn listed(c: &[Candidate]) -> Vec<(PathBuf, Source)> {
        c.iter().map(|c| (c.path.clone(), c.source)).collect()
    }

    #[test]
    fn names_follow_the_release_layout() {
        assert_eq!(asset_name("0.4.0"), "simee-ctrlproxy-v0.4.0.apk");
        assert_eq!(
            asset_url(RELEASES, "0.4.0", &asset_name("0.4.0")),
            "https://github.com/auto-mobile-oss/simee/releases/download/v0.4.0/simee-ctrlproxy-v0.4.0.apk"
        );
        assert_eq!(asset_url("file:///r/", "1.0.0", "a.apk"), "file:///r/v1.0.0/a.apk");
        assert_eq!(fetched_dir(Path::new("/s"), "0.4.0"), Path::new("/s/ctrlproxy/0.4.0"));
    }

    #[test]
    fn the_order_is_given_then_checkout_then_fetched() {
        let p = places(Some("/x/my.apk"), &["/src", "/src", "/other"], Some("/s"));
        let s = |p: &str, src| (PathBuf::from(p), src);
        assert_eq!(
            listed(&candidates(&p, "0.4.0")),
            vec![
                s("/x/my.apk", Source::Given),
                s("/src/ondevice/out/android/control-proxy-debug.apk", Source::Checkout),
                s("/other/ondevice/out/android/control-proxy-debug.apk", Source::Checkout),
                s("/s/ctrlproxy/0.4.0/simee-ctrlproxy-v0.4.0.apk", Source::Fetched),
            ]
        );
        assert!(candidates(&Places::default(), "0.4.0").is_empty());
    }

    #[test]
    fn plan_takes_the_first_that_exists_and_fetches_when_none_does() {
        let c = candidates(&places(None, &["/src"], Some("/s")), "0.4.0");
        let on = |want: &'static str| move |p: &Path| p == Path::new(want);
        assert_eq!(plan(&c, on("/src/ondevice/out/android/control-proxy-debug.apk")), Step::Use(c[0].clone()));
        assert_eq!(plan(&c, on("/s/ctrlproxy/0.4.0/simee-ctrlproxy-v0.4.0.apk")), Step::Use(c[1].clone()));
        assert_eq!(plan(&c, |_| false), Step::Fetch);
        assert_eq!(plan(&[], |_| true), Step::Fetch);
    }

    #[test]
    fn a_named_apk_is_used_even_when_missing_and_nothing_replaces_it() {
        let c = candidates(&places(Some("/x/my.apk"), &["/src"], Some("/s")), "0.4.0");
        assert_eq!(plan(&c, |p| p != Path::new("/x/my.apk")), Step::Use(c[0].clone()));
    }

    #[test]
    fn the_sha256_line_parses_and_malformed_ones_are_refused() {
        let asset = asset_name("0.4.0");
        let hash = "ab".repeat(32);
        assert_eq!(parse_sha256(&format!("{hash}  {asset}\n"), &asset).expect("ok"), hash);
        assert_eq!(parse_sha256(&format!("{} *dist/{asset}", hash.to_uppercase()), &asset).expect("ok"), hash);
        assert_eq!(parse_sha256(&hash, &asset).expect("ok"), hash);
        for bad in ["", "\n\n", "abc  simee-ctrlproxy-v0.4.0.apk", &format!("{}zz  {asset}", "a".repeat(62)), &format!("{hash}  other.apk")]
        {
            assert!(parse_sha256(bad, &asset).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_version_mismatch_or_unreadable_version_is_refused() {
        let p = Path::new("/x/a.apk");
        assert_eq!(check_version(p, Some("0.4.0"), "0.4.0"), Ok(()));
        assert!(check_version(p, Some("0.3.9"), "0.4.0").expect_err("refused").contains("0.3.9"));
        assert!(check_version(p, None, "0.4.0").expect_err("refused").contains("can't be read"));
    }

    #[test]
    fn the_download_follows_the_policy_and_names_the_apk() {
        assert_eq!(approval(Decision::Allow, false, false), Approval::Go);
        assert_eq!(approval(Decision::Ask(None), true, false), Approval::Go);
        assert_eq!(approval(Decision::Ask(None), false, true), Approval::Ask(None));
        assert!(matches!(approval(Decision::Refuse("never".into()), true, true), Approval::Refuse(w) if w == "never"));
        let Approval::Refuse(why) = approval(Decision::Ask(None), false, false) else { panic!("nobody to ask") };
        assert!(why.contains("CtrlProxy APK") && !why.contains("desktop"), "{why}");
    }
}
