#![allow(clippy::unwrap_used)]

use std::cell::RefCell;

use sim_core::scratch::Scratch;

use super::*;
use crate::fake_xip;
use crate::xcode_releases::Channel;

const SIGNED: &str = "Package \"Xcode.xip\":\n   Status: signed Apple Software\n   Certificate Chain:\n    1. Software Update\n    2. Apple Software Update Certification Authority\n    3. Apple Root CA\n";
const V: Version = Version::new(27, 2, 0);

fn plist(version: &str, build: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{version}</string><key>ProductBuildVersion</key><string>{build}</string></dict></plist>"
    )
}

/// The payload of a small Xcode, a read-only folder in it as Apple's have.
fn payload(app: &str, version: &str) -> Vec<u8> {
    let big: Vec<u8> = (0..20_000u32).flat_map(u32::to_le_bytes).collect();
    let at = |p: &str| format!("{app}/{p}");
    fake_xip::cpio(&[
        (app, 0o040_755, 1, 2, b""),
        (&at("Contents"), 0o040_755, 2, 2, b""),
        (&at("Contents/version.plist"), 0o100_644, 3, 1, plist(version, "27C5048a").as_bytes()),
        (&at("Contents/big"), 0o100_755, 4, 1, &big),
        (&at("Contents/sealed"), 0o040_555, 5, 2, b""),
        (&at("Contents/sealed/file"), 0o100_444, 6, 1, b"x"),
    ])
}

fn xcode_xip() -> Vec<u8> {
    fake_xip::xip(&payload("Xcode.app", "27.2"), 9_001)
}

type Hook<'a> = Box<dyn Fn(&str, &Path) + 'a>;

/// A host whose tools answer as a test says. `log` has each tool's name as it was asked.
struct Fake<'a> {
    signature: Result<String, Fail>,
    code: Result<(), Fail>,
    free: Option<u64>,
    /// The canceled look from which on the caller has canceled.
    cancel_at: Option<u32>,
    looks: Cell<u32>,
    log: RefCell<Vec<String>>,
    /// Called with a tool's name and its file before it answers.
    hook: Hook<'a>,
}

impl Fake<'_> {
    fn new() -> Self {
        Fake {
            signature: Ok(SIGNED.into()),
            code: Ok(()),
            free: None,
            cancel_at: None,
            looks: Cell::new(0),
            log: RefCell::default(),
            hook: Box::new(|_, _| {}),
        }
    }

    fn asked(&self, tool: &str, path: &Path) {
        self.log.borrow_mut().push(tool.to_owned());
        (self.hook)(tool, path);
    }
}

impl Host for Fake<'_> {
    fn check_signature(&self, xip: &Path) -> Result<String, Fail> {
        self.asked("pkgutil", xip);
        self.signature.clone()
    }
    fn verify_app(&self, app: &Path) -> Result<(), Fail> {
        self.asked("codesign", app);
        self.code.clone()
    }
    fn stock_expand(&self, xip: &Path, into: &Path) -> Result<(), Fail> {
        self.asked("xip", xip);
        assert_eq!(fs::read_dir(into).unwrap().count(), 0, "the stock reader starts in an empty folder");
        let app = into.join("Xcode.app/Contents");
        fs::create_dir_all(&app).unwrap();
        fs::write(app.join("version.plist"), plist("27.2", "27C5048a")).unwrap();
        Ok(())
    }
    fn free(&self, _: &Path) -> Option<u64> {
        self.free
    }
    fn flush(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn canceled(&self) -> bool {
        self.looks.set(self.looks.get() + 1);
        self.cancel_at.is_some_and(|at| self.looks.get() >= at)
    }
    fn step(&self, phase: &str, done: u64, total: u64, _: &str) {
        assert!(done <= total, "{phase}: {done} of {total}");
    }
}

/// A destination with another Xcode in it, and a source outside it.
struct Place {
    apps: PathBuf,
    xip: PathBuf,
    _dir: Scratch,
}

impl Place {
    fn new(xip: &[u8]) -> Place {
        let dir = Scratch::new("simee-xcode-install");
        let (apps, file) = (dir.join("Applications"), dir.join("Xcode_27.2.xip"));
        fs::create_dir_all(apps.join("Xcode-26.4.0.app")).unwrap();
        fs::write(apps.join("Xcode-26.4.0.app/mine"), "untouched").unwrap();
        fs::write(&file, xip).unwrap();
        Place { apps, xip: file, _dir: dir }
    }

    fn request(&self) -> Request {
        Request { version: V, source: Source::Local(self.xip.clone()), sha256: None, dir: self.apps.clone(), backend: Requested::Auto }
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(&self.apps).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        names.sort();
        names
    }

    /// Nothing but what was there before.
    fn untouched(&self) {
        assert_eq!(self.names(), ["Xcode-26.4.0.app"]);
        assert_eq!(fs::read_to_string(self.apps.join("Xcode-26.4.0.app/mine")).unwrap(), "untouched");
    }
}

/// The app's read-only folder would keep the scratch directory.
impl Drop for Place {
    fn drop(&mut self) {
        let _ = remove_tree(&self.apps);
    }
}

fn refusal(out: Result<Outcome, Fail>) -> String {
    match out {
        Err(Fail::Refused(why)) => why,
        other => panic!("not refused: {other:?}"),
    }
}

fn done(out: Result<Outcome, Fail>) -> Done {
    match out {
        Ok(Outcome::Installed(d)) => *d,
        other => panic!("not installed: {other:?}"),
    }
}

#[test]
fn a_local_xip_becomes_an_app_and_staging_goes() {
    let p = Place::new(&xcode_xip());
    let host = Fake::new();
    let sha = crate::runtime_fetch::hash_bytes(&xcode_xip());
    let got = done(install(&host, &Request { sha256: Some(sha.clone()), ..p.request() }, &[], &[]));
    assert_eq!(got.app, p.apps.join("Xcode-27.2.0.app"));
    assert_eq!((got.build.as_str(), got.sha256, got.backend, got.fallback), ("27C5048a", sha, Via::Native, None));
    assert_eq!((got.xip.as_path(), got.xip_bytes, got.leftover), (p.xip.as_path(), xcode_xip().len() as u64, None));
    assert_eq!(*host.log.borrow(), ["pkgutil", "codesign"]);
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
    assert_eq!(fs::metadata(got.app.join("Contents/big")).unwrap().len(), 80_000);
    assert_eq!(fs::metadata(got.app.join("Contents/sealed")).unwrap().mode() & 0o777, 0o555);
    assert_eq!(fs::read(&p.xip).unwrap(), xcode_xip(), "the source stays");
}

#[test]
fn another_digest_is_refused_before_anything_else_reads_the_file() {
    let p = Place::new(&xcode_xip());
    let host = Fake::new();
    let why = refusal(install(&host, &Request { sha256: Some("0".repeat(64)), ..p.request() }, &[], &[]));
    assert!(why.contains(&"0".repeat(64)) && why.contains(&crate::runtime_fetch::hash_bytes(&xcode_xip())), "{why}");
    assert!(host.log.borrow().is_empty());
    p.untouched();
}

#[test]
fn a_failed_check_ends_the_install_and_asks_no_other_reader() {
    // The signature.
    let p = Place::new(&xcode_xip());
    for signature in [Ok(SIGNED.replace("signed Apple Software", "no signature")), Err(Fail::from("exit 1"))] {
        let host = Fake { signature, ..Fake::new() };
        refusal(install(&host, &p.request(), &[], &[]));
        assert_eq!(*host.log.borrow(), ["pkgutil"]);
        p.untouched();
    }
    // The archive's own checksums.
    let mut changed = xcode_xip();
    let last = changed.len() - 1;
    changed[last] ^= 1;
    let p = Place::new(&changed);
    let host = Fake::new();
    let why = refusal(install(&host, &p.request(), &[], &[]));
    assert!(why.contains("checksum"), "{why}");
    assert_eq!(*host.log.borrow(), ["pkgutil"]);
    p.untouched();
    // The app's code signature.
    let p = Place::new(&xcode_xip());
    let host = Fake { code: Err("not Apple's".into()), ..Fake::new() };
    refusal(install(&host, &p.request(), &[], &[]));
    p.untouched();
}

#[test]
fn only_an_unknown_format_goes_on_to_the_stock_reader() {
    let mut newc = b"070701".to_vec();
    newc.resize(300, b'0');
    let p = Place::new(&fake_xip::xip(&newc, 100));
    let host = Fake::new();
    let native = Request { backend: Requested::Native, ..p.request() };
    assert!(refusal(install(&host, &native, &[], &[])).contains("backend: stock"));
    assert_eq!(*host.log.borrow(), ["pkgutil"]);
    p.untouched();
    let got = done(install(&host, &p.request(), &[], &[]));
    assert_eq!(got.backend, Via::Stock);
    assert!(got.fallback.unwrap().contains("odc"));
    assert_eq!(*host.log.borrow(), ["pkgutil", "pkgutil", "xip", "codesign"]);
}

#[test]
fn the_stock_reader_gets_the_same_checks() {
    let p = Place::new(&xcode_xip());
    let host = Fake::new();
    let got = done(install(&host, &Request { backend: Requested::Stock, ..p.request() }, &[], &[]));
    assert_eq!((got.backend, got.fallback), (Via::Stock, None));
    assert_eq!(*host.log.borrow(), ["pkgutil", "xip", "codesign"]);
}

#[test]
fn a_source_that_changes_meanwhile_changes_nothing() {
    let p = Place::new(&xcode_xip());
    let source = p.xip.clone();
    let host = Fake {
        hook: Box::new(move |tool, file| {
            if tool == "pkgutil" {
                assert_ne!(file, source, "only simee's copy is checked");
                assert_eq!(fs::metadata(file).unwrap().mode() & 0o777, 0o600);
                fs::write(&source, "something else").unwrap();
            }
        }),
        ..Fake::new()
    };
    let got = done(install(&host, &p.request(), &[], &[]));
    assert_eq!(got.sha256, crate::runtime_fetch::hash_bytes(&xcode_xip()));
}

#[test]
fn a_cancel_at_any_point_leaves_what_was_there() {
    let p = Place::new(&xcode_xip());
    let mut canceled = 0;
    for at in 1..500 {
        let host = Fake { cancel_at: Some(at), ..Fake::new() };
        match install(&host, &p.request(), &[], &[]) {
            Err(Fail::Canceled) => canceled += 1,
            Ok(Outcome::Installed(_)) => break,
            other => panic!("look {at}: {other:?}"),
        }
        p.untouched();
    }
    assert!(canceled >= 6, "copy, hash, signature, checksums, expanding and the last look: {canceled}");
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
}

#[test]
fn what_a_killed_install_left_goes_and_a_running_one_is_not_disturbed() {
    let p = Place::new(&xcode_xip());
    let root = p.apps.join(format!(".simee-xcode-install-{}", rustix::process::geteuid().as_raw()));
    let sealed = root.join("work/expanded/Xcode.app/sealed");
    fs::create_dir_all(&sealed).unwrap();
    fs::write(sealed.join("file"), "x").unwrap();
    fs::set_permissions(&sealed, fs::Permissions::from_mode(0o555)).unwrap();
    fs::write(root.join("lock"), "").unwrap();
    let host = Fake {
        hook: Box::new(|tool, _| {
            if tool == "pkgutil" {
                assert_eq!(fs::metadata(&root).unwrap().mode() & 0o777, 0o700);
                assert!(!sealed.exists());
                // A second install into the folder while this one runs.
                let why = refusal(install(&Fake::new(), &p.request(), &[], &[]));
                assert!(why.contains("is running"), "{why}");
                assert!(root.join("work/Xcode.xip").exists());
            }
        }),
        ..Fake::new()
    };
    done(install(&host, &p.request(), &[], &[]));
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
}

#[test]
fn a_staging_folder_that_is_a_link_is_refused_and_not_followed() {
    let p = Place::new(&xcode_xip());
    let other = p.apps.with_file_name("other");
    fs::create_dir_all(other.join("work")).unwrap();
    fs::write(other.join("work/keep"), "x").unwrap();
    let root = p.apps.join(format!(".simee-xcode-install-{}", rustix::process::geteuid().as_raw()));
    std::os::unix::fs::symlink(&other, &root).unwrap();
    assert!(refusal(install(&Fake::new(), &p.request(), &[], &[])).contains("move it away"));
    assert!(other.join("work/keep").exists());
}

#[test]
fn an_app_in_the_way_is_never_replaced() {
    let p = Place::new(&xcode_xip());
    let target = p.apps.join("Xcode-27.2.0.app");
    // There before: refused before the source is read.
    fs::create_dir(&target).unwrap();
    let host = Fake::new();
    assert!(refusal(install(&host, &p.request(), &[], &[])).contains("replaces nothing"));
    assert!(host.log.borrow().is_empty() && target.exists());
    fs::remove_dir(&target).unwrap();
    // An empty folder made during the last check: a plain rename would replace it.
    let host = Fake {
        hook: Box::new(|tool, _| {
            if tool == "codesign" {
                fs::create_dir(&target).unwrap();
            }
        }),
        ..Fake::new()
    };
    assert!(refusal(install(&host, &p.request(), &[], &[])).contains("appeared meanwhile"));
    assert_eq!(fs::read_dir(&target).unwrap().count(), 0);
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
}

#[test]
fn an_installed_release_is_the_answer_and_nothing_is_read() {
    let p = Place::new(b"");
    let have = |app: &str| [Installed { dir: format!("{app}/Contents/Developer"), version: Some(V) }];
    let host = Fake::new();
    let got = install(&host, &p.request(), &have("/Applications/Xcode.app"), &[]);
    assert_eq!(got, Ok(Outcome::Already { app: "/Applications/Xcode.app".into() }));
    // One in a folder the probe doesn't look in.
    let app = p.apps.join("Xcode-27.2.0.app");
    fs::create_dir_all(app.join("Contents")).unwrap();
    fs::write(app.join("Contents/version.plist"), plist("27.2", "27C5048a")).unwrap();
    assert_eq!(install(&host, &p.request(), &[], &[]), Ok(Outcome::Already { app: app.clone() }));
    fs::remove_dir_all(&app).unwrap();
    // A beta of the release isn't the release: the source is read, and this one is empty.
    refusal(install(&host, &p.request(), &have("/Applications/Xcode-beta.app"), &[]));
    p.untouched();
}

#[test]
fn another_release_or_a_beta_is_refused() {
    let host = Fake::new();
    let p = Place::new(&fake_xip::xip(&payload("Xcode.app", "26.4"), 9_001));
    assert!(refusal(install(&host, &p.request(), &[], &[])).contains("holds Xcode 26.4 (27C5048a), not 27.2"));
    p.untouched();
    let p = Place::new(&fake_xip::xip(&payload("Xcode-beta.app", "27.2"), 9_001));
    assert!(refusal(install(&host, &p.request(), &[], &[])).contains("beta"));
    p.untouched();
    // By its build, where the published releases are known; a final release may share a candidate's build.
    let p = Place::new(&xcode_xip());
    let release = |channel| Release { version: V, build: "27C5048a".into(), channel, date: None, requires: None, download: None };
    let candidate = release(Channel::ReleaseCandidate(1));
    let why = refusal(install(&host, &p.request(), &[], std::slice::from_ref(&candidate)));
    assert!(why.contains("27.2 Release Candidate"), "{why}");
    p.untouched();
    assert!(done(install(&host, &p.request(), &[], &[candidate, release(Channel::Release)])).listed);
}

#[test]
fn too_little_space_is_said_before_anything_is_expanded() {
    let p = Place::new(&xcode_xip());
    let host = Fake { free: Some(MARGIN), ..Fake::new() };
    let why = refusal(install(&host, &p.request(), &[], &[]));
    assert!(why.contains("not enough space"), "{why}");
    p.untouched();
    // `xip` doesn't say what it needs: taken from the size of the .xip.
    let stock = Request { backend: Requested::Stock, ..p.request() };
    let need = MARGIN + 3 * xcode_xip().len() as u64;
    let host = Fake { free: Some(need - 1), ..Fake::new() };
    let why = refusal(install(&host, &stock, &[], &[]));
    assert!(why.contains("3 times its .xip") && !host.log.borrow().contains(&"xip".to_owned()), "{why}");
    p.untouched();
    let host = Fake { free: Some(MARGIN + (1 << 20)), ..Fake::new() };
    done(install(&host, &p.request(), &[], &[]));
}

#[test]
fn a_folder_gives_its_xip_and_what_is_no_file_is_refused() {
    let p = Place::new(&xcode_xip());
    let folder = p.xip.parent().unwrap().to_owned();
    let from = |path: &Path| Request { source: Source::Local(path.into()), ..p.request() };
    assert!(
        refusal(install(&Fake::new(), &Request { version: Version::new(27, 1, 0), ..from(&folder) }, &[], &[])).contains("Xcode_27.2.xip")
    );
    refusal(install(&Fake::new(), &from(&folder.join("none.xip")), &[], &[]));
    refusal(install(&Fake::new(), &from(Path::new("/dev/null")), &[], &[]));
    p.untouched();
    assert_eq!(done(install(&Fake::new(), &from(&folder), &[], &[])).xip, p.xip);
}

#[test]
fn a_missing_destination_is_made_one_level_deep_and_goes_again_on_a_failure() {
    let p = Place::new(b"no archive");
    let dir = p.apps.join("mine");
    let into = |dir: PathBuf| Request { dir, ..p.request() };
    refusal(install(&Fake::new(), &into(dir.clone()), &[], &[]));
    assert!(!dir.exists());
    assert!(refusal(install(&Fake::new(), &into(dir.join("deeper")), &[], &[])).contains("doesn't exist"));
    fs::write(&p.xip, xcode_xip()).unwrap();
    assert_eq!(done(install(&Fake::new(), &into(dir.clone()), &[], &[])).app, dir.join("Xcode-27.2.0.app"));
}

#[cfg(target_os = "macos")]
fn chflags(flag: &str, path: &Path) {
    assert!(std::process::Command::new("/usr/bin/chflags").arg(flag).arg(path).status().unwrap().success());
}

#[cfg(target_os = "macos")]
#[test]
fn a_xip_locked_in_finder_installs_and_its_copy_goes() {
    let p = Place::new(&xcode_xip());
    chflags("uchg", &p.xip);
    refusal(install(&Fake { code: Err("no".into()), ..Fake::new() }, &p.request(), &[], &[]));
    p.untouched();
    let got = install(&Fake::new(), &p.request(), &[], &[]);
    let still = locked(&fs::metadata(&p.xip).unwrap());
    chflags("nouchg", &p.xip);
    let got = done(got);
    assert_eq!((got.leftover, got.listed), (None, false));
    assert!(still, "the source keeps its lock");
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
}

#[cfg(target_os = "macos")]
#[test]
fn a_leftover_that_cannot_be_removed_is_named_and_blocks_no_install() {
    let p = Place::new(&xcode_xip());
    let root = p.apps.join(format!(".simee-xcode-install-{}", rustix::process::geteuid().as_raw()));
    fs::create_dir_all(root.join("work")).unwrap();
    fs::write(root.join("work/Xcode.xip"), "x").unwrap();
    chflags("uchg", &root.join("work/Xcode.xip"));
    // One that fails says so beside its own reason, and the next one goes on all the same.
    let failed = install(&Fake { code: Err("no".into()), ..Fake::new() }, &p.request(), &[], &[]);
    let got = install(&Fake::new(), &p.request(), &[], &[]);
    chflags("nouchg", &root.join("stuck-0/Xcode.xip"));
    assert_eq!(failed, Err(Fail::Leftover(Box::new("no".into()), root.clone())));
    assert_eq!(done(got).leftover, Some(root.clone()));
    assert!(!root.join("work").exists() && !root.join("stuck-1").exists());
    // Once it can be, the next install removes it.
    remove_tree(&p.apps.join("Xcode-27.2.0.app")).unwrap();
    assert_eq!(done(install(&Fake::new(), &p.request(), &[], &[])).leftover, None);
    assert_eq!(p.names(), ["Xcode-26.4.0.app", "Xcode-27.2.0.app"]);
}

#[test]
fn a_source_that_grows_while_it_is_copied_is_refused() {
    let p = Place::new(&vec![7u8; 5 << 20]);
    let to = p.apps.join("copy");
    let grown = Cell::new(false);
    // The first look for a cancel comes after the size is read and before the first block.
    struct Growing<'a>(Fake<'a>, &'a Cell<bool>, PathBuf);
    impl Host for Growing<'_> {
        fn check_signature(&self, xip: &Path) -> Result<String, Fail> {
            self.0.check_signature(xip)
        }
        fn verify_app(&self, app: &Path) -> Result<(), Fail> {
            self.0.verify_app(app)
        }
        fn stock_expand(&self, xip: &Path, into: &Path) -> Result<(), Fail> {
            self.0.stock_expand(xip, into)
        }
        fn free(&self, _: &Path) -> Option<u64> {
            None
        }
        fn flush(&self, _: &Path) -> Result<(), String> {
            Ok(())
        }
        fn canceled(&self) -> bool {
            if !self.1.replace(true) {
                OpenOptions::new().append(true).open(&self.2).unwrap().write_all(b"more").unwrap();
            }
            false
        }
        fn step(&self, _: &str, _: u64, _: u64, _: &str) {}
    }
    let host = Growing(Fake::new(), &grown, p.xip.clone());
    let mut source = File::open(&p.xip).unwrap();
    let e = copy_blocks(&host, &mut source, 5 << 20, &p.xip, &to).unwrap_err();
    assert!(matches!(&e, Fail::Refused(why) if why.contains("changed while")), "{e:?}");
    assert!(fs::metadata(&to).unwrap().len() <= 5 << 20);
}
