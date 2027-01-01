use std::cell::RefCell;

use super::*;
use sim_core::scratch::Scratch;

const OLD: &str = "/private/tmp/set a/1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
const NEW: &str = "/Volumes/Big/simulators/1020C43E-2BEA-4A56-A238-49C26ACA1F4A";

fn repath() -> Repath {
    Repath::new(OLD, NEW).expect("two paths")
}

#[test]
fn every_spelling_of_the_old_place_is_replaced() {
    let r = repath();
    let old = "a 1020C43E-2BEA-4A56-A238-49C26ACA1F4A";
    for (text, want) in [
        (format!("{OLD}/data/x"), format!("{NEW}/data/x")),
        (format!("/tmp/set {old}/data"), format!("{NEW}/data")),
        (OLD.replace(' ', "%20"), NEW.to_owned()),
        (OLD.replace('/', "\\/"), NEW.replace('/', "\\/")),
        (format!("[{OLD}, {OLD}]"), format!("[{NEW}, {NEW}]")),
    ] {
        let text = text.replace("/set a 1020", "/set a/1020");
        assert_eq!(r.text(&text).as_deref(), Some(want.as_str()), "{text}");
    }
    assert_eq!(r.text("/private/tmp/set a/another/data"), None);
    // A new place whose path holds an old spelling is written once, not into itself.
    let inside = Repath::new("/tmp/U", "/x/tmp/U").expect("paths");
    assert_eq!(inside.text("/tmp/U/data").as_deref(), Some("/x/tmp/U/data"));
    assert!(Repath::new("relative", NEW).is_err() && Repath::new(OLD, OLD).is_err());
}

#[test]
fn files_links_and_property_lists_follow_the_device() {
    let s = Scratch::new("sim-move-repath");
    let write = |rel: &str, bytes: &[u8]| {
        let path = s.join(rel);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        std::fs::write(&path, bytes).expect("write");
        path
    };
    let nested = binary::write(&Plist::String(format!("file://{OLD}/data/n"))).expect("nested");
    let list = Plist::Dict(vec![
        ("path".into(), Plist::String(format!("{OLD}/data/Library"))),
        (format!("{OLD}/key"), Plist::Array(vec![Plist::Int(3), Plist::Data(nested)])),
    ]);
    let records = write("Library/Records.plist", &binary::write(&list).expect("plist"));
    let xml = write("var/run/bootstrap.plist", format!("<string>{OLD}/data</string>").as_bytes());
    let database = [b"SQLite format 3\0".as_slice(), OLD.as_bytes()].concat();
    let db = write("Library/tasks.sqlite", &database);
    let store = write("var/db/lsd/com.apple.LaunchServices-1-v2.csstore", OLD.as_bytes());
    let log = write("var/db/diagnostics/x.tracev3", OLD.as_bytes());
    let other = write("Library/other.txt", b"nothing of it");
    // Past the first piece that is read, and across its end.
    let mut big = vec![b'x'; CHUNK + 40];
    big.extend_from_slice(OLD.as_bytes());
    let big = write("big.txt", &big);
    // Windows makes no symbolic links here.
    if cfg!(unix) {
        sim_core::hostfs::symlink(Path::new(&format!("{OLD}/data/x")), &s.join("link")).expect("link");
        sim_core::hostfs::symlink(Path::new("Library/other.txt"), &s.join("relative")).expect("link");
    }

    let mut report = repath().apply(s.path(), &|rel| rel.ends_with(".csstore")).expect("apply");
    report.left.iter_mut().for_each(|l| *l = l.replace('\\', "/"));
    assert_eq!(report, Report { files: 3, links: usize::from(cfg!(unix)), dropped: 1, left: vec!["Library/tasks.sqlite".into()] });
    let now = binary::read(&std::fs::read(records).expect("read")).expect("plist");
    assert_eq!(now.get("path").and_then(Plist::as_str), Some(format!("{NEW}/data/Library").as_str()));
    let inner = now.get(&format!("{NEW}/key")).and_then(Plist::as_array).expect("the key too");
    let Plist::Data(inner) = &inner[1] else { panic!("{inner:?}") };
    assert_eq!(binary::read(inner), Ok(Plist::String(format!("file://{NEW}/data/n"))));
    assert_eq!(std::fs::read_to_string(xml).expect("xml"), format!("<string>{NEW}/data</string>"));
    assert!(std::fs::read_to_string(big).expect("big").ends_with(NEW));
    assert_eq!(std::fs::read(db).expect("db"), database, "a database is left as it is");
    assert_eq!(std::fs::read_to_string(log).expect("log"), OLD, "logs are history");
    assert!(!store.exists() && other.exists());
    if cfg!(unix) {
        assert_eq!(std::fs::read_link(s.join("link")).expect("link"), Path::new(&format!("{NEW}/data/x")));
        assert_eq!(std::fs::read_link(s.join("relative")).expect("link"), Path::new("Library/other.txt"));
    }
}

#[test]
fn a_copy_is_compared_entry_by_entry() {
    let s = Scratch::new("sim-move-same");
    let (a, b) = (s.join("a"), s.join("b"));
    for dir in [&a, &b] {
        std::fs::create_dir_all(dir.join("d")).expect("mkdir");
        std::fs::write(dir.join("d/f"), "same").expect("write");
    }
    let bytes = |x: &Path, y: &Path| match std::fs::read(x).ok() == std::fs::read(y).ok() {
        true => Ok(()),
        false => Err(format!("{} differs", y.display())),
    };
    let differs = || same_tree(&a, &b, &bytes).expect_err("they differ").replace('\\', "/");
    assert_eq!(same_tree(&a, &b, &bytes), Ok(()));
    assert_eq!(size(&a).expect("size").0, 1);
    // What the service is still deleting is no part of the device.
    std::fs::create_dir(a.join(format!("Deleting-{UDID}"))).expect("mkdir");
    assert_eq!(same_tree(&a, &b, &bytes), Ok(()));
    // exFAT's extended attributes are files of their own; one beside nothing is a file like any other.
    std::fs::write(b.join("d/._f"), "attributes").expect("write");
    assert_eq!(same_tree(&a, &b, &bytes), Ok(()));
    std::fs::write(b.join("d/._g"), "a file").expect("write");
    assert!(differs().contains("d/._g"), "a file more");
    std::fs::remove_file(b.join("d/._g")).expect("remove");
    std::fs::write(b.join("d/f"), "soup").expect("write");
    assert!(differs().contains("d/f"), "other bytes");
    std::fs::remove_file(b.join("d/f")).expect("remove");
    assert!(differs().contains("d/f"), "a file less");
}

const UDID: &str = "1020C43E-2BEA-4A56-A238-49C26ACA1F4A";

/// Two sets of devices: the original's last use, and the target's as (UDID, name, checked).
#[derive(Default)]
struct Fake {
    original: Option<String>,
    copies: Vec<(String, String, bool)>,
    made: usize,
    refuse_copy: bool,
    used_meanwhile: bool,
    /// A killed move's clone, which the service lists once the next one is made.
    late: bool,
}

impl Sims for Fake {
    fn original(&mut self) -> Result<Option<String>, String> {
        Ok(self.original.clone())
    }
    fn copies(&mut self, name: &str) -> Result<Vec<String>, String> {
        Ok(self.copies.iter().filter(|c| c.1 == name).map(|c| c.0.clone()).collect())
    }
    fn has_copy(&mut self, udid: &str) -> Result<bool, String> {
        Ok(self.copies.iter().any(|c| c.0 == udid))
    }
    fn clone_as(&mut self, name: &str) -> Result<String, String> {
        assert!(self.original.is_some(), "nothing to clone");
        if std::mem::take(&mut self.late) {
            self.copies.push(("late".into(), name.to_owned(), false));
        }
        self.made += 1;
        self.copies.push((format!("copy-{}", self.made), name.to_owned(), false));
        Ok(format!("copy-{}", self.made))
    }
    fn adopt(&mut self, copy: &str) -> Result<(), String> {
        if self.refuse_copy {
            return Err("it differs".into());
        }
        if self.used_meanwhile {
            self.original = Some("later".into());
        }
        self.copies.iter_mut().filter(|c| c.0 == copy).for_each(|c| c.2 = true);
        Ok(())
    }
    fn rename(&mut self, copy: &str, name: &str) -> Result<(), String> {
        self.copies.iter_mut().filter(|c| c.0 == copy).for_each(|c| c.1 = name.to_owned());
        Ok(())
    }
    fn delete_copy(&mut self, copy: &str) -> Result<(), String> {
        self.copies.retain(|c| c.0 != copy);
        Ok(())
    }
    fn delete_original(&mut self) -> Result<(), String> {
        assert!(self.copies.iter().any(|c| c.1 == "phone" && c.2), "a whole copy has the name before the original goes");
        self.original = None;
        Ok(())
    }
}

fn phone() -> Original {
    Original { udid: UDID.into(), name: "phone".into(), set: "/sets/a".into() }
}

fn fake() -> Fake {
    Fake { original: Some("monday".into()), ..Fake::default() }
}

/// The move as the API makes it: with the note an earlier one left.
fn again(to: &Path, sims: &mut Fake, step: &dyn Fn(&str) -> bool) -> Result<String, String> {
    let note = Note::find(to, "phone").expect("notes");
    run(&phone(), to, note, sims, step)
}

#[test]
fn a_move_killed_before_any_step_is_finished_by_the_next() {
    let names = RefCell::new(Vec::new());
    let s = Scratch::new("sim-move-steps");
    again(s.path(), &mut fake(), &|n| {
        names.borrow_mut().push(n.to_owned());
        true
    })
    .expect("a whole move");
    let names = names.into_inner();
    assert_eq!(names.len(), 8, "{names:?}");
    for stop in &names {
        let s = Scratch::new("sim-move-kill");
        let mut sims = fake();
        let e = again(s.path(), &mut sims, &|n| n != stop).expect_err("stopped");
        assert!(e.contains(stop.as_str()), "{e}");
        assert!(sims.original.is_some() || sims.copies.iter().any(|c| c.2), "{stop}: a whole device is left");
        let copy = again(s.path(), &mut sims, &|_| true).unwrap_or_else(|e| panic!("{stop}: {e}"));
        assert_eq!(sims.copies, [(copy, "phone".to_owned(), true)], "{stop}: one device, checked");
        assert_eq!(sims.original, None, "{stop}");
        assert_eq!(Note::find(s.path(), "phone"), Ok(None), "{stop}: no note is left");
    }
}

#[test]
fn a_copy_that_fails_its_check_leaves_only_the_original() {
    for (sims, why) in
        [(Fake { refuse_copy: true, late: true, ..fake() }, "it differs"), (Fake { used_meanwhile: true, ..fake() }, "was used while")]
    {
        let s = Scratch::new("sim-move-check");
        let mut sims = sims;
        assert!(again(s.path(), &mut sims, &|_| true).expect_err("refused").contains(why));
        assert!(sims.original.is_some() && sims.copies.is_empty());
        assert_eq!(Note::find(s.path(), "phone"), Ok(None));
    }
}

#[test]
fn an_original_used_after_its_copy_was_finished_is_not_deleted() {
    let s = Scratch::new("sim-move-used");
    let mut sims = fake();
    again(s.path(), &mut sims, &|n| n != "remove the original").expect_err("stopped");
    sims.original = Some("tuesday".into());
    let e = again(s.path(), &mut sims, &|_| true).expect_err("both hold something");
    assert!(e.contains("was used in /sets/a") && e.contains("copy-1"), "{e}");
    assert!(sims.original.is_some() && sims.copies.len() == 1);
    // The copy was thrown away: the move starts over.
    sims.copies.clear();
    assert_eq!(again(s.path(), &mut sims, &|_| true).as_deref(), Ok("copy-2"));
}

#[test]
fn a_clone_that_outlived_its_killed_move_is_removed() {
    let s = Scratch::new("sim-move-late");
    let mut sims = Fake { late: true, ..fake() };
    assert_eq!(again(s.path(), &mut sims, &|_| true).as_deref(), Ok("copy-1"));
    assert_eq!(sims.copies, [("copy-1".to_owned(), "phone".to_owned(), true)]);
}

#[test]
fn a_target_with_a_device_of_that_name_is_refused() {
    let s = Scratch::new("sim-move-taken");
    let mut sims = fake();
    sims.copies.push(("other".into(), "phone".into(), true));
    assert!(again(s.path(), &mut sims, &|_| true).expect_err("taken").contains("already"));
    assert!(sims.original.is_some() && sims.copies.len() == 1);
}

#[test]
fn a_file_that_is_no_note_stops_the_search() {
    let s = Scratch::new("sim-move-note");
    let note = Note { original: phone(), used: "monday".into(), copy: Some("copy-1".into()) };
    note.save(s.path()).expect("save");
    assert_eq!(Note::find(s.path(), &UDID.to_lowercase()), Ok(Some(note)));
    assert_eq!(Note::find(s.path(), "another"), Ok(None));
    std::fs::write(s.join(format!("{NOTE_PREFIX}x.txt")), "hello").expect("write");
    assert!(Note::find(s.path(), "phone").is_err());
}
