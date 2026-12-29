use super::*;
use crate::golden::tests::{avd, marker, sdk, settle};

const NOW: Option<&str> = Some("this-boot");

/// A device `two` made from `one`'s golden, its disks as they are before the drive has them: on a file system
/// with copy-on-write files `fill` gives them their names at once, so they are taken back here.
fn unsynced(tag: &str) -> (PathBuf, Env, Avd, Golden) {
    let (tmp, env) = sdk(&format!("clone-{tag}"), "2");
    avd(&env, "one");
    avd(&env, "two");
    let key = env.ensure_golden("one", |a| settle(a, "settled1"), &mut |_| {}).expect("golden").key;
    let golden = env.find_golden(&key).expect("golden");
    let two = env.load("two").expect("two");
    clone_again(&golden, &two);
    (tmp, env, two, golden)
}

fn clone_again(golden: &Golden, avd: &Avd) {
    let disks = state_dir(&avd.dir);
    std::fs::create_dir_all(&disks).expect("simee");
    fill_in(golden, &disks, NOW).expect("clone");
    for f in CLONED_DISKS.map(|f| disks.join(f)).iter().filter(|f| f.exists()) {
        std::fs::rename(f, made_at(f)).expect("as on ext4");
    }
    std::fs::write(disks.join(MARK), "this-boot\n").expect("mark");
}

fn names(disks: &Path) -> Vec<String> {
    let mut v: Vec<String> =
        std::fs::read_dir(disks).expect("simee").map(|e| e.expect("entry").file_name().to_string_lossy().into_owned()).collect();
    v.retain(|n| n != "instance.lock");
    v.sort();
    v
}

#[test]
fn a_clone_is_whole_while_the_host_runs_on_and_torn_after_a_restart() {
    let (tmp, _, two, _) = unsynced("found");
    let disks = state_dir(&two.dir);
    assert_eq!(found_in(&disks, NOW), Found::Whole);
    assert_eq!(found_in(&disks, Some("the-next-boot")), Found::Torn);
    assert_eq!(found_in(&disks, None), Found::Torn, "a host that can't say isn't believed");
    // Killed before the user data, the last one, was cloned.
    std::fs::remove_file(made_at(&disks.join(USER_DATA))).expect("remove");
    assert_eq!(found_in(&disks, NOW), Found::Torn);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn finishing_gives_the_disks_their_names_and_ends_the_marks_say() {
    let (tmp, env, two, _) = unsynced("finish");
    let disks = state_dir(&two.dir);
    assert_eq!(env.settle_clone_in(&two, NOW).expect("settle"), Settled::Whole);
    finish(&disks).expect("finish");
    assert_eq!(names(&disks), ["cache.img", "encryptionkey.img", "userdata.img"]);
    assert_eq!(marker(&two.dir), "settled1");
    assert_eq!(found_in(&disks, Some("the-next-boot")), Found::Nothing);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_torn_clone_is_made_again_whole() {
    let (tmp, env, two, golden) = unsynced("again");
    let disks = state_dir(&two.dir);
    for f in CLONED_DISKS {
        std::fs::write(made_at(&disks.join(f)), b"").expect("what a power cut left");
    }
    let settled = env.settle_clone_in(&two, Some("the-next-boot")).expect("settle");
    assert_eq!(settled, Settled::Again(golden.key.name));
    if found_in(&disks, Some("the-next-boot")) == Found::Whole {
        finish(&disks).expect("finish");
    }
    assert_eq!(marker(&two.dir), "settled1");
    assert_eq!(std::fs::read(disks.join("encryptionkey.img")).expect("key"), b"key");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_torn_clone_without_its_golden_leaves_a_first_boot() {
    let (tmp, env, two, golden) = unsynced("gone");
    std::fs::remove_dir_all(&golden.dir).expect("someone cleans up");
    assert_eq!(env.settle_clone_in(&two, NOW).expect("settle"), Settled::Whole, "a whole one doesn't need it");
    assert_eq!(env.settle_clone_in(&two, Some("the-next-boot")).expect("settle"), Settled::NoGolden);
    assert!(names(&state_dir(&two.dir)).is_empty());
    assert_eq!(env.settle_clone_in(&two, Some("the-next-boot")).expect("settle"), Settled::Nothing, "once");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_torn_clone_takes_every_disk_from_the_golden_there_is_now() {
    let (tmp, env, two, golden) = unsynced("rebuilt");
    std::fs::remove_dir_all(&golden.dir).expect("remove");
    avd(&env, "three");
    let rebuilt = |a: &Avd| {
        settle(a, "settled2")?;
        std::fs::write(state_dir(&a.dir).join("encryptionkey.img"), b"new key").expect("key");
        Ok(())
    };
    env.ensure_golden("three", rebuilt, &mut |_| {}).expect("a new golden");
    assert!(matches!(env.settle_clone_in(&two, Some("the-next-boot")).expect("settle"), Settled::Again(_)));
    let disks = state_dir(&two.dir);
    if found_in(&disks, Some("the-next-boot")) == Found::Whole {
        finish(&disks).expect("finish");
    }
    assert_eq!(marker(&two.dir), "settled2");
    assert_eq!(std::fs::read(disks.join("encryptionkey.img")).expect("key"), b"new key", "never one golden's data with another's key");
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_golden_that_cant_be_read_whole_makes_no_device() {
    let (tmp, env, two, golden) = unsynced("half");
    let disks = state_dir(&two.dir);
    std::fs::remove_file(golden.dir.join("cache.img")).expect("being removed");
    assert!(fill_in(&golden, &disks, NOW).is_err());
    assert!(names(&disks).is_empty(), "{:?}", names(&disks));
    assert_eq!(env.settle_clone_in(&two, NOW).expect("settle"), Settled::Nothing);
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn user_data_in_use_is_never_replaced() {
    let (tmp, env, two, _) = unsynced("used");
    let disks = state_dir(&two.dir);
    finish(&disks).expect("finish");
    settle(&two, "used it!").expect("the guest wrote");
    // The mark a power cut brought back.
    std::fs::write(disks.join(MARK), "this-boot\n").expect("mark");
    assert_eq!(env.settle_clone_in(&two, Some("the-next-boot")).expect("settle"), Settled::Nothing);
    assert_eq!(marker(&two.dir), "used it!");
    assert!(!disks.join(MARK).exists());
    let _ = std::fs::remove_dir_all(tmp);
}

#[test]
fn a_copy_of_a_device_takes_a_clone_that_has_no_names_yet() {
    let (tmp, env, two, _) = unsynced("copy");
    // Of this boot of the host or, where it can't say, made again.
    if let Some(boot) = host_boot() {
        std::fs::write(state_dir(&two.dir).join(MARK), boot).expect("mark");
    }
    assert!(host_boot().is_none() || has_user_data(&state_dir(&two.dir)));
    env.finish_clone(&two).expect("finish");
    let copy = env.clone_avd("two", "copy").expect("copy");
    assert_eq!((marker(&two.dir), marker(&copy)), ("settled1".into(), "settled1".into()));
    let _ = std::fs::remove_dir_all(tmp);
}
