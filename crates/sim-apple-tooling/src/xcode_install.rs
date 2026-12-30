//! Installing an Xcode from a `.xip` this host can read (#3662), with no Homebrew, `xcodes` or Apple ID:
//! what may be asked for, where the `.xip` comes from, and what `pkgutil` must say of it. The work
//! itself is [`run`].
//!
//! - **One copy.** The `.xip` is copied or downloaded into a private folder beside the destination, and only
//!   that copy is hashed, checked and expanded, so a source that changes meanwhile changes nothing.
//! - **Same checks for every source.** A download is trusted no more than a file on this host.
//! - **Order.** The digest (when one is given), then Apple's signature, then the archive's own
//!   checksums, then expanding, then the app's version, build and code signature, then one rename that
//!   replaces nothing. A check that fails ends the install.
//! - **Two readers.** `native` is [`crate::xip`]; `stock` is `/usr/bin/xip --expand`. `auto` takes the
//!   first and goes on to the second only for a format the first doesn't read, never after a failed check.
//! - **Nothing privileged.** No sudo and no license: the caller says what is left.
//!
//! Everything here is pure or reads a directory's names.

#[cfg(unix)]
pub mod run;

use std::path::{Path, PathBuf};

use sim_core::backend::{self, Requested};
use sim_core::support::Version;

use crate::runtime_fetch::aws_credentials::Var;
use crate::runtime_fetch::{Cache, Fetch, is_sha256};

/// What an install is asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub version: Version,
    pub source: Source,
    /// The SHA-256 the `.xip` must have, lower-case hex.
    pub sha256: Option<String>,
    /// The folder the app goes in.
    pub dir: PathBuf,
    pub backend: Requested,
}

/// Where the `.xip` comes from. A new source is a variant here, its spelling in [`Source::parse`] and its
/// arm where `run` brings the file into staging: everything after that is the same for all.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// A `.xip` file, or a folder that holds one named for the release.
    Local(PathBuf),
    /// The same on an https server or in a bucket.
    Remote(Remote),
}

/// A `.xip` that is downloaded into staging, by the rules and with the credentials of a runtime cache
/// ([`crate::runtime_fetch`]). Its `Debug` has no query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Remote {
    /// The folder the `.xip` is in, with the query an address had.
    store: Cache,
    /// The `.xip` in it; `None`: the one named for the release, which only a bucket can be asked for.
    object: Option<String>,
}

impl Remote {
    /// What answers, errors and logs say: no query.
    pub fn shown(&self) -> String {
        format!("{}/{}", self.store.describe(), self.object.as_deref().unwrap_or_default())
    }
}

impl Source {
    /// `--xip`'s value.
    pub fn parse(text: &str) -> Result<Source, String> {
        let text = text.trim();
        if let Some((scheme, _)) = text.split_once("://") {
            return Err(format!("`xip` is a file or folder on this host, not a {scheme} address: `from` takes https and s3 ones"));
        }
        let path = PathBuf::from(text);
        if !path.is_absolute() {
            return Err(format!(
                "`xip` '{text}' must be an absolute path: a relative one means the working directory of whichever process runs the call"
            ));
        }
        Ok(Source::Local(path))
    }

    /// `--from`'s value: the https address of a `.xip`, or `s3://bucket/key.xip`, or `s3://bucket/prefix/` for the
    /// one there that is named for the release. The rules and the environment (`var`) are a runtime cache's: https,
    /// except from this host, and no credentials in the address.
    pub fn parse_from(text: &str, var: Var<'_>) -> Result<Source, String> {
        let text = text.trim();
        // The text isn't repeated: it may be an address with a secret in it, mistyped.
        let store = Cache::remote(text, var).ok_or(
            "`from` is the https address of a .xip, or s3://bucket/key.xip or s3://bucket/prefix/: a file or folder on this host goes in `xip`",
        )??;
        let remote = match store {
            Cache::Url { base, query } => {
                let named = !text.split('?').next().is_some_and(|t| t.ends_with('/'));
                let whole = base.split_once("://").is_some_and(|(_, rest)| rest.contains('/'));
                let Some((folder, file)) = base.rsplit_once('/').filter(|_| named && whole) else {
                    return Err(format!(
                        "`from` '{base}/' names no file: a web server has no list simee reads, so give the .xip's own address"
                    ));
                };
                Remote { object: Some(file.to_owned()), store: Cache::Url { base: folder.to_owned(), query } }
            }
            Cache::S3 { bucket, prefix, endpoint, region } if prefix.is_empty() || text.ends_with('/') => {
                Remote { store: Cache::S3 { bucket, prefix, endpoint, region }, object: None }
            }
            Cache::S3 { bucket, prefix: key, endpoint, region } => {
                if !key.to_ascii_lowercase().ends_with(".xip") {
                    return Err(format!("`from` 's3://{bucket}/{key}' isn't a .xip: end a folder's address with `/`"));
                }
                let (prefix, file) = key.rsplit_once('/').unwrap_or(("", key.as_str()));
                let object = Some(file.to_owned());
                Remote { store: Cache::S3 { bucket, prefix: prefix.to_owned(), endpoint, region }, object }
            }
            Cache::Dir(_) => return Err("`from` is an address: a file or folder on this host goes in `xip`".into()),
        };
        Ok(Source::Remote(remote))
    }
}

/// `xip_sha256`: 64 hex digits, any case.
pub fn parse_sha256(text: &str) -> Result<String, String> {
    let sha = text.trim().to_ascii_lowercase();
    if is_sha256(&sha) { Ok(sha) } else { Err(format!("`xip_sha256` is a SHA-256 of 64 hex digits, not '{text}'")) }
}

/// `Xcode-27.2.0.app`: what simee calls the release it installs, as `xcodes` does.
pub fn app_name(v: Version) -> String {
    format!("Xcode-{}.{}.{}.app", v.major, v.minor, v.patch)
}

/// Which Macs a `.xip` is for, by its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flavor {
    AppleSilicon,
    Universal,
    /// The name says neither.
    Plain,
}

/// The final release a `.xip`'s name says it holds: Apple's `Xcode_27.2.xip` and `Xcode_27.2_Apple_silicon.xip`,
/// or `xcodes`' `Xcode-27.2.0+27C5048a.xip`. `None` for any other name, a beta's or a release candidate's
/// among them.
pub fn release_of(name: &str) -> Option<(Version, Flavor)> {
    let name = name.to_ascii_lowercase();
    let stem = name.strip_suffix(".xip")?;
    let stem = stem.strip_prefix("xcode_").or_else(|| stem.strip_prefix("xcode-"))?;
    let (version, rest) = stem.split_once('_').unwrap_or((stem, ""));
    let version = version.split_once('+').map_or(version, |(v, _)| v);
    let flavor = match rest {
        "" => Flavor::Plain,
        "apple_silicon" => Flavor::AppleSilicon,
        "universal" => Flavor::Universal,
        _ => return None,
    };
    Some((Version::parse(version)?, flavor))
}

/// Which Macs the `.xip` called `name` is for, when it is one of the release `version`: Apple's name, with spaces
/// for its underscores, or a browser's numbered copy of either (`Xcode_27.2 (1).xip`, `Xcode_27.2-2.xip`).
pub fn named_for(name: &str, version: Version) -> Option<Flavor> {
    let name = name.to_ascii_lowercase().replace(' ', "_");
    let stem = name.strip_suffix(".xip")?;
    let of = |stem: &str| release_of(&format!("{stem}.xip")).filter(|(v, _)| *v == version).map(|(_, f)| f);
    of(stem).or_else(|| of(uncopied(stem)?))
}

/// `stem` without the number a browser gave a copy.
fn uncopied(stem: &str) -> Option<&str> {
    let (rest, number) = match stem.strip_suffix(')') {
        Some(s) => s.rsplit_once('(')?,
        None => stem.rsplit_once(['-', '_'])?,
    };
    let number = (1..=4).contains(&number.len()) && number.bytes().all(|b| b.is_ascii_digit());
    number.then(|| rest.trim_end_matches('_'))
}

/// The `.xip` of `version` among a folder's `names`: on Apple silicon the one for it, else the universal
/// one. Of copies, the one with the name as Apple gives it. Others that fit equally are refused rather than
/// guessed at.
pub fn pick(names: &[String], version: Version, arm64: bool) -> Result<&str, String> {
    let order: &[Flavor] =
        if arm64 { &[Flavor::AppleSilicon, Flavor::Universal, Flavor::Plain] } else { &[Flavor::Universal, Flavor::Plain] };
    for flavor in order {
        let fits: Vec<&str> = names.iter().map(String::as_str).filter(|n| named_for(n, version) == Some(*flavor)).collect();
        let exact: Vec<&str> = fits.iter().copied().filter(|n| release_of(n).is_some()).collect();
        match if exact.is_empty() { &fits[..] } else { &exact[..] } {
            [] => {}
            [one] => return Ok(one),
            _ => return Err(format!("{} hold Xcode {version}: name one of them", fits.join(" and "))),
        }
    }
    let mut xips: Vec<&str> = names.iter().map(String::as_str).filter(|n| n.to_ascii_lowercase().ends_with(".xip")).collect();
    xips.sort_unstable();
    let there = if xips.is_empty() { "it holds no .xip".to_owned() } else { format!("it holds {}", xips.join(", ")) };
    Err(format!("no .xip named for Xcode {version} (`Xcode_{version}.xip`): {there}"))
}

/// What `pkgutil --check-signature` says of a file Apple signed for distribution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Signature {
    pub status: String,
    /// The certificates' names, the signer's first.
    pub chain: Vec<String>,
}

/// The status and certificates of an Apple `.xip`, by `pkgutil`'s words for Apple's packages.
const STATUS: &str = "signed Apple Software";
const CHAIN: [&str; 3] = ["Software Update", "Apple Software Update Certification Authority", "Apple Root CA"];

/// Reads what `pkgutil --check-signature` printed and accepts only Apple's own signature: exactly one
/// status, `STATUS`, and exactly the certificates of `CHAIN` in order. A Developer ID signature also
/// ends at Apple Root CA, so the chain's end alone says nothing.
///
/// The words are those of macOS 27 for the `.xip` of Xcode 27.2. Anything else is refused with what was read, so a difference shows at once and lets nothing in.
pub fn signature(printed: &str) -> Result<Signature, String> {
    let lines: Vec<&str> = printed.lines().map(str::trim).collect();
    let statuses: Vec<&str> = lines.iter().filter_map(|l| l.strip_prefix("Status:")).map(str::trim).collect();
    let status = match statuses[..] {
        [one] => one,
        [] => return Err(format!("pkgutil gave no signature status: {}", printed.trim())),
        _ => return Err(format!("pkgutil gave {} signature statuses", statuses.len())),
    };
    if status != STATUS {
        return Err(format!("the .xip isn't signed by Apple: pkgutil says \"{status}\", not \"{STATUS}\""));
    }
    if lines.iter().filter(|l| **l == "Certificate Chain:").count() != 1 {
        return Err("pkgutil gave no certificate chain, or more than one".into());
    }
    let mut chain = Vec::new();
    for line in lines.iter().skip_while(|l| **l != "Certificate Chain:") {
        let Some((number, name)) = line.split_once(". ") else { continue };
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if number != (chain.len() + 1).to_string() {
            return Err(format!("pkgutil's certificate chain isn't in order at \"{line}\""));
        }
        chain.push(name.trim().to_owned());
    }
    if chain != CHAIN {
        return Err(format!("the .xip isn't signed as Apple signs Xcode: its certificates are \"{}\"", chain.join("\", \"")));
    }
    Ok(Signature { status: status.to_owned(), chain })
}

/// The code signing requirement an Xcode must meet: Apple's own signature, not a Developer ID, on Xcode.
pub const REQUIREMENT: &str = "anchor apple and identifier \"com.apple.dt.Xcode\"";

/// What an install did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// The release was there: nothing was read or written.
    Already {
        app: PathBuf,
    },
    Installed(Box<Done>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Done {
    pub app: PathBuf,
    pub build: String,
    /// The `.xip` as named by the source: its path, or its address without the query.
    pub xip: String,
    pub xip_bytes: u64,
    pub sha256: String,
    pub signature: Signature,
    /// Whether the build is one of the published releases as this host knows them. When it isn't, a release
    /// candidate, which calls itself by the final version, can't be told from the release.
    pub listed: bool,
    pub backend: backend::Path,
    /// Why `auto` went on to the stock reader.
    pub fallback: Option<String>,
    /// The staging folder, when it couldn't be removed.
    pub leftover: Option<PathBuf>,
}

/// Why an install ended without one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fail {
    Canceled,
    Refused(String),
    /// Why it ended, and the staging folder, which couldn't be removed.
    Leftover(Box<Fail>, PathBuf),
    /// Why it ended while `xip` ran, and the folder where `xip` may have left what it wrote. It isn't looked
    /// at or cleaned: it is another program's, and other runs of `xip` use it too.
    ToolLeftover(Box<Fail>, PathBuf),
}

impl From<String> for Fail {
    fn from(why: String) -> Fail {
        Fail::Refused(why)
    }
}

impl From<&str> for Fail {
    fn from(why: &str) -> Fail {
        Fail::Refused(why.to_owned())
    }
}

/// What an install asks of this host, so a test answers it.
pub trait Host {
    /// What `pkgutil --check-signature` printed for `xip`; `Refused` when it didn't exit 0.
    fn check_signature(&self, xip: &Path) -> Result<String, Fail>;
    /// Whether `app` and all it holds have a valid code signature that meets [`REQUIREMENT`].
    fn verify_app(&self, app: &Path) -> Result<(), Fail>;
    /// `xip --expand` of `xip` into the folder `into`.
    fn stock_expand(&self, xip: &Path, into: &Path) -> Result<(), Fail>;
    /// Where `xip` writes before it moves the app into place, if that isn't the folder it is given.
    fn stock_work(&self) -> Option<PathBuf> {
        None
    }
    /// What gets a [`Source::Remote`].
    fn fetch(&self) -> &dyn Fetch;
    /// Bytes free on the volume of `dir`; `None`: not known.
    fn free(&self, dir: &Path) -> Option<u64>;
    /// Has the disk hold everything written so far.
    fn flush(&self, app: &Path) -> Result<(), String>;
    fn canceled(&self) -> bool;
    /// `done` of `total` of `phase`.
    fn step(&self, phase: &str, done: u64, total: u64, message: &str);
    fn arm64(&self) -> bool {
        cfg!(target_arch = "aarch64")
    }
}

#[cfg(test)]
#[path = "xcode_install_tests.rs"]
mod tests;
