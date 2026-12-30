//! Apple's public simulator runtime catalog (#3663): parse `index2.dvtdownloadableindex` and
//! resolve an OS version or build to the asset to fetch. Pure: the caller downloads the plist
//! (`https://devimages-cdn.apple.com/downloads/xcode/simulators/index2.dvtdownloadableindex`, no
//! authentication) and passes its text.
//!
//! What the catalog says, measured on 2026-12-12 (451 downloadables, all `category: simulator`):
//! - `diskImage` and `package` assets (iOS 17 and older, tvOS, watchOS, visionOS of that era) carry
//!   a plain `source` URL.
//! - `cryptexDiskImage` assets (iOS 18 and later) carry no URL: `downloadMethod` is `mobileAsset`,
//!   so they come through Apple's MobileAsset service, not a link ([`Delivery::MobileAsset`]).
//! - No asset carries a hash. [`Asset::sha256`] is therefore always `None` today; the downloader
//!   verifies against the image's signature, and a cache keys on the build and the bytes it saw.
//! - `architectures` lists `arm64` and `x86_64`, or only `arm64`, or is absent. Where a build
//!   has a universal and an arm64-only asset, the arm64-only one is smaller.
//! - One version can list several builds at the same level (27.2 has two final builds, two
//!   release candidates and two of beta 4), so a version whose best level names several builds
//!   drops the device-specific ones (`device_specific_build`: 24B91016s runs on iPhone Duo
//!   only) and picks the one left. With none or several left it is [`ResolveError::Ambiguous`].
//!   A build is exact, so a device-specific build still resolves by its own name.

use std::fmt;

use serde_json::Value;
use sim_core::platform::AppleOs;
use sim_core::support::Version;

/// How an asset reaches the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Delivery {
    /// A plain HTTPS link (`diskImage`, `package`).
    Url(String),
    /// Apple's MobileAsset service: the asset has no link (`cryptexDiskImage`).
    MobileAsset,
}

/// The kind of image an asset is (`contentType`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentType {
    Package,
    DiskImage,
    CryptexDiskImage,
}

/// A host architecture a runtime asset runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arch {
    Arm64,
    X86_64,
}

impl Arch {
    fn parse(s: &str) -> Option<Arch> {
        match s {
            "arm64" => Some(Arch::Arm64),
            "x86_64" => Some(Arch::X86_64),
            _ => None,
        }
    }

    /// The architecture of the host simee runs on.
    pub fn host() -> Arch {
        if cfg!(target_arch = "x86_64") { Arch::X86_64 } else { Arch::Arm64 }
    }
}

/// How new a release is: a beta is chosen only when nothing else matches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stability {
    Beta,
    ReleaseCandidate,
    Release,
}

impl Stability {
    /// What a sentence that names a build adds: nothing for a release.
    pub fn note(self) -> &'static str {
        match self {
            Stability::Release => "",
            Stability::ReleaseCandidate => " (a release candidate)",
            Stability::Beta => " (a beta)",
        }
    }
}

/// What an asset needs of the host (`hostRequirements`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HostRequirements {
    pub min_host: Option<Version>,
    pub max_host: Option<Version>,
    pub min_xcode: Option<Version>,
    pub max_xcode: Option<Version>,
}

/// One runtime the catalog offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub identifier: String,
    pub name: String,
    pub os: AppleOs,
    pub content: ContentType,
    /// The OS release (`simulatorVersion.version`: `18.6`).
    pub os_version: Version,
    /// The runtime build (`simulatorVersion.buildUpdate`: `22G86`).
    pub build: String,
    /// The catalog's own four-part asset version (`18.6.0.0`), as numbers; orders re-releases.
    pub asset_version: Vec<u64>,
    pub size: u64,
    pub delivery: Delivery,
    /// Empty when the catalog doesn't say.
    pub architectures: Vec<Arch>,
    pub host: HostRequirements,
    pub stability: Stability,
    /// A SHA-256 the catalog states, lower-case hex. No catalog entry has one (see the module doc).
    pub sha256: Option<String>,
}

impl Asset {
    /// Whether the asset runs on `arch`: one that lists no architectures is taken to.
    pub fn supports(&self, arch: Arch) -> bool {
        self.architectures.is_empty() || self.architectures.contains(&arch)
    }

    /// Whether the asset lists exactly one architecture, `arch`.
    fn only(&self, arch: Arch) -> bool {
        self.architectures == [arch]
    }

    /// Whether a host macOS and Xcode of these versions meet the asset's requirements; a version
    /// not given isn't checked.
    pub fn allows(&self, macos: Option<Version>, xcode: Option<Version>) -> bool {
        let within = |v: Option<Version>, min: Option<Version>, max: Option<Version>| {
            v.is_none_or(|v| min.is_none_or(|m| v >= m) && max.is_none_or(|m| v <= m))
        };
        within(macos, self.host.min_host, self.host.max_host) && within(xcode, self.host.min_xcode, self.host.max_xcode)
    }
}

/// The parsed catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Catalog {
    pub assets: Vec<Asset>,
    /// `refreshInterval`: how long the catalog says a copy stays fresh.
    pub refresh_secs: Option<u64>,
}

/// Why a catalog didn't parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError(pub String);

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "runtime catalog: {}", self.0)
    }
}

impl std::error::Error for ParseError {}

fn os_of_platform(platform: &str) -> Option<AppleOs> {
    match platform.strip_prefix("com.apple.platform.")? {
        "iphoneos" => Some(AppleOs::Ios),
        "appletvos" => Some(AppleOs::TvOs),
        "watchos" => Some(AppleOs::WatchOs),
        "xros" => Some(AppleOs::VisionOs),
        _ => None,
    }
}

fn stability_of(name: &str) -> Stability {
    let lower = name.to_ascii_lowercase();
    if lower.contains("beta") {
        Stability::Beta
    } else if lower.contains("release candidate") {
        Stability::ReleaseCandidate
    } else {
        Stability::Release
    }
}

fn asset_of(entry: &Value) -> Option<Asset> {
    let str_of = |v: &Value, key: &str| v.get(key).and_then(Value::as_str).map(str::to_owned);
    let content = match entry.get("contentType")?.as_str()? {
        "package" => ContentType::Package,
        "diskImage" => ContentType::DiskImage,
        "cryptexDiskImage" => ContentType::CryptexDiskImage,
        _ => return None,
    };
    let simulator = entry.get("simulatorVersion")?;
    let delivery = match entry.get("source") {
        Some(Value::String(url)) => Delivery::Url(url.clone()),
        Some(source) => Delivery::Url(str_of(source, "url")?),
        None if content == ContentType::CryptexDiskImage => Delivery::MobileAsset,
        None => return None,
    };
    let version_of = |key: &str| entry.get("hostRequirements").and_then(|h| str_of(h, key)).and_then(|s| Version::parse(&s));
    let name = str_of(entry, "name")?;
    Some(Asset {
        identifier: str_of(entry, "identifier")?,
        os: os_of_platform(entry.get("platform")?.as_str()?)?,
        content,
        os_version: Version::parse(&str_of(simulator, "version")?)?,
        build: str_of(simulator, "buildUpdate")?,
        asset_version: str_of(entry, "version")?.split('.').map(|p| p.parse().ok()).collect::<Option<_>>()?,
        size: entry.get("fileSize")?.as_u64()?,
        delivery,
        architectures: entry
            .get("architectures")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(|v| v.as_str().and_then(Arch::parse)).collect())
            .unwrap_or_default(),
        host: HostRequirements {
            min_host: version_of("minHostVersion"),
            max_host: version_of("maxHostVersion"),
            min_xcode: version_of("minXcodeVersion"),
            max_xcode: version_of("maxXcodeVersion"),
        },
        stability: stability_of(&name),
        name,
        sha256: entry
            .get("sha256")
            .and_then(Value::as_str)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
            .map(str::to_ascii_lowercase),
    })
}

/// Parse the catalog's XML property list. An entry this doesn't understand (an OS it doesn't know,
/// a missing field) is left out, not an error, so a new kind of asset doesn't break the rest; a
/// text that isn't a catalog is an error.
pub fn parse(text: &str) -> Result<Catalog, ParseError> {
    let root = sim_core::plist::xml_to_json(text).ok_or_else(|| ParseError("not an XML property list".into()))?;
    let entries = root.get("downloadables").and_then(Value::as_array).ok_or_else(|| ParseError("no `downloadables` array".into()))?;
    Ok(Catalog {
        assets: entries.iter().filter(|e| e.get("category").and_then(Value::as_str) == Some("simulator")).filter_map(asset_of).collect(),
        refresh_secs: root.get("refreshInterval").and_then(Value::as_u64),
    })
}

/// What to look for: an OS release or an exact runtime build.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Selector {
    Version(Version),
    Build(String),
}

/// A question for [`Catalog::resolve`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub os: AppleOs,
    pub selector: Selector,
    /// The architecture to run on; arm64 on Apple silicon (the default of [`Arch::host`]).
    pub arch: Arch,
    /// The host's macOS and Xcode versions, when assets they exclude should be passed over.
    pub macos: Option<Version>,
    pub xcode: Option<Version>,
}

impl Request {
    pub fn new(os: AppleOs, selector: Selector) -> Request {
        Request { os, selector, arch: Arch::host(), macos: None, xcode: None }
    }
}

/// Whether a build number looks like the device-specific build of a release that ships two.
///
/// Inferred, not documented: in the 27.2 entries (beta 4, the candidate and the final) the
/// build for iPhone Duo is `24B91011`, `24B91014` and `24B91016s`, five digits starting with 9,
/// while the general build is `24B5110a`, `24B114` and `24B8117`. The `s` suffix alone isn't the
/// signal (the first two lack it), nor is the highest build (24B91016s sorts above the older
/// general one). Revisit when a catalog shows another pair.
fn device_specific_build(build: &str) -> bool {
    let digits: String =
        build.chars().skip_while(|c| c.is_ascii_digit()).skip_while(|c| c.is_ascii_uppercase()).take_while(char::is_ascii_digit).collect();
    digits.len() == 5 && digits.starts_with('9')
}

/// Why nothing was resolved.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// The catalog lists nothing for that OS and release or build.
    NotListed,
    /// It lists some, but none runs on the architecture or meets the host's requirements.
    Excluded,
    /// The release names several builds of equal standing; ask for one of these.
    Ambiguous(Vec<String>),
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ResolveError::NotListed => write!(f, "the catalog lists no such runtime"),
            ResolveError::Excluded => write!(f, "the catalog lists it, but not for this architecture or host"),
            ResolveError::Ambiguous(builds) => write!(f, "several builds match; name one of {}", builds.join(", ")),
        }
    }
}

impl std::error::Error for ResolveError {}

impl Catalog {
    /// Whether Apple publishes runtime build `build` of `os`, for any architecture or host.
    pub fn lists(&self, os: AppleOs, build: &str) -> bool {
        self.assets.iter().any(|a| a.os == os && a.build.eq_ignore_ascii_case(build))
    }

    /// Whether runtime build `build` of `os` has an image that runs on `arch`: the newest are for
    /// Apple silicon only.
    pub fn runs_on(&self, os: AppleOs, build: &str, arch: Arch) -> bool {
        self.assets.iter().any(|a| a.os == os && a.build.eq_ignore_ascii_case(build) && a.supports(arch))
    }

    /// The build to run `version` on, on a Mac of `arch`: that release's, else its major.minor's
    /// (26.5 for 26.5.1), and how finished it is: a beta when nothing newer is out. Never one for a
    /// single device model.
    pub fn release_build(&self, os: AppleOs, version: Version, arch: Arch) -> Option<(String, Stability)> {
        [version, Version { patch: 0, ..version }]
            .into_iter()
            .find_map(|v| self.resolve(&Request { arch, ..Request::new(os, Selector::Version(v)) }).ok())
            .map(|a| (a.build.clone(), a.stability))
            .filter(|(b, _)| !device_specific_build(b))
    }

    /// The asset for `request`. A release is chosen over a candidate over a beta, then the newest
    /// asset version; of the assets for that build, the one listing only the requested
    /// architecture (the smaller download), then one listing it with others, then one that lists
    /// none. A build selector matches that build exactly, a beta included.
    pub fn resolve(&self, request: &Request) -> Result<&Asset, ResolveError> {
        let listed: Vec<&Asset> = self
            .assets
            .iter()
            .filter(|a| a.os == request.os)
            .filter(|a| match &request.selector {
                Selector::Version(v) => a.os_version == *v,
                Selector::Build(b) => a.build.eq_ignore_ascii_case(b),
            })
            .collect();
        if listed.is_empty() {
            return Err(ResolveError::NotListed);
        }
        let fits: Vec<&Asset> = listed.into_iter().filter(|a| a.supports(request.arch) && a.allows(request.macos, request.xcode)).collect();
        let Some(best) = fits.iter().map(|a| (a.stability, &a.asset_version)).max() else {
            return Err(ResolveError::Excluded);
        };
        let top: Vec<&Asset> = fits.into_iter().filter(|a| (a.stability, &a.asset_version) == best).collect();
        let mut builds: Vec<String> = top.iter().map(|a| a.build.clone()).collect();
        builds.sort();
        builds.dedup();
        let mut top = top;
        if builds.len() > 1 {
            let general: Vec<&String> = builds.iter().filter(|b| !device_specific_build(b)).collect();
            let [only] = general.as_slice() else {
                return Err(ResolveError::Ambiguous(builds));
            };
            let only = (*only).clone();
            top.retain(|a| a.build == only);
        }
        // Arm64-only before universal before unspecified; the catalog's order breaks a tie.
        Ok(top
            .into_iter()
            .min_by_key(|a| {
                if a.only(request.arch) {
                    0
                } else if a.architectures.is_empty() {
                    2
                } else {
                    1
                }
            })
            .expect("top is non-empty"))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    /// A trimmed copy of Apple's catalog (2026-12-12): iOS 12.4, 17.5, 18.6, 26.0 and 27.2,
    /// tvOS 16.0 and watchOS 11.0.
    const CATALOG: &str = include_str!("../testdata/runtime-catalog.plist");

    fn catalog() -> Catalog {
        parse(CATALOG).unwrap()
    }

    fn ask(os: AppleOs, selector: Selector) -> Request {
        Request { arch: Arch::Arm64, ..Request::new(os, selector) }
    }

    fn version(os: AppleOs, v: &str) -> Request {
        ask(os, Selector::Version(Version::parse(v).unwrap()))
    }

    #[test]
    fn parses_every_simulator_entry() {
        let c = catalog();
        assert_eq!(c.assets.len(), 24);
        assert_eq!(c.refresh_secs, Some(86400));
    }

    #[test]
    fn an_old_ios_runtime_has_a_url() {
        let c = catalog();
        let a = c.resolve(&version(AppleOs::Ios, "17.5")).unwrap();
        assert_eq!((a.build.as_str(), a.content), ("21F79", ContentType::DiskImage));
        assert!(matches!(&a.delivery, Delivery::Url(u) if u.starts_with("https://") && u.ends_with(".dmg")), "{:?}", a.delivery);
        assert!(a.size > 1_000_000_000);
        assert_eq!(a.sha256, None);
    }

    #[test]
    fn a_package_has_a_url_too() {
        let c = catalog();
        let a = c.resolve(&version(AppleOs::Ios, "12.4")).unwrap();
        assert_eq!((a.content, a.build.as_str()), (ContentType::Package, "16G73"));
        assert_eq!(a.host.max_host, Version::parse("12.99.0"));
    }

    #[test]
    fn a_cryptex_runtime_is_a_mobile_asset() {
        let c = catalog();
        let a = c.resolve(&version(AppleOs::Ios, "18.6")).unwrap();
        assert_eq!((a.build.as_str(), a.content, &a.delivery), ("22G86", ContentType::CryptexDiskImage, &Delivery::MobileAsset));
        assert_eq!(a.size, 8_858_413_428);
        assert_eq!(a.identifier, "com.apple.dmg.iPhoneSimulatorSDK18_6");
    }

    #[test]
    fn the_arm64_variant_is_the_default_where_both_exist() {
        let c = catalog();
        let a = c.resolve(&version(AppleOs::Ios, "26.0")).unwrap();
        assert_eq!((a.build.as_str(), a.architectures.as_slice()), ("23A343", &[Arch::Arm64][..]));
        assert_eq!(a.size, 7_986_028_446);
        let mut x86 = version(AppleOs::Ios, "26.0");
        x86.arch = Arch::X86_64;
        let a = c.resolve(&x86).unwrap();
        assert_eq!(a.architectures, [Arch::Arm64, Arch::X86_64]);
        assert_eq!(a.size, 10_066_611_438);
    }

    #[test]
    fn an_arm64_only_runtime_is_excluded_on_x86() {
        let c = catalog();
        let mut r = version(AppleOs::Ios, "27.2");
        r.arch = Arch::X86_64;
        assert_eq!(c.resolve(&r), Err(ResolveError::Excluded));
    }

    #[test]
    fn a_release_beats_a_candidate_and_the_general_final_build_beats_the_device_specific_one() {
        let c = catalog();
        assert_eq!(c.resolve(&version(AppleOs::Ios, "27.2")).unwrap().build, "24B8117");
        for b in ["24B91016s", "24B91014"] {
            assert_eq!(c.resolve(&ask(AppleOs::Ios, Selector::Build(b.into()))).unwrap().build, b);
        }
        let rc = c.resolve(&ask(AppleOs::Ios, Selector::Build("24B114".into()))).unwrap();
        assert_eq!(rc.stability, Stability::ReleaseCandidate);
    }

    #[test]
    fn two_general_builds_at_one_level_are_ambiguous() {
        let c = catalog();
        let mut dup = c.clone();
        let mut extra = dup.assets.iter().find(|a| a.build == "24B8117").unwrap().clone();
        extra.build = "24B8200".into();
        dup.assets.push(extra);
        assert_eq!(
            dup.resolve(&version(AppleOs::Ios, "27.2")),
            Err(ResolveError::Ambiguous(vec!["24B8117".into(), "24B8200".into(), "24B91016s".into()]))
        );
    }

    #[test]
    fn only_a_five_digit_build_starting_with_9_is_device_specific() {
        for b in ["24B91011", "24B91014", "24B91016s", "24A94401", "24A94425"] {
            assert!(device_specific_build(b), "{b}");
        }
        for b in ["24B8117", "24B114", "24B5110a", "24B5084k", "22G86", "23A343"] {
            assert!(!device_specific_build(b), "{b}");
        }
    }

    #[test]
    fn a_build_is_exact_and_case_blind_and_may_be_a_beta() {
        let c = catalog();
        let a = c.resolve(&ask(AppleOs::Ios, Selector::Build("23a5308g".into()))).unwrap();
        assert_eq!((a.stability, a.architectures.as_slice()), (Stability::Beta, &[Arch::Arm64][..]));
        assert_eq!(c.resolve(&ask(AppleOs::Ios, Selector::Build("22G86".into()))).unwrap().os_version, Version::new(18, 6, 0));
        assert_eq!(c.resolve(&ask(AppleOs::TvOs, Selector::Build("22G86".into()))), Err(ResolveError::NotListed));
    }

    #[test]
    fn a_release_is_chosen_over_a_beta_of_the_same_version() {
        let c = catalog();
        assert_eq!(c.resolve(&version(AppleOs::WatchOs, "11.0")).unwrap().build, "22R349");
    }

    #[test]
    fn an_os_is_kept_apart() {
        let c = catalog();
        assert_eq!(c.resolve(&version(AppleOs::TvOs, "16.0")).unwrap().build, "20J373");
        assert_eq!(c.resolve(&version(AppleOs::Ios, "16.0")), Err(ResolveError::NotListed));
        assert_eq!(c.resolve(&version(AppleOs::VisionOs, "2.0")), Err(ResolveError::NotListed));
    }

    #[test]
    fn host_requirements_pass_over_an_asset() {
        let c = catalog();
        let mut r = version(AppleOs::Ios, "12.4");
        r.macos = Version::parse("26.0");
        assert_eq!(c.resolve(&r), Err(ResolveError::Excluded));
        r.macos = Version::parse("12.0");
        assert!(c.resolve(&r).is_ok());
    }

    #[test]
    fn a_stated_hash_is_kept_lower_case() {
        let hash = "AB".repeat(32);
        let text = format!(
            "<plist version=\"1.0\"><dict><key>downloadables</key><array><dict>\
             <key>category</key><string>simulator</string><key>contentType</key><string>diskImage</string>\
             <key>fileSize</key><integer>5</integer><key>identifier</key><string>x</string>\
             <key>name</key><string>iOS 9 Simulator</string><key>platform</key><string>com.apple.platform.iphoneos</string>\
             <key>simulatorVersion</key><dict><key>buildUpdate</key><string>13A1</string><key>version</key><string>9.0</string></dict>\
             <key>source</key><dict><key>url</key><string>https://example.test/x.dmg</string></dict>\
             <key>sha256</key><string>{hash}</string><key>version</key><string>9.0.0.0</string>\
             </dict></array></dict></plist>"
        );
        let a = &parse(&text).unwrap().assets[0];
        assert_eq!(a.sha256.as_deref(), Some("ab".repeat(32).as_str()));
        assert_eq!(a.delivery, Delivery::Url("https://example.test/x.dmg".into()));
    }

    #[test]
    fn what_is_not_a_catalog_is_an_error() {
        assert!(parse("not xml").is_err());
        assert!(parse("<plist version=\"1.0\"><dict></dict></plist>").unwrap_err().0.contains("downloadables"));
    }
}
