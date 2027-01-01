//! Which iOS CtrlProxy runner bundle `install` uses (#3489): the `.xctestrun` and the runner app it
//! points at, per variant. The iOS twin of [`super::artifact`] (the Android APK, #3332), pure the same
//! way: the caller looks at the disk, runs `curl` and unpacks the archive.
//!
//! The order is the `.xctestrun` the caller named, then `ondevice/out/ios/ctrlproxy/DerivedData` of a
//! source checkout, then a bundle fetched earlier into `<state dir>/ctrlproxy/<version>/ios/<variant>/`,
//! then a download of the release asset [`asset_name`] with its `.sha256`. A downloaded archive is
//! checked against that digest ([`check_sha256`]: a mismatch is refused and the file deleted), its entry
//! names before anything is unpacked ([`check_entries`]), and the bundle's version against simee's
//! ([`check_version`]). The runner path comes from the `.xctestrun` itself, through
//! [`super::ios::runner`].

use std::path::{Path, PathBuf};

use super::artifact::{DIR, fetched_dir};
pub use super::artifact::{ITEM, approval};
pub use sim_core::desktop_fetch::{RELEASES, parse_sha256, sha256_hex};

/// Refuses a runner bundle whose version (`found`, `None` when it can't be read) isn't simee's
/// `version`: the runner and the host would speak different protocols.
pub fn check_version(runner: &Path, found: Option<&str>, version: &str) -> Result<(), String> {
    match found {
        Some(v) if v == version => Ok(()),
        Some(v) => {
            Err(format!("{} is CtrlProxy {v}, not this simee's {version}: build or fetch the matching runner bundle", runner.display()))
        }
        None => Err(format!("{}'s version can't be read (this simee is {version}): not a CtrlProxy runner, or damaged", runner.display())),
    }
}

/// A runner variant: the platform's simulator build of CtrlProxy's XCTest runner, as
/// `scripts/ondevice-build.sh` names them (`CTRLPROXY_VARIANTS`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    Iphone,
    Tvos,
    Visionos,
    Watchos,
}

impl Variant {
    pub const ALL: [Variant; 4] = [Variant::Iphone, Variant::Tvos, Variant::Visionos, Variant::Watchos];

    /// The name in asset names, the state directory and `ondevice-build.sh ios:<variant>`.
    pub fn name(self) -> &'static str {
        match self {
            Variant::Iphone => "iphone",
            Variant::Tvos => "tvos",
            Variant::Visionos => "visionos",
            Variant::Watchos => "watchos",
        }
    }

    pub fn parse(text: &str) -> Result<Variant, String> {
        Variant::ALL
            .into_iter()
            .find(|v| v.name() == text)
            .ok_or_else(|| format!("variant must be one of iphone|tvos|visionos|watchos (got `{text}`)"))
    }

    /// The Xcode scheme, which prefixes the `.xctestrun`'s file name.
    pub fn scheme(self) -> &'static str {
        match self {
            Variant::Iphone => "AutoMobileTest",
            Variant::Tvos => "AutoMobileTVTest",
            Variant::Visionos => "AutoMobileVisionTest",
            Variant::Watchos => "CtrlProxyWatch",
        }
    }

    /// The products directory's suffix: `Debug-<this>`.
    pub fn products(self) -> &'static str {
        match self {
            Variant::Iphone => "iphonesimulator",
            Variant::Tvos => "appletvsimulator",
            Variant::Visionos => "xrsimulator",
            Variant::Watchos => "watchsimulator",
        }
    }
}

/// The release asset for `variant` of `version` (no leading `v`); its digest is [`sha256_name`] of it.
pub fn asset_name(variant: Variant, version: &str) -> String {
    format!("simee-ctrlproxy-ios-{}-{version}.tar.gz", variant.name())
}

/// The digest file beside `asset`.
pub fn sha256_name(asset: &str) -> String {
    format!("{asset}.sha256")
}

/// `<state dir>/ctrlproxy/<version>/ios/<variant>/`: where a fetch unpacks the archive.
pub fn unpack_dir(state_dir: &Path, version: &str, variant: Variant) -> PathBuf {
    fetched_dir(state_dir, version).join("ios").join(variant.name())
}

/// `<checkout>/ondevice/out/ios/ctrlproxy/DerivedData/Build/Products`: where a source checkout's build
/// leaves every variant's `.xctestrun`.
pub fn built_dir(checkout: &Path) -> PathBuf {
    checkout.join("ondevice/out/ios").join(DIR).join("DerivedData/Build/Products")
}

/// Whether `file` is `variant`'s `.xctestrun` (`<scheme>_<...>.xctestrun`).
pub fn is_xctestrun(variant: Variant, file: &str) -> bool {
    file.strip_prefix(variant.scheme()).is_some_and(|rest| rest.starts_with('_')) && file.ends_with(".xctestrun")
}

/// `variant`'s `.xctestrun` among the file names of a directory (the first in sorted order).
pub fn find_xctestrun(variant: Variant, names: &[String]) -> Option<&str> {
    names.iter().map(String::as_str).filter(|n| is_xctestrun(variant, n)).min()
}

/// Where a runner bundle came from.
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

/// One place a bundle may be. A [`Source::Given`] path is the `.xctestrun` file; the others are the
/// directory to list for [`find_xctestrun`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub source: Source,
}

/// Where a bundle may be on a host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Places {
    /// The `.xctestrun` the caller named.
    pub xctestrun: Option<PathBuf>,
    /// Source checkout roots (the working directory's ancestors, the running binary's).
    pub checkouts: Vec<PathBuf>,
    pub state_dir: Option<PathBuf>,
}

/// Every place a bundle may be, in order: the named file, each checkout's [`built_dir`] (duplicates
/// dropped), then the fetched [`unpack_dir`] of `version`.
pub fn candidates(places: &Places, variant: Variant, version: &str) -> Vec<Candidate> {
    let mut out = Vec::new();
    if let Some(path) = &places.xctestrun {
        out.push(Candidate { path: path.clone(), source: Source::Given });
    }
    for root in &places.checkouts {
        let path = built_dir(root);
        if !out.iter().any(|c| c.path == path) {
            out.push(Candidate { path, source: Source::Checkout });
        }
    }
    if let Some(state) = places.state_dir.as_deref() {
        out.push(Candidate { path: unpack_dir(state, version, variant), source: Source::Fetched });
    }
    out
}

/// What to do next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Use(Candidate),
    /// Download the release archive: nothing is on the disk.
    Fetch,
}

/// The first of `candidates` that `has_xctestrun` says holds the variant's `.xctestrun`. A named file
/// is used without asking: if it is missing, reading it says so, and nothing else stands in for it.
pub fn plan(candidates: &[Candidate], has_xctestrun: impl Fn(&Path) -> bool) -> Step {
    candidates.iter().find(|c| c.source == Source::Given || has_xctestrun(&c.path)).map_or(Step::Fetch, |c| Step::Use(c.clone()))
}

/// What to do with a downloaded archive after its digest is compared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Checked {
    Keep,
    /// Refused: delete the file so a later run can't trust it.
    Delete(String),
}

/// Compares the archive's digest `actual` with the `.sha256` file's text. A digest file that can't be
/// read, or one that differs, refuses the archive.
pub fn check_sha256(asset: &str, sha256_text: &str, actual: &str) -> Checked {
    match parse_sha256(sha256_text, asset) {
        Ok(want) if want.eq_ignore_ascii_case(actual) => Checked::Keep,
        Ok(want) => Checked::Delete(format!("{asset} has SHA-256 {actual}, the release says {want}: refused and deleted")),
        Err(e) => Checked::Delete(format!("{e}: {asset} refused and deleted")),
    }
}

/// The kind of an archive entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryKind {
    File,
    Dir,
    Symlink,
    Hardlink,
    /// A device, FIFO or anything else.
    Other,
}

/// Checks every entry of the archive before any is unpacked: relative names that stay under the
/// unpack directory, and only files and directories (a link could point out of it).
pub fn check_entries<'a>(entries: impl IntoIterator<Item = (&'a str, EntryKind)>) -> Result<(), String> {
    let mut any = false;
    for (name, kind) in entries {
        any = true;
        let bad = |why: &str| Err(format!("the archive's entry `{name}` {why}: refused"));
        if name.is_empty() || name.contains('\0') {
            return bad("has no usable name");
        }
        if name.starts_with('/') || name.starts_with('\\') || name.as_bytes().get(1) == Some(&b':') {
            return bad("is an absolute path");
        }
        if name.split(['/', '\\']).any(|part| part == "..") {
            return bad("climbs out with `..`");
        }
        match kind {
            EntryKind::File | EntryKind::Dir => {}
            EntryKind::Symlink | EntryKind::Hardlink => return bad("is a link"),
            EntryKind::Other => return bad("is not a file or directory"),
        }
    }
    if any { Ok(()) } else { Err("the archive is empty".into()) }
}

#[cfg(test)]
mod tests;
