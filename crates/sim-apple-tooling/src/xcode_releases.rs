//! The Xcode releases Apple has published (#3662), from xcodereleases.com's `data.json`.
//!
//! Apple publishes no machine-readable Xcode list; `xcodes` and other tools read this community
//! feed, so simee names it as the source in every answer. The parse is pure and tolerant (an entry
//! without a version number is skipped, unknown fields are ignored); the cache decision takes the
//! clock and the fetch as arguments so tests run with neither the network nor a real clock. The one
//! network call, [`fetch`], runs the host's `curl` with a size cap and a deadline.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde_json::Value;
use sim_core::support::Version;

/// Where the list comes from.
pub const SOURCE_URL: &str = "https://xcodereleases.com/data.json";
/// A response larger than this is refused (the feed is about 400 KB).
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// How long a cached copy is current.
pub const TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// The cache file's name under the state directory.
pub const CACHE_FILE: &str = "xcode-releases.json";

/// How a release was published.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Channel {
    Release,
    /// A release candidate, `rc 1`.
    ReleaseCandidate(u32),
    /// The golden master of a major release.
    GoldenMaster,
    GoldenMasterSeed(u32),
    Beta(u32),
    DeveloperPreview(u32),
}

impl Channel {
    /// `xcodes`' naming: `Beta 2`, `Release Candidate`; `None` for a final release.
    pub fn label(&self) -> Option<String> {
        match self {
            Channel::Release => None,
            Channel::ReleaseCandidate(1) => Some("Release Candidate".to_owned()),
            Channel::ReleaseCandidate(n) => Some(format!("Release Candidate {n}")),
            Channel::GoldenMaster => Some("GM".to_owned()),
            Channel::GoldenMasterSeed(n) => Some(format!("GM Seed {n}")),
            Channel::Beta(n) => Some(format!("Beta {n}")),
            Channel::DeveloperPreview(n) => Some(format!("Developer Preview {n}")),
        }
    }

    /// A release a project would pin: final, or the golden master.
    pub fn is_final(&self) -> bool {
        matches!(self, Channel::Release | Channel::GoldenMaster)
    }
}

/// One published Xcode.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    pub build: String,
    pub channel: Channel,
    /// `2026-12-07`.
    pub date: Option<String>,
    /// The oldest macOS it runs on.
    pub requires: Option<String>,
    /// The `.xip` on Apple's download server.
    pub download: Option<String>,
}

impl Release {
    /// `16.2`, `27.3 Beta 2`: what `.xcode-version` and `xcodes` call it.
    pub fn name(&self) -> String {
        match self.channel.label() {
            Some(l) => format!("{} {l}", self.version),
            None => self.version.to_string(),
        }
    }
}

fn counter(v: &Value) -> Option<u32> {
    v.as_u64().and_then(|n| u32::try_from(n).ok())
}

fn channel(release: &Value) -> Option<Channel> {
    let obj = release.as_object()?;
    if obj.contains_key("release") {
        return Some(Channel::Release);
    }
    if obj.contains_key("gm") {
        return Some(Channel::GoldenMaster);
    }
    if let Some(n) = obj.get("rc") {
        return Some(Channel::ReleaseCandidate(counter(n).unwrap_or(1)));
    }
    if let Some(n) = obj.get("gmSeed") {
        return Some(Channel::GoldenMasterSeed(counter(n).unwrap_or(1)));
    }
    if let Some(n) = obj.get("beta") {
        return Some(Channel::Beta(counter(n).unwrap_or(1)));
    }
    obj.get("dp").map(|n| Channel::DeveloperPreview(counter(n).unwrap_or(1)))
}

/// Parse `data.json`: an array of releases. Entries without a version, a build or a known
/// channel are skipped; a document that isn't an array of objects is an error. Newest first.
pub fn parse(json: &str) -> Result<Vec<Release>, String> {
    let doc: Value = serde_json::from_str(json).map_err(|e| format!("xcodereleases.com's list isn't JSON: {e}"))?;
    let entries = doc.as_array().ok_or("xcodereleases.com's list isn't an array")?;
    let mut out: Vec<Release> = entries
        .iter()
        .filter(|e| e["name"].as_str().is_none_or(|n| n == "Xcode"))
        .filter_map(|e| {
            let v = &e["version"];
            let version = Version::parse(v["number"].as_str()?)?;
            let build = v["build"].as_str()?.to_owned();
            let channel = channel(&v["release"])?;
            let date = e["date"].as_object().and_then(|d| {
                Some(format!("{:04}-{:02}-{:02}", d.get("year")?.as_u64()?, d.get("month")?.as_u64()?, d.get("day")?.as_u64()?))
            });
            let download = e["links"]["download"]["url"].as_str().map(str::to_owned);
            Some(Release { version, build, channel, date, requires: e["requires"].as_str().map(str::to_owned), download })
        })
        .collect();
    out.sort_by(|a, b| b.version.cmp(&a.version).then_with(|| b.date.cmp(&a.date)).then_with(|| b.build.cmp(&a.build)));
    Ok(out)
}

/// Whether a cache written at `written` is still current at `now`. A cache from the future (the
/// clock moved back) is not.
pub fn fresh(written: SystemTime, now: SystemTime) -> bool {
    now.duration_since(written).is_ok_and(|age| age < TTL)
}

/// Where the list came from, for the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A cached copy within the TTL.
    Cache,
    /// Fetched just now.
    Network,
    /// The fetch failed and an older cached copy answered.
    StaleCache,
}

impl Origin {
    pub fn label(self) -> &'static str {
        match self {
            Origin::Cache => "cache",
            Origin::Network => "network",
            Origin::StaleCache => "stale cache",
        }
    }
}

/// The cache's path under `state_dir`.
pub fn cache_path(state_dir: &Path) -> PathBuf {
    state_dir.join(CACHE_FILE)
}

/// The releases and where they came from. A fresh cache answers unless `refresh`; otherwise
/// `fetch` runs, and a cache that fails to parse or a fetch that fails falls back to an older
/// copy when there is one, else the error names both what failed and how to retry.
/// `read` gives the cache's text and write time; `write` stores a good fetch (best effort: a
/// failed write doesn't fail the list).
pub fn load(
    now: SystemTime,
    refresh: bool,
    read: impl Fn() -> Option<(String, SystemTime)>,
    fetch: impl FnOnce() -> Result<String, String>,
    write: impl FnOnce(&str),
) -> Result<(Vec<Release>, Origin), String> {
    let cached = read();
    if let Some((text, written)) = &cached
        && !refresh
        && fresh(*written, now)
        && let Ok(list) = parse(text)
    {
        return Ok((list, Origin::Cache));
    }
    match fetch().and_then(|text| parse(&text).map(|list| (text, list))) {
        Ok((text, list)) => {
            write(&text);
            Ok((list, Origin::Network))
        }
        Err(e) => match cached.and_then(|(text, _)| parse(&text).ok()) {
            Some(list) => Ok((list, Origin::StaleCache)),
            None => Err(format!("cannot list Xcode releases from {SOURCE_URL}: {e}; the installed Xcodes are still listed")),
        },
    }
}

/// Read a response of at most [`MAX_BYTES`]; one byte more is an error, not a truncation.
pub fn read_bounded(r: impl std::io::Read) -> Result<String, String> {
    let mut body = Vec::new();
    std::io::Read::read_to_end(&mut std::io::Read::take(r, MAX_BYTES + 1), &mut body).map_err(|e| e.to_string())?;
    if body.len() as u64 > MAX_BYTES {
        return Err(format!("the response is larger than {MAX_BYTES} bytes"));
    }
    String::from_utf8(body).map_err(|_| "the response isn't UTF-8".to_owned())
}

/// Fetch the feed with the host's `curl` (macOS ships it): HTTPS only, a deadline, a size cap.
pub fn fetch() -> Result<String, String> {
    use std::process::{Command, Stdio};
    let mut child = Command::new("curl")
        .args(["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "30", "--max-filesize"])
        .arg(MAX_BYTES.to_string())
        .arg(SOURCE_URL)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("curl: {e}"))?;
    let body = read_bounded(child.stdout.take().ok_or("curl gave no output")?);
    if body.is_err() {
        child.kill().ok();
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    let body = body?;
    if !status.success() {
        return Err(format!("curl exited with {status}"));
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::cell::Cell;

    use super::*;

    /// Seven entries kept from xcodereleases.com's `data.json` as served on 2026-12-13, one of each
    /// channel it publishes plus a final release.
    const FIXTURE: &str = include_str!("../testdata/xcodereleases.json");

    fn at(secs: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_secs(secs)
    }

    #[test]
    fn the_captured_feed_parses_newest_first() {
        let list = parse(FIXTURE).unwrap();
        assert_eq!(list.len(), 7);
        let names: Vec<String> = list.iter().map(Release::name).collect();
        assert_eq!(names[0], "27.3 Release Candidate");
        assert_eq!(names[1], "27.3 Beta 2");
        assert_eq!(names[2], "27.2");
        assert!(names.contains(&"16.2".to_owned()));
        assert!(names.contains(&"12.1 GM".to_owned()));
        assert!(names.contains(&"12.1 GM Seed 1".to_owned()));
        assert!(names.contains(&"5.1 Developer Preview 2".to_owned()));
        let rc = &list[0];
        assert_eq!((rc.build.as_str(), rc.date.as_deref(), rc.requires.as_deref()), ("27C47", Some("2026-12-07"), Some("26.6")));
        assert!(rc.download.as_deref().unwrap().starts_with("https://download.developer.apple.com/"));
        assert!(rc.download.as_deref().unwrap().ends_with(".xip"));
        assert!(!rc.channel.is_final() && list[2].channel.is_final());
    }

    #[test]
    fn odd_entries_are_skipped_and_a_bad_document_is_an_error() {
        let list = parse(
            r#"[{"name":"Xcode","version":{"build":"1","release":{"release":true}}},
                {"name":"Xcode","version":{"number":"9.9","build":"9A","release":{"surprise":1}}},
                {"name":"Xcode","version":{"number":"9.0","build":"9A1","release":{"release":true}}},
                {"name":"Command Line Tools","version":{"number":"9.1","build":"x","release":{"release":true}}}]"#,
        )
        .unwrap();
        assert_eq!(list.iter().map(Release::name).collect::<Vec<_>>(), ["9"]);
        assert!(parse("{}").unwrap_err().contains("array"));
        assert!(parse("<html>").unwrap_err().contains("isn't JSON"));
    }

    #[test]
    fn a_cache_is_current_for_a_day() {
        assert!(fresh(at(1000), at(1000 + 3600)));
        assert!(!fresh(at(1000), at(1000 + TTL.as_secs())));
        assert!(!fresh(at(5000), at(1000)));
    }

    #[test]
    fn a_fresh_cache_answers_without_the_network() {
        let fetched = Cell::new(false);
        let (list, origin) = load(
            at(2000),
            false,
            || Some((FIXTURE.to_owned(), at(1000))),
            || {
                fetched.set(true);
                Err("no".into())
            },
            |_| {},
        )
        .unwrap();
        assert_eq!((origin, list.len(), fetched.get()), (Origin::Cache, 7, false));
    }

    #[test]
    fn a_stale_or_forced_cache_is_refetched_and_stored() {
        let stored = Cell::new(0);
        let day = TTL.as_secs();
        for (now, refresh) in [(at(1000 + day + 1), false), (at(1500), true)] {
            stored.set(0);
            let (_, origin) =
                load(now, refresh, || Some(("[]".to_owned(), at(1000))), || Ok(FIXTURE.to_owned()), |t| stored.set(t.len())).unwrap();
            assert_eq!((origin, stored.get()), (Origin::Network, FIXTURE.len()));
        }
    }

    #[test]
    fn a_failed_fetch_falls_back_to_an_old_copy_or_says_what_failed() {
        let day = TTL.as_secs();
        let (list, origin) =
            load(at(1000 + 2 * day), false, || Some((FIXTURE.to_owned(), at(1000))), || Err("offline".into()), |_| panic!("wrote"))
                .unwrap();
        assert_eq!((origin, list.len()), (Origin::StaleCache, 7));
        // A fetch that returns junk is a failed fetch: nothing is written.
        let (_, origin) =
            load(at(1000 + 2 * day), false, || Some((FIXTURE.to_owned(), at(1000))), || Ok("junk".into()), |_| panic!("wrote")).unwrap();
        assert_eq!(origin, Origin::StaleCache);
        let err = load(at(1), false, || None, || Err("offline".into()), |_| {}).unwrap_err();
        assert!(err.contains(SOURCE_URL) && err.contains("offline"), "{err}");
    }

    #[test]
    fn a_response_over_the_cap_is_refused_not_truncated() {
        assert_eq!(read_bounded(&b"[]"[..]).unwrap(), "[]");
        let exact = vec![b' '; MAX_BYTES as usize];
        assert_eq!(read_bounded(&exact[..]).unwrap().len() as u64, MAX_BYTES);
        let over = vec![b' '; MAX_BYTES as usize + 1];
        assert!(read_bounded(&over[..]).unwrap_err().contains("larger"));
        assert!(read_bounded(&[0xff, 0xfe][..]).unwrap_err().contains("UTF-8"));
    }
}
