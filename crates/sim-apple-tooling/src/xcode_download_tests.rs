#![allow(clippy::unwrap_used)]

use std::cell::{Cell, RefCell};

use sim_core::scratch::Scratch;

use super::*;
use crate::fake_xip;
use crate::xcode_releases::{Channel, parse};

const V: Version = Version::new(27, 2, 0);
const LIMIT: Duration = Duration::from_secs(60);
/// Nothing speaks against the download.
const OK: fn() -> Result<(), String> = || Ok(());

fn release(version: Version, channel: Channel, address: &str) -> Release {
    Release { version, build: "27B52".into(), channel, date: None, requires: Some("26.6".into()), download: Some(address.into()) }
}

fn at(path: &str) -> String {
    format!("https://download.developer.apple.com{path}")
}

fn download() -> Download {
    find(&[release(V, Channel::Release, &at("/Developer_Tools/Xcode_27.2/Xcode_27.2.xip"))], V, true).unwrap()
}

#[test]
fn the_lists_release_becomes_a_page_on_apples_site() {
    let list = parse(include_str!("../testdata/xcodereleases.json")).unwrap();
    let d = find(&list, V, true).unwrap();
    assert_eq!(d.url(), "https://developer.apple.com/services-account/download?path=/Developer_Tools/Xcode_27.2/Xcode_27.2.xip");
    assert_eq!((d.file(), d.requires.as_deref()), ("Xcode_27.2.xip", Some("26.6")));
    // 27.3 is a candidate and betas only.
    assert!(find(&list, Version::new(27, 3, 0), true).unwrap_err().contains("no final Xcode 27.3"));
    assert_eq!(newest(&list), Some(V));
}

#[test]
fn an_address_that_is_not_apples_xcode_is_never_opened() {
    for bad in [
        "https://example.com/Developer_Tools/Xcode_27.2/Xcode_27.2.xip".to_owned(),
        "http://download.developer.apple.com/Developer_Tools/Xcode_27.2/Xcode_27.2.xip".into(),
        "https://download.developer.apple.com.example.com/Developer_Tools/Xcode_27.2/Xcode_27.2.xip".into(),
        "https://download.developer.apple.com@example.com/Developer_Tools/Xcode_27.2/Xcode_27.2.xip".into(),
        "file:///Developer_Tools/Xcode_27.2/Xcode_27.2.xip".into(),
        at("/Other/Xcode_27.2/Xcode_27.2.xip"),
        at("/Developer_Tools/../Xcode_27.2.xip"),
        at("/Developer_Tools//Xcode_27.2.xip"),
        at("/Developer_Tools/Xcode_27.2/Xcode_27.2.xip?next=https://example.com"),
        at("/Developer_Tools/Xcode_27.2/Xcode_27.2.xip#x"),
        at("/Developer_Tools/Xcode_27.2/%2e%2e/Xcode_27.2.xip"),
        at("/Developer_Tools/Xcode_27.2&path=x/Xcode_27.2.xip"),
        at("/Developer_Tools/Xcode_27.2\n/Xcode_27.2.xip"),
        at("/Developer_Tools/Xcode_27.2/Xcode_27.2.dmg"),
        at("/Developer_Tools/Xcode_27.2/Xcode_27.2_beta.xip"),
        at("/Developer_Tools/Xcode_26.4/Xcode_26.4.xip"),
        at(&format!("/Developer_Tools/{}/Xcode_27.2.xip", "x".repeat(200))),
    ] {
        let e = find(&[release(V, Channel::Release, &bad)], V, true).unwrap_err();
        assert!(e.contains("nothing is opened") && e.contains(PAGE) && e.contains("--xip"), "{bad}: {e}");
    }
}

#[test]
fn each_kind_of_mac_gets_its_own_file() {
    let list: Vec<Release> = ["Apple_silicon", "Universal", "Universal"]
        .iter()
        .map(|kind| release(V, Channel::Release, &at(&format!("/Developer_Tools/Xcode_27.2/Xcode_27.2_{kind}.xip"))))
        .collect();
    assert_eq!(find(&list, V, true).unwrap().file(), "Xcode_27.2_Apple_silicon.xip");
    assert_eq!(find(&list, V, false).unwrap().file(), "Xcode_27.2_Universal.xip");
    assert!(find(&list[..1], V, false).unwrap_err().contains("--xip"));
}

#[test]
fn names_with_spaces_and_numbered_copies_are_the_release_and_others_are_not() {
    for name in [
        "Xcode_27.2.xip",
        "Xcode 27.2.xip",
        "xcode_27.2.XIP",
        "Xcode_27.2 (1).xip",
        "Xcode_27.2(12).xip",
        "Xcode_27.2-2.xip",
        "Xcode 27.2 2.xip",
        "Xcode_27.2_Apple_silicon.xip",
        "Xcode 27.2 Apple silicon (3).xip",
        "Xcode_27.2_Universal-1.xip",
        "Xcode-27.2.0+27B52.xip",
    ] {
        assert!(named_for(name, V).is_some(), "{name}");
        for end in [".download", ".crdownload", ".part", ".opdownload"] {
            assert!(partial(&format!("{name}{end}"), V) && named_for(&format!("{name}{end}"), V).is_none(), "{name}{end}");
        }
    }
    assert!(partial("Xcode_27.2.Ab3dE6gH.xip.part", V));
    for name in [
        "Xcode_27.2.1.xip",
        "Xcode_27.3.xip",
        "Xcode_27.xip",
        "Xcode_27.2_beta_2.xip",
        "Xcode_27.2_Release_Candidate.xip",
        "Command_Line_Tools_for_Xcode_27.2.xip",
        "Xcode_27.2.dmg",
        "Xcode_27.2 (1.xip",
        "Unconfirmed 1234.crdownload",
    ] {
        assert!(named_for(name, V).is_none() && !partial(name, V), "{name}");
    }
}

type Pause<'a> = Box<dyn Fn(u32) + 'a>;

/// A desk whose clock moves only by its pauses; `pause` hears which one it is, from 1.
struct Fake<'a> {
    refuses: Option<&'static str>,
    opened: RefCell<Vec<String>>,
    time: Cell<Duration>,
    pauses: Cell<u32>,
    cancel_at: Option<u32>,
    said: RefCell<Vec<String>>,
    pause: Pause<'a>,
}

impl<'a> Fake<'a> {
    fn new(pause: impl Fn(u32) + 'a) -> Fake<'a> {
        Fake {
            refuses: None,
            opened: RefCell::default(),
            time: Cell::default(),
            pauses: Cell::new(0),
            cancel_at: None,
            said: RefCell::default(),
            pause: Box::new(pause),
        }
    }
}

impl Desk for Fake<'_> {
    fn no_browser(&self) -> Option<String> {
        self.refuses.map(str::to_owned)
    }
    fn open(&self, url: &str) -> Result<(), String> {
        self.opened.borrow_mut().push(url.to_owned());
        Ok(())
    }
    fn now(&self) -> Duration {
        self.time.get()
    }
    fn pause(&self, time: Duration) {
        self.time.set(self.time.get() + time);
        self.pauses.set(self.pauses.get() + 1);
        assert!(self.pauses.get() < 1000, "the wait has no end");
        (self.pause)(self.pauses.get());
    }
    fn canceled(&self) -> bool {
        self.cancel_at.is_some_and(|at| self.pauses.get() >= at)
    }
    fn step(&self, waited: u64, limit: u64, message: &str) {
        assert!(waited <= limit);
        self.said.borrow_mut().push(message.to_owned());
    }
}

fn xip() -> Vec<u8> {
    fake_xip::xip(&fake_xip::cpio(&[("Xcode.app", 0o040_755, 1, 2, b"")]), 64)
}

fn folder() -> Scratch {
    let dir = Scratch::new("simee-xcode-download");
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn it_opens_apples_page_once_and_takes_the_file_when_the_browser_is_done() {
    let dir = folder();
    let (part, file) = (dir.join("Xcode_27.2.xip.crdownload"), dir.join("Xcode_27.2.xip"));
    let desk = Fake::new(|n| match n {
        3 => fs::write(&part, &xip()[..100]).unwrap(),
        5 => fs::write(&part, xip()).unwrap(),
        7 => fs::rename(&part, &file).unwrap(),
        _ => {}
    });
    let found = wait(&desk, &download(), &dir, LIMIT, true, &OK).unwrap();
    assert_eq!(found, Found::File { path: file.clone(), others: vec![], opened: true });
    assert_eq!(*desk.opened.borrow(), [download().url()]);
    assert_eq!(desk.pauses.get(), 8, "two looks at the whole file");
    let said = desk.said.borrow().join("\n");
    assert!(said.contains("sign in to Apple in your browser") && said.contains("GB so far"), "{said}");
    assert!(file.exists());
}

#[test]
fn a_whole_file_that_was_there_counts_and_opens_nothing() {
    let dir = folder();
    fs::write(dir.join("Xcode 27.2.xip"), xip()).unwrap();
    // Neither holds this release whole, and neither is written to any more.
    fs::write(dir.join("Xcode_27.2-1.xip"), b"<html>sign in</html>").unwrap();
    fs::write(dir.join("Xcode_26.4.xip"), xip()).unwrap();
    let desk = Fake::new(|_| {});
    let found = wait(&desk, &download(), &dir, Duration::ZERO, true, &OK).unwrap();
    assert_eq!(found, Found::File { path: dir.join("Xcode 27.2.xip"), others: vec![], opened: false });
    assert!(desk.opened.borrow().is_empty());
}

#[test]
fn a_file_cut_short_or_still_growing_is_not_taken() {
    let dir = folder();
    let file = dir.join("Xcode_27.2.xip");
    let all = xip();
    // Cut in the last member: the table is there and counts more bytes than the file has.
    fs::write(&file, &all[..all.len() - 1]).unwrap();
    assert!(!whole(&file).unwrap());
    fs::write(&file, b"").unwrap();
    assert!(!whole(&file).unwrap());
    // Whole by its table at every look, and longer at each.
    fs::write(&file, &all).unwrap();
    assert!(whole(&file).unwrap());
    let grows = Fake::new(|n| fs::write(&file, [&all[..], &vec![0; n as usize]].concat()).unwrap());
    let found = wait(&grows, &download(), &dir, Duration::from_secs(10), true, &OK).unwrap();
    assert!(matches!(found, Found::NotYet { why: Why::Time { coming: true, .. }, opened: false, .. }), "{found:?}");
}

#[test]
fn a_running_download_is_waited_for_without_a_second_page() {
    let dir = folder();
    let inner = dir.join("Xcode_27.2.xip.download");
    fs::create_dir(&inner).unwrap();
    fs::write(inner.join("Xcode_27.2.xip"), [0; 9]).unwrap();
    let mut desk = Fake::new(|_| {});
    // Without a desktop too: the user started it.
    desk.refuses = Some("no desktop");
    let found = wait(&desk, &download(), &dir, Duration::from_secs(4), true, &OK).unwrap();
    assert_eq!(
        found,
        Found::NotYet { why: Why::Time { limit: Duration::from_secs(4), coming: true }, opened: false, unfinished: None, other: None }
    );
    // One the browser gave up on days ago hides nothing.
    let old = SystemTime::now() - Duration::from_secs(86_400);
    File::options().write(true).open(inner.join("Xcode_27.2.xip")).unwrap().set_modified(old).unwrap();
    fs::rename(inner.join("Xcode_27.2.xip"), dir.join("Xcode_27.2.xip.part")).unwrap();
    fs::remove_dir(&inner).unwrap();
    let desk = Fake::new(|_| {});
    let found = wait(&desk, &download(), &dir, Duration::from_secs(4), true, &OK).unwrap();
    assert!(matches!(found, Found::NotYet { why: Why::Time { coming: false, .. }, opened: true, .. }), "{found:?}");
}

#[test]
fn the_wait_ends_at_its_limit_and_the_next_call_goes_on() {
    let dir = folder();
    let missing = dir.join("Downloads");
    let desk = Fake::new(|_| {});
    let found = wait(&desk, &download(), &missing, LIMIT, true, &OK).unwrap();
    assert_eq!(found, Found::NotYet { why: Why::Time { limit: LIMIT, coming: false }, opened: true, unfinished: None, other: None });
    assert_eq!(desk.time.get(), LIMIT);
    fs::create_dir(&missing).unwrap();
    fs::write(missing.join("Xcode_27.2.xip"), xip()).unwrap();
    let again = Fake::new(|_| {});
    assert!(matches!(wait(&again, &download(), &missing, LIMIT, true, &OK).unwrap(), Found::File { opened: false, .. }));
}

#[test]
fn a_file_that_never_gets_whole_is_named() {
    let dir = folder();
    let file = dir.join("Xcode_27.2.xip");
    fs::write(&file, b"<html>").unwrap();
    let found = wait(&Fake::new(|_| {}), &download(), &dir, Duration::from_secs(4), true, &OK).unwrap();
    assert!(matches!(found, Found::NotYet { unfinished: Some(f), .. } if f == file));
}

#[test]
fn a_cancel_ends_the_wait_and_leaves_the_folder_alone() {
    let dir = folder();
    let part = dir.join("Xcode_27.2.xip.part");
    fs::write(&part, "half").unwrap();
    let mut desk = Fake::new(|_| {});
    desk.cancel_at = Some(2);
    assert_eq!(wait(&desk, &download(), &dir, LIMIT, true, &OK), Err(Fail::Canceled));
    assert_eq!((desk.pauses.get(), fs::read(&part).unwrap()), (2, b"half".to_vec()));
}

#[test]
fn without_a_browser_it_answers_at_once() {
    let dir = folder();
    let mut desk = Fake::new(|_| {});
    desk.refuses = Some("simee runs over SSH");
    let found = wait(&desk, &download(), &dir, LIMIT, true, &OK).unwrap();
    assert_eq!(found, Found::NotYet { why: Why::NoBrowser("simee runs over SSH".into()), opened: false, unfinished: None, other: None });
    assert!(desk.opened.borrow().is_empty() && desk.pauses.get() == 0);
}

#[cfg(unix)]
#[test]
fn an_unreadable_folder_is_said_before_anything_is_opened() {
    use std::os::unix::fs::PermissionsExt;
    let dir = folder();
    let closed = dir.join("Downloads");
    fs::create_dir(&closed).unwrap();
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o000)).unwrap();
    // Root reads it all the same.
    if fs::read_dir(&closed).is_err() {
        let desk = Fake::new(|_| {});
        let found = wait(&desk, &download(), &closed, LIMIT, true, &OK).unwrap();
        assert!(matches!(found, Found::NotYet { why: Why::Unreadable(_), opened: false, .. }), "{found:?}");
        assert!(desk.opened.borrow().is_empty());
    }
    fs::set_permissions(&closed, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn a_browser_is_opened_only_on_the_users_own_desktop() {
    let none = |_: &str| false;
    assert_eq!(no_desktop(&none, false, false, Some("Aqua\n")), None);
    let why = |ssh: bool, root, container, session| no_desktop(&|v| ssh && v == "SSH_CONNECTION", root, container, session).unwrap();
    assert!(why(true, false, false, Some("Aqua")).contains("SSH"));
    assert!(why(false, true, false, Some("Aqua")).contains("root"));
    assert!(why(false, false, true, Some("Aqua")).contains("container"));
    for session in [Some("Background"), None] {
        assert!(why(false, false, false, session).contains("without a desktop session"));
    }
}

#[test]
fn a_download_that_would_be_for_nothing_opens_no_page() {
    let d = download();
    let mac = |minor| Some(Version::new(26, minor, 0));
    assert_eq!(fits(&d, mac(6), Some(20_000_000_000), APP_BYTES, Some(20_000_000_000)), Ok(()));
    assert_eq!(fits(&d, None, None, APP_BYTES, None), Ok(()), "what isn't known refuses nothing");
    let old = fits(&d, mac(5), None, APP_BYTES, None).unwrap_err();
    assert!(old.contains("needs macOS 26.6") && old.contains("has 26.5"), "{old}");
    assert!(fits(&d, mac(6), Some(7_000_000_000), APP_BYTES, None).unwrap_err().contains("7.0 GB free"));
    // 9 GB is enough where files are compressed, and only there.
    assert_eq!(fits(&d, mac(6), Some(9_000_000_000), APP_BYTES, None), Ok(()));
    assert!(fits(&d, mac(6), Some(9_000_000_000), FULL_APP_BYTES, None).unwrap_err().contains("9.0 GB free"));
    let here = std::env::temp_dir().join("simee-not/there");
    assert_eq!(app_bytes(&here) == APP_BYTES, emu_sparse::compress::volume_has(&std::env::temp_dir()));
    assert!(fits(&d, mac(6), None, APP_BYTES, Some(1_000_000_000)).unwrap_err().contains("download folder"));
    let dir = folder();
    let desk = Fake::new(|_| {});
    let no = || Err("not enough space".to_owned());
    assert_eq!(wait(&desk, &d, &dir, LIMIT, true, &no), Err(Fail::Refused("not enough space".into())));
    assert!(desk.opened.borrow().is_empty());
    // A file that is there already needs no page, so nobody is asked.
    fs::write(dir.join("Xcode_27.2.xip"), xip()).unwrap();
    assert!(matches!(wait(&desk, &d, &dir, LIMIT, true, &no), Ok(Found::File { .. })));
}

#[test]
fn a_download_without_a_name_starts_no_second_one() {
    let dir = folder();
    let part = dir.join("Unconfirmed 1234.crdownload");
    fs::write(&part, "half").unwrap();
    let desk = Fake::new(|_| {});
    let found = wait(&desk, &download(), &dir, Duration::from_secs(4), true, &OK).unwrap();
    assert!(matches!(&found, Found::NotYet { other: Some(o), opened: false, .. } if *o == part), "{found:?}");
    assert!(desk.opened.borrow().is_empty() && desk.said.borrow()[0].contains("waiting to see"));
    // It was something else: now the page is opened.
    let desk = Fake::new(|n| {
        if n == 1 {
            fs::remove_file(&part).unwrap()
        }
    });
    let found = wait(&desk, &download(), &dir, Duration::from_secs(4), true, &OK).unwrap();
    assert!(matches!(found, Found::NotYet { other: None, opened: true, .. }), "{found:?}");
}

#[test]
fn an_app_the_browser_expanded_is_named_and_not_taken() {
    let dir = folder();
    let app = dir.join("Xcode.app");
    let write = |version: &str| {
        fs::create_dir_all(app.join("Contents")).unwrap();
        let plist = format!(
            "<plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{version}</string><key>ProductBuildVersion</key><string>27B52</string></dict></plist>"
        );
        fs::write(app.join("Contents/version.plist"), plist).unwrap();
    };
    let desk = Fake::new(|n| {
        if n == 2 {
            write("27.2")
        }
    });
    let expanded = |opened| Found::NotYet { why: Why::Expanded(app.clone()), opened, unfinished: None, other: None };
    assert_eq!(wait(&desk, &download(), &dir, LIMIT, true, &OK).unwrap(), expanded(true));
    // The next call says the same and starts no second download.
    let desk = Fake::new(|_| {});
    assert_eq!(wait(&desk, &download(), &dir, Duration::ZERO, true, &OK).unwrap(), expanded(false));
    assert!(desk.opened.borrow().is_empty() && app.exists());
    // Its `.xip` beside it is what counts; another release's app isn't it.
    let file = dir.join("Xcode_27.2.xip");
    fs::write(&file, xip()).unwrap();
    assert!(matches!(wait(&desk, &download(), &dir, LIMIT, true, &OK).unwrap(), Found::File { path, .. } if path == file));
    fs::remove_file(&file).unwrap();
    write("26.4");
    let desk = Fake::new(|_| {});
    assert!(matches!(wait(&desk, &download(), &dir, Duration::ZERO, true, &OK).unwrap(), Found::NotYet { opened: true, .. }));
}

#[test]
fn of_several_whole_files_one_is_taken_and_the_others_are_named() {
    let dir = folder();
    let (own, plain) = (dir.join("Xcode_27.2_Apple_silicon.xip"), dir.join("Xcode_27.2 (1).xip"));
    fs::write(&own, xip()).unwrap();
    fs::write(&plain, xip()).unwrap();
    let found = wait(&Fake::new(|_| {}), &download(), &dir, LIMIT, true, &OK).unwrap();
    assert_eq!(found, Found::File { path: own, others: vec![plain], opened: false });
}
