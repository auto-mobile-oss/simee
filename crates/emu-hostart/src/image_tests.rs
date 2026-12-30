use std::cell::Cell;

use sim_core::scratch::Scratch;

use super::*;

/// A host's instruction set, which names a folder in each image.
const ISA: &str = "x86_64";

fn compile(dir: &Path) -> Result<()> {
    for name in FILES {
        let name = under(ISA, name);
        std::fs::write(dir.join(&name), format!("{name} compiled")).map_err(Error::io(dir))?;
    }
    Ok(())
}

fn never() -> bool {
    false
}

fn made(store: &Store, key: &str, session: &str) -> Image {
    match store.make(key, session, &never, &compile) {
        Ok(Made::Image(image)) => image,
        other => panic!("{other:?}"),
    }
}

fn names(store: &Store) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(&store.dir)
        .expect("ok")
        .map(|e| e.expect("ok").file_name().into_string().expect("ok"))
        .filter(|n| n != ".lock")
        .collect();
    names.sort();
    names
}

#[test]
fn an_image_is_made_once_and_found_again() {
    let dir = Scratch::new("emu-hostart-image");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    assert_eq!(store.find("k1"), None);
    let image = made(&store, "k1", "one");
    assert!(image.location.ends_with("boot.art") && image.location.with_file_name("x86_64/boot.oat").is_file(), "{image:?}");
    assert_eq!(store.find("k1"), Some(image.clone()));
    assert_eq!(store.find("k"), None, "part of a key");
    let again = store.make("k1", "one", &never, &|_| panic!("there is one")).expect("ok");
    assert_eq!(again, Made::Image(image.clone()));
    // A new session gets a new one, and what a process starts from now stays.
    let next = made(&store, "k1", "two");
    assert!(next.location != image.location && image.location.with_file_name("x86_64/boot.art").is_file());
    assert_eq!(store.find("k1"), Some(next));
    for n in 0..5 {
        made(&store, &format!("other{n}"), "two");
    }
    assert_eq!(names(&store).len(), KEPT);
    assert!(store.make("a-b", "", &never, &compile).is_err() && store.make("../x", "", &never, &compile).is_err());
}

#[test]
fn a_changed_image_is_not_used() {
    let dir = Scratch::new("emu-hostart-image-changed");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    type Change<'a> = (&'a str, &'a dyn Fn(&Path));
    let changes: [Change<'_>; 7] = [
        ("a byte", &|d| {
            let path = d.join("x86_64/boot.oat");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("ok");
            std::fs::write(&path, "x86_64/boot.oat compiler").expect("ok");
        }),
        ("cut short", &|d| {
            let path = d.join("x86_64/boot.art");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).expect("ok");
            std::fs::File::options().write(true).open(&path).expect("ok").set_len(3).expect("ok");
        }),
        ("a file gone", &|d| std::fs::remove_file(d.join("x86_64/boot.vdex")).expect("ok")),
        ("no manifest", &|d| std::fs::remove_file(d.join(MANIFEST)).expect("ok")),
        ("others may write a file", &|d| {
            std::fs::set_permissions(d.join("x86_64/boot.oat"), std::fs::Permissions::from_mode(0o666)).expect("ok");
        }),
        ("others may write its folder", &|d| std::fs::set_permissions(d, std::fs::Permissions::from_mode(0o777)).expect("ok")),
        ("a link", &|d| {
            let path = d.join("x86_64/boot.oat");
            std::fs::rename(&path, d.join("elsewhere")).expect("ok");
            std::os::unix::fs::symlink(d.join("elsewhere"), &path).expect("ok");
        }),
    ];
    for (n, (what, change)) in changes.iter().enumerate() {
        let key = format!("k{n}");
        let image = made(&store, &key, "s");
        change(image.location.parent().expect("ok"));
        assert_eq!(store.find(&key), None, "{what}");
        // Another is made in its place.
        assert_eq!(store.find(&key), None);
        made(&store, &key, "s");
        assert!(store.find(&key).is_some(), "{what}");
        let left = names(&store).iter().filter(|n| n.starts_with(&key)).count();
        assert_eq!(left, 1, "the changed one is gone: {what}");
    }
}

#[test]
fn the_folder_is_this_users_alone() {
    let dir = Scratch::new("emu-hostart-image-folder");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    assert_eq!(std::fs::metadata(&store.dir).expect("ok").mode() & 0o777, 0o700);
    std::fs::set_permissions(&store.dir, std::fs::Permissions::from_mode(0o770)).expect("ok");
    assert!(Store::at(dir.join("boot"), ISA).expect_err("refused").to_string().contains("alone"));
}

#[test]
fn what_failed_is_not_tried_again() {
    let dir = Scratch::new("emu-hostart-image-failed");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    // Half of it written, as when the disk fills up.
    let half = |d: &Path| {
        std::fs::write(d.join(under(ISA, FILES[0])), "half").expect("ok");
        Err(Error::Setup("no space left".into()))
    };
    assert!(store.make("k", "s", &never, &half).is_err());
    assert_eq!((store.find("k"), names(&store)), (None, vec![".failed-k".to_owned()]));
    let Made::Skipped(why) = store.make("k", "s", &never, &|_| panic!("again")).expect("ok") else { panic!("made") };
    assert!(why.contains("no space left"), "{why}");
    // A compiler that says it is done and isn't.
    assert!(store.make("missing", "s", &never, &|_| Ok(())).is_err());
    // No room is no failure: it is made once there is.
    let Made::Skipped(why) = store.make_with("full", "s", &|| FREE - 1, &never, &|_| panic!("no room")).expect("ok") else {
        panic!("made")
    };
    assert!(why.contains("255 MB"), "{why}");
    made(&store, "full", "s");
}

#[test]
fn giving_up_and_a_disk_that_fills_up_are_no_failure() {
    let dir = Scratch::new("emu-hostart-image-canceled");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    let ended = |_: &Path| Err(Error::Setup("the compiler ended".into()));
    // More often than one that was cut short is tried.
    for _ in 0..=TRIES {
        assert!(store.make("k", "s", &|| true, &ended).is_err());
        assert_eq!(names(&store), Vec::<String>::new());
    }
    let room = Cell::new(FREE);
    let fills = |d: &Path| {
        room.set(0);
        ended(d)
    };
    assert!(store.make_with("k", "s", &|| room.get(), &never, &fills).is_err());
    assert_eq!(names(&store), Vec::<String>::new());
    made(&store, "k", "s");
}

#[test]
fn a_process_that_was_killed_leaves_nothing_that_is_used() {
    let dir = Scratch::new("emu-hostart-image-killed");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    // What a killed one leaves: its folder, and that it tried.
    let killed = |tries: usize| {
        let part = store.dir.join(".making-k-0");
        std::fs::create_dir_all(part.join("x86_64")).expect("ok");
        compile(&part).expect("ok");
        std::fs::write(store.dir.join(".tried-k"), vec![b'.'; tries]).expect("ok");
    };
    killed(TRIES - 1);
    assert_eq!(store.find("k"), None);
    made(&store, "k", "s");
    assert!(names(&store).iter().all(|n| n.starts_with("k-")), "{:?}", names(&store));
    killed(TRIES);
    let Made::Skipped(why) = store.make("k", "next", &never, &|_| panic!("again")).expect("ok") else { panic!("made") };
    assert!(why.contains("cut short 3 times"), "{why}");
    assert!(store.find("k").is_some(), "the last one is still good");
}

#[test]
fn a_compiler_that_was_killed_is_tried_again_a_few_times() {
    let dir = Scratch::new("emu-hostart-image-compiler");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    let killed = |_: &Path| Err(Error::Killed("the compiler was killed".into()));
    for _ in 1..TRIES {
        assert!(store.make("k", "s", &never, &killed).is_err());
        assert_eq!(names(&store), [".tried-k"]);
    }
    made(&store, "k", "s");
    assert!(names(&store).iter().all(|n| n.starts_with("k-")), "{:?}", names(&store));
    for _ in 0..TRIES {
        assert!(store.make("k", "next", &never, &killed).is_err());
    }
    let Made::Skipped(why) = store.make("k", "next", &never, &killed).expect("ok") else { panic!("made") };
    assert!(why.contains("cut short 3 times"), "{why}");
}

#[test]
fn two_at_once_make_one() {
    let dir = Scratch::new("emu-hostart-image-twice");
    let store = Store::at(dir.join("boot"), ISA).expect("ok");
    let ran = Cell::new(0);
    let first = store.make("k", "s", &never, &|d| {
        ran.set(ran.get() + 1);
        // The other comes while this one compiles: it doesn't wait, and sees no part of it.
        assert_eq!(store.make("k", "s", &never, &|_| panic!("twice")).expect("ok"), Made::Busy);
        compile(&d.join(""))?;
        assert_eq!(store.find("k"), None);
        Ok(())
    });
    assert!(matches!(first, Ok(Made::Image(_))) && ran.get() == 1);
}

#[test]
fn a_session_lasts_until_the_host_starts_again() {
    let now = session().expect("a session");
    assert_eq!(session(), Some(now));
    assert_ne!(random().expect("a number"), random().expect("another"));
}
