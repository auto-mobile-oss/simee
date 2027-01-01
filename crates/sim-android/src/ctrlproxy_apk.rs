//! Finding or fetching the CtrlProxy APK (#3332): the lookup order and the checks are
//! `sim_guest::ctrlproxy::artifact`; this runs them on the disk and with the host's `curl`, the way
//! `simee ui` fetches the desktop. The artifacts are simee's own, so a caller reports
//! `backend_used: native`.
//!
//! [`find_or_fetch`] is what `install` (#3324) calls: it returns an APK whose `versionName` is
//! simee's version, and whose SHA-256 matched the release's `.sha256` when it was fetched. A file
//! whose digest doesn't match is deleted and refused. Nothing is downloaded unless the caller's
//! [`Download`] says so (the tooling policy's download class, resolved by
//! `sim_guest::ctrlproxy::artifact::approval`).

use std::path::{Path, PathBuf};

use sim_apk::install_identity::apk_version_name;
use sim_guest::ctrlproxy::artifact::{self as art, Places, Source, Step};

/// Whether a download may start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Download {
    Allowed,
    /// Not allowed: the reason, said when nothing is on the disk.
    Refused(String),
}

/// What to find.
#[derive(Clone, Copy, Debug)]
pub struct Request<'a> {
    /// simee's version, no leading `v`.
    pub version: &'a str,
    pub places: &'a Places,
    pub download: &'a Download,
    /// The release base URL ([`art::RELEASES`]; a `file://` base serves tests).
    pub releases: &'a str,
}

/// An APK that passed its checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub path: PathBuf,
    pub source: Source,
    /// Downloaded by this call.
    pub fetched: bool,
    /// The SHA-256 of a fetched APK (this call's or an earlier one's), checked against the release's.
    pub sha256: Option<String>,
}

/// The first APK of `req.places` that exists, else a download. Errors say what was tried.
pub fn find_or_fetch(req: &Request<'_>) -> Result<Found, String> {
    let candidates = art::candidates(req.places, req.version);
    match art::plan(&candidates, |p| p.is_file()) {
        Step::Use(c) => use_local(req, c.path, c.source),
        Step::Fetch => fetch(req, &candidates),
    }
}

fn read_checked(path: &Path, version: &str) -> Result<Vec<u8>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("reading {}: {e}", path.display()))?;
    art::check_version(path, apk_version_name(&bytes).as_deref(), version)?;
    Ok(bytes)
}

fn use_local(req: &Request<'_>, path: PathBuf, source: Source) -> Result<Found, String> {
    let bytes = read_checked(&path, req.version)?;
    let mut sha256 = None;
    if source == Source::Fetched {
        // The digest it was fetched with sits beside it: a byte changed since is refused.
        let sums = sums_path(&path);
        let asset = art::asset_name(req.version);
        let want = std::fs::read_to_string(&sums)
            .map_err(|e| format!("reading {}: {e}", sums.display()))
            .and_then(|t| art::parse_sha256(&t, &asset))?;
        let got = art::sha256_hex(&bytes[..]).map_err(|e| e.to_string())?;
        if got != want {
            let _ = std::fs::remove_file(&path);
            return Err(format!("{} has SHA-256 {got} but {want} was fetched: deleted, fetch again", path.display()));
        }
        sha256 = Some(got);
    }
    Ok(Found { path, source, fetched: false, sha256 })
}

fn sums_path(apk: &Path) -> PathBuf {
    let mut s = apk.as_os_str().to_owned();
    s.push(".sha256");
    PathBuf::from(s)
}

fn fetch(req: &Request<'_>, tried: &[art::Candidate]) -> Result<Found, String> {
    let tried_list = || tried.iter().map(|c| c.path.display().to_string()).collect::<Vec<_>>().join(", ");
    if let Download::Refused(why) = req.download {
        return Err(format!("no CtrlProxy APK found (looked at {}) and it may not be downloaded: {why}", tried_list()));
    }
    let state = req
        .places
        .state_dir
        .as_deref()
        .ok_or("no state directory to fetch the CtrlProxy APK into: set HOME (LOCALAPPDATA on Windows) or SIMEE_STATE_DIR")?;
    let proto = if req.releases.starts_with("https://") {
        "=https"
    } else if req.releases.starts_with("file://") {
        "=file"
    } else {
        return Err(format!("release base {} is neither https nor file", req.releases));
    };
    let asset = art::asset_name(req.version);
    let url = art::asset_url(req.releases, req.version, &asset);
    let root = state.join(art::DIR);
    std::fs::create_dir_all(&root).map_err(|e| format!("creating {}: {e}", root.display()))?;
    let tmp = TempDir(root.join(format!(".fetch-{}-{}", req.version, std::process::id())));
    let _ = std::fs::remove_dir_all(&tmp.0);
    std::fs::create_dir(&tmp.0).map_err(|e| format!("creating {}: {e}", tmp.0.display()))?;

    let apk = tmp.0.join(&asset);
    let sums = sums_path(&apk);
    curl(&url, &apk, proto)?;
    curl(&format!("{url}.sha256"), &sums, proto)?;
    let text = std::fs::read_to_string(&sums).map_err(|e| format!("reading {}: {e}", sums.display()))?;
    let want = art::parse_sha256(&text, &asset)?;
    let got = art::sha256_hex(std::fs::File::open(&apk).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    if got != want {
        // The temporary folder, and the APK in it, goes on return.
        return Err(format!("{asset}'s SHA-256 is {got} but the release says {want}: deleted, nothing kept"));
    }
    read_checked(&apk, req.version)?;

    let dest = art::fetched_dir(state, req.version);
    std::fs::create_dir_all(&dest).map_err(|e| format!("creating {}: {e}", dest.display()))?;
    let final_apk = dest.join(&asset);
    // The digest first: an APK without one is never taken as fetched.
    std::fs::rename(&sums, sums_path(&final_apk)).map_err(|e| format!("keeping the digest: {e}"))?;
    std::fs::rename(&apk, &final_apk).map_err(|e| format!("keeping {}: {e}", final_apk.display()))?;
    Ok(Found { path: final_apk, source: Source::Fetched, fetched: true, sha256: Some(got) })
}

/// Removed when dropped, whatever the fetch's outcome.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The host's own `curl`: macOS's in `/usr/bin`, else the `PATH`'s.
fn curl_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        return PathBuf::from("/usr/bin/curl");
    }
    sim_core::exe::find("curl").unwrap_or_else(|| PathBuf::from(sim_core::exe::file_name("curl", sim_core::exe::Os::HOST)))
}

fn curl(url: &str, to: &Path, proto: &str) -> Result<(), String> {
    let curl = curl_path();
    let command = || {
        let mut cmd = std::process::Command::new(&curl);
        cmd.args(["-fsSL", "--proto", proto, "--proto-redir", "=https", "-o"]).arg(to).arg(url);
        cmd
    };
    let status = sim_core::curl_retry::run(command).map_err(|e| format!("running {}: {e}", curl.display()))?;
    if status.success() { Ok(()) } else { Err(format!("downloading {url} failed ({status})")) }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use sim_apk::install_identity::testing::apk;

    struct Release {
        _dir: tempdir_lite::Dir,
        base: String,
        apk_path: PathBuf,
    }

    /// A release folder `<root>/v<version>/` holding the asset and its `.sha256`.
    fn release(version: &str, bytes: &[u8]) -> Release {
        let dir = tempdir_lite::Dir::new("rel");
        let v = dir.path().join(format!("v{version}"));
        std::fs::create_dir_all(&v).expect("ok");
        let asset = art::asset_name(version);
        std::fs::write(v.join(&asset), bytes).expect("ok");
        let sum = art::sha256_hex(bytes).expect("ok");
        std::fs::write(v.join(format!("{asset}.sha256")), format!("{sum}  {asset}\n")).expect("ok");
        Release { base: format!("file://{}", dir.path().display()), apk_path: v.join(&asset), _dir: dir }
    }

    fn places(state: &Path) -> Places {
        Places { apk: None, checkouts: vec![], state_dir: Some(state.to_path_buf()) }
    }

    const ALLOWED: Download = Download::Allowed;

    #[test]
    fn fetches_verifies_caches_and_then_reads_the_cache() {
        let good = apk("dev.simee.ctrlproxy", "0.4.0");
        let rel = release("0.4.0", &good);
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let req = Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: &rel.base };

        let first = find_or_fetch(&req).expect("ok");
        assert!(first.fetched);
        assert_eq!(first.source, Source::Fetched);
        assert_eq!(first.path, state.path().join("ctrlproxy/0.4.0/simee-ctrlproxy-v0.4.0.apk"));
        assert_eq!(std::fs::read(&first.path).expect("ok"), good);
        assert_eq!(first.sha256.as_deref(), Some(art::sha256_hex(&good[..]).expect("ok").as_str()));
        assert!(!state.path().join("ctrlproxy/.fetch-0.4.0-".to_owned() + &std::process::id().to_string()).exists(), "temp folder removed");

        // The release is gone: a second call that fetched again would fail.
        std::fs::remove_file(&rel.apk_path).expect("ok");
        let second = find_or_fetch(&req).expect("ok");
        assert!(!second.fetched);
        assert_eq!(second.path, first.path);
        assert_eq!(second.sha256, first.sha256);
    }

    #[test]
    fn a_tampered_download_is_refused_and_nothing_is_kept() {
        let mut bytes = apk("dev.simee.ctrlproxy", "0.4.0");
        let rel = release("0.4.0", &bytes);
        // One byte changes after the release's digest was written.
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        std::fs::write(&rel.apk_path, &bytes).expect("ok");
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let err =
            find_or_fetch(&Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: &rel.base }).expect_err("refused");
        assert!(err.contains("SHA-256") && err.contains("deleted"), "{err}");
        let kept: Vec<_> = std::fs::read_dir(state.path().join("ctrlproxy")).expect("ok").collect();
        assert!(kept.is_empty(), "{kept:?}");
    }

    #[test]
    fn a_cached_apk_changed_since_is_deleted_and_refused() {
        let good = apk("dev.simee.ctrlproxy", "0.4.0");
        let rel = release("0.4.0", &good);
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let req = Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: &rel.base };
        let found = find_or_fetch(&req).expect("ok");
        let mut bytes = std::fs::read(&found.path).expect("ok");
        // Same version string, different content: the digest alone catches it.
        let at = bytes.iter().position(|b| *b == b'd').expect("ok");
        bytes[at] = b'D';
        std::fs::write(&found.path, bytes).expect("ok");
        let err = find_or_fetch(&req).expect_err("refused");
        assert!(err.contains("deleted"), "{err}");
        assert!(!found.path.exists());
    }

    #[test]
    fn a_release_of_another_version_is_refused_and_not_kept() {
        let rel = release("0.4.0", &apk("dev.simee.ctrlproxy", "0.3.9"));
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let err =
            find_or_fetch(&Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: &rel.base }).expect_err("refused");
        assert!(err.contains("0.3.9") && err.contains("0.4.0"), "{err}");
        assert!(!art::fetched_dir(state.path(), "0.4.0").exists());
    }

    #[test]
    fn a_malformed_sha256_file_is_refused() {
        let rel = release("0.4.0", &apk("dev.simee.ctrlproxy", "0.4.0"));
        std::fs::write(format!("{}.sha256", rel.apk_path.display()), "not a digest\n").expect("ok");
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let err =
            find_or_fetch(&Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: &rel.base }).expect_err("refused");
        assert!(err.contains("SHA-256"), "{err}");
    }

    #[test]
    fn nothing_downloads_unless_allowed() {
        let rel = release("0.4.0", &apk("dev.simee.ctrlproxy", "0.4.0"));
        let state = tempdir_lite::Dir::new("state");
        let places = places(state.path());
        let refused = Download::Refused("the policy says never".into());
        let err =
            find_or_fetch(&Request { version: "0.4.0", places: &places, download: &refused, releases: &rel.base }).expect_err("refused");
        assert!(err.contains("the policy says never"), "{err}");
        assert!(!state.path().join("ctrlproxy").exists());
        let err = find_or_fetch(&Request { version: "0.4.0", places: &places, download: &ALLOWED, releases: "http://example.com" })
            .expect_err("refused");
        assert!(err.contains("neither https nor file"), "{err}");
    }

    #[test]
    fn a_given_apk_wins_over_a_checkout_and_is_version_checked() {
        let dir = tempdir_lite::Dir::new("given");
        let given = dir.path().join("mine.apk");
        std::fs::write(&given, apk("dev.simee.ctrlproxy", "0.4.0")).expect("ok");
        let built = art::out_dir(dir.path());
        std::fs::create_dir_all(&built).expect("ok");
        std::fs::write(built.join(art::BUILT_NAME), apk("dev.simee.ctrlproxy", "0.4.0")).expect("ok");
        let mut places = Places { apk: Some(given.clone()), checkouts: vec![dir.path().to_path_buf()], state_dir: None };
        let req = |p: &Places| find_or_fetch(&Request { version: "0.4.0", places: p, download: &ALLOWED, releases: art::RELEASES });
        let found = req(&places).expect("ok");
        assert_eq!((found.path.as_path(), found.source, found.fetched), (given.as_path(), Source::Given, false));
        places.apk = None;
        assert_eq!(req(&places).expect("ok").source, Source::Checkout);
        std::fs::write(&given, apk("dev.simee.ctrlproxy", "0.1.0")).expect("ok");
        places.apk = Some(given);
        assert!(req(&places).expect_err("refused").contains("0.1.0"));
        places.apk = Some(dir.path().join("missing.apk"));
        assert!(req(&places).expect_err("refused").contains("missing.apk"), "a named APK that is missing is an error, not a fallback");
    }

    /// Scratch directories without a dependency: removed on drop.
    mod tempdir_lite {
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU32, Ordering};

        pub struct Dir(PathBuf);

        impl Dir {
            pub fn new(tag: &str) -> Dir {
                static N: AtomicU32 = AtomicU32::new(0);
                let p = std::env::temp_dir().join(format!(
                    "simee-ctrlproxy-apk-{tag}-{}-{}",
                    std::process::id(),
                    N.fetch_add(1, Ordering::Relaxed)
                ));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).expect("ok");
                Dir(p)
            }

            pub fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for Dir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
}
