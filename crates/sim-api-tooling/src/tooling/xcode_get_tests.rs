//! `xcode_get` over a fake screen, fake tools and scratch folders: no browser opens, nothing is downloaded.

#![allow(clippy::unwrap_used)]

use std::cell::{Cell, RefCell};

use serde_json::json;
use sim_apple_tooling::fake_xip;
use sim_apple_tooling::xcode_download::Desk;
use sim_apple_tooling::xcode_install::{Fail, Host};
use sim_apple_tooling::xcode_releases::{Channel, Release};
use sim_core::scratch::Scratch;
use sim_core::support::Version;

use super::unix::{Env, Stock, get};
use super::*;
use crate::tooling::setup::Exec;
use crate::tooling::xcode_install::options;

const PLIST: &str = "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>26.4</string><key>ProductBuildVersion</key><string>17E1</string></dict></plist>";
const SIGNED: &str = "   Status: signed Apple Software\n   Certificate Chain:\n    1. Software Update\n    2. Apple Software Update Certification Authority\n    3. Apple Root CA\n";
const URL: &str = "https://developer.apple.com/services-account/download?path=/Developer_Tools/Xcode_26.4/Xcode_26.4.xip";

fn xip() -> Vec<u8> {
    let files = [
        ("Xcode.app", 0o040_755, 1, 2, &b""[..]),
        ("Xcode.app/Contents", 0o040_755, 2, 2, b""),
        ("Xcode.app/Contents/version.plist", 0o100_644, 3, 1, PLIST.as_bytes()),
    ];
    fake_xip::xip(&fake_xip::cpio(&files), 64)
}

/// A user, their folders, their browser and their tools.
struct Bench {
    dir: Scratch,
    /// What `pkgutil` says.
    signature: &'static str,
    no_browser: Option<&'static str>,
    /// The browser saves the file when it is opened.
    saves: bool,
    opened: RefCell<Vec<String>>,
    time: Cell<Duration>,
    canceled: Cell<bool>,
    tools: Vec<&'static str>,
    root: bool,
    /// What a stock tool does, and what it was called with.
    tool: Exec,
    ran: RefCell<Vec<String>>,
    /// The newest release Apple has published.
    newest: Version,
}

impl Bench {
    fn new() -> Bench {
        let dir = Scratch::new("simee-xcode-get");
        std::fs::create_dir_all(dir.join("Applications")).unwrap();
        std::fs::create_dir(dir.join("Downloads")).unwrap();
        Bench {
            dir,
            signature: SIGNED,
            no_browser: None,
            saves: true,
            opened: RefCell::default(),
            time: Cell::default(),
            canceled: Cell::new(false),
            tools: Vec::new(),
            root: false,
            tool: Exec::Done,
            ran: RefCell::default(),
            newest: Version::new(26, 4, 0),
        }
    }

    fn file(&self) -> PathBuf {
        self.dir.join("Downloads/Xcode_26.4.xip")
    }

    fn call(&self, extra: Value) -> Result<Value, String> {
        let mut p = json!({"action": "install", "version": "26.4", "dir": self.dir.join("Applications"), "timeout_ms": null});
        p.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let i = options(&p).unwrap();
        let wait = i.fetch.as_ref().unwrap().wait;
        let list = || {
            let release = |version: Version| Release {
                version,
                build: "17E1".into(),
                channel: Channel::Release,
                date: None,
                requires: None,
                download: Some(format!("https://download.developer.apple.com/Developer_Tools/Xcode_{version}/Xcode_{version}.xip")),
            };
            Ok(vec![release(Version::new(26, 4, 0)), release(self.newest)])
        };
        let applications = self.dir.join("Applications");
        let e = Env {
            apple: self,
            first_run: &|_| (Some(false), Some(false)),
            desk: self,
            stock: self,
            releases: &list,
            state: &self.dir.join("state"),
            installed: Vec::new(),
            applications: &applications,
        };
        get(&e, &i, &Fetch { folder: self.dir.join("Downloads"), wait }, None)
    }

    fn apps(&self) -> Vec<String> {
        std::fs::read_dir(self.dir.join("Applications")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect()
    }
}

impl Host for Bench {
    fn check_signature(&self, _: &Path) -> Result<String, Fail> {
        Ok(self.signature.into())
    }
    fn verify_app(&self, _: &Path) -> Result<(), Fail> {
        Ok(())
    }
    fn stock_expand(&self, _: &Path, _: &Path) -> Result<(), Fail> {
        unreachable!("simee's own reader reads it")
    }
    fn free(&self, _: &Path) -> Option<u64> {
        None
    }
    fn flush(&self, _: &Path) -> Result<(), String> {
        Ok(())
    }
    fn canceled(&self) -> bool {
        self.canceled.get()
    }
    fn step(&self, _: &str, _: u64, _: u64, _: &str) {}
    fn arm64(&self) -> bool {
        true
    }
}

impl Desk for Bench {
    fn no_browser(&self) -> Option<String> {
        self.no_browser.map(str::to_owned)
    }
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.borrow_mut().push(url.to_owned());
        if self.saves {
            std::fs::write(self.file(), xip()).unwrap();
        }
        Ok(())
    }
    fn now(&self) -> Duration {
        self.time.get()
    }
    fn pause(&self, time: Duration) {
        self.time.set(self.time.get() + time);
    }
    fn canceled(&self) -> bool {
        self.canceled.get()
    }
    fn step(&self, _: u64, _: u64, _: &str) {}
}

impl Stock for Bench {
    fn find(&self, name: &str) -> Option<String> {
        self.tools.contains(&name).then(|| format!("/tools/{name}"))
    }
    fn run(&self, name: &str, argv: &[String]) -> Exec {
        self.ran.borrow_mut().push(argv.join(" "));
        if self.tool == Exec::Done {
            let app = if name == "mas" { "Xcode.app" } else { "Xcode-26.4.0.app" };
            let contents = self.dir.join("Applications").join(app).join("Contents");
            std::fs::create_dir_all(&contents).unwrap();
            std::fs::write(contents.join("version.plist"), PLIST).unwrap();
        }
        self.tool.clone()
    }
    fn root(&self) -> bool {
        self.root
    }
}

#[test]
fn the_browsers_file_is_installed_and_left_where_it_is() {
    let b = Bench::new();
    let r = b.call(json!({})).unwrap();
    assert_eq!(
        (&r["status"], &r["backend_used"], &r["url"], &r["opened_browser"]),
        (&json!("installed"), &json!("native"), &json!(URL), &json!(true))
    );
    assert_eq!(*b.opened.borrow(), [URL]);
    assert_eq!(b.apps(), ["Xcode-26.4.0.app"]);
    assert_eq!(std::fs::read(b.file()).unwrap(), xip());
    assert!(r["note"].as_str().is_some_and(|n| n.contains("you can delete") && n.contains("Xcode_26.4.xip")), "{r}");
    assert!(r["next"].as_str().is_some_and(|n| n.contains("prepare")), "what is left is still said: {r}");
    // Installed now: nothing opens, and Downloads isn't looked at.
    std::fs::remove_file(b.file()).unwrap();
    let r = b.call(json!({})).unwrap();
    assert_eq!((&r["status"], b.opened.borrow().len()), (&json!("already_installed"), 1));
}

#[test]
fn every_check_of_an_install_still_holds() {
    let mut b = Bench::new();
    b.signature = "   Status: no signature\n";
    let e = b.call(json!({})).unwrap_err();
    assert!(e.contains("isn't signed by Apple") && e.contains("Xcode_26.4.xip as it was"), "{e}");
    assert!(b.apps().is_empty() && b.file().exists());
    b.signature = SIGNED;
    let e = b.call(json!({"xip_sha256": "0".repeat(64)})).unwrap_err();
    assert!(e.contains("not the 000"), "{e}");
    assert!(b.apps().is_empty() && b.file().exists());
}

#[test]
fn no_file_yet_answers_with_the_address_and_the_next_call_goes_on() {
    let mut b = Bench::new();
    b.saves = false;
    let r = b.call(json!({"timeout_ms": 120_000})).unwrap();
    assert_eq!((&r["status"], &r["reason"], &r["url"]), (&json!("needs_download"), &json!("waiting"), &json!(URL)));
    assert_eq!((&r["file"], &r["folder"]), (&json!("Xcode_26.4.xip"), &json!(b.dir.join("Downloads"))));
    assert!(
        r["next"].as_str().is_some_and(|n| n.contains("after 2 minutes") && n.contains("repeat this call") && n.contains("--xip")),
        "{r}"
    );
    assert!(b.apps().is_empty());
    b.no_browser = Some("simee runs over SSH");
    let r = b.call(json!({})).unwrap();
    assert_eq!((&r["reason"], &r["opened_browser"]), (&json!("no_browser"), &json!(false)));
    assert!(r["next"].as_str().is_some_and(|n| n.starts_with("simee runs over SSH") && n.contains(URL)), "{r}");
    std::fs::write(b.dir.join("Downloads/Xcode 26.4 (1).xip"), xip()).unwrap();
    assert_eq!(b.call(json!({})).unwrap()["status"], "installed");
    assert_eq!(b.opened.borrow().len(), 1);
}

#[test]
fn an_unreadable_downloads_folder_names_xip() {
    use std::os::unix::fs::PermissionsExt;
    let b = Bench::new();
    let downloads = b.dir.join("Downloads");
    let mode = |m| std::fs::set_permissions(&downloads, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000);
    let readable = std::fs::read_dir(&downloads).is_ok();
    let r = if readable { json!({}) } else { b.call(json!({})).unwrap() };
    mode(0o700);
    // Root reads it all the same.
    if !readable {
        assert_eq!((&r["status"], &r["reason"]), (&json!("needs_download"), &json!("downloads_unreadable")));
        assert!(r["next"].as_str().is_some_and(|n| n.contains("--xip") && n.contains("Files & Folders") && n.contains(URL)), "{r}");
        assert!(b.opened.borrow().is_empty());
    }
}

#[test]
fn what_would_refuse_the_install_is_said_before_the_browser_opens() {
    let b = Bench::new();
    std::fs::create_dir(b.dir.join("Applications/Xcode-26.4.0.app")).unwrap();
    assert!(b.call(json!({})).unwrap_err().contains("replaces nothing"));
    assert!(b.call(json!({"dir": b.dir.join("no/such/folder")})).unwrap_err().contains("doesn't exist"));
    assert!(b.opened.borrow().is_empty());
}

#[test]
fn a_canceled_wait_installs_nothing() {
    let b = Bench::new();
    b.canceled.set(true);
    let e = b.call(json!({})).unwrap_err();
    assert!(e.starts_with("canceled") && e.contains("the same call finds it"), "{e}");
    assert!(b.apps().is_empty() && b.opened.borrow().is_empty());
}

#[test]
fn stock_is_xcodes_when_it_is_there_and_auto_never_is() {
    let mut b = Bench::new();
    b.tools = vec!["xcodes", "mas"];
    let r = b.call(json!({"backend": "stock"})).unwrap();
    assert_eq!(
        (&r["status"], &r["backend_used"], &r["installed_by"], &r["build"]),
        (&json!("installed"), &json!("stock"), &json!("xcodes"), &json!("17E1"))
    );
    assert!(r["needs_root"] == true && r.get("sha256").is_none(), "{r}");
    let dir = b.dir.join("Applications");
    assert_eq!(
        *b.ran.borrow(),
        [format!("/tools/xcodes install 26.4 --directory {} --experimental-unxip --no-superuser --no-color", dir.display())]
    );
    assert!(b.opened.borrow().is_empty());

    let mut b = Bench::new();
    b.tools = vec!["xcodes", "mas"];
    b.root = true;
    assert_eq!(b.call(json!({})).unwrap()["backend_used"], "native");
    assert!(b.ran.borrow().is_empty());

    let mut b = Bench::new();
    assert!(b.call(json!({"backend": "stock"})).unwrap_err().contains("neither is installed"));
    b.tools = vec!["xcodes"];
    assert!(b.call(json!({"backend": "stock", "xip_sha256": "0".repeat(64)})).unwrap_err().contains("xip_sha256"));
    b.tool = Exec::Failed { status: "exit status: 1".into(), tail: "Missing username or a password. Please try again.".into() };
    let r = b.call(json!({"backend": "stock"})).unwrap();
    assert_eq!((&r["status"], &r["command"]), (&json!("needs_sign_in"), &json!("xcodes signin")));
}

#[test]
fn mas_gets_the_newest_release_only_and_never_a_password() {
    let stock = json!({"backend": "stock"});
    let mut b = Bench::new();
    b.tools = vec!["mas"];
    let r = b.call(stock.clone()).unwrap();
    assert_eq!((&r["status"], &r["command"]), (&json!("needs_terminal"), &json!("mas install 497799835")));
    assert!(b.ran.borrow().is_empty(), "nothing that would ask for a password was started");
    b.root = true;
    b.newest = Version::new(27, 2, 0);
    assert!(b.call(stock.clone()).unwrap_err().contains("the newest: that is Xcode 27.2, not 26.4"));
    b.newest = Version::new(26, 4, 0);
    assert!(b.call(json!({"backend": "stock", "dir": b.dir.path()})).unwrap_err().contains("only"));
    assert!(b.ran.borrow().is_empty());
    let r = b.call(stock.clone()).unwrap();
    assert_eq!((&r["status"], &r["installed_by"]), (&json!("installed"), &json!("mas")));
    assert!(r["app"].as_str().is_some_and(|a| a.ends_with("Applications/Xcode.app")), "{r}");
    // Another Xcode in its place is left alone.
    let plist = b.dir.join("Applications/Xcode.app/Contents/version.plist");
    std::fs::write(&plist, PLIST.replace("26.4", "26.3")).unwrap();
    assert!(b.call(stock).unwrap_err().contains("replaces nothing"));
    assert_eq!(b.ran.borrow().len(), 1);
}
