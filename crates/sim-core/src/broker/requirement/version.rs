//! Numeric OS versions, compared as AutoMobile does: dotted positive integers, `27.0` equal to
//! `27.0.0`. API levels (`api-36`, `android-36`), letter releases and QPR labels are not versions.

use std::cmp::Ordering;

use super::{OsSpec, Refusal};
use crate::platform::Platform;

/// How much of an Android release the image's metadata proves. API level and package revision
/// are not release-version precision.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Precision {
    Major,
    Minor,
    Patch,
}

impl Precision {
    fn rank(self) -> usize {
        self as usize + 1
    }
}

/// A parsed release: components without trailing zeros (`27.0.0` is `[27]`).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Version(Vec<u64>);

impl Version {
    /// Parses `^\d+(\.\d+)*$` and rejects zero. `field` names the request field in the refusal.
    pub fn parse(text: &str, field: &str) -> Result<Version, Refusal> {
        let bad = |why: &str| Refusal::invalid(format!("{field} {why}: {text:?}"), field);
        if text.is_empty() || !text.split('.').all(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit())) {
            return Err(bad("must be a dotted numeric release (an API level or QPR label is not a version)"));
        }
        let mut parts = text.split('.').map(|c| c.parse::<u64>().map_err(|_| bad("is out of range"))).collect::<Result<Vec<_>, _>>()?;
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        if parts == [0] {
            return Err(bad("must be greater than zero"));
        }
        Ok(Version(parts))
    }

    /// How many components remain after trailing zeros are dropped.
    pub fn precision(&self) -> usize {
        self.0.len()
    }

    pub fn major(&self) -> u64 {
        self.0[0]
    }

    fn first(&self, n: usize) -> Version {
        let mut parts: Vec<u64> = self.0.iter().copied().take(n).collect();
        while parts.len() > 1 && parts.last() == Some(&0) {
            parts.pop();
        }
        Version(parts)
    }

    pub fn canonical(&self) -> String {
        self.0.iter().map(u64::to_string).collect::<Vec<_>>().join(".")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        let n = self.0.len().max(other.0.len());
        (0..n).map(|i| self.0.get(i).unwrap_or(&0).cmp(other.0.get(i).unwrap_or(&0))).find(|o| o.is_ne()).unwrap_or(Ordering::Equal)
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Compares two dotted versions numerically; `None` when either is not a version.
pub fn compare(a: &str, b: &str) -> Option<Ordering> {
    Some(Version::parse(a, "a").ok()?.cmp(&Version::parse(b, "b").ok()?))
}

impl OsSpec {
    /// The same predicate with a canonical version (`27.0.0` becomes `27`), or why it is invalid.
    pub fn canonical(&self) -> Result<OsSpec, Refusal> {
        Ok(match self {
            OsSpec::Major(0) => return Err(Refusal::invalid("os.major must be a positive integer", "os.major")),
            OsSpec::ApiLevel(0) | OsSpec::ApiLevelMin(0) => return Err(Refusal::invalid("an API level is a positive integer", "os")),
            OsSpec::Major(_) | OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_) => self.clone(),
            OsSpec::Exact(v) => OsSpec::Exact(Version::parse(v, "os.exact")?.canonical()),
            OsSpec::Minimum(v) => OsSpec::Minimum(Version::parse(v, "os.minimum")?.canonical()),
        })
    }

    /// Refuses an API level for a platform that has none.
    pub fn check(&self, platform: Platform) -> Result<(), Refusal> {
        match (self, platform) {
            (OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_), Platform::Ios) => {
                Err(Refusal::invalid("os.api_level and os.api_level_min are Android's: iOS takes exact, major or minimum", "os"))
            }
            _ => Ok(()),
        }
    }

    /// Whether an Android API level satisfies the predicate; `None` for one about the release.
    pub fn matches_api(&self, api: u64) -> Option<bool> {
        match self {
            OsSpec::ApiLevel(want) => Some(api == *want),
            OsSpec::ApiLevelMin(want) => Some(api >= *want),
            _ => None,
        }
    }

    /// Whether a release satisfies the predicate (numeric comparison; a non-version never does).
    pub fn matches(&self, version: &str) -> bool {
        let Ok(v) = Version::parse(version, "version") else { return false };
        self.matches_parsed(&v)
    }

    fn matches_parsed(&self, v: &Version) -> bool {
        match self {
            OsSpec::Major(m) => v.major() == *m,
            OsSpec::Exact(want) => Version::parse(want, "os").is_ok_and(|w| *v == w),
            OsSpec::Minimum(want) => Version::parse(want, "os").is_ok_and(|w| *v >= w),
            // A release doesn't say its API level (12 is 31 and 32): `matches_api` answers.
            OsSpec::ApiLevel(_) | OsSpec::ApiLevelMin(_) => false,
        }
    }

    /// Like [`OsSpec::matches`] for an Android image whose metadata proves only `precision`: a
    /// major-only image proves `>= 16` but not `exact 15.1` or `>= 15.1`. Trailing zeros demand no
    /// extra precision (`15`, `15.0` and `15.0.0` are one release).
    pub fn matches_evidence(&self, version: &str, precision: Precision) -> bool {
        let Ok(v) = Version::parse(version, "version") else { return false };
        let rank = precision.rank();
        if let OsSpec::Exact(want) = self {
            let Ok(w) = Version::parse(want, "os") else { return false };
            if w.precision() > rank || v.precision() > rank {
                return false;
            }
        }
        self.matches_parsed(&v.first(rank))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn trailing_zeros_and_leading_zeros_do_not_matter() {
        assert_eq!(compare("27.0", "27.0.0"), Some(Ordering::Equal));
        assert_eq!(compare("027.1", "27.1.0"), Some(Ordering::Equal));
        assert_eq!(compare("27.0.1", "27"), Some(Ordering::Greater));
        assert_eq!(compare("9", "10"), Some(Ordering::Less), "numeric, not lexical");
        assert_eq!(Version::parse("27.0.0", "v").unwrap().canonical(), "27");
    }

    #[test]
    fn minimum_26_4_is_below_27() {
        assert!(OsSpec::Minimum("26.4".into()).matches("27"));
        assert!(!OsSpec::Minimum("27".into()).matches("26.4"));
        assert_eq!(compare("26.4", "27"), Some(Ordering::Less));
    }

    #[test]
    fn documented_table() {
        let exact = OsSpec::Exact("27.0".into());
        assert!(exact.matches("27.0.0"));
        assert!(!exact.matches("27.0.1"));
        assert!(!exact.matches("27.1"));
        assert!(OsSpec::Major(27).matches("27.9.4"));
        assert!(!OsSpec::Major(27).matches("28.0"));
        assert!(OsSpec::Minimum("27.0.1".into()).matches("28"));
    }

    #[test]
    fn labels_and_api_levels_are_not_versions() {
        for bad in [
            "",
            "api-36",
            "API 36",
            "android-36",
            "36-qpr1",
            "16.0-QPR2",
            "Baklava",
            "+1",
            " 1",
            "1.",
            ".1",
            "1..2",
            "0",
            "0.0",
            "99999999999999999999",
        ] {
            assert!(Version::parse(bad, "os.exact").is_err(), "{bad:?}");
            assert!(!OsSpec::Exact("27".into()).matches(bad), "{bad:?}");
        }
        assert_eq!(Version::parse("api-36", "os.exact").unwrap_err().field.as_deref(), Some("os.exact"));
    }

    #[test]
    fn android_evidence_precision() {
        let min = OsSpec::Minimum("15.1".into());
        assert!(min.matches_evidence("16", Precision::Major), "a later major proves it");
        assert!(!min.matches_evidence("15", Precision::Major));
        assert!(!min.matches_evidence("15.1", Precision::Major), "a finer string than the proof");
        assert!(min.matches_evidence("15.1", Precision::Minor));
        let exact = OsSpec::Exact("15.1".into());
        assert!(!exact.matches_evidence("15", Precision::Major));
        assert!(OsSpec::Exact("15.0.0".into()).matches_evidence("15", Precision::Major));
        assert!(OsSpec::Exact("15.0".into()).matches_evidence("15.0.0", Precision::Major));
    }
}
