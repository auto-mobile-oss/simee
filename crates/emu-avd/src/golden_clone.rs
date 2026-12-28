//! A golden's disks in an AVD, before the drive has them (#3273).
//!
//! Without copy-on-write files a clone is about a gigabyte written, and waiting for the drive takes
//! longer than all else that makes a device. So [`fill`] doesn't wait there. It leaves the
//! disks under names that say so ([`made_at`]), beside [`MARK`], which was on the drive before them and
//! names the host's boot. While that boot lasts the disks are what was written, whoever was killed:
//! the host's memory has what the drive hasn't. The device's next start syncs them while the guest boots
//! and gives them their names after that ([`finish`] does it for whoever else needs them). In another boot of
//! the host nothing says how much of them arrived, so they are cloned again ([`Env::settle_clone`]).
//!
//! A disk under its real name is on the drive, and is never replaced here.

use std::fs::File;
use std::path::{Path, PathBuf};

use crate::clone::{CloneKind, clone_file_unsynced};
use crate::golden::{Golden, worst};
use crate::relocate::sync_dir;
use crate::{Avd, CLONED_DISKS, Env, Error, Result, read, state_dir, write_synced};

/// In `<avd>/simee/`: the host's boot in which a golden was cloned there. It counts only while there is
/// no `userdata.img`.
pub const MARK: &str = "golden-clone";

const USER_DATA: &str = "userdata.img";

/// The name of `disk` until it is known to be on the drive, or its device's first boot is over
/// (emu's `first_boot`).
pub fn made_at(disk: &Path) -> PathBuf {
    let name = disk.file_name().unwrap_or_default().to_string_lossy();
    disk.with_file_name(format!(".{name}.first-boot"))
}

/// Which start of the host this is, on Linux. Elsewhere a clone waits for the drive, which is quick on a Mac's own.
fn host_boot() -> Option<String> {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    Some(id.trim().to_owned()).filter(|id| !id.is_empty())
}

/// What a start finds of a golden's clone that never got its names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Found {
    /// Nothing: the device has its user data, or never had a golden's.
    Nothing,
    /// The clone, whole, made in this boot of the host.
    Whole,
    /// A clone that was interrupted, or from an earlier boot of the host.
    Torn,
}

/// What `disks` (an AVD's `simee/`) holds of a clone.
pub fn found(disks: &Path) -> Found {
    found_in(disks, host_boot().as_deref())
}

fn found_in(disks: &Path, boot: Option<&str>) -> Found {
    if there(&disks.join(USER_DATA)) {
        return Found::Nothing;
    }
    match std::fs::read_to_string(disks.join(MARK)) {
        // The user data is cloned last.
        Ok(made) if boot == Some(made.trim()) && made_at(&disks.join(USER_DATA)).is_file() => Found::Whole,
        Ok(_) => Found::Torn,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Found::Nothing,
        Err(_) => Found::Torn,
    }
}

/// Whether the AVD whose `simee/` is `disks` has user data to boot from, its own or a golden's.
pub fn has_user_data(disks: &Path) -> bool {
    disks.join(USER_DATA).exists() || found(disks) == Found::Whole
}

/// Whether anything has `path`'s name, a dangling link included.
fn there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Removes what is left of a clone in `disks`; what has its real name stays.
pub fn discard(disks: &Path) -> Result<()> {
    let made = CLONED_DISKS.iter().map(|f| made_at(&disks.join(f)));
    // The mark last: until then the rest is known for what it is.
    for p in made.chain([disks.join(MARK)]) {
        match std::fs::remove_file(&p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Io(p, e)),
            _ => {}
        }
    }
    Ok(())
}

/// Clones `golden`'s disks into `disks`, an AVD's `simee/` without user data whose instance lock the caller
/// holds. A failure leaves nothing of them. They are on the drive when this returns if the files are
/// copy-on-write clones, or the host can't say later that it is still the same boot.
pub fn fill(golden: &Golden, disks: &Path) -> Result<CloneKind> {
    fill_in(golden, disks, host_boot().as_deref())
}

fn fill_in(golden: &Golden, disks: &Path, boot: Option<&str>) -> Result<CloneKind> {
    let made = clone_all(golden, disks, boot);
    if made.is_err() {
        let _ = discard(disks);
    }
    made
}

fn clone_all(golden: &Golden, disks: &Path, boot: Option<&str>) -> Result<CloneKind> {
    discard(disks)?;
    // On the drive before the disks: with the mark and no user data, a power cut is known for one.
    write_synced(&disks.join(MARK), &format!("{}\n", boot.unwrap_or("unknown")))?;
    sync_dir(disks);
    if let Some(avd) = disks.parent() {
        sync_dir(avd);
    }
    let ini = golden.dir.join("golden.ini");
    let before = read(&ini)?;
    let mut kind = CloneKind::Reflink;
    // The user data last: with it there, the others are.
    let (data, others): (Vec<_>, Vec<_>) = golden.disks.iter().partition(|(f, _)| f == USER_DATA);
    for (f, _) in others.into_iter().chain(data) {
        let to = disks.join(f);
        // Without its user data the device is new, so what has the name is a leftover.
        match std::fs::remove_file(&to) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(Error::Io(to, e)),
            _ => {}
        }
        kind = worst(kind, clone_file_unsynced(&golden.dir.join(f), &made_at(&to))?);
    }
    // User data opens only with the key it was made with, so disks of two goldens are no device.
    if read(&ini).ok().as_deref() != Some(before.as_str()) {
        return Err(Error::Config(format!("golden {} was replaced while it was cloned", golden.key.name)));
    }
    if boot.is_none() || kind == CloneKind::Reflink {
        finish(disks)?;
    }
    Ok(kind)
}

/// Puts a whole clone on the drive and gives its disks their names, the user data first. The caller holds the
/// AVD's instance lock and has checked that it is whole ([`Found::Whole`]).
pub fn finish(disks: &Path) -> Result<()> {
    let made: Vec<PathBuf> = CLONED_DISKS.iter().map(|f| disks.join(f)).filter(|d| made_at(d).is_file()).collect();
    for d in &made {
        let at = made_at(d);
        File::options().write(true).open(&at).and_then(|f| f.sync_all()).map_err(|e| Error::Io(at, e))?;
    }
    for d in &made {
        std::fs::rename(made_at(d), d).map_err(|e| Error::Io(d.clone(), e))?;
        sync_dir(disks);
    }
    let _ = std::fs::remove_file(disks.join(MARK));
    Ok(())
}

/// What [`Env::settle_clone`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Settled {
    /// There was nothing to settle.
    Nothing,
    /// The clone is whole, under the names [`made_at`] gives.
    Whole,
    /// It was torn, and was cloned again from this golden: whole, or already under its real names.
    Again(String),
    /// It was torn and its image has no golden now, so the device starts with a first boot.
    NoGolden,
}

impl Env {
    /// Settles what `avd`'s `simee/` holds of a golden's clone, before a boot or a copy; the caller
    /// holds its instance lock. A torn clone is replaced whole, by the golden the AVD's image and shape
    /// have now: nothing of the device was ever promised to be kept, so it may be a newer one.
    pub fn settle_clone(&self, avd: &Avd) -> Result<Settled> {
        self.settle_clone_in(avd, host_boot().as_deref())
    }

    fn settle_clone_in(&self, avd: &Avd, boot: Option<&str>) -> Result<Settled> {
        let disks = state_dir(&avd.dir);
        match found_in(&disks, boot) {
            Found::Nothing => {
                // The user data has its name, and a power cut came before the mark was gone.
                let _ = std::fs::remove_file(disks.join(MARK));
                return Ok(Settled::Nothing);
            }
            Found::Whole => return Ok(Settled::Whole),
            Found::Torn => {}
        }
        // Twice: a golden can be replaced while it is cloned.
        for _ in 0..2 {
            let Some(golden) = self.golden_key(avd).ok().and_then(|key| self.find_golden(&key)) else { break };
            match fill_in(&golden, &disks, boot) {
                Ok(_) => return Ok(Settled::Again(golden.key.name)),
                // Its golden is still there, so the reason is something else: a full drive, say.
                Err(e) if self.find_golden(&golden.key).is_some_and(|g| g.built_unix == golden.built_unix) => {
                    write_synced(&disks.join(MARK), "unknown\n")?;
                    return Err(e);
                }
                Err(_) => {}
            }
        }
        discard(&disks)?;
        Ok(Settled::NoGolden)
    }

    /// `avd`'s user data under its real name, for a copy of the device: a clone that has none yet is settled and
    /// put on the drive. The caller holds the instance lock.
    pub fn finish_clone(&self, avd: &Avd) -> Result<()> {
        self.settle_clone(avd)?;
        let disks = state_dir(&avd.dir);
        if found(&disks) == Found::Whole { finish(&disks) } else { Ok(()) }
    }
}

#[cfg(all(test, unix))]
#[path = "golden_clone_tests.rs"]
mod tests;
