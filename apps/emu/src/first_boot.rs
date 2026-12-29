//! A device's first boot, which a power cut may undo but never leave half done (#3273).
//!
//! Until the guest reports boot completed, nothing on a new device's disks is worth a flush: the
//! boot can run again. So the disks a first boot makes have names of their own
//! (`.userdata.img.first-boot`), the guest's flushes cost nothing, and then [`NewDisks::keep`] has
//! guest flushes reach the drive from then on, puts everything written so far there, and gives the
//! disks their names, the user data first. A start that finds no `userdata.img` finds no device:
//! it removes what an interrupted first boot left and runs it again ([`clear`]). A disk is never
//! removed under its real name, so a device in use can't be taken for a half-made one.
//!
//! That is for a host that stopped. When only `emu` was killed, the host still holds all the guest
//! wrote, so the next start goes on with those disks. A file beside them ([`mark`]) says which start of
//! the host they were made in (`emu_hvf::host::host_boot`); a host that can't tell starts over.
//!
//! An orderly stop or a guest reset before boot completed keeps the disks too: the machine is gone
//! by then, so they are as whole as at any later stop.
//!
//! A golden's clone the drive doesn't have yet (`emu_avd::golden_clone`) starts under the same names, and is
//! kept at the same point ([`NewDisks::cloned`]): the machine opens its disks by those names, so none
//! changes before the guest runs. What the clone wrote goes to the drive while the guest boots.

use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

/// When the guest's flushes reach the drive (`-disk-cache`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DiskCache {
    /// `auto`: once the device's first boot is over.
    #[default]
    AfterFirstBoot,
    /// `fsync`: always.
    Always,
    /// `unsafe`: never. The disks sync when the machine stops.
    Never,
}

/// A guest that hasn't reported boot completed by then is used as it is (an image whose service
/// for that never runs): its disks are kept, so a later crash doesn't start it over.
const GIVE_UP: Duration = Duration::from_secs(20 * 60);

/// The name `disk` has until its device's first boot is over.
pub use emu_avd::golden_clone::made_at;

/// The file a boot opens for `disk`, when that isn't `disk` itself.
pub fn opened(disk: &Path) -> Option<PathBuf> {
    if there(disk) {
        return None;
    }
    Some(made_at(disk)).filter(|m| m.is_file())
}

/// Whether anything has `path`'s name, a dangling link included (which a rename would replace).
fn there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// The file that says which start of the host a first boot's disks were made in, beside the user data.
fn mark(data: &Path) -> PathBuf {
    let mut name = made_at(data).into_os_string();
    name.push("-host");
    PathBuf::from(name)
}

/// Says that this boot has made all its disks, `data` the user data among them.
pub fn made(data: &Path, host_boot: Option<&str>) -> std::io::Result<()> {
    host_boot.map_or(Ok(()), |boot| std::fs::write(mark(data), boot))
}

/// Whether an interrupted first boot left disks the guest can go on with: all of them were made, and
/// the host hasn't stopped since.
pub fn goes_on(data: &Path, host_boot: Option<&str>) -> bool {
    opened(data).is_some() && host_boot.is_some_and(|boot| std::fs::read(mark(data)).is_ok_and(|m| m == boot.as_bytes()))
}

/// Settles what an earlier first boot left of `disks`, the user data first, before a boot that
/// holds their locks. With the user data in place that boot was over: the others get their names,
/// if a power cut came between. Without it the boot was interrupted: what it made is removed, and
/// this answers true, unless this boot [`goes_on`] with it.
pub fn clear(disks: &[&Path], host_boot: Option<&str>) -> std::io::Result<bool> {
    let Some((data, rest)) = disks.split_first() else { return Ok(false) };
    if goes_on(data, host_boot) {
        return Ok(false);
    }
    // First, so that it never speaks for the disks of a later boot.
    let mark = mark(data);
    if there(&mark) {
        std::fs::remove_file(&mark)?;
    }
    let over = there(data);
    let mut interrupted = false;
    for disk in std::iter::once(data).chain(rest) {
        let made = made_at(disk);
        if !there(&made) {
            continue;
        }
        if over && !there(disk) {
            std::fs::rename(&made, disk)?;
        } else {
            std::fs::remove_file(&made)?;
            interrupted |= !over;
        }
    }
    Ok(interrupted)
}

/// The disks a first boot is making, and whether the guest's flushes reach the drive.
#[derive(Debug)]
pub struct NewDisks {
    cache: DiskCache,
    /// The disks still under their first name ([`made_at`]), the user data first.
    pending: Mutex<Vec<PathBuf>>,
    /// What every disk's flush asks (`emu_vmm::MachineConfig::disk_fsync`).
    flushes: Arc<AtomicBool>,
    booted: (Mutex<bool>, Condvar),
    /// What says the disks are a golden's clone ([`NewDisks::cloned`]): removed once they have their names.
    mark: Option<PathBuf>,
}

impl NewDisks {
    /// `pending`: the disks this boot makes, by their real names, the user data first; none on a later boot.
    pub fn new(cache: DiskCache, pending: Vec<PathBuf>) -> Arc<NewDisks> {
        NewDisks::made(cache, pending, None)
    }

    /// `pending`: a golden's clone, which `mark` says it is.
    pub fn cloned(cache: DiskCache, pending: Vec<PathBuf>, mark: PathBuf) -> Arc<NewDisks> {
        NewDisks::made(cache, pending, Some(mark))
    }

    fn made(cache: DiskCache, pending: Vec<PathBuf>, mark: Option<PathBuf>) -> Arc<NewDisks> {
        let on = match cache {
            DiskCache::Always => true,
            DiskCache::Never => false,
            DiskCache::AfterFirstBoot => pending.is_empty(),
        };
        Arc::new(NewDisks {
            cache,
            pending: Mutex::new(pending),
            flushes: Arc::new(AtomicBool::new(on)),
            booted: (Mutex::new(false), Condvar::new()),
            mark,
        })
    }

    pub fn flushes(&self) -> Arc<AtomicBool> {
        self.flushes.clone()
    }

    /// Whether the first boot's disks still have their first names.
    pub fn pending(&self) -> bool {
        !self.pending.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    /// Keeps the disks once the guest has booted ([`NewDisks::boot_completed`]), on a thread of its
    /// own: writing them out takes a moment, and the guest runs on.
    pub fn watch(self: &Arc<Self>) {
        if !self.pending() {
            return;
        }
        let me = self.clone();
        let watching = std::thread::Builder::new().name("first-boot".into()).spawn(move || {
            if me.mark.is_some() {
                me.write_out();
            }
            let (booted, bell) = &me.booted;
            let guard = booted.lock().unwrap_or_else(PoisonError::into_inner);
            drop(bell.wait_timeout_while(guard, GIVE_UP, |booted| !*booted));
            me.keep();
        });
        if let Err(e) = watching {
            eprintln!("emu: warning: no thread to keep the new device's disks ({e}); they are kept when it stops");
        }
    }

    /// Has the drive take what the disks hold so far, so that [`NewDisks::keep`] has little left to
    /// write. It says what fails.
    fn write_out(&self) {
        let disks = self.pending.lock().unwrap_or_else(PoisonError::into_inner).clone();
        for disk in disks {
            let _ = File::options().write(true).open(made_at(&disk)).and_then(|f| f.sync_all());
        }
    }

    pub fn boot_completed(&self) {
        *self.booted.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.booted.1.notify_all();
    }

    /// The first boot is over: [`NewDisks::try_keep`], saying so when it fails. A later call tries again.
    pub fn keep(&self) {
        if let Err(e) = self.try_keep() {
            eprintln!("emu: warning: the new device's disks aren't kept yet, so a crash now would start it over: {e}");
        }
    }

    /// In this order, so that a power cut at any point leaves no device or a whole one: flushes
    /// reach the drive, what was written before is there, the user data gets its name, the rest do.
    fn try_keep(&self) -> std::io::Result<()> {
        let mut pending = self.pending.lock().unwrap_or_else(PoisonError::into_inner);
        if pending.is_empty() {
            return Ok(());
        }
        let sync = |disk: &PathBuf| File::options().write(true).open(made_at(disk))?.sync_all();
        // What is there already, while the guest's flushes still cost nothing: one of them would wait for all of it.
        pending.iter().try_for_each(sync)?;
        if self.cache != DiskCache::Never {
            self.flushes.store(true, Ordering::Release);
        }
        // On macOS this empties the drive's own cache too (F_FULLFSYNC).
        pending.iter().try_for_each(sync)?;
        let mark = pending.first().map(|data| mark(data));
        while let Some(disk) = pending.first() {
            std::fs::rename(made_at(disk), disk)?;
            // Best effort, as a directory can't always be synced; without it the names come a little later.
            if let Some(dir) = disk.parent() {
                let _ = File::open(dir).and_then(|d| d.sync_all());
            }
            pending.remove(0);
        }
        // Without disks under their first names neither means anything, so they may stay.
        for mark in mark.iter().chain(&self.mark) {
            let _ = std::fs::remove_file(mark);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOST: Option<&str> = Some("this start");

    fn disks(tag: &str) -> (PathBuf, [PathBuf; 3]) {
        let dir = std::env::temp_dir().join(format!("emu-first-boot-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let at = ["userdata.img", "cache.img", "encryptionkey.img"].map(|f| dir.join(f));
        (dir, at)
    }

    fn make(disks: &[PathBuf]) {
        for d in disks {
            std::fs::write(made_at(d), b"first").expect("made");
        }
    }

    fn refs(d: &[PathBuf; 3]) -> Vec<&Path> {
        d.iter().map(PathBuf::as_path).collect()
    }

    #[test]
    fn a_first_boot_flushes_nothing_until_its_disks_are_kept() {
        let (dir, d) = disks("switch");
        make(&d);
        let new = NewDisks::new(DiskCache::AfterFirstBoot, d.to_vec());
        let flushes = new.flushes();
        assert!(!flushes.load(Ordering::Acquire) && new.pending());
        assert!(d.iter().all(|p| !p.exists() && opened(p) == Some(made_at(p))), "no device before the boot is over");
        new.keep();
        assert!(flushes.load(Ordering::Acquire) && !new.pending());
        assert!(d.iter().all(|p| p.is_file() && opened(p).is_none() && !made_at(p).exists()));
        new.keep();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_guests_boot_completed_keeps_the_disks_while_it_runs_on() {
        let (dir, d) = disks("watch");
        make(&d);
        let new = NewDisks::new(DiskCache::AfterFirstBoot, d.to_vec());
        new.watch();
        assert!(new.pending());
        new.boot_completed();
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        while new.pending() {
            assert!(std::time::Instant::now() < limit, "never kept");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(d[0].is_file());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn the_modes_say_when_flushes_reach_the_drive() {
        let (dir, d) = disks("modes");
        for (cache, new_device, after, later) in
            [(DiskCache::AfterFirstBoot, false, true, true), (DiskCache::Always, true, true, true), (DiskCache::Never, false, false, false)]
        {
            make(&d);
            let new = NewDisks::new(cache, d.to_vec());
            assert_eq!(new.flushes().load(Ordering::Acquire), new_device, "{cache:?}");
            new.keep();
            assert_eq!(new.flushes().load(Ordering::Acquire), after, "{cache:?}");
            assert_eq!(NewDisks::new(cache, Vec::new()).flushes().load(Ordering::Acquire), later, "{cache:?}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn an_interrupted_first_boot_is_removed_and_run_again() {
        let (dir, d) = disks("interrupted");
        assert!(!clear(&refs(&d), HOST).expect("nothing there"));
        make(&d);
        assert!(clear(&refs(&d), HOST).expect("clear"), "it says so");
        assert!(d.iter().all(|p| !p.exists() && !made_at(p).exists()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_first_boot_goes_on_when_only_emu_was_killed() {
        let (dir, d) = disks("killed");
        make(&d);
        made(&d[0], HOST).expect("mark");
        assert!(goes_on(&d[0], HOST) && !clear(&refs(&d), HOST).expect("clear"));
        assert!(d.iter().all(|p| !p.exists() && made_at(p).is_file()), "as they were");
        // It ends as any first boot does, and leaves nothing beside the disks.
        NewDisks::new(DiskCache::AfterFirstBoot, d.to_vec()).keep();
        assert!(!goes_on(&d[0], HOST));
        assert_eq!(std::fs::read_dir(&dir).expect("ls").count(), 3);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_first_boot_starts_over_when_the_host_stopped_or_cant_tell() {
        for (tag, now) in [("restarted", Some("another start")), ("unknown", None)] {
            let (dir, d) = disks(tag);
            make(&d);
            made(&d[0], HOST).expect("mark");
            assert!(!goes_on(&d[0], now) && clear(&refs(&d), now).expect("clear"), "{tag}");
            assert_eq!(std::fs::read_dir(&dir).expect("ls").count(), 0, "{tag}: the mark is gone too");
            // Killed again before all disks were made: nothing speaks for them.
            make(&d[..1]);
            made(&d[0], None).expect("no mark");
            assert!(!goes_on(&d[0], HOST) && !goes_on(&d[0], None), "{tag}");
            let _ = std::fs::remove_dir_all(dir);
        }
    }

    #[test]
    fn a_cut_between_the_renames_finishes_them() {
        let (dir, d) = disks("between");
        make(&d);
        std::fs::rename(made_at(&d[0]), &d[0]).expect("the user data has its name");
        made(&d[0], HOST).expect("mark");
        assert!(!clear(&refs(&d), HOST).expect("clear"), "that boot was over");
        assert!(d.iter().all(|p| std::fs::read(p).expect("kept") == b"first" && !made_at(p).exists()));
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Another emu's device, or a golden's clone, put in place after an interrupted first boot.
    #[test]
    fn a_device_in_use_is_never_touched() {
        let (dir, d) = disks("in-use");
        make(&d);
        for p in &d {
            std::fs::write(p, b"mine").expect("in use");
        }
        made(&d[0], HOST).expect("mark");
        assert!(!clear(&refs(&d), HOST).expect("clear"));
        assert!(d.iter().all(|p| std::fs::read(p).expect("kept") == b"mine" && !made_at(p).exists()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_goldens_clone_keeps_its_first_names_until_the_guest_has_booted() {
        let (dir, d) = disks("cloned");
        make(&d);
        let mark = dir.join(emu_avd::golden_clone::MARK);
        std::fs::write(&mark, b"this boot").expect("mark");
        let new = NewDisks::cloned(DiskCache::AfterFirstBoot, d.to_vec(), mark.clone());
        assert!(!new.flushes().load(Ordering::Acquire), "not before the drive has what the clone wrote");
        new.watch();
        // The machine may still be opening the disks: a start whose copy is on the drive already renamed them under it.
        std::thread::sleep(Duration::from_millis(200));
        assert!(new.pending() && mark.exists() && d.iter().all(|p| !p.exists() && made_at(p).is_file()));
        new.boot_completed();
        let limit = std::time::Instant::now() + Duration::from_secs(20);
        while new.pending() || mark.exists() {
            assert!(std::time::Instant::now() < limit, "never kept");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(new.flushes().load(Ordering::Acquire) && d.iter().all(|p| p.is_file()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn disks_that_cant_be_kept_yet_are_tried_again() {
        let (dir, d) = disks("again");
        make(&d[..2]);
        let new = NewDisks::new(DiskCache::AfterFirstBoot, d.to_vec());
        assert!(new.try_keep().is_err() && new.pending(), "the key is missing");
        assert!(!d[0].exists(), "nothing gets its name before all of it is on the drive");
        make(&d[2..]);
        new.keep();
        assert!(!new.pending() && d.iter().all(|p| p.is_file()));
        let _ = std::fs::remove_dir_all(dir);
    }
}
