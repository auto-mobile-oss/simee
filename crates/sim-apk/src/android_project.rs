//! A project's Android SDK request and its lock (#3673): the `[android]` table of `simee.toml`
//! (or `.simee/android.toml`), found by walking up from the working directory; short system
//! image names (`36`, `36/play`, `37.0/google_apis_ps16k`) resolved against the host's ABI; the
//! `simee.lock` that records the revisions and sha1s a run resolved, and the stable key a CI
//! cache is keyed on. Pure but for [`find_up`]: installing, downloading and the cache live in
//! `emu-sdk`, and `sim-api` ties them together.

use crate::android_image::{DEFAULT_TAG, ImageSpec};
use sha2::Digest;
use std::path::{Path, PathBuf};

/// Where a project file may live, nearest to the root first within one directory.
pub const PROJECT_FILES: [&str; 2] = ["simee.toml", ".simee/android.toml"];

/// The lock's file name: beside the project file that requested it.
pub const LOCK_FILE: &str = "simee.lock";

/// What a project asks for. A request, not a lock: revisions are the lock's business.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Project {
    /// Short image names as written (`36/google_apis`); the ABI is always the host's.
    pub images: Vec<String>,
    /// The renderer revision (`37.3.10`), if the project pins one.
    pub renderer: Option<String>,
    /// The SDK channel (`stable`, `beta`, ...), if the project names one.
    pub channel: Option<String>,
    /// The settings pinned per host class (`[android.host.<class>]`, [`crate::android_pins`]).
    pub hosts: Vec<(crate::host_class::HostClass, crate::android_pins::Pins)>,
}

/// The nearest project file at or above `start`, as its path.
pub fn find_up(start: &Path) -> Option<PathBuf> {
    start.ancestors().find_map(|dir| PROJECT_FILES.iter().map(|f| dir.join(f)).find(|p| p.is_file()))
}

/// The lock file for the project file at `file`: `simee.lock` in the same directory.
pub fn lock_path(file: &Path) -> PathBuf {
    file.parent().unwrap_or_else(|| Path::new(".")).join(LOCK_FILE)
}

/// Reads the `[android]` table of a project file. A file with no `[android]` table asks for
/// nothing (the file may serve other features); an unknown key or a wrong type is an error that
/// names it, so a typo isn't silently ignored.
pub fn parse(text: &str) -> Result<Project, String> {
    let doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("the project file isn't valid TOML: {e}"))?;
    let Some(item) = doc.get("android") else { return Ok(Project::default()) };
    let table = item.as_table_like().ok_or("`android` must be a table")?;
    let mut project = Project::default();
    for (key, value) in table.iter() {
        match key {
            "images" => {
                let array = value.as_array().ok_or("`android.images` must be an array of strings")?;
                for v in array {
                    let name = v.as_str().ok_or("`android.images` must be an array of strings")?;
                    parse_short(name, "x86_64")?;
                    project.images.push(name.trim().to_owned());
                }
            }
            "renderer" => project.renderer = Some(string(value, "android.renderer")?),
            "channel" => project.channel = Some(string(value, "android.channel")?),
            "host" => project.hosts = crate::android_pins::hosts(value)?,
            other => return Err(format!("unknown key `android.{other}` (known: images, renderer, channel, host)")),
        }
    }
    Ok(project)
}

fn string(item: &toml_edit::Item, name: &str) -> Result<String, String> {
    let s = item.as_str().ok_or_else(|| format!("`{name}` must be a string"))?.trim();
    if s.is_empty() {
        return Err(format!("`{name}` is empty"));
    }
    Ok(s.to_owned())
}

/// What a short tag stands for: `play` is the Play Store image, `aosp` the plain one.
fn tag_of(short: &str) -> &str {
    match short {
        "play" | "playstore" => "google_apis_playstore",
        "aosp" => "default",
        "atd" => "aosp_atd",
        "tv" => "android-tv",
        "wear" => "android-wear",
        other => other,
    }
}

/// The inverse of [`tag_of`] for the tags that have a short form.
fn short_tag(tag: &str) -> &str {
    match tag {
        "google_apis_playstore" => "play",
        "default" => "aosp",
        "aosp_atd" => "atd",
        "android-tv" => "tv",
        "android-wear" => "wear",
        other => other,
    }
}

fn parse_short(name: &str, abi: &str) -> Result<ImageSpec, String> {
    let name = name.trim();
    let bad = || format!("`{name}` isn't an image name: use `API` or `API/tag`, such as `36`, `36/play` or `37.0/google_apis_ps16k`");
    let (api, tag) = match name.split_once('/') {
        Some((api, tag)) => (api, Some(tag)),
        None => (name, None),
    };
    let api = api.strip_prefix("android-").unwrap_or(api);
    let word = |s: &str| {
        !s.is_empty()
            && s.starts_with(|c: char| c.is_ascii_alphanumeric())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    };
    if !word(api) || tag.is_some_and(|t| !word(t)) {
        return Err(bad());
    }
    let tag = tag.map_or(DEFAULT_TAG, tag_of);
    Ok(ImageSpec { api: api.to_owned(), tag: tag.to_owned(), abi: abi.to_owned() })
}

/// The image a short name (`36`, `36/play`, `37.0/google_apis_ps16k`) means on a host with
/// `host_abi`. A full package id passes through with its own ABI (see
/// [`crate::android_image::resolve_spec`]).
pub fn resolve_short(name: &str, host_abi: &str) -> Result<ImageSpec, String> {
    if name.contains(';') || name.starts_with("system-images/") {
        return crate::android_image::resolve_spec(name, host_abi);
    }
    parse_short(name, host_abi)
}

/// The short name of `spec`: `36` for the default tag, else `36/<tag>`. The ABI is the host's, so
/// it isn't part of the name.
pub fn short_name(spec: &ImageSpec) -> String {
    if spec.tag == DEFAULT_TAG { spec.api.clone() } else { format!("{}/{}", spec.api, short_tag(&spec.tag)) }
}

/// One resolved image in the lock.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    /// The SDK package id.
    pub package: String,
    pub revision: String,
    pub sha1: String,
}

/// What a run resolved: the same bytes on another host.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lock {
    pub images: Vec<Locked>,
    pub renderer: Option<String>,
}

impl Lock {
    /// The lock's text. Images sorted by package, so the same resolution always writes the same
    /// bytes and [`Lock::key`] is stable.
    pub fn render(&self) -> String {
        let mut images = self.images.clone();
        images.sort_by(|a, b| a.package.cmp(&b.package));
        let mut out = String::from("# Written by simee from the project file; commit it so every host installs the same bytes.\n");
        if let Some(r) = &self.renderer {
            out.push_str(&format!("renderer = {}\n", quote(r)));
        }
        for i in &images {
            out.push_str(&format!(
                "\n[[image]]\npackage = {}\nrevision = {}\nsha1 = {}\n",
                quote(&i.package),
                quote(&i.revision),
                quote(&i.sha1)
            ));
        }
        out
    }

    /// Reads a lock written by [`Lock::render`].
    pub fn parse(text: &str) -> Result<Lock, String> {
        let doc: toml_edit::DocumentMut = text.parse().map_err(|e| format!("the lock isn't valid TOML: {e}"))?;
        let renderer = match doc.get("renderer") {
            Some(v) => Some(string(v, "renderer")?),
            None => None,
        };
        let mut images = Vec::new();
        if let Some(array) = doc.get("image") {
            let array = array.as_array_of_tables().ok_or("`image` must be an array of tables")?;
            for t in array {
                let field = |k: &str| {
                    t.get(k)
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| format!("an `image` entry has no `{k}`"))
                };
                images.push(Locked { package: field("package")?, revision: field("revision")?, sha1: field("sha1")? });
            }
        }
        Ok(Lock { images, renderer })
    }

    /// A stable key for a CI cache (`actions/cache`): the SHA-256 of the rendered lock, in hex.
    pub fn key(&self) -> String {
        sha2::Sha256::digest(self.render().as_bytes()).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// The locked entry for `package`.
    pub fn get(&self, package: &str) -> Option<&Locked> {
        self.images.iter().find(|i| i.package == package)
    }
}

fn quote(s: &str) -> String {
    let mut out = String::from('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// How a project's request differs from what is installed and locked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Drift {
    /// Requested images that aren't installed.
    pub missing: Vec<String>,
    /// Requested images with no entry in the lock (the lock must be written).
    pub unlocked: Vec<String>,
    /// Locked images the project no longer requests.
    pub stale: Vec<String>,
}

impl Drift {
    pub fn is_clean(&self) -> bool {
        self.missing.is_empty() && self.unlocked.is_empty() && self.stale.is_empty()
    }
}

/// Compares the request with the installed package ids and the lock, on a host with `host_abi`.
pub fn drift(project: &Project, host_abi: &str, installed: &[String], lock: &Lock) -> Result<Drift, String> {
    let wanted: Vec<String> = project.images.iter().map(|n| resolve_short(n, host_abi).map(|s| s.package())).collect::<Result<_, _>>()?;
    let mut d = Drift::default();
    for p in &wanted {
        if !installed.contains(p) {
            d.missing.push(p.clone());
        }
        if lock.get(p).is_none() {
            d.unlocked.push(p.clone());
        }
    }
    d.stale = lock.images.iter().filter(|i| !wanted.contains(&i.package)).map(|i| i.package.clone()).collect();
    Ok(d)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn scratch() -> PathBuf {
        static N: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("simee-android-project-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    #[test]
    fn discovery_walks_up_and_prefers_the_nearest_directory() {
        let root = scratch();
        let deep = root.join("app/src/main");
        std::fs::create_dir_all(&deep).expect("dirs");
        assert_eq!(find_up(&deep).filter(|p| p.starts_with(&root)), None);
        std::fs::write(root.join("simee.toml"), "").expect("write");
        assert_eq!(find_up(&deep), Some(root.join("simee.toml")));
        std::fs::create_dir_all(root.join("app/.simee")).expect("dirs");
        std::fs::write(root.join("app/.simee/android.toml"), "").expect("write");
        assert_eq!(find_up(&deep), Some(root.join("app/.simee/android.toml")));
        assert_eq!(lock_path(&root.join("simee.toml")), root.join("simee.lock"));
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn parses_the_android_table() {
        let p =
            parse("[android]\nimages = [\"36/google_apis\", \"34/play\"]\nrenderer = \"37.3.10\"\nchannel = \"stable\"\n").expect("parse");
        assert_eq!(p.images, ["36/google_apis", "34/play"]);
        assert_eq!(p.renderer.as_deref(), Some("37.3.10"));
        assert_eq!(p.channel.as_deref(), Some("stable"));
        assert_eq!(parse("[other]\nx = 1\n").expect("no table"), Project::default());
    }

    #[test]
    fn rejects_typos_and_wrong_types() {
        assert!(parse("[android]\nimage = []\n").expect_err("typo").contains("android.image"));
        assert!(parse("[android]\nimages = \"36\"\n").is_err());
        assert!(parse("[android]\nimages = [\"36/\"]\n").expect_err("empty tag").contains("isn't an image name"));
        assert!(parse("[android]\nrenderer = \"\"\n").is_err());
        assert!(parse("[android\n").is_err());
    }

    #[test]
    fn short_names_resolve_per_host_abi() {
        let cases = [
            ("36", "system-images;android-36;google_apis;arm64-v8a"),
            ("36/play", "system-images;android-36;google_apis_playstore;arm64-v8a"),
            ("android-34/aosp", "system-images;android-34;default;arm64-v8a"),
            ("37.0/google_apis_ps16k", "system-images;android-37.0;google_apis_ps16k;arm64-v8a"),
        ];
        for (name, id) in cases {
            assert_eq!(resolve_short(name, "arm64-v8a").expect(name).package(), id);
            assert_eq!(resolve_short(name, "x86_64").expect(name).package(), id.replace("arm64-v8a", "x86_64"));
        }
        let full = resolve_short("system-images;android-35;google_apis;x86_64", "arm64-v8a").expect("full");
        assert_eq!(full.abi, "x86_64");
        assert!(resolve_short("a b", "x86_64").is_err());
    }

    #[test]
    fn short_name_round_trips() {
        for name in ["36", "36/play", "34/aosp", "37.0/google_apis_ps16k", "35/tv"] {
            assert_eq!(short_name(&resolve_short(name, "x86_64").expect(name)), name);
        }
        assert_eq!(short_name(&resolve_short("36/google_apis", "x86_64").expect("explicit")), "36");
    }

    fn lock() -> Lock {
        Lock {
            images: vec![
                Locked { package: "system-images;android-36;google_apis;arm64-v8a".into(), revision: "7".into(), sha1: "ab12".into() },
                Locked { package: "system-images;android-34;google_apis;arm64-v8a".into(), revision: "14".into(), sha1: "cd34".into() },
            ],
            renderer: Some("37.3.10".into()),
        }
    }

    #[test]
    fn the_lock_round_trips_and_its_text_is_order_independent() {
        let l = lock();
        let text = l.render();
        let back = Lock::parse(&text).expect("parse");
        assert_eq!(back.renderer, l.renderer);
        assert_eq!(back.images.len(), 2);
        assert_eq!(back.get("system-images;android-36;google_apis;arm64-v8a").map(|i| i.sha1.as_str()), Some("ab12"));
        let mut swapped = l.clone();
        swapped.images.reverse();
        assert_eq!(swapped.render(), text);
        assert_eq!(swapped.key(), l.key());
        assert_eq!(l.key().len(), 64);
    }

    #[test]
    fn the_key_changes_with_any_resolved_byte() {
        let mut other = lock();
        other.images[0].sha1 = "ab13".into();
        assert_ne!(other.key(), lock().key());
        let mut no_renderer = lock();
        no_renderer.renderer = None;
        assert_ne!(no_renderer.key(), lock().key());
    }

    #[test]
    fn a_lock_entry_missing_a_field_is_an_error() {
        let err = Lock::parse("[[image]]\npackage = \"p\"\nrevision = \"1\"\n").expect_err("no sha1");
        assert!(err.contains("`sha1`"), "{err}");
        assert!(Lock::parse("").expect("empty").images.is_empty());
    }

    #[test]
    fn drift_names_missing_unlocked_and_stale_images() {
        let project = parse("[android]\nimages = [\"36\", \"35/play\"]\n").expect("parse");
        let installed = vec!["system-images;android-36;google_apis;arm64-v8a".to_owned()];
        let d = drift(&project, "arm64-v8a", &installed, &lock()).expect("drift");
        assert_eq!(d.missing, ["system-images;android-35;google_apis_playstore;arm64-v8a"]);
        assert_eq!(d.unlocked, ["system-images;android-35;google_apis_playstore;arm64-v8a"]);
        assert_eq!(d.stale, ["system-images;android-34;google_apis;arm64-v8a"]);
        assert!(!d.is_clean());
        let clean = drift(
            &Project { images: vec!["36".into(), "34".into()], ..Project::default() },
            "arm64-v8a",
            &["system-images;android-36;google_apis;arm64-v8a".to_owned(), "system-images;android-34;google_apis;arm64-v8a".to_owned()],
            &lock(),
        )
        .expect("clean");
        assert!(clean.is_clean());
    }
}
