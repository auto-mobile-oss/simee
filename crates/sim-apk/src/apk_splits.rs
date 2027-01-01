//! Android Auto's APK splits, picked from a directory the user supplies, and their signer checked
//! against the installed stub (#3354, the host half of `car_prepare`).
//!
//! [`select`] matches a listing the way `bundletool` and `pm` match a device: `base.apk`, the
//! `split_config.<abi>` split of the device's ABI, one `<lang>` split per wanted locale and the
//! `<dpi>` split of its density (the nearest one when the exact density has none). It says what it
//! couldn't find. [`signing_of_file`] reads a file's signers from its tail and its signing block
//! alone (or, for a v1-only APK, from its central directory and signature files), so a 100 MB
//! split is never read whole; [`same_signer`] refuses a candidate the stub's key didn't sign,
//! naming both certificate digest lists. [`is_stub`] tells a stub by its `versionName`.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use crate::apk_sign::{self, Signing};

/// What a part of a bundle is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Base,
    Abi,
    Locale,
    Density,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Base => "base",
            Kind::Abi => "abi",
            Kind::Locale => "locale",
            Kind::Density => "density",
        }
    }
}

/// A part the listing doesn't have.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub kind: Kind,
    /// What was asked for: `base.apk`, `arm64-v8a`, `en-US`, `xxhdpi`.
    pub wanted: String,
}

impl Missing {
    /// Without the base or the ABI split the app can't run; a missing language or density falls
    /// back to the base's own resources.
    pub fn fatal(&self) -> bool {
        matches!(self.kind, Kind::Base | Kind::Abi)
    }
}

/// What [`select`] picked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// The file names to install together, base first.
    pub files: Vec<String>,
    pub missing: Vec<Missing>,
}

impl Selection {
    /// The missing parts that stop an install, as a sentence; `None` when there are none.
    pub fn fatal(&self) -> Option<String> {
        let wanted: Vec<String> =
            self.missing.iter().filter(|m| m.fatal()).map(|m| format!("{} `{}`", m.kind.as_str(), m.wanted)).collect();
        (!wanted.is_empty()).then(|| format!("the listing has no {}", wanted.join(" or ")))
    }
}

/// The densities `bundletool` names, with their dpi.
const DENSITIES: &[(&str, u32)] =
    &[("ldpi", 120), ("mdpi", 160), ("tvdpi", 213), ("hdpi", 240), ("xhdpi", 320), ("xxhdpi", 480), ("xxxhdpi", 640)];

/// The part of a split's file name that says what it is: `split_config.arm64_v8a.apk` and
/// `config.arm64_v8a.apk` name `arm64_v8a`; `base-xxhdpi.apk` names `xxhdpi`. `None` for the base
/// and any other file.
fn config(file: &str) -> Option<String> {
    let stem = file.strip_suffix(".apk").or_else(|| file.strip_suffix(".APK"))?;
    let rest = stem.strip_prefix("split_config.").or_else(|| stem.strip_prefix("config.")).or_else(|| stem.strip_prefix("base-"))?;
    (!rest.is_empty()).then(|| normalize(rest))
}

/// A name compared the way the splits spell it: lowercase, `-` and `.` as `_`.
fn normalize(name: &str) -> String {
    name.to_ascii_lowercase().replace(['-', '.'], "_")
}

/// The splits and base APK in `listing` (file names) for a device with `abi` (`arm64-v8a`), the
/// language or full tags in `locales` (`en-US`: its split is `en`, or `en_us` when the bundle has
/// one) and `density` (`xxhdpi`, or a number as `getprop ro.sf.lcd_density` prints it).
pub fn select(listing: &[String], abi: &str, locales: &[String], density: &str) -> Selection {
    let mut out = Selection::default();
    let has = |name: &str| listing.iter().find(|f| f.as_str() == name);
    match has("base.apk").or_else(|| has("base-master.apk")) {
        Some(base) => out.files.push(base.clone()),
        None => out.missing.push(Missing { kind: Kind::Base, wanted: "base.apk".into() }),
    }
    let configs: Vec<(String, &String)> = listing.iter().filter_map(|f| config(f).map(|c| (c, f))).collect();
    let find = |wanted: &str| configs.iter().find(|(c, _)| c == wanted).map(|(_, f)| (*f).clone());
    let push = |found: Option<String>, kind: Kind, wanted: &str, out: &mut Selection| match found {
        Some(f) if !out.files.contains(&f) => out.files.push(f),
        Some(_) => {}
        None => out.missing.push(Missing { kind, wanted: wanted.to_owned() }),
    };
    push(find(&normalize(abi)), Kind::Abi, abi, &mut out);
    for locale in locales {
        let tag = normalize(locale);
        let language = tag.split('_').next().unwrap_or(&tag).to_owned();
        let found = find(&tag).or_else(|| find(&language));
        push(found, Kind::Locale, locale, &mut out);
    }
    let available: Vec<(&str, u32)> = DENSITIES.iter().copied().filter(|(name, _)| find(name).is_some()).collect();
    let found = match density_dpi(density) {
        Some(want) => available.iter().min_by_key(|(_, dpi)| (dpi.abs_diff(want), u32::MAX - dpi)).and_then(|(name, _)| find(name)),
        None => find(&normalize(density)),
    };
    push(found, Kind::Density, density, &mut out);
    out
}

/// The ABIs a split is named for, spelled as [`normalize`] does.
const ABIS: &[&str] = &["arm64_v8a", "armeabi", "armeabi_v7a", "mips", "mips64", "riscv64", "x86", "x86_64"];

/// Which of an app's `splits` a device with `abi`, `language` (`en`) and `dpi` gets, by the names their manifests give
/// them: every feature, and of the configurations of the base and of each feature (`config.xxhdpi`,
/// `feature.config.en`) the ones that fit. What a configuration is for that isn't known stays in.
pub fn fitting<'a>(splits: &[&'a str], abi: &str, language: &str, dpi: u32) -> Vec<&'a str> {
    let of = |name: &'a str| match name.strip_prefix("config.") {
        Some(config) => Some(("", normalize(config))),
        None => name.split_once(".config.").map(|(feature, config)| (feature, normalize(config))),
    };
    let density = |config: &str| DENSITIES.iter().find(|(n, _)| *n == config).map(|(_, dpi)| *dpi);
    let nearest = |feature: &str| {
        let all = splits.iter().filter_map(|s| of(s)).filter(|(f, _)| *f == feature).filter_map(|(_, c)| density(&c));
        all.min_by_key(|d| (d.abs_diff(dpi), u32::MAX - d))
    };
    let is_language = |c: &str| {
        let first = c.split('_').next().unwrap_or(c);
        (2..=3).contains(&first.len()) && first.bytes().all(|b| b.is_ascii_lowercase())
    };
    let fits = |name: &'a str| {
        let Some((feature, config)) = of(name) else { return true };
        if ABIS.contains(&config.as_str()) {
            config == normalize(abi)
        } else if let Some(d) = density(&config) {
            nearest(feature) == Some(d)
        } else {
            !is_language(&config) || config.split('_').next() == Some(language)
        }
    };
    splits.iter().copied().filter(|s| fits(s)).collect()
}

/// A density as dpi: a name (`xxhdpi`) or a number (`440`). `None` for neither.
fn density_dpi(density: &str) -> Option<u32> {
    let name = density.to_ascii_lowercase();
    DENSITIES.iter().find(|(n, _)| *n == name).map(|(_, dpi)| *dpi).or_else(|| density.trim().parse().ok())
}

/// A `versionName` of a stub: Android Auto's stub on a Play image ends in `-stub`.
pub fn is_stub(version_name: &str) -> bool {
    version_name.ends_with("-stub")
}

/// `len` bytes at `start`.
pub(crate) fn range<R: Read + Seek>(file: &mut R, start: u64, len: u64) -> Result<Vec<u8>, String> {
    file.seek(SeekFrom::Start(start)).map_err(|e| e.to_string())?;
    let mut out = vec![0; usize::try_from(len).map_err(|e| e.to_string())?];
    file.read_exact(&mut out).map_err(|e| e.to_string())?;
    Ok(out)
}

/// The signing block of the APK in `file` (`size` bytes long); `None` of one that has none, or isn't a ZIP this can read.
pub fn signing_block<R: Read + Seek>(file: &mut R, size: u64) -> Option<Vec<u8>> {
    let tail_at = size.saturating_sub(apk_sign::TAIL_LEN);
    let (cd, _) = apk_sign::end_record(&range(file, tail_at, size - tail_at).ok()?)?;
    let footer = range(file, cd.checked_sub(apk_sign::FOOTER_LEN)?, apk_sign::FOOTER_LEN).ok()?;
    let len = apk_sign::block_len(&footer)?;
    range(file, cd.checked_sub(len)?, len).ok()
}

/// The signers of the APK in `file` (`size` bytes long), read in a few ranges: the end of central
/// directory record, the signing block's footer and the block; with no block, the central
/// directory and each v1 signature file. An APK with neither answers an empty [`Signing`].
pub fn signing_of_reader<R: Read + Seek>(file: &mut R, size: u64) -> Result<Signing, String> {
    let tail_at = size.saturating_sub(apk_sign::TAIL_LEN);
    let tail = range(file, tail_at, size - tail_at)?;
    let (cd, cd_size) = apk_sign::end_record(&tail).ok_or("not a ZIP file this can read (or a ZIP64 one)")?;
    if let Some(footer_at) = cd.checked_sub(apk_sign::FOOTER_LEN) {
        let footer = range(file, footer_at, apk_sign::FOOTER_LEN)?;
        if let Some(len) = apk_sign::block_len(&footer) {
            let start = cd.checked_sub(len).ok_or("the signing block is larger than the file before it")?;
            let signing = apk_sign::signers(&range(file, start, len)?);
            if signing.scheme.is_some() {
                return Ok(signing);
            }
        }
    }
    if cd_size > apk_sign::MAX_DIRECTORY || cd.saturating_add(cd_size) > size {
        return Ok(Signing::default());
    }
    let directory = range(file, cd, cd_size)?;
    let mut files = Vec::new();
    for entry in apk_sign::signature_entries(&directory) {
        let local = range(file, entry.offset, apk_sign::LOCAL_HEADER_LEN.min(size.saturating_sub(entry.offset)))?;
        let Some(at) = apk_sign::data_offset(&entry, &local) else { continue };
        if at.saturating_add(entry.compressed) > size {
            continue;
        }
        files.extend(apk_sign::v1_signature(&entry, &range(file, at, entry.compressed)?));
    }
    Ok(apk_sign::v1_signers(&files))
}

/// [`signing_of_reader`] for the file at `path`.
pub fn signing_of_file(path: &Path) -> Result<Signing, String> {
    let mut file = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let size = file.metadata().map_err(|e| format!("{}: {e}", path.display()))?.len();
    signing_of_reader(&mut file, size).map_err(|e| format!("{}: {e}", path.display()))
}

fn digests(s: &Signing) -> String {
    if s.certificates.is_empty() { "none (unsigned)".to_owned() } else { s.certificates.join(", ") }
}

/// Whether every `candidates` file (name, signing) is signed by the stub's key: each of the stub's
/// certificate digests is among the candidate's (a rotated v3.1 lineage may add more). The
/// refusal names the candidate and both digest lists.
pub fn same_signer(stub: &Signing, candidates: &[(String, Signing)]) -> Result<(), String> {
    if stub.certificates.is_empty() {
        return Err("the installed stub has no readable signing certificate to compare with".into());
    }
    for (name, signing) in candidates {
        if let Some(absent) = stub.certificates.iter().find(|c| !signing.certificates.contains(c)) {
            return Err(format!(
                "{name} isn't signed by the installed stub's key (its certificate {absent} is absent): the stub has [{}], {name} has [{}]; \
                 Android would refuse the update",
                digests(stub),
                digests(signing)
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An Android Auto bundle's listing: the base, one split per ABI, dozens of languages, every density.
    fn listing() -> Vec<String> {
        let mut files = vec!["base.apk".to_owned(), "notes.txt".to_owned()];
        for abi in ["arm64_v8a", "armeabi_v7a", "x86", "x86_64"] {
            files.push(format!("split_config.{abi}.apk"));
        }
        for lang in [
            "af", "am", "ar", "az", "be", "bg", "bn", "bs", "ca", "cs", "da", "de", "el", "en", "es", "et", "eu", "fa", "fi", "fr", "gl",
            "gu", "hi", "hr", "hu", "hy", "id", "is", "it", "iw", "ja", "ka", "kk", "km", "kn", "ko", "ky", "lo", "lt", "lv", "mk", "ml",
            "mn", "mr", "ms", "my", "nb", "ne", "nl", "pa", "pl", "pt", "ro", "ru", "si", "sk", "sl", "sq", "sr", "sv", "sw", "ta", "te",
            "th", "tl", "tr", "uk", "ur", "uz", "vi", "zh", "zu",
        ] {
            files.push(format!("split_config.{lang}.apk"));
        }
        for dpi in ["ldpi", "mdpi", "hdpi", "xhdpi", "xxhdpi", "xxxhdpi"] {
            files.push(format!("split_config.{dpi}.apk"));
        }
        files
    }

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn picks_the_base_and_the_abi_language_and_density_splits() {
        let got = select(&listing(), "arm64-v8a", &strings(&["en-US"]), "xxhdpi");
        assert_eq!(got.files, ["base.apk", "split_config.arm64_v8a.apk", "split_config.en.apk", "split_config.xxhdpi.apk"]);
        assert!(got.missing.is_empty() && got.fatal().is_none(), "{got:?}");
    }

    #[test]
    fn a_missing_abi_split_is_reported_and_fatal() {
        let files: Vec<String> = listing().into_iter().filter(|f| !f.contains("arm64")).collect();
        let got = select(&files, "arm64-v8a", &strings(&["en-US"]), "xxhdpi");
        assert_eq!(got.missing, [Missing { kind: Kind::Abi, wanted: "arm64-v8a".into() }]);
        assert!(!got.files.iter().any(|f| f.contains("arm64")));
        assert_eq!(got.fatal().as_deref(), Some("the listing has no abi `arm64-v8a`"));
    }

    #[test]
    fn a_missing_base_language_or_density_is_named() {
        let got =
            select(&strings(&["split_config.arm64_v8a.apk", "split_config.hdpi.apk"]), "arm64-v8a", &strings(&["xx-YY", "fr"]), "xxhdpi");
        let kinds: Vec<(Kind, &str)> = got.missing.iter().map(|m| (m.kind, m.wanted.as_str())).collect();
        assert_eq!(kinds, [(Kind::Base, "base.apk"), (Kind::Locale, "xx-YY"), (Kind::Locale, "fr")]);
        assert_eq!(got.files, ["split_config.arm64_v8a.apk", "split_config.hdpi.apk"], "the nearest density stands in");
        assert_eq!(got.fatal().as_deref(), Some("the listing has no base `base.apk`"));
        let none = select(&strings(&["base.apk", "split_config.arm64_v8a.apk"]), "arm64-v8a", &[], "xxhdpi");
        assert_eq!(none.missing, [Missing { kind: Kind::Density, wanted: "xxhdpi".into() }]);
        assert!(none.fatal().is_none(), "a missing density isn't fatal");
    }

    #[test]
    fn density_numbers_pick_the_nearest_split_and_a_full_tag_beats_its_language() {
        let files = strings(&[
            "base.apk",
            "split_config.arm64_v8a.apk",
            "split_config.xhdpi.apk",
            "split_config.xxhdpi.apk",
            "split_config.pt.apk",
            "split_config.pt_br.apk",
        ]);
        let got = select(&files, "arm64-v8a", &strings(&["pt-BR", "pt-PT"]), "420");
        assert_eq!(
            got.files[1..],
            ["split_config.arm64_v8a.apk", "split_config.pt_br.apk", "split_config.pt.apk", "split_config.xxhdpi.apk"]
        );
    }

    #[test]
    fn config_dot_and_base_dash_names_match_too() {
        let files = strings(&["base-master.apk", "config.arm64_v8a.apk", "base-en.apk"]);
        let got = select(&files, "arm64-v8a", &strings(&["en"]), "mdpi");
        assert_eq!(got.files, ["base-master.apk", "config.arm64_v8a.apk", "base-en.apk"]);
    }

    #[test]
    fn an_app_gets_every_feature_and_the_configurations_that_fit() {
        let all = [
            "config.arm64_v8a",
            "config.armeabi_v7a",
            "config.x86_64",
            "config.xhdpi",
            "config.xxhdpi",
            "config.en",
            "config.pt_br",
            "config.fil",
            "camera",
            "camera.config.arm64_v8a",
            "camera.config.x86",
            "camera.config.mdpi",
            "camera.config.de",
            "config.astc",
        ];
        let got = fitting(&all, "arm64-v8a", "en", 420);
        let want =
            ["config.arm64_v8a", "config.xxhdpi", "config.en", "camera", "camera.config.arm64_v8a", "camera.config.mdpi", "config.astc"];
        assert_eq!(got, want);
        assert_eq!(fitting(&["config.x86"], "arm64-v8a", "en", 420), Vec::<&str>::new());
    }

    #[test]
    fn a_stub_ends_in_stub() {
        assert!(is_stub("14.2.640004-stub") && !is_stub("14.2.640004-rc") && !is_stub("stub-1"));
    }

    fn signing(certs: &[&str]) -> Signing {
        Signing { scheme: Some("v3"), certificates: certs.iter().map(|c| (*c).to_owned()).collect() }
    }

    #[test]
    fn a_candidate_signed_by_another_key_is_refused_naming_both_digests() {
        let stub = signing(&["aa11"]);
        assert_eq!(same_signer(&stub, &[("base.apk".into(), signing(&["aa11"]))]), Ok(()));
        assert_eq!(same_signer(&stub, &[("base.apk".into(), signing(&["bb22", "aa11"]))]), Ok(()), "a rotated lineage adds certificates");
        let err = same_signer(&stub, &[("base.apk".into(), signing(&["aa11"])), ("split_config.en.apk".into(), signing(&["bb22"]))])
            .expect_err("other key");
        assert!(err.contains("split_config.en.apk") && err.contains("[aa11]") && err.contains("[bb22]"), "{err}");
        let err = same_signer(&stub, &[("base.apk".into(), Signing::default())]).expect_err("unsigned");
        assert!(err.contains("none (unsigned)"), "{err}");
        assert!(same_signer(&Signing::default(), &[]).is_err());
    }

    /// Counts the bytes read.
    struct Counting<R>(R, u64);

    impl<R: Read> Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.read(buf)?;
            self.1 += n as u64;
            Ok(n)
        }
    }

    impl<R: Seek> Seek for Counting<R> {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            self.0.seek(to)
        }
    }

    #[test]
    fn the_signer_read_takes_the_tail_and_the_block_not_the_file() {
        let mut file = apk_sign::testing::signed_apk(b"cert-der");
        // A large payload at the front, which no read may touch.
        let payload = 5 << 20;
        file.splice(0..0, vec![7u8; payload]);
        // The end record's directory offset moved with it.
        let at = file.len() - 22 + 16;
        let moved = u32::from_le_bytes(file[at..at + 4].try_into().expect("offset")) + payload as u32;
        file[at..at + 4].copy_from_slice(&moved.to_le_bytes());
        let size = file.len() as u64;
        let mut reader = Counting(std::io::Cursor::new(file), 0);
        let got = signing_of_reader(&mut reader, size).expect("signing");
        assert_eq!(got.scheme, Some("v3"));
        // The tail (up to 64 KiB) plus the footer and the block, a file's end and no more.
        assert!(reader.1 < apk_sign::TAIL_LEN + 1024, "read {} of {size} bytes", reader.1);
    }

    #[cfg(not(target_family = "wasm"))]
    #[test]
    fn a_v1_only_apk_is_read_from_its_signature_file() {
        let certs = [apk_sign::testing::fake_cert(1, "a"), apk_sign::testing::fake_cert(2, "b")];
        let file = apk_sign::testing::v1_apk(&certs, 1);
        let size = file.len() as u64;
        let got = signing_of_reader(&mut std::io::Cursor::new(file), size).expect("signing");
        assert_eq!(got.scheme, Some("v1"));
        assert_eq!(got.certificates.len(), 1);
    }

    #[test]
    fn a_file_that_is_no_zip_is_an_error_naming_it() {
        let dir = sim_core::scratch::Scratch::short("apk-splits");
        let path = dir.join("junk.apk");
        std::fs::write(&path, b"not a zip").expect("write");
        let err = signing_of_file(&path).expect_err("junk");
        assert!(err.contains("junk.apk") && err.contains("not a ZIP"), "{err}");
        assert!(signing_of_file(&dir.join("missing.apk")).is_err());
    }

    /// Two small APKs signed by two keys, built in a temporary directory, through the file entry.
    #[test]
    fn two_apks_one_key_and_two_keys() {
        let dir = sim_core::scratch::Scratch::short("apk-splits-keys");
        let (stub, same, other) = (dir.join("stub.apk"), dir.join("base.apk"), dir.join("other.apk"));
        std::fs::write(&stub, apk_sign::testing::signed_apk(b"key-one")).expect("stub");
        std::fs::write(&same, apk_sign::testing::signed_apk(b"key-one")).expect("same");
        std::fs::write(&other, apk_sign::testing::signed_apk(b"key-two")).expect("other");
        let stub = signing_of_file(&stub).expect("stub");
        let one = [("base.apk".to_owned(), signing_of_file(&same).expect("same"))];
        assert_eq!(same_signer(&stub, &one), Ok(()));
        let two = [one[0].clone(), ("other.apk".to_owned(), signing_of_file(&other).expect("other"))];
        let err = same_signer(&stub, &two).expect_err("two keys");
        assert!(err.contains("other.apk") && err.contains(&stub.certificates[0]) && err.contains(&two[1].1.certificates[0]), "{err}");
    }
}
