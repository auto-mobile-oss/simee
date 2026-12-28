//! Tests of `relocate.rs`: a move stopped at every step and finished by the next call.
#![allow(clippy::unwrap_used)]

use std::cell::Cell;

use super::*;

const NOBODY: &dyn Fn(i32) -> Option<String> = &|_| None;

struct Tmp(PathBuf);

impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An AVD home with one stopped AVD `dev` that both emulators have used, and an empty new home.
fn fixture(test: &str) -> (Tmp, Env, PathBuf) {
    let root = std::env::temp_dir().join(format!("simee-relocate-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // macOS' temporary directory is behind a link.
    let root = root.canonicalize().unwrap();
    let home = root.join("old/avd");
    let dir = home.join("dev.avd");
    std::fs::create_dir_all(state_dir(&dir)).unwrap();
    std::fs::create_dir_all(dir.join("data/misc")).unwrap();
    let put = |rel: &str, text: &str| std::fs::write(dir.join(rel), text).unwrap();
    std::fs::write(
        home.join("dev.ini"),
        format!("avd.ini.encoding=UTF-8\npath={}\npath.rel=avd/dev.avd\ntarget=android-36\n", dir.display()),
    )
    .unwrap();
    put("config.ini", &format!("AvdId=dev\nsdcard.path = {}\nskin.path=/sdk/skins/pixel\n", dir.join("sdcard.img").display()));
    put("data/misc/state", "kept");
    // Windows flushes a file only through a handle that may write, which it refuses for this one.
    let state = dir.join("data/misc/state");
    let mut locked = std::fs::metadata(&state).unwrap().permissions();
    locked.set_readonly(true);
    std::fs::set_permissions(&state, locked).unwrap();
    put("multiinstance.lock", "");
    put("simee/instance.lock", "");
    put("simee/frames-1-2.ring", "old frames");
    let disk = File::create(state_dir(&dir).join("userdata.img")).unwrap();
    disk.set_len(40 << 20).unwrap();
    disk.write_all_at(b"user data", 30 << 20).unwrap();
    let env = Env { avd_home: home, sdk_root: None };
    let new = root.join("new/avd");
    (Tmp(root), env, new)
}

/// `dev` is whole in `home`, and it's the only thing there.
fn check_whole(env: &Env, home: &Path) {
    let dir = env.with_home(home).content_dir("dev").unwrap();
    assert_eq!(dir, home.join("dev.avd"));
    let config = read(&dir.join("config.ini")).unwrap();
    assert!(config.contains(&format!("sdcard.path = {}\n", dir.join("sdcard.img").display())), "{config}");
    assert!(config.contains("skin.path=/sdk/skins/pixel\n"), "{config}");
    assert_eq!(read(&dir.join("data/misc/state")).unwrap(), "kept");
    assert!(std::fs::metadata(dir.join("data/misc/state")).unwrap().permissions().readonly());
    let disk = File::open(state_dir(&dir).join("userdata.img")).unwrap();
    let mut b = [0; 9];
    disk.read_exact_at(&mut b, 30 << 20).unwrap();
    assert_eq!((&b, disk.metadata().unwrap().len()), (b"user data", 40 << 20));
}

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn a_move_takes_the_device_and_leaves_what_a_running_emulator_owned() {
    let (_tmp, env, new) = fixture("whole");
    let plan = env.plan_relocate("dev", &new).unwrap();
    assert_eq!((plan.files, plan.resumes, plan.blocker()), (3, false, None));
    assert!(!new.exists() && names(new.parent().unwrap().parent().unwrap()) == ["old"], "a plan writes nothing");
    let moved = env.relocate("dev", &new, None, NOBODY).unwrap();
    assert!(moved.copied.is_some());
    check_whole(&env, &new);
    assert_eq!(names(&new), ["dev.avd", "dev.ini"]);
    assert_eq!(names(&new.join("dev.avd")), ["config.ini", "data", "simee"]);
    assert_eq!(names(&new.join("dev.avd/simee")), ["userdata.img"]);
    let pointer = read(&new.join("dev.ini")).unwrap();
    assert!(pointer.contains("target=android-36\n") && pointer.contains("path.rel=avd/dev.avd\n"), "{pointer}");
    assert_eq!(names(&env.avd_home), Vec::<String>::new());
}

/// Stops at the first step, then the second, and so on. After each, one whole device is there
/// and another call finishes the move.
#[test]
fn a_move_stopped_at_any_step_is_finished_by_the_next() {
    let mut steps = Vec::new();
    for stop_at in 0.. {
        let (_tmp, env, new) = fixture(&format!("stop{stop_at}"));
        let (n, last) = (Cell::new(0), Cell::new(String::new()));
        let step = |name: &str| {
            last.set(name.to_owned());
            n.set(n.get() + 1);
            n.get() <= stop_at
        };
        let done = env.relocate_with("dev", &new, None, NOBODY, &step);
        if done.is_ok() {
            break;
        }
        let at = last.take();
        let whole = [&env.avd_home, &new].into_iter().filter(|h| env.with_home(h).content_dir("dev").is_ok_and(|d| d.is_dir())).count();
        assert!(whole >= 1, "stopped at `{at}`: no device left");
        let plan = env.plan_relocate("dev", &new).unwrap_or_else(|e| panic!("stopped at `{at}`: {e}"));
        assert_eq!(plan.token, token("dev", &env.avd_home.join("dev.avd"), &new.join("dev.avd")), "stopped at `{at}`");
        env.relocate("dev", &new, None, NOBODY).unwrap_or_else(|e| panic!("stopped at `{at}`: {e}"));
        check_whole(&env, &new);
        assert_eq!((names(&env.avd_home), names(&new)), (vec![], vec!["dev.avd".to_owned(), "dev.ini".into()]), "stopped at `{at}`");
        assert!(!Note::at(&new.join("dev.avd")).exists());
        steps.push(at);
    }
    steps.dedup();
    assert_eq!(
        steps,
        [
            "copy a file",
            "point the files at the new directory",
            "put the copy in place",
            "write the new pointer",
            "mark the old one as leaving",
            "set the old directory aside",
            "remove the old pointer",
            "remove the old directory",
            "remove the note",
        ]
    );
}

fn stop_before(env: &Env, new: &Path, at: &str) {
    env.relocate_with("dev", new, None, NOBODY, &|s| s != at).unwrap_err();
}

#[test]
fn a_device_used_after_an_interrupted_move_keeps_what_it_wrote() {
    let (_tmp, env, new) = fixture("used");
    stop_before(&env, &new, "mark the old one as leaving");
    std::fs::write(env.avd_home.join("dev.avd/data/misc/new"), "written since").unwrap();
    // Killed while it drops the old copy, too.
    stop_before(&env, &new, "copy a file");
    env.relocate("dev", &new, None, NOBODY).unwrap();
    check_whole(&env, &new);
    assert_eq!(read(&new.join("dev.avd/data/misc/new")).unwrap(), "written since");
}

#[test]
fn both_sides_used_or_a_new_device_of_that_name_is_refused() {
    let (_tmp, env, new) = fixture("both");
    stop_before(&env, &new, "mark the old one as leaving");
    for home in [&env.avd_home, &new] {
        std::fs::write(home.join("dev.avd/data/misc/new"), "written since").unwrap();
    }
    let e = env.relocate("dev", &new, None, NOBODY).unwrap_err().to_string();
    assert!(e.contains("used both in"), "{e}");
    assert!(env.avd_home.join("dev.avd/data/misc/new").exists() && new.join("dev.avd/data/misc/new").exists());

    let (_tmp, env, new) = fixture("again");
    stop_before(&env, &new, "set the old directory aside");
    std::fs::write(env.avd_home.join("dev.avd/data/misc/new"), "written since").unwrap();
    assert!(env.relocate("dev", &new, None, NOBODY).is_err(), "the copy is the device by now");
}

#[test]
fn what_cannot_move_is_refused_and_nothing_changes() {
    let (tmp, env, new) = fixture("refused");
    let fails = |home: &Path, want: &str| {
        let e = env.relocate("dev", home, None, NOBODY).unwrap_err().to_string();
        assert!(e.contains(want), "{want}: {e}");
        check_whole(&env, &env.avd_home);
    };
    fails(&env.avd_home, "already");
    fails(Path::new("relative"), "absolute");
    fails(&env.avd_home.join("dev.avd/data"), "inside dev itself");
    std::fs::create_dir_all(new.join("dev.avd")).unwrap();
    fails(&new, "has a device named dev already");
    std::fs::remove_dir(new.join("dev.avd")).unwrap();
    std::fs::write(new.join("dev.ini"), format!("path={}\n", tmp.0.display())).unwrap();
    fails(&new, "has a device named dev already");
    std::fs::remove_file(new.join("dev.ini")).unwrap();
    let lock = Unlocking(File::create(env.avd_home.join("dev.avd/simee/instance.lock")).unwrap());
    lock.try_lock().unwrap();
    fails(&new, "is running");
    drop(lock);
    let mut plan = env.plan_relocate("dev", &new).unwrap();
    plan.free = Some(1);
    assert!(plan.blocker().unwrap().contains("1 bytes free"));
}

/// The home knows the device by a link to another directory: the device moves and the link goes.
#[cfg(unix)]
#[test]
fn a_linked_device_moves_and_its_link_goes() {
    let (tmp, env, new) = fixture("linked");
    let (dir, real) = (env.avd_home.join("dev.avd"), tmp.0.join("disk/dev.avd"));
    std::fs::create_dir_all(tmp.0.join("disk")).unwrap();
    std::fs::rename(&dir, &real).unwrap();
    sim_core::hostfs::symlink(&real, &dir).unwrap();
    env.relocate("dev", &new, None, NOBODY).unwrap();
    check_whole(&env, &new);
    assert!(dir.symlink_metadata().is_err() && names(&tmp.0.join("disk")).is_empty());
}

#[test]
fn a_note_reads_back_as_written() {
    let files: Seen = [("simee/a b".into(), (3, -4)), ("config.ini".into(), (5, 1_700_000_000_123_456_789))].into();
    let note = Note { name: "dev".into(), from: "/a b".into(), known_as: "/c".into(), leaving: true, source: files.clone(), copy: files };
    assert_eq!(Note::parse(&note.text()), Some(note));
    assert_eq!(Note::parse("anything else\n"), None);
}

#[test]
fn ini_values_below_the_old_directory_follow_it() {
    let old = [Path::new("/a/dev.avd")];
    let text = "one=/a/dev.avd\r\ntwo = /a/dev.avd/x y\nthree=/a/dev.avd2\nfour\n";
    let new = Path::new("/b/dev.avd");
    let want = format!("one=/b/dev.avd\r\ntwo = {}\nthree=/a/dev.avd2\nfour\n", new.join("x y").display());
    assert_eq!(ini_moved(text, &old, new), want);
}
