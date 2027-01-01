//! `apk_check` (#5474): whether an app's APKs (a base and its splits) will install and run, read on
//! the host, and against a device's ABIs, API level, page size and installed copy when they are known.
//!
//! [`read`] takes what the checks need from one file in small ranges: its `AndroidManifest.xml`, the
//! first bytes of each `lib/<abi>/*.so` (its ELF program headers) and where a stored one's bytes
//! start, and its signers. [`check`] compares the files with each other and with [`DeviceFacts`].
//! What couldn't be read or compared is a [`Skipped`], never a finding and never silence.
//!
//! An APK is untrusted: every offset is checked against the file, every read has a cap, and damage is
//! a [`Skipped`] or an error.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek};

use serde::Serialize;

use crate::apk_sign::{self, Entry, Signing};
use crate::apk_splits::range;

/// The largest compressed or inflated `AndroidManifest.xml` read.
const MAX_MANIFEST: u64 = 4 << 20;
/// The most libraries of one APK whose headers are read.
const MAX_LIBRARIES: usize = 4096;
/// How much of a library is read: its program headers follow its header.
const ELF_PREFIX: u64 = 16 << 10;
/// The libraries a sentence names; `libraries` has [`MAX_LISTED`].
const NAMED: usize = 3;
const MAX_LISTED: usize = 50;

const PAGE_4K: u64 = 4 << 10;
const PAGE_16K: u64 = 16 << 10;
/// From this API level a 16 KB device runs an app aligned for 4 KB in page size compatibility mode.
const PAGE_COMPAT_API: u32 = 36;
/// From this API level the package manager checks `requiredSplitTypes`.
const SPLIT_TYPES_API: u32 = 31;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The package manager refuses it, or a library in it can't load.
    WillFail,
    /// It depends on the device, or on what the app does.
    MayFail,
}

/// Each finding's stable code.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    NoMatchingAbi,
    AbiMissingLibraries,
    #[serde(rename = "elf_not_16kb_aligned")]
    ElfNot16kbAligned,
    ZipNotPageAligned,
    #[serde(rename = "zip_not_16kb_aligned")]
    ZipNot16kbAligned,
    MissingBase,
    MissingSplit,
    DuplicateSplit,
    SplitPackageMismatch,
    SplitVersionMismatch,
    SplitSignerMismatch,
    MinSdkTooHigh,
    Unsigned,
    InstalledSignerMismatch,
}

impl Code {
    /// Whether the package manager is what stops it, so it can be why an install failed. The others
    /// show when the app runs.
    pub fn at_install(self) -> bool {
        !matches!(self, Code::AbiMissingLibraries | Code::ElfNot16kbAligned)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Finding {
    pub code: Code,
    pub severity: Severity,
    pub file: String,
    pub message: String,
    /// The libraries it is about, at most 50.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub libraries: Vec<String>,
}

/// The five checks, and the version name the answer carries, as [`Skipped`] names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    Abis,
    PageSize,
    Splits,
    ApiLevel,
    Signature,
    VersionName,
}

/// A check that couldn't be made, or not for all of a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Skipped {
    pub check: Check,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    pub reason: String,
}

/// What a manifest declares that the checks read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Manifest {
    pub package: String,
    /// `versionCodeMajor` and `versionCode` as one number, as the package manager compares them.
    pub version_code: u64,
    /// `android:versionName`; `None` when it declares none, `Err` why what it declares isn't known.
    pub version_name: Option<Result<String, &'static str>>,
    /// The split's name; `None` for a base.
    pub split: Option<String>,
    /// `Err`: a preview's codename. An app that declares none runs from 1.
    pub min_sdk: Option<Result<u32, String>>,
    /// `android:isSplitRequired`.
    split_required: bool,
    /// The Play Core library's own `com.android.vending.splits.required`.
    play_splits_required: bool,
    required_split_types: BTreeSet<String>,
    split_types: BTreeSet<String>,
    /// Whether libraries are copied out at install (the platform's default). `None`: a resource says.
    extract_native_libs: Option<bool>,
}

impl Manifest {
    fn parse(xml: &[u8]) -> Result<Manifest, String> {
        let mut elements = crate::axml::elements(xml).ok_or("its AndroidManifest.xml isn't binary XML")?;
        let root = elements.next().ok_or("its AndroidManifest.xml is empty")??;
        if !root.is("manifest") {
            return Err("its AndroidManifest.xml doesn't start with <manifest>".into());
        }
        let types = |name: &str| -> BTreeSet<String> {
            let text = root.attr(true, name).and_then(|a| a.text()).unwrap_or_default();
            text.split(',').map(str::trim).filter(|t| !t.is_empty()).map(str::to_owned).collect()
        };
        let number = |name: &str| root.attr(true, name).and_then(|a| a.int()).map_or(0, u64::from);
        let yes = |e: &crate::axml::Element<'_>, name: &str| e.attr(true, name).and_then(|a| a.boolean()) == Some(true);
        let mut m = Manifest {
            package: root.attr(false, "package").and_then(|a| a.text()).ok_or("its manifest names no package")?,
            version_code: number("versionCodeMajor") << 32 | number("versionCode"),
            version_name: root.attr(true, "versionName").map(|a| match a.text() {
                _ if a.is_reference() => Err("its versionName is a resource, whose value the manifest doesn't hold"),
                Some(name) => Ok(name),
                None => Err("its versionName isn't text that can be read"),
            }),
            split: root.attr(false, "split").and_then(|a| a.text()).filter(|s| !s.is_empty()),
            min_sdk: None,
            split_required: yes(&root, "isSplitRequired"),
            play_splits_required: false,
            required_split_types: types("requiredSplitTypes"),
            split_types: types("splitTypes"),
            extract_native_libs: Some(true),
        };
        let mut application = false;
        for e in elements {
            let e = e?;
            if m.min_sdk.is_none() && e.is("uses-sdk") {
                m.min_sdk = e.attr(true, "minSdkVersion").and_then(|a| a.int().map(Ok).or_else(|| a.text().map(Err)));
            } else if !application && e.is("application") {
                application = true;
                m.split_required |= yes(&e, "isSplitRequired");
                m.extract_native_libs = e.attr(true, "extractNativeLibs").map_or(Some(true), |a| a.boolean());
            } else if !m.play_splits_required && e.is("meta-data") {
                m.play_splits_required = yes(&e, "value")
                    && e.attr(true, "name").and_then(|a| a.text()).is_some_and(|n| n == "com.android.vending.splits.required");
            }
        }
        Ok(m)
    }
}

/// A `lib/<abi>/<name>.so`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Library {
    abi: String,
    name: String,
    /// Where its bytes start in the file, when it is stored (not compressed).
    stored_at: Option<u64>,
    /// The smallest alignment of its loadable segments: read for 64-bit ABIs only.
    align: Option<u64>,
}

/// What [`read`] took from one file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Apk {
    pub file: String,
    pub manifest: Result<Manifest, String>,
    pub libraries: Vec<Library>,
    pub signing: Result<Signing, String>,
    /// What of its libraries couldn't be read.
    unread: Vec<String>,
}

impl Apk {
    fn declared(&self) -> Option<&Manifest> {
        self.manifest.as_ref().ok()
    }
}

/// What the checks compare with, from the device. `None` and `Err` are what it didn't say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceFacts {
    pub api: Option<u32>,
    /// `ro.product.cpu.abilist`, in preference order, the ABIs a native bridge translates included.
    pub abis: Vec<String>,
    pub page_size: Option<u64>,
    /// The installed copy's certificates; `None` when the package isn't installed.
    pub installed: Option<Result<Vec<String>, String>>,
}

/// One `adb shell` line that prints what [`DeviceFacts::from_output`] reads.
pub const DEVICE_COMMAND: &str = "echo \"abis=$(getprop ro.product.cpu.abilist)\"; echo \"api=$(getprop ro.build.version.sdk)\"; \
                                  echo \"page=$(getconf PAGE_SIZE 2>/dev/null)\"";

impl DeviceFacts {
    pub fn from_output(output: &str) -> DeviceFacts {
        let value = |key: &str| output.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).unwrap_or("").trim();
        DeviceFacts {
            api: value("api").parse().ok(),
            abis: parse_abis(value("abis")),
            page_size: value("page").parse().ok().filter(|p: &u64| p.is_power_of_two()),
            installed: None,
        }
    }
}

/// What [`check`] found.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Those that will fail first.
    pub findings: Vec<Finding>,
    pub not_checked: Vec<Skipped>,
}

impl Report {
    /// `will_fail`, `may_fail` or `nothing_found`, which `not_checked` may qualify.
    pub fn verdict(&self) -> &'static str {
        match self.findings.iter().map(|f| f.severity).min() {
            Some(Severity::WillFail) => "will_fail",
            Some(Severity::MayFail) => "may_fail",
            None => "nothing_found",
        }
    }

    /// The findings that can be why the package manager refused these files, as the end of the
    /// install's error; empty when there are none.
    pub fn beside_failure(&self) -> String {
        let lines: Vec<String> = self
            .findings
            .iter()
            .filter(|f| f.code.at_install())
            .map(|f| {
                let code = serde_json::to_value(f.code).ok().and_then(|c| c.as_str().map(str::to_owned)).unwrap_or_default();
                format!("\napk_check: {} ({code}, {})", f.message, f.file)
            })
            .collect();
        lines.concat()
    }

    fn found(&mut self, code: Code, severity: Severity, file: &str, message: String) {
        self.findings.push(Finding { code, severity, file: file.to_owned(), message, libraries: Vec::new() });
    }

    fn found_in(&mut self, code: Code, severity: Severity, file: &str, libraries: &[&Library], why: &str) {
        let paths: Vec<String> = libraries.iter().map(|l| format!("lib/{}/{}", l.abi, l.name)).collect();
        self.found(code, severity, file, format!("{} {why}", some_of(&paths)));
        if let Some(f) = self.findings.last_mut() {
            f.libraries = paths.into_iter().take(MAX_LISTED).collect();
        }
    }

    fn skip(&mut self, check: Check, file: Option<&str>, reason: impl Into<String>) {
        self.not_checked.push(Skipped { check, file: file.map(str::to_owned), reason: reason.into() });
    }
}

/// `names` in a sentence: the first [`NAMED`], and how many more.
fn some_of(names: &[String]) -> String {
    let shown = names.iter().take(NAMED).map(String::as_str).collect::<Vec<_>>().join(", ");
    match names.len().saturating_sub(NAMED) {
        0 => shown,
        more => format!("{shown} and {more} more"),
    }
}

/// `len` bytes at `start`, when the file has them.
fn bytes_at<R: Read + Seek>(file: &mut R, size: u64, start: u64, len: u64) -> Result<Vec<u8>, String> {
    if start.checked_add(len).is_none_or(|end| end > size) {
        return Err("it names bytes past the end of the file".into());
    }
    range(file, start, len)
}

/// Where `entry`'s bytes start.
fn data_at<R: Read + Seek>(file: &mut R, size: u64, entry: &Entry) -> Result<u64, String> {
    let local = bytes_at(file, size, entry.offset, apk_sign::LOCAL_HEADER_LEN)?;
    apk_sign::data_offset(entry, &local).ok_or_else(|| "it has no local file header where the directory says".to_owned())
}

/// Reads the APK in `r` (`size` bytes long), named `file` in the findings. `Err` when it isn't a ZIP
/// file whose directory can be read.
pub fn read<R: Read + Seek>(file: &str, r: &mut R, size: u64) -> Result<Apk, String> {
    let tail_at = size.saturating_sub(apk_sign::TAIL_LEN);
    let tail = range(r, tail_at, size - tail_at)?;
    let (cd_at, cd_size) = apk_sign::end_record(&tail).ok_or("not a ZIP file this can read (or a ZIP64 one)")?;
    if cd_size > apk_sign::MAX_DIRECTORY {
        return Err("its directory is too large to read".into());
    }
    let directory = bytes_at(r, size, cd_at, cd_size).map_err(|e| format!("its directory: {e}"))?;

    let manifest = (|| {
        let listed = apk_sign::listed(&directory).find(|l| l.name == b"AndroidManifest.xml").ok_or("it has no AndroidManifest.xml")?;
        let entry = listed.entry;
        if !listed.plain || entry.compressed > MAX_MANIFEST || entry.size > MAX_MANIFEST {
            return Err("its AndroidManifest.xml is encrypted or too large to read".to_owned());
        }
        let at = data_at(r, size, &entry)?;
        let packed = bytes_at(r, size, at, entry.compressed)?;
        Manifest::parse(&crate::install_identity::unpack(&entry, &packed).ok_or("its AndroidManifest.xml doesn't inflate")?)
    })();

    let (mut libraries, mut unread) = (Vec::new(), Vec::new());
    let mut found = apk_sign::listed(&directory).filter_map(|l| Some((library(l.name)?, l)));
    for ((abi, name), listed) in found.by_ref().take(MAX_LIBRARIES) {
        let mut lib = Library { abi, name, stored_at: None, align: None };
        if let Err(why) = headers(r, size, &listed, &mut lib) {
            unread.push(format!("lib/{}/{}: {why}", lib.abi, lib.name));
        }
        libraries.push(lib);
    }
    let more = found.count();
    if more > 0 {
        unread.push(format!("{more} libraries past the first {MAX_LIBRARIES}"));
    }
    let signing = crate::apk_splits::signing_of_reader(r, size);
    Ok(Apk { file: file.to_owned(), manifest, libraries, signing, unread })
}

/// The ABI and file name of an entry the package manager takes for a library.
fn library(entry: &[u8]) -> Option<(String, String)> {
    let (abi, name) = std::str::from_utf8(entry).ok()?.strip_prefix("lib/")?.split_once('/')?;
    (!abi.is_empty() && !name.contains('/') && name.len() > ".so".len() && name.ends_with(".so")).then(|| (abi.to_owned(), name.to_owned()))
}

fn is_64_bit(abi: &str) -> bool {
    matches!(abi, "arm64-v8a" | "x86_64" | "riscv64")
}

/// Fills in where `lib` starts, and its segments' alignment.
fn headers<R: Read + Seek>(r: &mut R, size: u64, listed: &apk_sign::Listed<'_>, lib: &mut Library) -> Result<(), String> {
    let entry = listed.entry;
    if !listed.plain {
        return Err("it is encrypted, or past what a ZIP32 directory can say".into());
    }
    let at = data_at(r, size, &entry)?;
    if entry.method == 0 {
        lib.stored_at = Some(at);
    }
    if !is_64_bit(&lib.abi) {
        return Ok(());
    }
    let start = bytes_at(r, size, at, entry.compressed.min(ELF_PREFIX))?;
    let start = match entry.method {
        0 => start,
        8 => inflate_start(&start),
        method => return Err(format!("it is compressed with method {method}, which Android doesn't read")),
    };
    lib.align = load_alignment(&start)?;
    Ok(())
}

/// The first [`ELF_PREFIX`] bytes that the first bytes of a deflated file inflate to.
#[cfg(not(target_family = "wasm"))]
fn inflate_start(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // Its end is cut off, which is an error once everything before it is read.
    let _ = flate2::read::DeflateDecoder::new(data).take(ELF_PREFIX).read_to_end(&mut out);
    out
}

#[cfg(target_family = "wasm")]
fn inflate_start(_: &[u8]) -> Vec<u8> {
    Vec::new()
}

/// The smallest `p_align` of the loadable segments of the 64-bit ELF file that starts with `elf`, as the
/// linker compares it with the page size; `None` when it has none that says.
fn load_alignment(elf: &[u8]) -> Result<Option<u64>, String> {
    const PT_LOAD: [u8; 4] = 1u32.to_le_bytes();
    let word = |at: usize| elf.get(at..)?.first_chunk::<8>().map(|b| u64::from_le_bytes(*b));
    let half = |at: usize| elf.get(at..)?.first_chunk::<2>().map(|b| usize::from(u16::from_le_bytes(*b)));
    // The class (64-bit) and the byte order (little endian) follow the magic.
    if !elf.starts_with(b"\x7fELF\x02\x01") {
        return Err("it isn't a 64-bit ELF library".into());
    }
    let (Some(at), Some(entry), Some(count)) = (word(32), half(54), half(56)) else {
        return Err("its ELF header is cut short".into());
    };
    if entry < 56 {
        return Err("its ELF program headers are damaged".into());
    }
    let table = usize::try_from(at).ok().and_then(|at| elf.get(at..at.checked_add(entry * count)?));
    let table = table.ok_or_else(|| format!("its ELF program headers aren't in its first {} KB", ELF_PREFIX >> 10))?;
    let aligns = table.chunks_exact(entry).filter(|h| h.starts_with(&PT_LOAD));
    let aligns = aligns.filter_map(|h| h.get(48..56)?.first_chunk::<8>().map(|b| u64::from_le_bytes(*b)));
    Ok(aligns.filter(|a| *a > 1 && a.is_power_of_two()).min())
}

/// Checks `apks`, the APKs of one app in any order, against each other and `device`.
pub fn check(apks: &[Apk], device: Option<&DeviceFacts>) -> Report {
    let mut r = Report::default();
    let base = apks.iter().find(|a| a.declared().is_some_and(|m| m.split.is_none()));
    let abi = abis(&mut r, apks, device);
    page_size(&mut r, apks, base.and_then(Apk::declared), device, &abi);
    splits(&mut r, apks, base, device);
    api_level(&mut r, base, device);
    signatures(&mut r, apks, base, device);
    if let Some((apk, Manifest { version_name: Some(Err(why)), .. })) = subject(apks) {
        r.skip(Check::VersionName, Some(&apk.file), *why);
    }
    r.findings.sort_by_key(|f| f.severity);
    r
}

/// The file whose package and version are the app's, with its manifest: the base, or with none given
/// the first that has a manifest.
pub fn subject(apks: &[Apk]) -> Option<(&Apk, &Manifest)> {
    let declared = || apks.iter().filter_map(|a| Some((a, a.declared()?)));
    declared().find(|(_, m)| m.split.is_none()).or_else(|| declared().next())
}

/// The ABIs whose libraries a device would run.
enum Runs {
    /// Any of them: no device says which.
    Any,
    Abi(String),
    /// The device runs none, or there are no libraries.
    None,
}

impl Runs {
    fn has(&self, abi: &str) -> bool {
        match self {
            Runs::Any => true,
            Runs::Abi(a) => a == abi,
            Runs::None => false,
        }
    }
}

/// The ABIs present against the device's, and an ABI that has fewer libraries than another.
fn abis(r: &mut Report, apks: &[Apk], device: Option<&DeviceFacts>) -> Runs {
    for a in apks {
        for why in &a.unread {
            r.skip(Check::PageSize, Some(&a.file), why);
        }
    }
    let mut present: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for l in apks.iter().flat_map(|a| &a.libraries) {
        present.entry(&l.abi).or_default().insert(&l.name);
    }
    let with = |abi: &str| apks.iter().find(|a| a.libraries.iter().any(|l| l.abi == abi)).map_or("", |a| a.file.as_str());
    let Some(&first) = present.keys().next() else { return Runs::None };
    let runs = match device {
        None => {
            r.skip(Check::Abis, None, "no `device` to compare the libraries' ABIs with");
            Runs::Any
        }
        Some(d) if d.abis.is_empty() => {
            r.skip(Check::Abis, None, "the device didn't say which ABIs it runs");
            Runs::Any
        }
        Some(d) => match d.abis.iter().find(|a| present.contains_key(a.as_str())) {
            Some(abi) => Runs::Abi(abi.clone()),
            None => {
                let have = present.keys().copied().collect::<Vec<_>>().join(", ");
                let message = format!("its native libraries are for {have} and the device runs {}", d.abis.join(", "));
                r.found(Code::NoMatchingAbi, Severity::WillFail, with(first), message);
                Runs::None
            }
        },
    };
    for (abi, own) in present.iter().filter(|(a, _)| runs.has(a)) {
        // Against the ABI that has the most this one lacks.
        let lacks = |other: &BTreeSet<&str>| other.difference(own).map(|n| (*n).to_owned()).collect::<Vec<_>>();
        let Some((other, missing)) =
            present.iter().map(|(o, names)| (*o, lacks(names))).max_by_key(|(_, m)| m.len()).filter(|(_, m)| !m.is_empty())
        else {
            continue;
        };
        let message =
            format!("lib/{abi} has no {}, which lib/{other} has: loading one there throws UnsatisfiedLinkError", some_of(&missing));
        r.found(Code::AbiMissingLibraries, Severity::MayFail, with(abi), message);
        if let Some(f) = r.findings.last_mut() {
            f.libraries = missing.into_iter().take(MAX_LISTED).collect();
        }
    }
    runs
}

/// 16 KB pages: the libraries' segments, and where the ones loaded from inside the APK start.
fn page_size(r: &mut Report, apks: &[Apk], base: Option<&Manifest>, device: Option<&DeviceFacts>, runs: &Runs) {
    if apks.iter().all(|a| a.libraries.is_empty()) {
        return;
    }
    let page = device.and_then(|d| d.page_size);
    if device.is_some() && page.is_none() {
        r.skip(Check::PageSize, None, "the device didn't say its page size: checked for 16 KB pages, which it may not have");
    }
    let wants_16k = page.is_none_or(|p| p > PAGE_4K);
    // Without a device to say, or with compatibility mode there, it may still run.
    let (severity, there) = match (page, device.and_then(|d| d.api)) {
        (Some(_), Some(api)) if api < PAGE_COMPAT_API => (Severity::WillFail, "this device's 16 KB pages need that"),
        (Some(_), _) => (Severity::MayFail, "this device has 16 KB pages: it runs only in page size compatibility mode, if at all"),
        (None, _) => (Severity::MayFail, "a device with 16 KB pages needs that"),
    };
    // Libraries copied out at install load from files, wherever they are in the APK.
    let extracted = base.and_then(|m| m.extract_native_libs);
    let stored = |l: &&Library| l.stored_at.is_some();
    for a in apks {
        let run: Vec<&Library> = a.libraries.iter().filter(|l| runs.has(&l.abi)).collect();
        if wants_16k {
            let short: Vec<&Library> = run.iter().copied().filter(|l| l.align.is_some_and(|n| n < PAGE_16K)).collect();
            if !short.is_empty() {
                let why = format!("has ELF segments that aren't aligned to 16 KB; {there} (link with `-Wl,-z,max-page-size=16384`)");
                r.found_in(Code::ElfNot16kbAligned, severity, &a.file, &short, &why);
            }
        }
        if extracted != Some(false) {
            if extracted.is_none() && run.iter().any(stored) {
                let why = "whether its libraries load from inside the APK isn't known (its base's `extractNativeLibs` can't be read), so their place in it wasn't checked";
                r.skip(Check::PageSize, Some(&a.file), why);
            }
            continue;
        }
        let off = |l: &Library, page: u64| l.stored_at.is_some_and(|at| at % page != 0);
        let (bad, rest): (Vec<&Library>, Vec<&Library>) = run.into_iter().partition(|l| off(l, PAGE_4K));
        if !bad.is_empty() {
            let why = "is stored in the APK off a page boundary, and `extractNativeLibs` is false, so it can't be loaded from there (run `zipalign -P 16 4`)";
            r.found_in(Code::ZipNotPageAligned, Severity::WillFail, &a.file, &bad, why);
        }
        let bad: Vec<&Library> = rest.into_iter().filter(|l| wants_16k && is_64_bit(&l.abi) && off(l, PAGE_16K)).collect();
        if !bad.is_empty() {
            let why =
                format!("is stored in the APK off a 16 KB boundary, and `extractNativeLibs` is false; {there} (run `zipalign -P 16 4`)");
            r.found_in(Code::ZipNot16kbAligned, severity, &a.file, &bad, &why);
        }
    }
}

/// The splits the files declare they need, and splits of another version or package.
fn splits(r: &mut Report, apks: &[Apk], base: Option<&Apk>, device: Option<&DeviceFacts>) {
    let mut whole = true;
    for a in apks {
        if let Err(why) = &a.manifest {
            whole = false;
            r.skip(Check::Splits, Some(&a.file), why);
        }
    }
    let read = || apks.iter().filter_map(|a| Some((a.file.as_str(), a.declared()?)));
    let mut seen: Vec<(Option<&str>, &str)> = Vec::new();
    for (file, m) in read() {
        let split = m.split.as_deref();
        if let Some((_, other)) = seen.iter().find(|(s, _)| *s == split) {
            let what = split.map_or("a base APK".to_owned(), |s| format!("the split `{s}`"));
            r.found(Code::DuplicateSplit, Severity::WillFail, file, format!("it is {what}, and so is {other}: one app has one of each"));
        }
        seen.push((split, file));
    }
    let Some((base_file, b)) = base.and_then(|a| Some((a.file.as_str(), a.declared()?))) else {
        if whole && let Some(a) = apks.first() {
            r.found(Code::MissingBase, Severity::WillFail, &a.file, "every APK given is a split: the base APK is missing".into());
        }
        return;
    };
    for (file, m) in read().filter(|(_, m)| m.split.is_some()) {
        if m.package != b.package {
            let message = format!("it is a split of `{}`, and {base_file} is `{}`", m.package, b.package);
            r.found(Code::SplitPackageMismatch, Severity::WillFail, file, message);
        } else if m.version_code != b.version_code {
            let message = format!("it is a split of version {}, and {base_file} is version {}", m.version_code, b.version_code);
            r.found(Code::SplitVersionMismatch, Severity::WillFail, file, message);
        }
    }
    // A file that can't be read may be the split that is missing.
    if !whole {
        return;
    }
    let given: BTreeSet<&String> = read().flat_map(|(_, m)| &m.split_types).collect();
    let mut told = false;
    for (file, m) in read() {
        let missing: Vec<&str> = m.required_split_types.iter().filter(|t| !given.contains(t)).map(String::as_str).collect();
        if !missing.is_empty() {
            told = true;
            let old = device.and_then(|d| d.api).is_some_and(|api| api < SPLIT_TYPES_API);
            let severity = if old { Severity::MayFail } else { Severity::WillFail };
            let message =
                format!("it requires splits of type {}, and none was given: pass every APK of the app in `paths`", missing.join(", "));
            r.found(Code::MissingSplit, severity, file, message);
        }
    }
    if told || apks.len() > 1 {
        return;
    }
    if b.split_required {
        let message = "it declares `isSplitRequired`, and no split was given: pass every APK of the app in `paths`";
        r.found(Code::MissingSplit, Severity::WillFail, base_file, message.into());
    } else if b.play_splits_required {
        let message = "it declares that it needs its splits (`com.android.vending.splits.required`), and none was given: it installs, and can stop at \
                       its first launch";
        r.found(Code::MissingSplit, Severity::MayFail, base_file, message.into());
    }
}

/// `minSdkVersion` against the device's API level.
fn api_level(r: &mut Report, base: Option<&Apk>, device: Option<&DeviceFacts>) {
    let Some((file, m)) = base.and_then(|a| Some((a.file.as_str(), a.declared()?))) else {
        return r.skip(Check::ApiLevel, None, "no base APK whose manifest can be read");
    };
    let Some(device) = device else { return r.skip(Check::ApiLevel, None, "no `device` to compare `minSdkVersion` with") };
    match (&m.min_sdk, device.api) {
        (None, _) => {}
        (_, None) => r.skip(Check::ApiLevel, None, "the device didn't say its API level"),
        (Some(Err(codename)), _) => {
            r.skip(Check::ApiLevel, Some(file), format!("its `minSdkVersion` is the preview `{codename}`, which only that preview runs"));
        }
        (Some(Ok(min)), Some(api)) if *min > api => {
            let message = format!("its `minSdkVersion` is {min} and the device runs API {api}");
            r.found(Code::MinSdkTooHigh, Severity::WillFail, file, message);
        }
        (Some(Ok(_)), Some(_)) => {}
    }
}

/// Each file's signature: there, the base's, and the installed app's. Two signings are taken for the same
/// when they share a certificate, as one scheme lists a whole chain and another its signer alone.
fn signatures(r: &mut Report, apks: &[Apk], base: Option<&Apk>, device: Option<&DeviceFacts>) {
    let shares = |a: &[String], b: &[String]| a.iter().any(|c| b.contains(c));
    let signed = |a: &Apk| a.signing.as_ref().ok().filter(|s| !s.certificates.is_empty()).cloned();
    let of_base = base.and_then(signed);
    for a in apks {
        match &a.signing {
            Err(why) => r.skip(Check::Signature, Some(&a.file), why),
            Ok(s) if s.certificates.is_empty() => {
                r.found(Code::Unsigned, Severity::WillFail, &a.file, "it isn't signed, and Android installs only signed APKs".into());
            }
            Ok(s) => {
                if let (Some(base), Some(b)) = (base, &of_base)
                    && !shares(&s.certificates, &b.certificates)
                {
                    let message = format!("it isn't signed with the key of {}: every APK of an app has the same signer", base.file);
                    r.found(Code::SplitSignerMismatch, Severity::WillFail, &a.file, message);
                }
            }
        }
    }
    let Some(device) = device else {
        return r.skip(Check::Signature, None, "no `device` to compare the signer with an installed copy's");
    };
    let (Some(base), Some(new)) = (base, of_base) else { return };
    match &device.installed {
        None => {}
        Some(Err(why)) => r.skip(Check::Signature, None, why),
        Some(Ok(old)) if old.is_empty() => r.skip(Check::Signature, None, "the installed copy's certificates can't be read"),
        Some(Ok(old)) if !shares(old, &new.certificates) => {
            // Scheme v3 can carry a key rotation, which makes another key a valid update.
            let rotates = new.scheme.is_some_and(|s| s.starts_with("v3"));
            let severity = if rotates { Severity::MayFail } else { Severity::WillFail };
            let unless = if rotates { ", unless its v3 signature proves the key was rotated (not read here)" } else { "" };
            let message = format!(
                "it is signed by {} and the installed copy by {}: Android refuses the update{unless}; uninstall the app first",
                some_of(&new.certificates),
                some_of(old)
            );
            r.found(Code::InstalledSignerMismatch, severity, &base.file, message);
        }
        Some(Ok(_)) => {}
    }
}

/// Builders of the APKs the checks read, for tests here and in the crates that call them.
#[cfg(not(target_family = "wasm"))]
pub mod testing {
    use crate::axml::testing::{Element, document};

    /// A 64-bit ELF library whose loadable segments have the alignments `aligns`.
    pub fn elf(aligns: &[u64]) -> Vec<u8> {
        let mut out = vec![0; 64];
        out[..6].copy_from_slice(b"\x7fELF\x02\x01");
        out[32..40].copy_from_slice(&64u64.to_le_bytes());
        out[54..56].copy_from_slice(&56u16.to_le_bytes());
        out[56..58].copy_from_slice(&(aligns.len() as u16 + 1).to_le_bytes());
        // PT_NOTE first: its alignment isn't a page's.
        for (kind, align) in std::iter::once((4u32, 4u64)).chain(aligns.iter().map(|a| (1, *a))) {
            let mut header = [0; 56];
            header[..4].copy_from_slice(&kind.to_le_bytes());
            header[48..].copy_from_slice(&align.to_le_bytes());
            out.extend(header);
        }
        out
    }

    /// An APK of `manifest`'s elements and `files` (name, bytes, deflated), signed with `cert` by
    /// scheme v2, or unsigned.
    pub fn apk(manifest: &[Element<'_>], files: &[(&str, &[u8], bool)], cert: Option<&[u8]>) -> Vec<u8> {
        let xml = document(manifest);
        let mut entries = vec![("AndroidManifest.xml", xml.as_slice(), true)];
        entries.extend_from_slice(files);
        let zip = crate::apk_sign::testing::zip(&entries);
        match cert {
            Some(cert) => crate::apk_sign::testing::signed(&zip, 0x7109_871a, cert),
            None => zip,
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
#[path = "apk_check_tests.rs"]
mod tests;

/// The ABIs in `ro.product.cpu.abilist` (comma-separated), in order.
pub fn parse_abis(text: &str) -> Vec<String> {
    text.trim().split(',').map(str::trim).filter(|a| !a.is_empty()).map(str::to_owned).collect()
}
