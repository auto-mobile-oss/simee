#![allow(clippy::unwrap_used)]

use serde_json::json;
use sim_core::support::Version;

use super::*;

#[test]
fn an_install_names_a_release_and_a_xip_and_refuses_what_it_does_not_take() {
    // Absolute on every host, as the default folder isn't.
    let place = std::env::temp_dir();
    let base = json!({"action": "install", "version": "26.4", "xip": place.join("Xcode_26.4.xip"), "dir": place});
    let with = |k: &str, v: Value| {
        let mut p = base.clone();
        p[k] = v;
        options(&p)
    };
    let apps = place.join("apps");
    let got = with("dir", json!(apps)).unwrap();
    assert_eq!((got.request.version, got.request.dir, got.pin), (Version::new(26, 4, 0), apps, false));
    assert_eq!((got.request.backend, got.request.sha256), (Requested::Auto, None));
    let sha = "A".repeat(64);
    assert_eq!(with("xip_sha256", json!(sha)).unwrap().request.sha256, Some("a".repeat(64)));
    assert!(with("pin", json!(true)).unwrap().pin);
    for (k, v, why) in [
        ("version", json!(null), "needs `version`"),
        ("version", json!("27.2 beta 2"), "betas"),
        ("timeout_ms", json!(1000), "your browser's download"),
        ("xip", json!("Downloads"), "absolute"),
        ("xip", json!("https://example.com/Xcode_26.4.xip"), "on this host"),
        ("xip_sha256", json!("abc"), "64 hex digits"),
        ("dir", json!("apps"), "absolute"),
        ("backend", json!("xcodes"), "backend must be"),
        ("developer_dir", json!("/x"), "not `developer_dir`"),
        ("dry_run", json!(true), "no `dry_run`"),
    ] {
        let e = with(k, v).unwrap_err();
        assert!(e.contains(why), "{k}: {e}");
    }
    // Without a .xip the browser gets it, and the wait has a bound.
    let get = |extra: Value| {
        let mut p = json!({"action": "install", "version": "26.4", "dir": place});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        options(&p)
    };
    assert_eq!(get(json!({})).unwrap().fetch.unwrap().wait, xcode_get::WAIT);
    assert_eq!(get(json!({"timeout_ms": 0})).unwrap().fetch.unwrap().wait, std::time::Duration::ZERO);
    assert!(get(json!({"timeout_ms": 99_999_999_999u64})).unwrap_err().contains("at most"));
    assert!(get(json!({"timeout_ms": 5, "backend": "stock"})).unwrap_err().contains("backend: stock"));
    assert!(with("backend", json!("stock")).unwrap().fetch.is_none());
    // Or an address, in place of a file.
    let from = |from: &str, extra: Value| {
        let mut p = json!({"from": from});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        get(p)
    };
    let address = "https://farm.example/Xcode_26.4.xip?sig=s3cret";
    let got = from(address, json!({"backend": "stock"})).unwrap();
    assert!(matches!(&got.request.source, Source::Remote(r) if r.shown() == "https://farm.example/Xcode_26.4.xip"));
    assert!(got.fetch.is_none() && !format!("{got:?}").contains("s3cret"));
    assert!(from(address, json!({"xip": place})).unwrap_err().contains("give one of them"));
    assert!(from(address, json!({"timeout_ms": 5})).unwrap_err().contains("`from`"));
    assert!(from("http://farm.example/Xcode_26.4.xip", json!({})).unwrap_err().contains("use https"));
    // Elsewhere an install's own parameters are refused, not ignored.
    for p in [
        json!({"xip": "/x"}),
        json!({"action": "list", "from": address}),
        json!({"backend": "native"}),
        json!({"action": "list", "pin": true}),
        json!({"action": "remove", "version": "26.4", "dir": "/x"}),
    ] {
        assert!(crate::tooling::xcode::action(&p).unwrap_err().contains("is for `action: install`"), "{p}");
    }
    assert!(crate::tooling::xcode_sets(&base));
}

/// A project with this digest for the release.
fn project(sha: &str) -> Digest {
    Ok(Some(("/p/.simee/tooling.toml".into(), sha.to_owned())))
}

#[test]
fn the_projects_digest_holds_unless_the_call_names_the_same_one() {
    let (sha, other) = ("a".repeat(64), "b".repeat(64));
    let v = Version::new(26, 4, 0);
    let unread = || -> Digest { Err("not TOML".into()) };
    let file = || Some(PathBuf::from("/p/.simee/tooling.toml"));
    let given = |s: &str| Some(s.to_owned());
    assert_eq!(digest(v, None, Ok(None)), Ok((None, None)));
    assert_eq!(digest(v, given(&sha), Ok(None)), Ok((given(&sha), None)));
    assert_eq!(digest(v, None, project(&sha)), Ok((given(&sha), file())));
    assert_eq!(digest(v, given(&sha), project(&sha)), Ok((given(&sha), None)));
    let e = digest(v, given(&other), project(&sha)).unwrap_err();
    assert!(e.contains(&sha) && e.contains(&other) && e.contains("tooling.toml"), "{e}");
    // One that can't be read is no reason to install unpinned, and none to refuse the call's own.
    assert!(digest(v, None, unread()).unwrap_err().contains("not TOML"));
    assert_eq!(digest(v, given(&other), unread()), Ok((given(&other), None)));
    let place = std::env::temp_dir().join("simee-no-such-folder");
    let i = options(&json!({"action": "install", "version": "26.4", "dir": place, "xip": place})).unwrap();
    let has = pinned(&i, &[], project(&sha)).unwrap();
    assert_eq!((has.request.sha256, has.digest_file), (given(&sha), file()));
    assert!(pinned(&i, &[], unread()).unwrap_err().contains("not TOML"));
}

/// Real processes for Apple's tools: scripts that answer as the tools do, and note how they were called.
#[cfg(unix)]
mod tools {
    use std::path::Path;

    use sim_apple_tooling::fake_http::Server;
    use sim_apple_tooling::fake_xip;
    use sim_apple_tooling::runtime_fetch::Curl;
    use sim_core::scratch::Scratch;
    use sim_core::script::write_script;

    use super::super::unix::{Tools, UNPINNED, with};
    use super::*;

    const PLIST: &str = "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>26.4</string><key>ProductBuildVersion</key><string>17E1</string></dict></plist>";
    const SIGNED: &str = "echo 'Package \"Xcode.xip\":'\necho '   Status: signed Apple Software'\necho '   Certificate Chain:'\necho '    1. Software Update'\necho '    2. Apple Software Update Certification Authority'\necho '    3. Apple Root CA'\n";

    struct Bench {
        dir: Scratch,
        tools: Tools,
    }

    impl Bench {
        fn new() -> Bench {
            let dir = Scratch::new("simee-xcode-install-api");
            std::fs::create_dir(dir.join("apps")).unwrap();
            let xip = fake_xip::xip(
                &fake_xip::cpio(&[
                    ("Xcode.app", 0o040_755, 1, 2, b""),
                    ("Xcode.app/Contents", 0o040_755, 2, 2, b""),
                    ("Xcode.app/Contents/version.plist", 0o100_644, 3, 1, PLIST.as_bytes()),
                    ("Xcode.app/Contents/run", 0o100_755, 4, 1, b"#!/bin/sh\n"),
                    ("Xcode.app/Contents/link", 0o120_777, 5, 1, b"run"),
                ]),
                64,
            );
            std::fs::write(dir.join("Xcode_26.4.xip"), xip).unwrap();
            let calls = dir.join("calls");
            let tool = |name: &str, body: &str| {
                let path = dir.join(name);
                write_script(&path, &format!("echo \"{name} $*\" >> '{}'\n{body}", calls.display()));
                path
            };
            let expand = format!(
                "mkdir -p Xcode.app/Contents && printf '%s' '{PLIST}' > Xcode.app/Contents/version.plist\nprintf '#!/bin/sh\\n' > Xcode.app/Contents/run\nchmod 755 Xcode.app/Contents/run\nln -s run Xcode.app/Contents/link\n"
            );
            let tools = Tools {
                pkgutil: tool("pkgutil", SIGNED),
                codesign: tool("codesign", ""),
                xip: tool("xip", &expand),
                // Not this machine's: a sandbox's volume may have less than an install keeps free.
                free: |_| Some(1 << 40),
                curl: Curl::default(),
            };
            Bench { dir, tools }
        }

        fn install(&self, extra: Value) -> Result<Value, String> {
            let mut p = json!({"action": "install", "version": "26.4", "xip": self.dir.path(), "dir": self.dir.join("apps")});
            p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let i = options(&p).unwrap();
            with(&self.tools, &|_| (Some(false), None), &self.dir.join("state"), &[], &i)
        }

        fn calls(&self) -> String {
            std::fs::read_to_string(self.dir.join("calls")).unwrap_or_default()
        }

        fn empty(&self) -> bool {
            std::fs::read_dir(self.dir.join("apps")).unwrap().count() == 0
        }
    }

    /// What a reader left: each path with its mode, link target and bytes.
    fn tree(dir: &Path) -> Vec<(String, u32, Option<PathBuf>, Vec<u8>)> {
        use std::os::unix::fs::PermissionsExt;
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
            let (path, meta) = (e.path(), e.metadata().unwrap());
            let link = std::fs::read_link(&path).ok();
            let bytes = if meta.is_file() { std::fs::read(&path).unwrap() } else { Vec::new() };
            let mode = if meta.is_file() { meta.permissions().mode() & 0o777 } else { 0 };
            out.push((e.file_name().into_string().unwrap(), mode, link, bytes));
            if meta.is_dir() {
                out.extend(tree(&path));
            }
        }
        out.sort();
        out
    }

    #[test]
    fn both_backends_install_the_same_app_and_say_which_ran_and_what_is_left() {
        let (mut trees, mut answers) = (Vec::new(), Vec::new());
        for backend in ["native", "stock"] {
            let b = Bench::new();
            let r = b.install(json!({"backend": backend})).unwrap();
            assert_eq!((&r["status"], &r["backend_used"], &r["build"]), (&json!("installed"), &json!(backend), &json!("17E1")));
            assert_eq!((&r["pinned"], &r["release_checked"]), (&json!(false), &json!(false)));
            assert_eq!(r["signature"]["status"], json!("signed Apple Software"));
            assert_eq!((&r["license_accepted"], &r["first_launch_done"], &r["needs_root"]), (&json!(false), &json!(null), &json!(true)));
            assert!(r["next"].as_str().unwrap().contains("simee tooling xcode prepare"), "{r}");
            assert!(r.get("fallback_reason").is_none() && r.get("simee_pin").is_none(), "{r}");
            let calls = b.calls();
            assert!(calls.contains("pkgutil --check-signature ") && calls.contains("anchor apple and identifier"), "{calls}");
            assert_eq!(calls.contains("xip --expand "), backend == "stock", "{calls}");
            trees.push(tree(&b.dir.join("apps/Xcode-26.4.0.app")));
            answers.push(r["sha256"].clone());
        }
        assert_eq!(trees[0], trees[1]);
        assert_eq!(answers[0], answers[1]);
    }

    #[test]
    fn an_address_installs_as_a_file_does_with_either_reader() {
        let address = |srv: &Server| srv.url("/x/Xcode_26.4.xip?sig=s3cret");
        for backend in ["native", "stock"] {
            let b = Bench::new();
            let xip = std::fs::read(b.dir.join("Xcode_26.4.xip")).unwrap();
            let srv = Server::start(vec![("/x/Xcode_26.4.xip".into(), xip.clone())]);
            let r = b.install(json!({"backend": backend, "xip": null, "from": address(&srv)})).unwrap();
            assert_eq!((&r["status"], &r["backend_used"]), (&json!("installed"), &json!(backend)));
            assert_eq!((&r["xip"], &r["xip_bytes"]), (&json!(srv.url("/x/Xcode_26.4.xip")), &json!(xip.len())));
            assert_eq!((&r["pinned"], &r["note"]), (&json!(false), &json!(UNPINNED)));
            assert!(r.get("digest_file").is_none() && !r.to_string().contains("s3cret"), "{r}");
            assert_eq!(srv.requests().len(), 1);
        }
    }

    #[test]
    fn a_projects_digest_is_compared_and_its_file_named() {
        let b = Bench::new();
        let xip = std::fs::read(b.dir.join("Xcode_26.4.xip")).unwrap();
        let sha = sim_apple_tooling::runtime_fetch::hash_bytes(&xip);
        let go = |sha: &str| {
            let p = json!({"action": "install", "version": "26.4", "xip": b.dir.path(), "dir": b.dir.join("apps")});
            let i = pinned(&options(&p).unwrap(), &[], project(sha)).unwrap();
            with(&b.tools, &|_| (Some(false), None), &b.dir.join("state"), &[], &i)
        };
        assert!(go(&"0".repeat(64)).unwrap_err().contains("not the 000"));
        assert!(b.empty());
        let r = go(&sha).unwrap();
        assert_eq!((&r["pinned"], &r["digest_file"]), (&json!(true), &json!("/p/.simee/tooling.toml")));
        assert!(r.get("note").is_none(), "{r}");
        // One that names no release isn't compared, and the note says what it lacks.
        let b = Bench::new();
        let p = json!({"action": "install", "version": "26.4", "xip": b.dir.path(), "dir": b.dir.join("apps")});
        let i = Install { unnamed_digest: Some("/p/.simee/tooling.toml".into()), ..options(&p).unwrap() };
        let r = with(&b.tools, &|_| (Some(false), None), &b.dir.join("state"), &[], &i).unwrap();
        let note = r["note"].as_str().unwrap();
        assert!(
            note.starts_with(UNPINNED) && note.contains("/p/.simee/tooling.toml has") && note.contains("add `xcode = \"26.4"),
            "{note}"
        );
        assert!(r["pinned"] == false && r.get("digest_file").is_none(), "{r}");
    }

    #[test]
    fn an_installed_release_is_answered_whatever_there_is_to_say_of_its_digest() {
        let b = Bench::new();
        let unread = || -> Digest { Err("not TOML".into()) };
        let p = json!({"action": "install", "version": "26.4", "xip": b.dir.path(), "dir": b.dir.join("apps")});
        let i = options(&p).unwrap();
        let mut given = i.clone();
        given.request.sha256 = Some("a".repeat(64));
        let app = |name: &str| Installed {
            dir: b.dir.join(name).join("Contents/Developer").display().to_string(),
            version: Some(Version::new(26, 4, 0)),
        };
        // A beta that calls itself 26.4 is not that release: the install would go on, without the digest.
        assert!(pinned(&i, &[], unread()).is_err() && pinned(&i, &[app("Xcode-beta.app")], unread()).is_err());
        let there = [app("Xcode.app")];
        for (i, project) in [(&i, unread()), (&given, project(&"b".repeat(64)))] {
            let i = pinned(i, &there, project).unwrap();
            let r = with(&b.tools, &|_| (Some(true), Some(true)), &b.dir.join("state"), &there, &i).unwrap();
            assert_eq!(r["status"], json!("already_installed"));
        }
        assert!(b.empty() && b.calls().is_empty());
    }

    #[test]
    fn free_space_is_asked_of_the_volume_and_too_little_is_refused() {
        use sim_apple_tooling::xcode_install::Host;
        let mut b = Bench::new();
        // The real query answers, also for a folder that isn't there yet; how much is this machine's affair.
        let real = Tools::default();
        assert!(real.free(b.dir.path()).is_some() && real.free(&b.dir.join("none/yet")).is_some());
        b.tools.free = |_| Some(1 << 30);
        for backend in ["native", "stock"] {
            assert!(b.install(json!({"backend": backend})).unwrap_err().contains("not enough space"), "{backend}");
            assert!(b.empty());
        }
    }

    #[test]
    fn a_tool_that_refuses_ends_it_and_its_words_are_in_the_answer() {
        let mut b = Bench::new();
        write_script(&b.tools.codesign, "echo 'a sealed resource is missing or invalid' >&2\nexit 1\n");
        let e = b.install(json!({})).unwrap_err();
        assert!(e.contains("was not installed") && e.contains("a sealed resource"), "{e}");
        assert!(b.empty());
        // A pkgutil that says all the right words but exits with an error.
        write_script(&b.tools.pkgutil, &format!("{SIGNED}exit 1\n"));
        assert!(b.install(json!({"backend": "stock"})).unwrap_err().contains("pkgutil"));
        assert!(b.empty());
        b.tools.pkgutil = b.dir.join("none");
        assert!(b.install(json!({})).unwrap_err().contains("not started"));
        assert!(b.empty() && !b.calls().contains("xip --expand"));
    }

    #[test]
    fn a_canceled_call_stops_the_tool_it_waits_on() {
        use crate::progress::{CallHooks, with_call_hooks};
        let b = Bench::new();
        let started = b.dir.join("started");
        write_script(&b.tools.xip, &format!("touch '{}'\nmkdir half\nexec sleep 60\n", started.display()));
        let t = std::time::Instant::now();
        let hooks = CallHooks { canceled: Box::new(move || started.exists()), progress: Box::new(|_| {}) };
        let e = with_call_hooks(hooks, || b.install(json!({"backend": "stock"}))).unwrap_err();
        // The real one works elsewhere and cleans nothing up when it is stopped: the answer says where.
        assert!(e.starts_with("canceled") && !e.contains("is removed") && e.contains("PKSignedContainer-UnarchiveOperations"), "{e}");
        assert!(b.empty() && t.elapsed() < std::time::Duration::from_secs(30));
    }

    #[test]
    fn a_pin_that_cannot_be_saved_leaves_the_install() {
        // The fake app has no developer directory, which a pin needs.
        let b = Bench::new();
        let r = b.install(json!({"pin": true})).unwrap();
        assert_eq!(r["status"], json!("installed"));
        assert!(r["pin_error"].as_str().unwrap().contains("doesn't exist"), "{r}");
        let again = b.install(json!({})).unwrap();
        assert_eq!((&again["status"], &again["app"]), (&json!("already_installed"), &r["app"]));
        assert!(again.get("sha256").is_none());
        // With one, a repeated call only pins it.
        let app = b.dir.join("apps/Xcode-26.4.0.app/Contents");
        std::fs::create_dir_all(app.join("Developer")).unwrap();
        std::fs::create_dir_all(app.join("SharedFrameworks/SimulatorKit.framework")).unwrap();
        std::fs::write(app.join("SharedFrameworks/SimulatorKit.framework/SimulatorKit"), "").unwrap();
        let r = b.install(json!({"pin": true})).unwrap();
        assert_eq!((&r["status"], &r["simee_pin"]), (&json!("already_installed"), &json!(app.join("Developer"))));
    }
}

/// The real thing: Apple's own `.xip` through Apple's own tools. It needs the file, a few minutes and
/// about 10 GB, and reads the file only:
///
/// ```text
/// SIMEE_XIP=<Xcode_27.2.xip> cargo test --release -p simee-api-tooling --lib real_xip -- --ignored --nocapture --test-threads 1
/// ```
///
/// `SIMEE_XIP_VERSION` names the release when the file's name doesn't. `SIMEE_XIP_DIR` is an empty folder
/// for the two apps, which then stay for a look; else they go.
#[cfg(target_os = "macos")]
mod real_xip {
    use std::collections::{BTreeMap, BTreeSet};
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;
    use std::rc::Rc;
    use std::time::Instant;

    use sim_apple_tooling::runtime_fetch::hash_file;
    use sim_apple_tooling::xcode_install::release_of;
    use sim_core::scratch::Scratch;

    use super::super::unix::{Tools, with};
    use super::*;
    use crate::progress::{CallHooks, with_call_hooks};

    fn xip() -> PathBuf {
        PathBuf::from(std::env::var_os("SIMEE_XIP").expect("SIMEE_XIP: the .xip to read"))
    }

    /// Installs into `dir` as a host with no Xcode would: one that has the release would answer that.
    fn install(dir: &Path, state: &Path, backend: &str) -> Result<Value, String> {
        let xip = xip();
        let version = std::env::var("SIMEE_XIP_VERSION").unwrap_or_else(|_| {
            let name = xip.file_name().unwrap().to_string_lossy().into_owned();
            release_of(&name).expect("SIMEE_XIP_VERSION: the release in the .xip").0.to_string()
        });
        let i = options(&json!({"action": "install", "version": version, "xip": xip, "dir": dir, "backend": backend})).unwrap();
        with(&Tools::default(), &crate::tooling::apple::first_run_of, state, &[], &i)
    }

    /// What tells whether the file was touched.
    fn stamp() -> (u64, u64, u32, i64, i64, i64, i64) {
        let m = std::fs::metadata(xip()).unwrap();
        (m.ino(), m.len(), m.mode(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec())
    }

    /// One path of an app. Quarantine is left out, where the readers differ by design, and the size on disk, which
    /// [`on_disk`] compares.
    #[derive(Debug, PartialEq)]
    struct Entry {
        mode: u32,
        link: Option<PathBuf>,
        bytes: Option<(u64, String)>,
        /// The first path with the same inode.
        same_file_as: Option<String>,
        /// A regular file's. The native reader leaves folders and links with the time it made them.
        mtime: Option<i64>,
    }

    fn tree(root: &Path) -> BTreeMap<String, Entry> {
        let (mut out, mut folders) = (BTreeMap::new(), vec![root.to_owned()]);
        while let Some(dir) = folders.pop() {
            for e in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
                let (path, m) = (e.path(), e.metadata().unwrap());
                if m.is_dir() {
                    folders.push(path.clone());
                }
                let entry = Entry {
                    mode: m.mode(),
                    link: std::fs::read_link(&path).ok(),
                    bytes: m.is_file().then(|| hash_file(&path, &|| false).unwrap()),
                    same_file_as: (m.is_file() && m.nlink() > 1).then(|| m.ino().to_string()),
                    mtime: m.is_file().then(|| m.mtime()),
                };
                out.insert(path.strip_prefix(root).unwrap().to_str().unwrap().to_owned(), entry);
            }
        }
        let mut first = BTreeMap::new();
        for (path, e) in &mut out {
            e.same_file_as = e.same_file_as.take().map(|ino| first.entry(ino).or_insert_with(|| path.clone()).clone());
        }
        out
    }

    /// The space an app takes, each file once, and how many files are compressed.
    fn on_disk(root: &Path) -> (u64, usize) {
        use std::os::macos::fs::MetadataExt as _;
        let (mut seen, mut folders, mut out) = (BTreeSet::new(), vec![root.to_owned()], (0, 0));
        while let Some(dir) = folders.pop() {
            for e in std::fs::read_dir(&dir).unwrap().map(Result::unwrap) {
                let m = e.metadata().unwrap();
                if m.is_dir() {
                    folders.push(e.path());
                } else if m.is_file() && seen.insert(m.ino()) {
                    out = (out.0 + m.blocks() * 512, out.1 + usize::from(m.st_flags() & 0x20 != 0));
                }
            }
        }
        out
    }

    #[test]
    #[ignore = "needs SIMEE_XIP, a real Xcode .xip, and about 10 GB"]
    fn both_backends_install_the_same_xcode() {
        let scratch = Scratch::new("simee-real-xip");
        let base = std::env::var_os("SIMEE_XIP_DIR").map_or_else(|| scratch.path().to_owned(), PathBuf::from);
        let before = stamp();
        let (mut trees, mut digests, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
        for backend in ["native", "stock"] {
            let dir = base.join(backend);
            let t = Instant::now();
            let r = install(&dir, &scratch.join("state"), backend).unwrap();
            println!("{backend}: {:.1} s\n{r:#}", t.elapsed().as_secs_f64());
            assert_eq!((&r["status"], &r["backend_used"]), (&json!("installed"), &json!(backend)));
            // Only the app: staging is gone.
            let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path()).collect();
            assert_eq!(names, [PathBuf::from(r["app"].as_str().unwrap())]);
            let (bytes, compressed) = on_disk(&names[0]);
            println!("{backend}: {bytes} bytes on disk, {compressed} files compressed");
            sizes.push(bytes);
            trees.push(tree(&names[0]));
            digests.push((r["sha256"].clone(), r["build"].clone(), r["version"].clone()));
        }
        assert_eq!(digests[0], digests[1]);
        assert_eq!(stamp(), before, "the .xip was touched");
        let (native, stock) = (&trees[0], &trees[1]);
        let mut odd: BTreeMap<&str, Vec<String>> = BTreeMap::new();
        for path in native.keys().chain(stock.keys()).collect::<BTreeSet<_>>() {
            let (Some(n), Some(s)) = (native.get(path), stock.get(path)) else {
                odd.entry(if native.contains_key(path) { "only native" } else { "only stock" }).or_default().push(path.clone());
                continue;
            };
            for (what, differs) in [
                ("mode", n.mode != s.mode),
                ("link", n.link != s.link),
                ("bytes", n.bytes != s.bytes),
                ("hard link", n.same_file_as != s.same_file_as),
                ("mtime", n.mtime != s.mtime),
            ] {
                if differs {
                    odd.entry(what).or_default().push(format!("{path}: {n:?} | {s:?}"));
                }
            }
        }
        println!("{} paths native, {} stock", native.len(), stock.len());
        for (what, paths) in &odd {
            println!("{what}: {} differ, such as {:#?}", paths.len(), &paths[..paths.len().min(5)]);
        }
        assert!(odd.is_empty(), "the two apps differ");
        assert!(sizes[0] <= sizes[1] / 20 * 21, "the native app takes more space: {sizes:?}");
    }

    #[test]
    #[ignore = "needs SIMEE_XIP, a real Xcode .xip, and about 10 GB"]
    fn a_native_install_canceled_halfway_leaves_nothing() {
        let scratch = Scratch::new("simee-real-xip-cancel");
        let dir = scratch.join("apps");
        std::fs::create_dir(&dir).unwrap();
        let before = stamp();
        let at = Rc::new(std::cell::Cell::new(None));
        let (seen, told, staged) = (Rc::clone(&at), Rc::clone(&at), dir.clone());
        let hooks = CallHooks {
            canceled: Box::new(move || seen.get().is_some()),
            progress: Box::new(move |p| {
                if told.get().is_none() && p.phase == "expanding" && p.total.is_some_and(|t| p.done >= t / 2) {
                    assert_eq!(std::fs::read_dir(&staged).unwrap().count(), 1, "staging is there while it runs");
                    told.set(Some(Instant::now()));
                }
            }),
        };
        let e = with_call_hooks(hooks, || install(&dir, &scratch.join("state"), "native")).unwrap_err();
        println!("ended {:.2} s after the cancel: {e}", at.get().expect("it got halfway").elapsed().as_secs_f64());
        assert!(e.starts_with("canceled"), "{e}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        assert_eq!(stamp(), before, "the .xip was touched");
    }
}
