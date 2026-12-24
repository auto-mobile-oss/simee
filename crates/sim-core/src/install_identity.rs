//! `install {if_changed: true}` (#3051): whether a device already has the identical build, so the
//! install can be skipped.
//!
//! A build's identity is a SHA-256 [`digest`] of named parts: on iOS a bundle's `Info.plist`, its
//! executable and `_CodeSignature/CodeResources` (which hashes every other file of a signed
//! bundle), compared with the same parts of the bundle installed in the device's data directory;
//! on Android every APK given, whole. Android's installed APKs aren't on the host, so what simee
//! installed is kept in a per-device [`Record`] on the host, with the package manager's
//! `codePath` and `lastUpdateTime` at that moment as a marker ([`android_marker`]): an install from
//! outside simee changes them, and the record no longer vouches for the device. [`decide`] turns the two into a [`Verdict`].
//!
//! [`apk_package`] reads the package name an APK declares (its binary `AndroidManifest.xml`'s
//! `package`), which the record is keyed by. Every length is checked, so a damaged or hostile file
//! is `None`, never a panic.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::Digest as _;

/// The SHA-256 of `parts`, each its name and bytes with their lengths before them (so moving bytes
/// between parts changes it), as lowercase hex.
pub fn digest(parts: &[(&str, &[u8])]) -> String {
    let mut h = sha2::Sha256::new();
    for (name, bytes) in parts {
        h.update((name.len() as u64).to_le_bytes());
        h.update(name.as_bytes());
        h.update((bytes.len() as u64).to_le_bytes());
        h.update(bytes);
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// What simee installed of one app on one device.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Installed {
    /// The build's [`digest`].
    pub digest: String,
    /// What the device said of the app right after the install ([`android_marker`]), so an
    /// install from outside simee is noticed. `None` when it said nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub marker: Option<String>,
}

/// One device's installs, by app id, as kept on the host.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    #[serde(default)]
    pub apps: BTreeMap<String, Installed>,
}

impl Record {
    /// A record from its file's text: an unreadable one is empty (every app then installs).
    pub fn parse(text: &str) -> Self {
        serde_json::from_str(text).unwrap_or_default()
    }

    /// The text [`Record::parse`] reads.
    pub fn to_text(&self) -> String {
        serde_json::to_string_pretty(self).unwrap_or_default()
    }
}

/// The file of `device`'s [`Record`] under simee's state directory `state`: `installs/<device>.json`,
/// the id with anything but letters, digits, `.`, `_` and `-` as `_` (and never `.` or `..`).
pub fn record_path(state: &Path, device: &str) -> PathBuf {
    let mut name: String =
        device.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect();
    if name.is_empty() || name.chars().all(|c| c == '.') {
        name = format!("_{name}");
    }
    state.join("installs").join(format!("{name}.json"))
}

/// Whether to install, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Verdict {
    Skip(String),
    Install(String),
}

/// What the device has of the app now: `None` when it isn't installed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OnDevice<'a> {
    /// The installed build's [`digest`], where the host can read it (iOS); `None` on Android.
    pub digest: Option<&'a str>,
    /// What the device says of the app now ([`android_marker`]).
    pub marker: Option<&'a str>,
}

/// The verdict for a build of digest `build`: skip only when the device has the app and either its
/// own bundle hashes to `build`, or the host's record says simee installed `build` and the device's
/// marker is still the one recorded then.
pub fn decide(build: &str, on_device: Option<OnDevice<'_>>, recorded: Option<&Installed>) -> Verdict {
    let Some(now) = on_device else { return Verdict::Install("the app isn't installed".into()) };
    if let Some(digest) = now.digest {
        return if digest == build {
            Verdict::Skip(format!("the installed build is identical (sha256 {})", short(build)))
        } else {
            Verdict::Install("the installed build differs".into())
        };
    }
    let Some(rec) = recorded else { return Verdict::Install("simee has no record of installing this app on this device".into()) };
    if rec.digest != build {
        return Verdict::Install("the build differs from the one simee installed".into());
    }
    if rec.marker.is_none() || rec.marker.as_deref() != now.marker {
        return Verdict::Install("the app was reinstalled or updated since simee installed it".into());
    }
    Verdict::Skip(format!("simee installed this identical build (sha256 {}) and the app wasn't updated since", short(build)))
}

/// What `dumpsys package <package>` (its whole output) says of the installed app, as the marker
/// [`decide`] compares: its `codePath` (a new random directory for every install) and its
/// `lastUpdateTime` (whole seconds), from the package's own `Package [<package>]` section. `None`
/// when the app isn't installed for user 0: no such section, or a section whose `User 0:` line
/// doesn't say `installed=true` (the section stays after `pm uninstall --user 0`, and while
/// another user has the app). `Some(None)` when it names neither field.
pub fn android_marker(dumpsys: &str, package: &str) -> Option<Option<String>> {
    let head = format!("Package [{package}]");
    let mut lines = dumpsys.lines().skip_while(|l| !l.trim_start().starts_with(&head));
    let first = lines.next()?;
    let depth = first.len() - first.trim_start().len();
    let (mut code, mut updated, mut user0) = (None, None, false);
    for line in lines.take_while(|l| l.trim().is_empty() || l.len() - l.trim_start().len() > depth) {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("codePath=") {
            code.get_or_insert(v);
        } else if let Some(v) = line.strip_prefix("lastUpdateTime=") {
            updated.get_or_insert(v);
        } else if let Some(v) = line.strip_prefix("User 0:") {
            user0 |= v.split_whitespace().any(|f| f == "installed=true");
        }
    }
    if !user0 {
        return None;
    }
    Some(match (code, updated) {
        (None, None) => None,
        (code, updated) => Some(format!("{} {}", code.unwrap_or("-"), updated.unwrap_or("-"))),
    })
}

fn short(digest: &str) -> &str {
    digest.get(..12).unwrap_or(digest)
}

/// The largest `AndroidManifest.xml` read (real ones are tens of kilobytes).
const MAX_MANIFEST: u64 = 4 << 20;

/// The package name the APK `apk` (its whole bytes) declares: its `AndroidManifest.xml` found
/// through the central directory, inflated, and read as binary XML. `None` when any of that fails.
pub fn apk_package(apk: &[u8]) -> Option<String> {
    apk_manifest_attr(apk, "package")
}

/// The `android:versionName` the APK `apk` declares, read the way [`apk_package`] reads the package.
pub fn apk_version_name(apk: &[u8]) -> Option<String> {
    apk_manifest_attr(apk, "versionName")
}

fn apk_manifest_attr(apk: &[u8], attr: &str) -> Option<String> {
    manifest_attr(&entry(apk, |name| name == b"AndroidManifest.xml", MAX_MANIFEST)?, attr)
}

/// The largest base APK read out of an APK set.
const MAX_BASE: u64 = 1 << 30;

/// The base APK in the bundletool APK set `apks` (its whole bytes): `splits/base-master.apk`, or
/// for a set built otherwise `universal.apk` or the first standalone. `None` when it has none.
pub fn apk_set_base(apks: &[u8]) -> Option<Vec<u8>> {
    let named = |wanted: fn(&[u8]) -> bool| entry(apks, wanted, MAX_BASE);
    named(|n| n == b"splits/base-master.apk")
        .or_else(|| named(|n| n == b"universal.apk"))
        .or_else(|| named(|n| n.starts_with(b"splits/base-master") && n.ends_with(b".apk")))
        .or_else(|| named(|n| n.starts_with(b"standalones/") && n.ends_with(b".apk")))
}

/// The first entry of the ZIP `apk` whose name is `wanted`, inflated; at most `max` bytes.
fn entry(apk: &[u8], wanted: impl Fn(&[u8]) -> bool, max: u64) -> Option<Vec<u8>> {
    let tail = &apk[apk.len().saturating_sub(crate::apk_sign::TAIL_LEN as usize)..];
    let (cd_at, cd_len) = crate::apk_sign::end_record(tail)?;
    let cd = apk.get(usize::try_from(cd_at).ok()?..usize::try_from(cd_at.checked_add(cd_len)?).ok()?)?;
    let (offset, method, compressed, size) = find_entry(cd, wanted, max)?;
    let local = apk.get(usize::try_from(offset).ok()?..)?;
    let entry = crate::apk_sign::Entry { offset, method, compressed, size };
    let start = usize::try_from(crate::apk_sign::data_offset(&entry, local)?).ok()?;
    let data = apk.get(start..start.checked_add(usize::try_from(compressed).ok()?)?)?;
    match method {
        0 => Some(data.to_vec()),
        8 => inflate(data, size),
        _ => None,
    }
}

/// The first entry named as `wanted` in the central directory `cd`: its local header's offset, method
/// and compressed and inflated sizes. `None` for an encrypted or ZIP64 one, or one over `max` bytes.
fn find_entry(cd: &[u8], wanted: impl Fn(&[u8]) -> bool, max: u64) -> Option<(u64, u16, u64, u64)> {
    let mut at = 0usize;
    loop {
        let h = cd.get(at..at.checked_add(46)?).filter(|h| h[..4] == [0x50, 0x4b, 0x01, 0x02])?;
        let word = |i: usize| u32::from_le_bytes([h[i], h[i + 1], h[i + 2], h[i + 3]]);
        let half = |i: usize| u16::from_le_bytes([h[i], h[i + 1]]);
        let name_len = usize::from(half(28));
        let name = cd.get(at + 46..at + 46 + name_len)?;
        if wanted(name) {
            let (compressed, size, offset) = (word(20), word(24), word(42));
            let ok = h[8] & 1 == 0 && ![compressed, size, offset].contains(&u32::MAX) && u64::from(size) <= max;
            return ok.then(|| (u64::from(offset), half(10), u64::from(compressed), u64::from(size)));
        }
        at += 46 + name_len + usize::from(half(30)) + usize::from(half(32));
    }
}

#[cfg(not(target_family = "wasm"))]
fn inflate(data: &[u8], size: u64) -> Option<Vec<u8>> {
    use std::io::Read as _;
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data).take(size.saturating_add(1)).read_to_end(&mut out).ok()?;
    (out.len() as u64 == size).then_some(out)
}

#[cfg(target_family = "wasm")]
fn inflate(_: &[u8], _: u64) -> Option<Vec<u8>> {
    None
}

const RES_XML: u16 = 0x0003;
const RES_STRING_POOL: u16 = 0x0001;
const RES_XML_START_ELEMENT: u16 = 0x0102;
const UTF8_FLAG: u32 = 1 << 8;
/// `Res_value`'s string type.
const TYPE_STRING: u8 = 0x03;

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

/// The `package` attribute of the first element (`<manifest>`) of a binary XML document.
pub fn manifest_package(xml: &[u8]) -> Option<String> {
    manifest_attr(xml, "package")
}

/// The attribute `attr` of the first element (`<manifest>`) of a binary XML document. `package`
/// has no namespace; the others (`versionName`) are `android:` ones, matched by local name.
fn manifest_attr(xml: &[u8], attr: &str) -> Option<String> {
    if u16_at(xml, 0)? != RES_XML {
        return None;
    }
    let mut at = usize::from(u16_at(xml, 2)?);
    let mut pool: Option<&[u8]> = None;
    while at < xml.len() {
        let kind = u16_at(xml, at)?;
        let header = usize::from(u16_at(xml, at + 2)?);
        let size = usize::try_from(u32_at(xml, at + 4)?).ok()?;
        let chunk = xml.get(at..at.checked_add(size)?)?;
        if size < 8 || header > size {
            return None;
        }
        match kind {
            RES_STRING_POOL => pool = Some(chunk),
            RES_XML_START_ELEMENT => {
                let strings = pool?;
                if string(strings, u32_at(chunk, 20)?)? != "manifest" {
                    return None;
                }
                let attr_start = header + usize::from(u16_at(chunk, 24)?);
                let attr_size = usize::from(u16_at(chunk, 26)?);
                let count = usize::from(u16_at(chunk, 28)?);
                if attr_size < 20 {
                    return None;
                }
                return (0..count).find_map(|i| {
                    let a = attr_start.checked_add(i.checked_mul(attr_size)?)?;
                    let (ns, name, raw) = (u32_at(chunk, a)?, u32_at(chunk, a + 4)?, u32_at(chunk, a + 8)?);
                    if (ns != u32::MAX) != (attr != "package") || string(strings, name)? != attr {
                        return None;
                    }
                    let index = if raw != u32::MAX {
                        raw
                    } else if *chunk.get(a + 15)? == TYPE_STRING {
                        u32_at(chunk, a + 16)?
                    } else {
                        return None;
                    };
                    string(strings, index)
                });
            }
            _ => {}
        }
        at += size;
    }
    None
}

/// String `index` of the string pool chunk `pool`, UTF-8 or UTF-16.
fn string(pool: &[u8], index: u32) -> Option<String> {
    let count = u32_at(pool, 8)?;
    if index >= count {
        return None;
    }
    let flags = u32_at(pool, 16)?;
    let strings = usize::try_from(u32_at(pool, 20)?).ok()?;
    let header = usize::from(u16_at(pool, 2)?);
    let offset = usize::try_from(u32_at(pool, header.checked_add(usize::try_from(index).ok()?.checked_mul(4)?)?)?).ok()?;
    let mut at = strings.checked_add(offset)?;
    if flags & UTF8_FLAG != 0 {
        // Its length in UTF-16 units, then in bytes, each one byte or two with the high bit set.
        fn len8(pool: &[u8], at: &mut usize) -> Option<usize> {
            let first = usize::from(*pool.get(*at)?);
            *at += 1;
            if first & 0x80 == 0 {
                return Some(first);
            }
            let second = usize::from(*pool.get(*at)?);
            *at += 1;
            Some(((first & 0x7f) << 8) | second)
        }
        len8(pool, &mut at)?;
        let bytes = len8(pool, &mut at)?;
        return String::from_utf8(pool.get(at..at.checked_add(bytes)?)?.to_vec()).ok();
    }
    let first = usize::from(u16_at(pool, at)?);
    at += 2;
    let units = if first & 0x8000 == 0 {
        first
    } else {
        let second = usize::from(u16_at(pool, at)?);
        at += 2;
        ((first & 0x7fff) << 16) | second
    };
    let raw = pool.get(at..at.checked_add(units.checked_mul(2)?)?)?;
    String::from_utf16(&raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect::<Vec<_>>()).ok()
}

/// Builders of small APKs for tests (here and in the crates that fetch one).
pub mod testing {
    use super::*;

    /// A binary XML document: a string pool of `strings` (UTF-8 or UTF-16) and one start element
    /// `element` with `attrs` (namespace index or none, name index, raw value index or none, typed
    /// string index).
    pub fn axml(strings: &[&str], utf8: bool, element: u32, attrs: &[(Option<u32>, u32, Option<u32>, u32)]) -> Vec<u8> {
        let mut data = Vec::new();
        let mut offsets = Vec::new();
        for s in strings {
            offsets.push(data.len() as u32);
            if utf8 {
                data.push(s.encode_utf16().count() as u8);
                data.push(s.len() as u8);
                data.extend_from_slice(s.as_bytes());
                data.push(0);
            } else {
                let units: Vec<u16> = s.encode_utf16().collect();
                data.extend_from_slice(&(units.len() as u16).to_le_bytes());
                units.iter().for_each(|u| data.extend_from_slice(&u.to_le_bytes()));
                data.extend_from_slice(&[0, 0]);
            }
        }
        while data.len() % 4 != 0 {
            data.push(0);
        }
        let strings_start = 28 + 4 * offsets.len() as u32;
        let mut pool = Vec::new();
        pool.extend_from_slice(&RES_STRING_POOL.to_le_bytes());
        pool.extend_from_slice(&28u16.to_le_bytes());
        pool.extend_from_slice(&(strings_start + data.len() as u32).to_le_bytes());
        pool.extend_from_slice(&(offsets.len() as u32).to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes());
        pool.extend_from_slice(&(if utf8 { UTF8_FLAG } else { 0 }).to_le_bytes());
        pool.extend_from_slice(&strings_start.to_le_bytes());
        pool.extend_from_slice(&0u32.to_le_bytes());
        offsets.iter().for_each(|o| pool.extend_from_slice(&o.to_le_bytes()));
        pool.extend_from_slice(&data);

        let mut el = Vec::new();
        el.extend_from_slice(&RES_XML_START_ELEMENT.to_le_bytes());
        el.extend_from_slice(&16u16.to_le_bytes());
        el.extend_from_slice(&(36 + 20 * attrs.len() as u32).to_le_bytes());
        el.extend_from_slice(&[1, 0, 0, 0]);
        el.extend_from_slice(&u32::MAX.to_le_bytes());
        el.extend_from_slice(&u32::MAX.to_le_bytes());
        el.extend_from_slice(&element.to_le_bytes());
        el.extend_from_slice(&20u16.to_le_bytes());
        el.extend_from_slice(&20u16.to_le_bytes());
        el.extend_from_slice(&(attrs.len() as u16).to_le_bytes());
        el.extend_from_slice(&[0; 6]);
        for (ns, name, raw, typed) in attrs {
            el.extend_from_slice(&ns.unwrap_or(u32::MAX).to_le_bytes());
            el.extend_from_slice(&name.to_le_bytes());
            el.extend_from_slice(&raw.unwrap_or(u32::MAX).to_le_bytes());
            el.extend_from_slice(&[8, 0, 0, TYPE_STRING]);
            el.extend_from_slice(&typed.to_le_bytes());
        }

        let mut out = Vec::new();
        out.extend_from_slice(&RES_XML.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&((8 + pool.len() + el.len()) as u32).to_le_bytes());
        out.extend_from_slice(&pool);
        out.extend_from_slice(&el);
        out
    }

    #[cfg(not(target_family = "wasm"))]
    /// An APK whose manifest declares `package` and `android:versionName` `version`.
    pub fn apk(package: &str, version: &str) -> Vec<u8> {
        const NS: u32 = 0;
        let strings = ["http://schemas.android.com/apk/res/android", "manifest", "package", "versionName", package, version];
        let attrs = [(None, 2, Some(4), 4), (Some(NS), 3, Some(5), 5)];
        let xml = axml(&strings, true, 1, &attrs);
        crate::apk_sign::testing::zip(&[("classes.dex", b"dex", false), ("AndroidManifest.xml", &xml, true)])
    }
}

#[cfg(test)]
mod tests {
    use super::testing::axml;
    use super::*;

    const STRINGS: &[&str] = &["versionCode", "android", "manifest", "package", "com.example.app"];

    #[test]
    fn the_manifest_package_in_utf8_and_utf16_pools() {
        // `android:versionCode` (namespaced) comes first and isn't the package.
        let attrs = [(Some(1), 0, Some(4), 4), (None, 3, Some(4), 4)];
        for utf8 in [true, false] {
            assert_eq!(manifest_package(&axml(STRINGS, utf8, 2, &attrs)).as_deref(), Some("com.example.app"), "utf8 {utf8}");
        }
        // No raw value: the typed string.
        assert_eq!(manifest_package(&axml(STRINGS, true, 2, &[(None, 3, None, 4)])).as_deref(), Some("com.example.app"));
    }

    #[test]
    fn no_package_from_another_element_a_missing_attribute_or_damaged_bytes() {
        assert_eq!(manifest_package(&axml(STRINGS, true, 0, &[(None, 3, Some(4), 4)])), None, "not <manifest>");
        assert_eq!(manifest_package(&axml(STRINGS, true, 2, &[(Some(1), 3, Some(4), 4)])), None, "android:package");
        assert_eq!(manifest_package(&axml(STRINGS, true, 2, &[(None, 3, Some(99), 99)])), None, "index past the pool");
        let whole = axml(STRINGS, false, 2, &[(None, 3, Some(4), 4)]);
        for cut in 0..whole.len() {
            assert_eq!(manifest_package(&whole[..cut]), None, "cut at {cut}");
        }
        assert_eq!(manifest_package(b"not xml at all"), None);
    }

    #[test]
    fn an_apks_package_through_its_central_directory() {
        let xml = axml(STRINGS, true, 2, &[(None, 3, Some(4), 4)]);
        for deflate in [true, false] {
            let apk = crate::apk_sign::testing::zip(&[("classes.dex", b"dex", false), ("AndroidManifest.xml", &xml, deflate)]);
            assert_eq!(apk_package(&apk).as_deref(), Some("com.example.app"), "deflate {deflate}");
        }
        assert_eq!(apk_package(&crate::apk_sign::testing::zip(&[("classes.dex", b"dex", false)])), None);
        // An APK set's base is an entry of its own.
        let set = crate::apk_sign::testing::zip(&[
            ("toc.pb", b"t", true),
            ("splits/base-en.apk", b"en", false),
            ("splits/base-master.apk", b"base", true),
        ]);
        assert_eq!(apk_set_base(&set).as_deref(), Some(b"base".as_slice()));
        let universal = crate::apk_sign::testing::zip(&[("toc.pb", b"t", true), ("universal.apk", b"all", false)]);
        assert_eq!(apk_set_base(&universal).as_deref(), Some(b"all".as_slice()));
        assert_eq!(apk_set_base(&crate::apk_sign::testing::zip(&[("toc.pb", b"t", false)])), None);
        assert_eq!(apk_package(b"PK"), None);
    }

    #[test]
    fn an_apks_version_name_is_its_android_attribute() {
        let apk = testing::apk("dev.simee.ctrlproxy", "0.4.0");
        assert_eq!(apk_version_name(&apk).as_deref(), Some("0.4.0"));
        assert_eq!(apk_package(&apk).as_deref(), Some("dev.simee.ctrlproxy"));
        // `package` is not namespaced, so it is never taken for `versionName`, nor the reverse.
        let xml = axml(STRINGS, true, 2, &[(None, 3, Some(4), 4)]);
        assert_eq!(manifest_attr(&xml, "versionName"), None);
        assert_eq!(apk_version_name(b"PK"), None);
    }

    #[test]
    fn a_digest_changes_with_any_byte_or_a_moved_boundary() {
        let d = digest(&[("Info.plist", b"ab"), ("exe", b"c")]);
        assert_eq!(d.len(), 64);
        assert_eq!(d, digest(&[("Info.plist", b"ab"), ("exe", b"c")]));
        assert_ne!(d, digest(&[("Info.plist", b"ab"), ("exe", b"d")]), "one byte");
        assert_ne!(d, digest(&[("Info.plist", b"a"), ("exe", b"bc")]), "a byte moved to the next part");
        assert_ne!(d, digest(&[("Info.plis", b"tab"), ("exe", b"c")]), "a byte moved into the name");
    }

    fn rec(digest: &str, marker: Option<&str>) -> Installed {
        Installed { digest: digest.into(), marker: marker.map(str::to_owned) }
    }

    #[test]
    fn ios_compares_the_installed_bundle_itself() {
        let here = |d| Some(OnDevice { digest: Some(d), marker: None });
        assert!(matches!(decide("aa", here("aa"), None), Verdict::Skip(_)));
        assert!(matches!(decide("aa", here("bb"), Some(&rec("aa", None))), Verdict::Install(_)), "the device wins over a record");
        assert!(matches!(decide("aa", None, None), Verdict::Install(_)));
    }

    #[test]
    fn android_trusts_its_record_only_while_the_marker_holds() {
        let now = |m| Some(OnDevice { digest: None, marker: m });
        let t1 = Some("2026-12-10 10:00:00");
        assert_eq!(
            decide("aa", now(t1), Some(&rec("aa", t1))),
            Verdict::Skip("simee installed this identical build (sha256 aa) and the app wasn't updated since".into())
        );
        let Verdict::Install(why) = decide("bb", now(t1), Some(&rec("aa", t1))) else { panic!("a rebuild installs") };
        assert!(why.contains("differs"), "{why}");
        let Verdict::Install(why) = decide("aa", now(Some("2026-12-10 11:00:00")), Some(&rec("aa", t1))) else { panic!() };
        assert!(why.contains("reinstalled"), "{why}");
        assert!(matches!(decide("aa", now(t1), None), Verdict::Install(_)), "no record");
        assert!(matches!(decide("aa", now(None), Some(&rec("aa", None))), Verdict::Install(_)), "no marker vouches for nothing");
        assert!(matches!(decide("aa", None, Some(&rec("aa", t1))), Verdict::Install(_)), "uninstalled since");
    }

    #[test]
    fn the_android_marker_is_the_packages_own_code_path_and_update_time() {
        let dump = "Packages:\n  Package [com.example.app.debug] (1):\n    codePath=/data/app/~~X==/other\n    lastUpdateTime=2026-12-10 09:00:00\n  Package [com.example.app] (2e55320):\n    userId=10210\n    codePath=/data/app/~~lLhw==/com.example.app-SgWm==\n    lastUpdateTime=2026-12-10 11:39:18\n    User 0: ceDataInode=1 installed=true hidden=false\n      firstInstallTime=2026-12-10 11:39:07\n\nQueries:\n  codePath=/elsewhere\n";
        assert_eq!(
            android_marker(dump, "com.example.app"),
            Some(Some("/data/app/~~lLhw==/com.example.app-SgWm== 2026-12-10 11:39:18".into()))
        );
        assert_eq!(android_marker("Packages:\n", "com.example.app"), None, "not installed");
        assert_eq!(
            android_marker(
                "  Package [com.example.app] (1):\n    userId=1\n    User 0: ceDataInode=1 installed=true hidden=false\n",
                "com.example.app"
            ),
            Some(None)
        );
        // The section outlives an uninstall for user 0 (`pm uninstall --user 0`) and stays while
        // another user has the app: user 0 must have it installed.
        let gone = dump.replace("User 0: ceDataInode=1 installed=true", "User 0: ceDataInode=1 installed=false");
        assert_eq!(android_marker(&gone, "com.example.app"), None, "uninstalled for user 0");
        let other = dump.replace("User 0: ceDataInode=1 installed=true", "User 10: ceDataInode=1 installed=true");
        assert_eq!(android_marker(&other, "com.example.app"), None, "installed only for user 10");
        assert_eq!(android_marker("  Package [com.example.app] (1):\n    userId=1\n", "com.example.app"), None, "no user line");
        // A reinstall in the same second moves the code path.
        let again = dump.replace("~~lLhw==/com.example.app-SgWm==", "~~Zq==/com.example.app-Tt==");
        assert_ne!(android_marker(dump, "com.example.app"), android_marker(&again, "com.example.app"));
    }

    #[test]
    fn a_record_round_trips_and_a_damaged_one_is_empty() {
        let mut r = Record::default();
        r.apps.insert("com.example.app".into(), rec("aa", Some("t")));
        assert_eq!(Record::parse(&r.to_text()), r);
        assert_eq!(Record::parse("{not json"), Record::default());
        assert_eq!(Record::parse(""), Record::default());
    }

    #[test]
    fn a_record_path_stays_in_the_installs_directory() {
        let state = Path::new("/s");
        assert_eq!(record_path(state, "Pixel_9_API_36"), Path::new("/s/installs/Pixel_9_API_36.json"));
        assert_eq!(record_path(state, "../x/y"), Path::new("/s/installs/.._x_y.json"));
        assert_eq!(record_path(state, ".."), Path::new("/s/installs/_...json"));
        assert_eq!(record_path(state, ""), Path::new("/s/installs/_.json"));
    }
}
