//! Tests of `volume.rs`. `every_mounted_file_system` runs on the ones `scripts/check-volumes.sh`
//! mounts.
#![allow(clippy::unwrap_used)]

use super::*;
use sim_core::scratch::Scratch;

fn names(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    v.sort();
    v
}

#[test]
fn a_probe_of_a_directory_to_come_leaves_nothing_behind() {
    let dir = Scratch::new("simee-volume");
    let v = measure(&dir.join("not/yet"));
    assert_eq!(v.path, dir.display().to_string());
    assert_eq!((v.problem, v.rename, v.fsync, v.locks), (None, Some(true), Some(true), Some(Locks::Work)));
    assert_eq!(names(&dir), Vec::<String>::new());
}

#[test]
fn the_largest_device_is_the_one_whose_files_take_the_most() {
    let dir = Scratch::new("simee-volume-largest");
    assert_eq!(largest_device(&dir), None);
    for (at, len) in [("small.avd/a", 1 << 20), ("big.avd/simee/b", 3 << 20), ("not-a-device/c", 5 << 20)] {
        let at = dir.join(at);
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(&at, uneven(len)).unwrap();
    }
    // A hole takes nothing, where the file system keeps one. On Windows `allocated_bytes` is the length, hole and
    // all, so a hole that counts must leave the small device the smaller one.
    let len = if cfg!(unix) { 2 << 20 } else { 1 << 20 };
    let hole = dir.join("small.avd/hole");
    File::create(&hole).unwrap().set_len(len).unwrap();
    let read = std::fs::read(&hole).unwrap();
    assert!(read.len() as u64 == len && read.iter().all(|b| *b == 0), "a hole reads as zeros");
    let d = largest_device(&dir).unwrap();
    assert_eq!(d.name, "big");
    assert!(d.bytes >= 3 << 20, "{d:?}");
}

#[test]
fn a_held_lock_is_told_from_one_that_does_not_work() {
    let dir = Scratch::new("simee-volume-lock");
    let at = dir.join("lock");
    let first = File::create(&at).unwrap();
    take_lock(&first, &at).unwrap();
    let second = File::options().read(true).write(true).open(&at).unwrap();
    assert!(matches!(take_lock(&second, &at), Err(LockError::Held)));
}

#[test]
fn the_deepest_mount_names_the_file_system() {
    let table = "21 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
                 30 21 8:2 / /mnt/my\\040disk rw - xfs /dev/sdb1 rw\n\
                 31 21 8:3 / /mnt rw - btrfs /dev/sdc1 rw\n\
                 32 30 0:9 / /mnt/my\\040disk rw master:2 - nfs4 host:/x rw\n";
    let kind = |p: &str| kind_in(table, Path::new(p));
    assert_eq!(kind("/home/x").as_deref(), Some("ext4"));
    assert_eq!(kind("/mnt/other").as_deref(), Some("btrfs"));
    assert_eq!(kind("/mnt/my disk/avd").as_deref(), Some("nfs4"), "the last one mounted there");
    assert_eq!(kind("/mntx").as_deref(), Some("ext4"));
    assert_eq!(kind_in("", Path::new("/")), None);
}

/// `SIMEE_TEST_VOLUMES` is `name=directory` pairs, one per line. On each: the probe answers as the
/// file system is known to, and an AVD's disk is cloned, read back, written and moved.
#[test]
#[ignore = "needs mounted file systems: scripts/check-volumes.sh"]
fn every_mounted_file_system() {
    let given = std::env::var("SIMEE_TEST_VOLUMES").expect("SIMEE_TEST_VOLUMES");
    let mut wrong = Vec::new();
    for (name, dir) in given.lines().filter_map(|l| l.split_once('=')) {
        let dir = Path::new(dir);
        let before = names(dir);
        let v = measure(dir);
        println!("{name}: {v:?}");
        // clones, holes, sockets, private files, case kept apart
        let known = match name {
            "apfs" => [true, true, true, true, false],
            "apfs-case" => [true, true, true, true, true],
            "btrfs" | "xfs" => [true, true, true, true, true],
            "xfs-plain" | "ext4" | "tmpfs" | "nfs" => [false, true, true, true, true],
            // As the file systems under it, which are the host's.
            "overlay" => [v.clones == Some(true), true, true, true, true],
            "exfat" => [false, false, false, false, false],
            other => panic!("nothing is known of {other}"),
        };
        let got = [v.clones, v.holes, v.sockets, v.modes, v.case_sensitive];
        if got != known.map(Some) || v.locks != Some(Locks::Work) || v.rename != Some(true) || v.problem.is_some() {
            wrong.push(format!("{name}: clones, holes, sockets, modes, case: {got:?}, known {known:?}; {v:?}"));
        }
        // A device's screen is served wherever its disks are.
        let avd = dir.join("s.avd");
        let served = std::fs::create_dir_all(crate::state_dir(&avd)).and_then(|()| crate::display_link::prepare(&avd)).and_then(|()| {
            let at = crate::display_link::endpoint(&avd);
            let bound = crate::display_link::Listener::bind(&at);
            let _ = std::fs::remove_file(&at);
            bound.map(|_| at.starts_with(dir))
        });
        std::fs::remove_dir_all(&avd).unwrap();
        if !matches!(served, Ok(own) if Some(own) == v.sockets) {
            wrong.push(format!("{name}: the screen's socket: {served:?} (true: in the AVD)"));
        }
        if v.write_bytes_per_s.is_some() != (v.clones == Some(false)) {
            wrong.push(format!("{name}: a copy's speed is for where there are no clones: {v:?}"));
        }
        if names(dir) != before {
            wrong.push(format!("{name}: the probe left {:?}", names(dir)));
        }
        if let Err(e) = clone_write_and_move(dir) {
            wrong.push(format!("{name}: {e}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A golden's disk cloned on `dir`'s file system, the clone written and both read back; then the
/// AVD that holds it moved within it.
fn clone_write_and_move(dir: &Path) -> Result<(), String> {
    use sim_core::hostfs::FileExt as _;
    let text = |e: &dyn std::fmt::Display| e.to_string();
    let home = dir.join("t/avd");
    let disks = home.join("dev.avd/simee");
    // What a failed try left.
    let _ = std::fs::remove_dir_all(dir.join("t"));
    std::fs::create_dir_all(&disks).map_err(|e| text(&e))?;
    std::fs::write(home.join("dev.avd/config.ini"), "AvdId=dev\n").map_err(|e| text(&e))?;
    let (golden, disk) = (dir.join("t/golden.img"), disks.join("userdata.img"));
    let made = File::create(&golden).and_then(|f| f.set_len(20 << 20).and_then(|()| f.write_all_at(b"golden", 9 << 20)));
    made.map_err(|e| text(&e))?;
    clone::clone_file(&golden, &disk).map_err(|e| text(&e))?;
    let written = File::options().write(true).open(&disk).and_then(|f| f.write_all_at(b"device", 9 << 20).and_then(|()| f.sync_all()));
    written.map_err(|e| text(&e))?;
    let env = crate::Env { sdk_root: None, avd_home: home };
    let moved = env.relocate("dev", &dir.join("t/to"), None, &|_| None).map_err(|e| text(&e))?;
    let read = |p: &Path| {
        let mut b = [0; 6];
        File::open(p).and_then(|f| f.read_exact_at(&mut b, 9 << 20)).map(|()| b).map_err(|e| text(&e))
    };
    let both = (read(&golden)?, read(&moved.dir.join("simee/userdata.img"))?);
    std::fs::remove_dir_all(dir.join("t")).map_err(|e| text(&e))?;
    if both == (*b"golden", *b"device") { Ok(()) } else { Err(format!("read back {both:?}")) }
}
