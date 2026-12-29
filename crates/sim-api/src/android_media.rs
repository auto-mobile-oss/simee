//! `add_media` (#163): photos and videos from host files put into a device's library. The host
//! files are checked here for both platforms ([`host_files`]) before a device is touched. On
//! Android each file is pushed to `/sdcard/DCIM/<album>` under a safe name that replaces nothing
//! already there, the media provider is asked to scan it, and the media store is read until it
//! holds the file, so photo pickers list it ([`place`], which `add_files` shares for documents in
//! `/sdcard/Download` and `/sdcard/Documents`). The checks, names and commands are
//! `sim_core::media`'s.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device, apps::Adb};
use sim_core::media::{self, Media, android as cmd};
use sim_core::platform::Platform;

use crate::android_fault::Shell;
use crate::android_locale::{Clock, HostClock};
use crate::params::str_param;

/// The methods this module serves.
pub(crate) const METHODS: [&str; 1] = ["add_media"];

/// How long one `adb push` may take (a long video over a slow adb).
const PUSH_TIMEOUT: Duration = Duration::from_secs(300);
/// How long the media store has to list every pushed file after its scan.
const INDEX_TIMEOUT: Duration = Duration::from_secs(15);
/// How often it is asked while it hasn't.
const INDEX_POLL: Duration = Duration::from_millis(500);

/// One host file `add_media` was given, checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HostFile {
    pub path: PathBuf,
    pub media: Media,
}

/// The files `p.paths` names, each an absolute path to a photo or video `platform` (at API level
/// `api` on Android, when known) takes, checked on the host before any device is touched: the
/// first that isn't is an error naming it.
pub(crate) fn host_files(p: &Value, platform: Platform, api: Option<u32>) -> Result<Vec<HostFile>, String> {
    let paths = match p.get("paths") {
        Some(Value::Array(a)) => {
            a.iter().map(|v| v.as_str().ok_or("`paths` holds a value that isn't a string")).collect::<Result<Vec<_>, _>>()?
        }
        Some(Value::String(s)) => vec![s.as_str()],
        _ => return Err("missing `paths`: the host files to add, an array of absolute paths".into()),
    };
    if paths.is_empty() {
        return Err("`paths` is empty: name at least one photo or video".into());
    }
    if paths.len() > media::MAX_FILES {
        return Err(format!("`paths` names {} files; add at most {} in one call", paths.len(), media::MAX_FILES));
    }
    paths.into_iter().map(|path| host_file(Path::new(path), platform, api)).collect()
}

fn host_file(path: &Path, platform: Platform, api: Option<u32>) -> Result<HostFile, String> {
    let shown = path.display();
    if !path.is_absolute() {
        return Err(format!("`{shown}` isn't an absolute path (the server's working directory isn't the caller's)"));
    }
    let meta = std::fs::metadata(path).map_err(|e| format!("`{shown}`: {e}"))?;
    if !meta.is_file() {
        return Err(format!("`{shown}` isn't a file"));
    }
    let mut head = Vec::with_capacity(media::HEAD_BYTES);
    std::fs::File::open(path)
        .and_then(|f| f.take(media::HEAD_BYTES as u64).read_to_end(&mut head))
        .map_err(|e| format!("reading `{shown}`: {e}"))?;
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let media = media::classify(&name, &head).map_err(|e| format!("{e} ({shown})"))?;
    if let Some(why) = media.format.refusal(platform, api) {
        return Err(format!("`{shown}`: {why}"));
    }
    Ok(HostFile { path: path.to_owned(), media })
}

/// iOS `add_media` refuses `album`: both its paths add to the Photos library and can neither pick
/// an album nor create one, so a named album would silently not exist (#4208).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn refuse_ios_album(p: &Value) -> Result<(), String> {
    match str_param(p, "album") {
        Some(name) => Err(format!(
            "no album `{name}` on iOS: media goes into the Photos library, and neither CoreSimulator nor `simctl addmedia` can pick or create an album (`album` is Android's)"
        )),
        None => Ok(()),
    }
}

/// Whether `p.replace` asks for a file of the same name to be overwritten (#5585).
pub(crate) fn replace(p: &Value) -> Result<bool, String> {
    Ok(crate::params::opt_bool(p, "replace")?.unwrap_or(false))
}

/// iOS refuses `replace`: Photos has no file names to go by, and the Files app's folder isn't swept yet.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(crate) fn refuse_ios_replace(p: &Value) -> Result<(), String> {
    if replace(p)? { Err("`replace` is Android's: on iOS a file added again is another item".into()) } else { Ok(()) }
}

/// The album `p.album` names, or the default.
pub(crate) fn album(p: &Value) -> Result<String, String> {
    media::album(str_param(p, "album"))
}

/// A device files are pushed to and whose shell runs the scans: adb in production, a fake in tests.
/// The media scan and the media store read run the stock `content` commands through the shell
/// unless a path overrides them (`add_files`' native path asks simee's guest agent).
pub(crate) trait Target: Shell {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String>;

    /// Asks the media provider to scan the file at `path` (under `/sdcard`): what ran, and
    /// whether it was taken.
    fn scan(&self, api: u32, path: &str) -> Result<(String, bool), String> {
        let scan = cmd::scan(api, path);
        let (out, code) = self.run(&scan)?;
        Ok((scan.join(" "), code == Some(0) && media::scan_taken(&out)))
    }

    /// The media store's row id of the file at `path` (under `/sdcard`), if it lists it.
    fn row_id(&self, path: &str) -> Result<Option<u64>, String> {
        let (out, _) = self.run(&cmd::query_path(path))?;
        Ok(media::parse_row_id(&out))
    }
}

impl Target for Adb {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        self.push_file(local, remote, PUSH_TIMEOUT)
    }
}

/// Dispatches [`METHODS`].
pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    crate::backend::refuse_on_bypass(method, p, "on Android")?;
    let known = d.avd.as_ref().and_then(|a| a.api_level());
    // Checked on the host first, with what the AVD says of the API level, so a bad file is named
    // on a stopped device too.
    let files = host_files(p, Platform::Android, known)?;
    let album = album(p)?;
    let adb = d.adb(android)?;
    add(&adb, known, &files, &album, replace(p)?, &HostClock)
}

/// The device's API level: the AVD's image's, else the guest's own `ro.build.version.sdk`.
pub(crate) fn api_level(sh: &impl Shell, known: Option<u32>) -> Result<u32, String> {
    if let Some(api) = known {
        return Ok(api);
    }
    let argv: Vec<String> = ["getprop", "ro.build.version.sdk"].map(String::from).into();
    let (out, _) = sh.run(&argv)?;
    out.trim().parse().map_err(|_| format!("ro.build.version.sdk is `{}`", out.trim()))
}

/// One file on its way into shared storage.
pub(crate) struct Placed {
    /// It took the place of a file of that name (`replace`).
    pub replaced: bool,
    /// What the call reports of the host file.
    pub described: Value,
    pub name: String,
    pub remote: String,
    pub scanned_by: Option<String>,
    pub uri: Option<String>,
}

/// Pushes each `(host path, description)` of `files` into `dir` (under `/sdcard`) under a safe
/// name that replaces nothing already there (`/sdcard` ignores case), scans each and waits for the
/// media store to list them: what was placed, and the commands that ran. With `replace` a file of
/// the same name is overwritten instead, though never one this call put there. `add_media` and
/// `add_files` both put files here.
pub(crate) fn place(
    t: &impl Target,
    api: u32,
    dir: &str,
    files: &[(&Path, Value)],
    replace: bool,
    clock: &dyn Clock,
) -> Result<(Vec<Placed>, Vec<String>), String> {
    let mut commands = Vec::new();
    let (listed, _) = t.run(&if replace { cmd::list_marked(dir) } else { cmd::list(dir) })?;
    // The files a name given here may overwrite: with `replace` those that were there, but no folder.
    let (mut taken, mut there) = (media::parse_list(&listed), std::collections::HashSet::new());
    if replace {
        there = taken.iter().filter(|name| !name.ends_with('/')).cloned().collect();
        taken = taken.iter().map(|name| name.trim_end_matches('/').to_owned()).collect();
    }
    let mut added: Vec<Placed> = Vec::new();
    for (path, described) in files {
        let fallback = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let name = media::safe_name(&fallback);
        // Once: a second file of that name in the call gets a number no file has.
        let replaced = there.remove(&name.to_ascii_lowercase());
        let name = if replaced { name } else { media::unique_name(&name, &mut taken) };
        let remote = format!("{dir}/{name}");
        t.push(path, &remote).map_err(|e| partial(&added, e))?;
        commands.push(format!("adb push {} {remote}", path.display()));
        // `scan` is the command that was taken, or null: from API 30 a refused call leaves the
        // file to the provider's index on close, which the store's answer below confirms or not.
        let (line, taken) = t.scan(api, &remote)?;
        commands.push(line.clone());
        let scanned_by = taken.then_some(line);
        added.push(Placed { replaced, described: described.clone(), name, remote, scanned_by, uri: None });
    }
    // From API 30 the provider also indexes what is written to shared storage when it is closed:
    // the store is the judge of whether pickers see a file, whether or not a scan was taken.
    let deadline = clock.now() + INDEX_TIMEOUT;
    loop {
        for a in added.iter_mut().filter(|a| a.uri.is_none()) {
            a.uri = t.row_id(&a.remote)?.map(cmd::uri);
        }
        if added.iter().all(|a| a.uri.is_some()) || clock.now() >= deadline {
            break;
        }
        clock.sleep(INDEX_POLL);
    }
    Ok((added, commands))
}

/// The names of the placed files the media store didn't list, and the note that says what that
/// means for pickers (`listed` when it listed every one).
pub(crate) fn index_note(added: &[Placed], listed: String) -> String {
    let missing: Vec<&str> = added.iter().filter(|a| a.uri.is_none()).map(|a| a.name.as_str()).collect();
    if missing.is_empty() {
        return listed;
    }
    format!(
        "pushed, but the media store didn't list {} within {INDEX_TIMEOUT:?}: photo and file pickers won't show {} until it scans \
         (a reboot always does)",
        missing.join(", "),
        if missing.len() == 1 { "it" } else { "them" }
    )
}

/// Pushes `files` into `album`, scans each and waits for the media store to list them.
pub(crate) fn add(
    t: &impl Target,
    known: Option<u32>,
    files: &[HostFile],
    album: &str,
    replace: bool,
    clock: &dyn Clock,
) -> Result<Value, String> {
    let api = api_level(t, known)?;
    if known.is_none() {
        // The AVD didn't say: the formats are checked again against the guest's own level.
        if let Some((f, why)) = files.iter().find_map(|f| f.media.format.refusal(Platform::Android, Some(api)).map(|w| (f, w))) {
            return Err(format!("`{}`: {why}", f.path.display()));
        }
    }
    let dir = media::album_dir(album);
    let described: Vec<(&Path, Value)> = files.iter().map(|f| (f.path.as_path(), describe(f))).collect();
    let (added, commands) = place(t, api, &dir, &described, replace, clock)?;
    let note = index_note(&added, format!("each file is in the media store's {album} album under /sdcard/DCIM; photo pickers list it"));
    Ok(json!({
        "added": added.iter().map(entry).collect::<Vec<_>>(),
        "album": album,
        "commands": commands,
        "note": note,
    }))
}

/// What a call reports of one placed file: its description, and where it went and how.
pub(crate) fn entry(a: &Placed) -> Value {
    let mut v = a.described.clone();
    v["name"] = json!(a.name);
    if a.replaced {
        v["replaced"] = json!(true);
    }
    v["device_path"] = json!(a.remote);
    v["scan"] = json!(a.scanned_by);
    v["uri"] = json!(a.uri);
    v["indexed"] = json!(a.uri.is_some());
    v
}

/// An error that says which files were already added before it.
fn partial(added: &[Placed], e: String) -> String {
    if added.is_empty() {
        e
    } else {
        let names: Vec<&str> = added.iter().map(|a| a.remote.as_str()).collect();
        format!("{e} (already added: {})", names.join(", "))
    }
}

/// What `add_media` reports for a file on any platform: its host path and kind.
pub(crate) fn describe(f: &HostFile) -> Value {
    json!({"path": f.path.display().to_string(), "kind": f.media.kind.name(), "format": f.media.format.name()})
}

#[cfg(test)]
mod tests {
    #[test]
    fn ios_refuses_a_named_album() {
        let e = refuse_ios_album(&json!({"album": "Nope"})).expect_err("album");
        assert!(e.contains("no album `Nope`"), "{e}");
        assert_eq!(refuse_ios_album(&json!({"paths": ["/a.png"], "album": null})), Ok(()));
    }

    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::time::Instant;

    const JPEG: &[u8] = &[0xFF, 0xD8, 0xFF, 0xE0, 0, 0x10, b'J', b'F', b'I', b'F', 0, 1, 1, 0, 0, 1, 0xFF, 0xD9];
    const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\x02\0isomiso2";
    const HEIC: &[u8] = b"\0\0\0\x18ftypheic\0\0\0\0mif1heic";

    /// A scratch directory of host files, removed on drop.
    struct Files(sim_core::scratch::Scratch);

    impl Files {
        fn new(tag: &str) -> Files {
            Files(sim_core::scratch::Scratch::new(&format!("sa-media-{tag}")))
        }
        fn put(&self, name: &str, bytes: &[u8]) -> String {
            let p = self.0.join(name);
            std::fs::write(&p, bytes).expect("write");
            p.display().to_string()
        }
    }

    /// A guest: shared storage as a map of path to bytes, a media store indexing what is scanned
    /// (or, with `fuse`, what is pushed), and the commands it ran.
    #[derive(Default)]
    struct Guest {
        sdk: u32,
        files: RefCell<BTreeMap<String, Vec<u8>>>,
        store: RefCell<Vec<String>>,
        ran: RefCell<Vec<String>>,
        /// The provider indexes on close (API 30+'s FUSE), so a scan only confirms.
        fuse: bool,
        /// `content call ... scan_file` is refused (a provider that doesn't let the shell call it).
        call_refused: bool,
        /// Nothing is ever indexed.
        never: bool,
    }

    impl Shell for Guest {
        fn run(&self, argv: &[String]) -> Result<(String, Option<i32>), String> {
            let line = argv.join(" ");
            self.ran.borrow_mut().push(line.clone());
            let index = |path: &str| {
                if !self.never {
                    self.store.borrow_mut().push(path.replace("/sdcard/", "/storage/emulated/0/"));
                }
            };
            Ok(match argv.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
                ["getprop", "ro.build.version.sdk"] => (format!("{}\n", self.sdk), Some(0)),
                ["ls", flags @ ("-1" | "-1p"), dir] => {
                    let prefix = format!("{dir}/");
                    // A key that ends in `/` is a folder; only `-p` marks it.
                    let shown = |k: &str| if *flags == "-1p" { k.to_owned() } else { k.trim_end_matches('/').to_owned() };
                    let names: Vec<String> = self.files.borrow().keys().filter_map(|k| k.strip_prefix(&prefix).map(shown)).collect();
                    if names.is_empty() {
                        (format!("ls: {dir}: No such file or directory\n"), Some(1))
                    } else {
                        (names.join("\n") + "\n", Some(0))
                    }
                }
                ["content", "call", .., "--arg", path] => {
                    if self.call_refused {
                        ("Error while accessing provider:media\njava.lang.SecurityException: nope\n".into(), Some(1))
                    } else {
                        index(path);
                        ("Result: Bundle[{_data=content://media/external_primary/file/9}]\n".into(), Some(0))
                    }
                }
                ["am", "broadcast", "-a", "android.intent.action.MEDIA_SCANNER_SCAN_FILE", "-d", uri, ..] => {
                    index(uri.trim_start_matches("file://"));
                    ("Broadcasting: Intent\nBroadcast completed: result=0\n".into(), Some(0))
                }
                ["content", "query", .., "--where", clause] => {
                    let hit = |p: &str| match (clause.strip_prefix("_data LIKE '"), clause.strip_prefix("_data = '")) {
                        (Some(pat), _) => sql_like(pat.trim_end_matches('\''), p),
                        (_, Some(exact)) => exact.trim_end_matches('\'').eq_ignore_ascii_case(p),
                        _ => false,
                    };
                    match self.store.borrow().iter().position(|p| hit(p)) {
                        Some(i) => (format!("Row: 0 _id={}\n", 100 + i), Some(0)),
                        None => ("No result found.\n".into(), Some(0)),
                    }
                }
                _ => (format!("fake guest: {line}\n"), Some(1)),
            })
        }
    }

    /// SQLite's `LIKE` with no `ESCAPE`: `%` any run, `_` any one character, ASCII case ignored.
    fn sql_like(pat: &str, s: &str) -> bool {
        let (pat, s) = (pat.to_ascii_lowercase().into_bytes(), s.to_ascii_lowercase().into_bytes());
        fn go(p: &[u8], s: &[u8]) -> bool {
            match p.split_first() {
                None => s.is_empty(),
                Some((b'%', rest)) => (0..=s.len()).any(|i| go(rest, &s[i..])),
                Some((b'_', rest)) => !s.is_empty() && go(rest, &s[1..]),
                Some((c, rest)) => s.first() == Some(c) && go(rest, &s[1..]),
            }
        }
        go(&pat, &s)
    }

    impl Target for Guest {
        fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
            let bytes = std::fs::read(local).map_err(|e| e.to_string())?;
            self.ran.borrow_mut().push(format!("push {remote}"));
            self.files.borrow_mut().insert(remote.to_owned(), bytes);
            if self.fuse && !self.never {
                self.store.borrow_mut().push(remote.replace("/sdcard/", "/storage/emulated/0/"));
            }
            Ok(())
        }
    }

    /// A clock that moves only when slept on.
    struct Fake(RefCell<Instant>);

    impl Default for Fake {
        fn default() -> Self {
            Fake(RefCell::new(Instant::now()))
        }
    }

    impl Clock for Fake {
        fn now(&self) -> Instant {
            *self.0.borrow()
        }
        fn sleep(&self, d: Duration) {
            *self.0.borrow_mut() += d;
        }
    }

    fn go(g: &Guest, known: Option<u32>, p: Value) -> Result<Value, String> {
        let files = host_files(&p, Platform::Android, known.or(Some(g.sdk)))?;
        add(g, known, &files, &album(&p)?, replace(&p)?, &Fake::default())
    }

    #[test]
    fn add_media_is_on_both_platforms() {
        assert_eq!(crate::platforms("add_media"), Platform::ALL);
    }

    #[test]
    fn photos_and_a_video_land_in_dcim_and_the_media_store() {
        let f = Files::new("both");
        let (a, b) = (f.put("IMG 0001.JPG", JPEG), f.put("clip.mp4", MP4));
        let g = Guest { sdk: 34, ..Guest::default() };
        let r = go(&g, Some(34), json!({"paths": [a, b]})).expect("add");
        assert_eq!(r["album"], "simee");
        let added = r["added"].as_array().expect("added");
        assert_eq!(added.len(), 2);
        assert_eq!(added[0]["device_path"], "/sdcard/DCIM/simee/IMG_0001.jpg");
        assert_eq!((added[0]["kind"].as_str(), added[1]["kind"].as_str()), (Some("image"), Some("video")));
        assert_eq!(added[1]["format"], "mp4");
        assert!(added.iter().all(|a| a["indexed"] == true && a["uri"].as_str().is_some_and(|u| u.starts_with("content://media/"))));
        assert!(added[0]["scan"].as_str().expect("scan").starts_with("content call"), "{r}");
        assert_eq!(g.files.borrow().get("/sdcard/DCIM/simee/clip.mp4").map(Vec::as_slice), Some(MP4));
        let commands: Vec<&str> = r["commands"].as_array().expect("commands").iter().filter_map(Value::as_str).collect();
        assert!(commands[0].starts_with("adb push ") && commands[0].ends_with(" /sdcard/DCIM/simee/IMG_0001.jpg"), "{commands:?}");
        assert!(r["note"].as_str().expect("note").contains("photo pickers list it"));
    }

    #[test]
    fn a_refused_scan_call_claims_no_scan() {
        // From API 30 an unaddressed scanner broadcast reaches no receiver: none is sent, and the
        // index on close (FUSE) is what lists the file.
        let f = Files::new("refused");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 33, call_refused: true, fuse: true, ..Guest::default() };
        let r = go(&g, Some(33), json!({"paths": [a], "album": "Camera"})).expect("add");
        let one = &r["added"][0];
        assert_eq!(one["device_path"], "/sdcard/DCIM/Camera/a.jpg");
        assert_eq!(one["scan"], Value::Null, "{r}");
        assert_eq!(one["indexed"], true);
        assert!(!g.ran.borrow().iter().any(|l| l.starts_with("am broadcast")), "{:?}", g.ran.borrow());
    }

    #[test]
    fn another_files_row_is_not_this_ones() {
        // `a-b.jpg` is in the store; `a_b.jpg` never gets indexed. A `LIKE` would take `_` as a
        // wildcard (and ignore case) and report the other file's row.
        let f = Files::new("like");
        let a = f.put("a_b.jpg", JPEG);
        let g = Guest { sdk: 34, never: true, ..Guest::default() };
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/a-b.jpg".into(), JPEG.to_vec());
        g.store.borrow_mut().push("/storage/emulated/0/DCIM/simee/a-b.jpg".into());
        let r = go(&g, Some(34), json!({"paths": [a]})).expect("add");
        assert_eq!(r["added"][0]["name"], "a_b.jpg");
        assert_eq!(r["added"][0]["indexed"], false, "{r}");
        assert_eq!(r["added"][0]["uri"], Value::Null, "{r}");
    }

    #[test]
    fn a_name_differing_only_in_case_is_not_replaced() {
        let f = Files::new("case");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 34, ..Guest::default() };
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/A.jpg".into(), b"theirs".to_vec());
        let r = go(&g, Some(34), json!({"paths": [a]})).expect("add");
        assert_eq!(r["added"][0]["name"], "a-2.jpg", "{r}");
    }

    #[test]
    fn below_api_30_the_broadcast_names_the_provider() {
        let f = Files::new("legacy");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 28, ..Guest::default() };
        go(&g, Some(28), json!({"paths": [a]})).expect("add");
        let ran = g.ran.borrow();
        assert!(!ran.iter().any(|l| l.starts_with("content call")), "{ran:?}");
        assert!(ran.iter().any(|l| l.starts_with("am broadcast") && l.ends_with("-p com.android.providers.media")), "{ran:?}");
    }

    #[test]
    fn nothing_already_in_the_album_is_replaced() {
        let f = Files::new("unique");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 34, ..Guest::default() };
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/a.jpg".into(), b"theirs".to_vec());
        let r = go(&g, Some(34), json!({"paths": [&a, &a]})).expect("add");
        let names: Vec<&str> = r["added"].as_array().expect("added").iter().filter_map(|e| e["name"].as_str()).collect();
        assert_eq!(names, ["a-2.jpg", "a-3.jpg"]);
        assert_eq!(g.files.borrow().get("/sdcard/DCIM/simee/a.jpg").map(Vec::as_slice), Some(&b"theirs"[..]));
    }

    #[test]
    fn replace_overwrites_a_file_of_the_same_name_but_never_this_calls_own() {
        let f = Files::new("replace");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 34, ..Guest::default() };
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/a.jpg".into(), b"theirs".to_vec());
        let r = go(&g, Some(34), json!({"paths": [&a, &a], "replace": true})).expect("add");
        let names: Vec<(&str, bool)> =
            r["added"].as_array().expect("added").iter().map(|e| (e["name"].as_str().expect("name"), e["replaced"] == true)).collect();
        assert_eq!(names, [("a.jpg", true), ("a-2.jpg", false)]);
        assert_eq!(g.files.borrow().get("/sdcard/DCIM/simee/a.jpg").map(Vec::as_slice), Some(JPEG));
        // Two of one name in a call: the second gets a number that no file on the device has.
        let twin = f.0.join("twin");
        std::fs::create_dir_all(&twin).expect("dir");
        std::fs::write(twin.join("a.jpg"), JPEG).expect("file");
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/a-2.jpg".into(), Vec::new());
        let r = go(&g, Some(34), json!({"paths": [&a, twin.join("a.jpg")], "replace": true})).expect("add");
        let got: Vec<_> = r["added"].as_array().expect("added").iter().map(|a| (a["name"].clone(), a["replaced"].clone())).collect();
        assert_eq!(got, [(json!("a.jpg"), json!(true)), (json!("a-3.jpg"), Value::Null)], "{r}");
        // A folder of that name keeps it.
        let b = f.put("b.jpg", JPEG);
        g.files.borrow_mut().insert("/sdcard/DCIM/simee/b.jpg/".into(), Vec::new());
        let r = go(&g, Some(34), json!({"paths": [&b], "replace": true})).expect("add");
        assert_eq!((&r["added"][0]["name"], &r["added"][0]["replaced"]), (&json!("b-2.jpg"), &Value::Null), "{r}");
        assert!(go(&g, Some(34), json!({"paths": [&a], "replace": "yes"})).is_err());
        assert!(refuse_ios_replace(&json!({"replace": true})).is_err() && refuse_ios_replace(&json!({})).is_ok());
    }

    #[test]
    fn a_file_the_store_never_lists_is_reported_not_hidden() {
        let f = Files::new("never");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 34, never: true, ..Guest::default() };
        let r = go(&g, Some(34), json!({"paths": [a]})).expect("add");
        assert_eq!(r["added"][0]["indexed"], false);
        assert!(r["note"].as_str().expect("note").contains("didn't list a.jpg"), "{r}");
        // Asked until the deadline on the fake clock, then given up on.
        let queries = g.ran.borrow().iter().filter(|l| l.starts_with("content query")).count();
        assert_eq!(queries as u128, INDEX_TIMEOUT.as_millis() / INDEX_POLL.as_millis() + 1);
    }

    #[test]
    fn with_fuse_the_push_alone_is_indexed() {
        let f = Files::new("fuse");
        let a = f.put("a.jpg", JPEG);
        let g = Guest { sdk: 34, fuse: true, call_refused: true, ..Guest::default() };
        let r = go(&g, Some(34), json!({"paths": [a]})).expect("add");
        assert_eq!(r["added"][0]["indexed"], true);
    }

    #[test]
    fn host_files_are_checked_before_the_device() {
        let f = Files::new("checks");
        let text = f.put("notes.png", b"just some text, not a picture");
        let dir = f.0.display().to_string();
        let heic = f.put("p.heic", HEIC);
        let webm = f.put("v.webm", &[0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x86, 0x81, 1, 0, 0, 0, 0, 0, 0, 0]);
        let cases = [
            (json!({}), "missing `paths`"),
            (json!({"paths": []}), "`paths` is empty"),
            (json!({"paths": [1]}), "isn't a string"),
            (json!({"paths": ["relative.jpg"]}), "isn't an absolute path"),
            (json!({"paths": [format!("{dir}/nope.jpg")]}), "nope.jpg"),
            (json!({"paths": [dir]}), "isn't a file"),
            (json!({"paths": [text]}), "bytes aren't an image or video"),
            (json!({"paths": (0..=media::MAX_FILES).map(|_| "/x.jpg").collect::<Vec<_>>()}), "at most 100"),
        ];
        for (p, want) in cases {
            let err = host_files(&p, Platform::Android, Some(34)).expect_err(&p.to_string());
            assert!(err.contains(want), "{p}: {err}");
        }
        assert!(host_files(&json!({"paths": [&heic]}), Platform::Android, Some(27)).expect_err("27").contains("API 28"));
        assert!(host_files(&json!({"paths": [&heic]}), Platform::Android, Some(28)).is_ok());
        assert!(host_files(&json!({"paths": [&webm]}), Platform::Ios, None).expect_err("ios").contains("MP4 or MOV"));
        assert!(album(&json!({"album": "../x"})).is_err());
        // The guest's own level is the judge when the AVD doesn't say.
        let g = Guest { sdk: 27, ..Guest::default() };
        let files = host_files(&json!({"paths": [&heic]}), Platform::Android, None).expect("unknown level");
        assert!(add(&g, None, &files, "simee", false, &Fake::default()).expect_err("27").contains("API 27"));
        assert!(g.files.borrow().is_empty());
    }

    /// The real adb path: `Adb::exec` (the shell's commands) and `adb push` against a fake adb
    /// whose guest keeps shared storage in a directory.
    #[cfg(unix)]
    #[test]
    fn files_reach_the_guest_through_adb() {
        use sim_android::testing::write_script;
        let f = Files::new("adb");
        let a = f.put("a b.jpg", JPEG);
        let root = f.0.join("rig");
        let guest = root.join("guest");
        std::fs::create_dir_all(&guest).expect("guest dir");
        write_script(
            &root.join("adb"),
            r#"here="$(cd "$(dirname "$0")" && pwd)"
[ "$1" = "-s" ] && shift 2
case "$1" in
  push) mkdir -p "$here/sd$(dirname "$3")" && cp "$2" "$here/sd$3" && echo "$2: 1 file pushed";;
  shell) PATH="$here/guest:$PATH" /bin/sh -c "$2";;
  *) echo "fake adb: $*" >&2; exit 2;;
esac"#,
        );
        write_script(&guest.join("ls"), r#"here="$(cd "$(dirname "$0")/.." && pwd)"; /bin/ls -1 "$here/sd$2""#);
        write_script(
            &guest.join("content"),
            r#"here="$(cd "$(dirname "$0")/.." && pwd)"
case "$1" in
  call) echo "$7" >> "$here/scanned"; echo "Result: Bundle[{}]";;
  query) for w; do last="$w"; done; want="${last#_data = \'/storage/emulated/0/}"; want="/sdcard/${want%\'}"
         grep -qxF "$want" "$here/scanned" 2>/dev/null && echo "Row: 0 _id=5" || echo "No result found.";;
esac"#,
        );
        let adb = Adb {
            adb: root.join("adb"),
            serial: "emulator-5554".into(),
            bundletool: None,
            pid_wait: Duration::ZERO,
            deadlines: sim_android::apps::Deadlines::default(),
            native: None,
        };
        let files = host_files(&json!({"paths": [a]}), Platform::Android, Some(34)).expect("files");
        let r = add(&adb, Some(34), &files, "simee", false, &Fake::default()).expect("add");
        assert_eq!(r["added"][0]["device_path"], "/sdcard/DCIM/simee/a_b.jpg", "{r}");
        assert_eq!(r["added"][0]["uri"], "content://media/external/file/5", "{r}");
        assert_eq!(std::fs::read(root.join("sd/sdcard/DCIM/simee/a_b.jpg")).expect("pushed"), JPEG);
    }
}
