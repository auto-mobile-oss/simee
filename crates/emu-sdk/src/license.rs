//! The one check every SDK package download goes through (#3029): the license the package is
//! under is named (its title and where to read it), and the download waits for a yes.
//!
//! A yes comes from, in this order: an acceptance remembered for the SDK root (`<sdk>/simee/
//! accepted-licenses`, one license id a line; simee's own file, never one of the stock tools'),
//! the front end's flag (`--accept-android-sdk-license`, `accept_android_sdk_license: true`,
//! `-accept-licenses`), the [`ENV`] variable, or a person at a terminal who is asked once. A run
//! with none of these (no terminal, `--yes`, the API, MCP) is refused with [`Error::LicenseRequired`],
//! which names the next action. The package's own license is named, so a preview package names the
//! preview license and not the Android SDK License.

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use crate::{Download, Error, License, Result, Sdk};

/// Set to `1` (or `true`, `yes`) to accept the licenses of the packages a run downloads.
pub const ENV: &str = "SIMEE_ACCEPT_ANDROID_SDK_LICENSE";
/// The Android Software Development Kit License's id in the repository manifests.
pub const SDK_LICENSE: &str = crate::dhu::SDK_LICENSE;
/// Where the Android SDK License is published.
pub const SDK_LICENSE_URL: &str = "https://developer.android.com/studio/terms";
/// The title of the license an id of [`SDK_LICENSE`] names.
const SDK_LICENSE_NAME: &str = "Android Software Development Kit License Agreement";
/// Under `<sdk>/simee/`: the license ids a person accepted for this SDK root.
const REMEMBERED: &str = "accepted-licenses";

/// A license a package is under, as shown to the person who accepts it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Terms {
    pub id: String,
    pub name: String,
    pub url: String,
    /// SHA-256 of the license text the manifest published, so a revised text asks again; `None`
    /// when no text is known.
    pub digest: Option<String>,
}

impl Terms {
    /// What an acceptance is remembered under: the id, and the text's hash when there is one.
    pub fn key(&self) -> String {
        match &self.digest {
            Some(d) => format!("{}:{d}", self.id),
            None => self.id.clone(),
        }
    }

    /// The Android SDK License, which a package that names no license is under.
    pub fn android_sdk() -> Terms {
        Terms { id: SDK_LICENSE.to_owned(), name: SDK_LICENSE_NAME.to_owned(), url: SDK_LICENSE_URL.to_owned(), digest: None }
    }

    /// The terms of the manifest's `license`: the Android SDK License by its page, any other (the
    /// preview license, a vendor's) by the title line of the text the repository publishes and the
    /// manifest it is published in.
    pub fn of(license: &License, manifest_url: &str) -> Terms {
        let digest = Some(license.text.trim()).filter(|t| !t.is_empty()).map(|t| {
            use sha2::Digest;
            sha2::Sha256::digest(t.as_bytes()).iter().map(|b| format!("{b:02x}")).collect::<String>()
        });
        if license.id == SDK_LICENSE {
            return Terms { digest, ..Terms::android_sdk() };
        }
        let title = license.text.lines().map(str::trim).find(|l| !l.is_empty()).filter(|l| l.len() <= 120);
        Terms { id: license.id.clone(), name: title.unwrap_or(&license.id).to_owned(), url: manifest_url.to_owned(), digest }
    }

    /// `name (id): url`, the line printed before a download.
    pub fn line(&self) -> String {
        format!("{} ({}): {}", self.name, self.id, self.url)
    }
}

/// What a front end offers for accepting a license.
pub struct Consent<'a> {
    /// The flag was given.
    pub flag: bool,
    /// [`ENV`] is set.
    pub env: bool,
    /// How this front end spells the flag, for the refusal: `--accept-android-sdk-license`.
    pub how: &'a str,
    /// A person to ask, when there is one: shown the terms, answers yes or no. `None`: nobody to ask.
    pub ask: Option<&'a mut dyn FnMut(&Terms) -> bool>,
}

/// How a license came to be accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Remembered,
    Flag,
    Env,
    Asked,
}

impl Via {
    pub fn name(self) -> &'static str {
        match self {
            Via::Remembered => "remembered",
            Via::Flag => "flag",
            Via::Env => "env",
            Via::Asked => "asked",
        }
    }
}

/// Whether [`ENV`] says yes.
pub fn env_accepts() -> bool {
    std::env::var(ENV).is_ok_and(|v| says_yes(&v))
}

fn says_yes(value: &str) -> bool {
    matches!(value.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes")
}

impl<'a> Consent<'a> {
    /// No flag, nobody to ask: only [`ENV`] and a remembered acceptance say yes.
    pub fn non_interactive(how: &'a str, flag: bool) -> Consent<'a> {
        Consent { flag, env: env_accepts(), how, ask: None }
    }
}

fn remembered_file(root: &Path) -> PathBuf {
    root.join("simee").join(REMEMBERED)
}

/// Whether a person accepted the license under `key` ([`Terms::key`]) for the SDK at `root`.
pub fn is_remembered(root: &Path, key: &str) -> bool {
    std::fs::read_to_string(remembered_file(root)).is_ok_and(|t| t.lines().any(|l| l.trim() == key))
}

/// Records the acceptance under `key` for the SDK at `root`. Best effort: a read-only SDK root asks again next time.
fn remember(root: &Path, key: &str) {
    if is_remembered(root, key) {
        return;
    }
    let file = remembered_file(root);
    let Some(dir) = file.parent() else { return };
    if std::fs::create_dir_all(dir).is_err() {
        return;
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&file) {
        let _ = writeln!(f, "{key}");
    }
}

/// Lets the download of a package under `terms` into the SDK at `root` go ahead, or says what to
/// do. An acceptance given by the flag, [`ENV`] or a person is remembered for `root`.
pub fn require(root: &Path, terms: &Terms, consent: &mut Consent) -> Result<Via> {
    if is_remembered(root, &terms.key()) {
        return Ok(Via::Remembered);
    }
    let via = if consent.flag {
        Via::Flag
    } else if consent.env {
        Via::Env
    } else {
        match consent.ask.as_mut() {
            Some(ask) => {
                if !ask(terms) {
                    return Err(Error::LicenseDeclined(terms.line()));
                }
                Via::Asked
            }
            None => return Err(Error::LicenseRequired { terms: terms.line(), how: consent.how.to_owned() }),
        }
    };
    remember(root, &terms.key());
    Ok(via)
}

/// The prompt a terminal gets: the terms, then a yes/no on `input`. Anything but `y` or `yes`
/// (an empty line, end of input) is a no.
pub fn ask_on(terms: &Terms, input: &mut dyn BufRead, out: &mut dyn Write) -> bool {
    let _ = write!(
        out,
        "Downloading Android SDK packages needs your acceptance of the {}\nRead it at {}\nAccept the license? [y/N] ",
        terms.name, terms.url
    );
    let _ = out.flush();
    let mut line = String::new();
    input.read_line(&mut line).is_ok() && matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// Asks on the terminal: `Some(answer)` when stdin and stderr are terminals, `None` when nobody is there to ask.
pub fn ask_on_terminal() -> Option<impl FnMut(&Terms) -> bool> {
    use std::io::IsTerminal;
    (std::io::stdin().is_terminal() && std::io::stderr().is_terminal()).then_some(|terms: &Terms| {
        let stdin = std::io::stdin();
        ask_on(terms, &mut stdin.lock(), &mut std::io::stderr())
    })
}

impl Sdk {
    /// The terms package `d` is under: its manifest's `uses-license`, the Android SDK License
    /// when the manifest lists none or can't be read.
    pub fn terms_of(&self, d: &Download) -> Terms {
        let mut urls = vec![crate::repository_url()];
        if d.path.starts_with("system-images;") {
            let tag = d.path.split(';').nth(2).unwrap_or_default();
            urls.insert(0, crate::sys_img_url(tag));
        }
        urls.iter()
            .filter_map(|u| self.manifest(u).ok().map(|m| (m, u)))
            .find_map(|(m, u)| m.license_of(&d.path).map(|l| Terms::of(l, u)))
            .unwrap_or_else(Terms::android_sdk)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> sim_core::scratch::Scratch {
        sim_core::scratch::Scratch::new(&format!("emu-sdk-license-{name}"))
    }

    fn consent<'a>(flag: bool, env: bool, ask: Option<&'a mut dyn FnMut(&Terms) -> bool>) -> Consent<'a> {
        Consent { flag, env, how: "--accept-android-sdk-license", ask }
    }

    fn preview() -> Terms {
        Terms::of(
            &License {
                id: "android-sdk-preview-license".into(),
                text: "\n  Android Software Development Kit Preview License\n\nterms".into(),
            },
            "https://dl.google.com/android/repository/repository2-3.xml",
        )
    }

    #[test]
    fn the_sdk_license_is_named_with_its_url() {
        let t = Terms::android_sdk();
        assert_eq!(
            t.line(),
            "Android Software Development Kit License Agreement (android-sdk-license): https://developer.android.com/studio/terms"
        );
    }

    #[test]
    fn a_preview_license_names_itself_not_the_sdk_license() {
        let t = preview();
        assert_eq!(t.id, "android-sdk-preview-license");
        assert_eq!(t.name, "Android Software Development Kit Preview License");
        assert!(t.url.ends_with("repository2-3.xml"), "{}", t.url);
        assert!(!t.line().contains("developer.android.com/studio/terms"));
    }

    #[test]
    fn a_revised_license_text_asks_again() {
        let dir = scratch("revised");
        let v1 = License { id: SDK_LICENSE.into(), text: "Terms v1".into() };
        let v2 = License { id: SDK_LICENSE.into(), text: "Terms v2".into() };
        let url = "https://example.com/m.xml";
        let (t1, t2) = (Terms::of(&v1, url), Terms::of(&v2, url));
        assert_eq!(t1.name, Terms::android_sdk().name, "still the SDK License by name");
        assert_ne!(t1.key(), t2.key());
        require(&dir, &t1, &mut consent(true, false, None)).expect("v1");
        require(&dir, &t1, &mut consent(false, false, None)).expect("v1 remembered");
        assert!(require(&dir, &t2, &mut consent(false, false, None)).is_err(), "the revised text isn't the one accepted");
    }

    #[test]
    fn a_license_without_a_short_title_is_named_by_its_id() {
        let long = License { id: "vendor-license".into(), text: "x".repeat(500) };
        assert_eq!(Terms::of(&long, "https://example.com/m.xml").name, "vendor-license");
    }

    #[test]
    fn without_a_flag_a_variable_or_a_person_the_download_is_refused_naming_the_flag() {
        let dir = scratch("refuse");
        let e = require(&dir, &Terms::android_sdk(), &mut consent(false, false, None)).expect_err("refused");
        let text = e.to_string();
        assert!(text.contains("--accept-android-sdk-license") && text.contains(ENV), "{text}");
        assert!(text.contains("Android Software Development Kit License") && text.contains("developer.android.com/studio/terms"), "{text}");
        assert!(!is_remembered(&dir, SDK_LICENSE), "a refusal remembers nothing");
    }

    #[test]
    fn the_flag_accepts_and_is_remembered() {
        let dir = scratch("flag");
        assert_eq!(require(&dir, &Terms::android_sdk(), &mut consent(true, false, None)).expect("flag"), Via::Flag);
        assert!(is_remembered(&dir, SDK_LICENSE));
    }

    #[test]
    fn the_variable_accepts() {
        let dir = scratch("env");
        assert_eq!(require(&dir, &Terms::android_sdk(), &mut consent(false, true, None)).expect("env"), Via::Env);
    }

    #[test]
    fn the_variable_says_yes_to_one_true_and_yes_only() {
        assert!(says_yes("1") && says_yes("TRUE") && says_yes(" yes "));
        assert!(!says_yes("0") && !says_yes("") && !says_yes("no"));
    }

    #[test]
    fn the_manifest_names_the_license_a_package_is_under() {
        let xml = r#"<sdk:sdk-repository xmlns:sdk="http://schemas.android.com/sdk/android/repo/repository2/03" xmlns:xsi="http://www.w3.org/2001/XMLSchema-instance">
<license id="android-sdk-preview-license" type="text">Preview License Agreement

terms</license>
<remotePackage path="platform-tools"><uses-license ref="android-sdk-preview-license"/><revision><major>1</major></revision><display-name>x</display-name><channelRef ref="channel-0"/><archives/></remotePackage>
<channel id="channel-0">Stable</channel></sdk:sdk-repository>"#;
        let m = crate::Manifest::parse(xml, crate::REPO_URL).expect("parse");
        let t = Terms::of(m.license_of("platform-tools").expect("license"), "https://example.com/m.xml");
        assert_eq!((t.id.as_str(), t.name.as_str()), ("android-sdk-preview-license", "Preview License Agreement"));
    }

    #[test]
    fn a_person_is_asked_once_and_a_yes_is_remembered_for_that_sdk_root_only() {
        let (dir, other) = (scratch("asked"), scratch("asked-other"));
        let mut asked = Vec::new();
        let mut yes = |t: &Terms| {
            asked.push(t.id.clone());
            true
        };
        assert_eq!(require(&dir, &Terms::android_sdk(), &mut consent(false, false, Some(&mut yes))).expect("asked"), Via::Asked);
        assert_eq!(require(&dir, &Terms::android_sdk(), &mut consent(false, false, None)).expect("remembered"), Via::Remembered);
        assert!(require(&other, &Terms::android_sdk(), &mut consent(false, false, None)).is_err(), "another root asks again");
        assert_eq!(asked, [SDK_LICENSE]);
    }

    #[test]
    fn a_no_refuses_and_is_not_remembered() {
        let dir = scratch("declined");
        let mut no = |_: &Terms| false;
        let e = require(&dir, &Terms::android_sdk(), &mut consent(false, false, Some(&mut no))).expect_err("declined");
        assert!(matches!(e, Error::LicenseDeclined(_)), "{e}");
        assert!(!is_remembered(&dir, SDK_LICENSE));
    }

    #[test]
    fn each_license_is_accepted_on_its_own() {
        let dir = scratch("each");
        require(&dir, &Terms::android_sdk(), &mut consent(true, false, None)).expect("sdk");
        let e = require(&dir, &preview(), &mut consent(false, false, None)).expect_err("the preview license is not the sdk license");
        assert!(e.to_string().contains("android-sdk-preview-license"), "{e}");
        require(&dir, &preview(), &mut consent(true, false, None)).expect("preview");
        assert!(is_remembered(&dir, SDK_LICENSE) && is_remembered(&dir, &preview().key()));
        let file = std::fs::read_to_string(dir.join("simee").join(REMEMBERED)).expect("file");
        assert_eq!(file.lines().count(), 2);
    }

    #[test]
    fn the_prompt_shows_the_terms_and_reads_a_yes_or_a_no() {
        let answer = |input: &str| {
            let mut out = Vec::new();
            let yes = ask_on(&Terms::android_sdk(), &mut input.as_bytes(), &mut out);
            (yes, String::from_utf8(out).expect("utf8"))
        };
        let (yes, shown) = answer("y\n");
        assert!(
            yes && shown.contains("Android Software Development Kit License") && shown.contains("developer.android.com/studio/terms"),
            "{shown}"
        );
        assert!(answer("YES\n").0);
        assert!(!answer("\n").0 && !answer("").0 && !answer("no\n").0 && !answer("sure\n").0);
    }
}
