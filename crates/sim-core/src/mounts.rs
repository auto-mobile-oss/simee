//! Drives that should be mounted and aren't (#5615). A directory option can name a place on an
//! external drive or an attached volume. While that is away its mount point is missing, or an empty
//! directory of the system disk, and creating the option's directory there would put devices on the
//! wrong disk: [`missing`] says so before anything is written. [`Watch`] tells when a running device's
//! drive goes away.
//!
//! What should be mounted is known from `/Volumes/NAME` on a Mac, `/media` and `/run/media` on
//! Linux, `/etc/fstab`, and what was mounted when simee last used the directory (`mounts.json` in the
//! state directory).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::dirs::{AVD_ENV, CACHE_ENV, DOWNLOAD_ENV, RUN_ENV, SDK_ENV, XCODE_ENV};

/// The state directory's file of directory to mount point.
pub const FILE: &str = "mounts.json";

/// The options every call depends on.
pub const OWN: &[&str] = &["SIMEE_STATE_DIR", CACHE_ENV, DOWNLOAD_ENV, RUN_ENV];
/// Those that say where devices, images and tools are.
pub const PLACES: &[&str] = &[AVD_ENV, "ANDROID_AVD_HOME", SDK_ENV, crate::device::DEVICE_SET_ENV, XCODE_ENV];

/// A directory whose drive isn't mounted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Missing {
    pub dir: PathBuf,
    /// Where the drive is mounted when it is there.
    pub point: PathBuf,
    /// The file that remembers it, when nothing else says a drive belongs there.
    pub remembered_in: Option<PathBuf>,
}

impl Missing {
    /// The error, starting with its code; `what` names the option or the device.
    pub fn error(&self, what: &str) -> String {
        let (dir, point) = (self.dir.display(), self.point.display());
        let forget = self.remembered_in.as_ref().map_or(String::new(), |f| {
            format!(" If {dir} is meant to be on this disk from now on, remove the lines with {point} from {}.", f.display())
        });
        crate::error_detail::coded(
            "volume_missing",
            format!(
                "no drive is mounted at {point}, and {what} ({dir}) is on it. Connect or mount it and try again; nothing was written there.{forget}"
            ),
        )
    }
}

/// `doctor`'s finding for a directory of the row `name`.
pub fn finding(name: &str, m: &Missing) -> crate::doctor::Finding {
    crate::doctor::Finding {
        area: "drives",
        id: "volume_missing",
        status: crate::doctor::Level::Fail,
        finding: format!("no drive is mounted at {}, and the {name} directory {} is on it", m.point.display(), m.dir.display()),
        fix: None,
    }
}

/// The file system as the rules ask about it.
trait Host {
    /// The device a directory is on; `None` when it isn't there.
    fn dev(&self, p: &Path) -> Option<u64>;
    /// Whether something is mounted at `p`.
    fn mounted(&self, p: &Path) -> bool {
        match (self.dev(p), p.parent()) {
            (Some(d), Some(up)) => self.dev(up) != Some(d),
            (d, None) => d.is_some(),
            (None, _) => false,
        }
    }
}

/// Where a removable drive that holds `dir` is mounted: `/Volumes/NAME`, `/media/USER/LABEL`,
/// `/run/media/USER/LABEL`.
fn removable(dir: &Path, mac: bool) -> Option<PathBuf> {
    let depth = |base: &str, n: usize| {
        let rest = dir.strip_prefix(base).ok()?;
        (rest.components().count() >= n).then(|| Path::new(base).join(rest.components().take(n).collect::<PathBuf>()))
    };
    if mac { depth("/Volumes", 1) } else { depth("/run/media", 2).or_else(|| depth("/media", 2)) }
}

/// The deepest mount point `fstab` has for `dir`, but the root's.
fn in_fstab(fstab: &str, dir: &Path) -> Option<PathBuf> {
    fstab
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_whitespace().nth(1))
        .map(|p| PathBuf::from(p.replace("\\040", " ")))
        .filter(|p| p.is_absolute() && p.parent().is_some() && dir.starts_with(p))
        .max_by_key(|p| p.components().count())
}

/// The mount point `dir` should have and hasn't. `real` is `dir` with its symlinks resolved.
fn find(host: &dyn Host, real: &Path, mac: bool, fstab: &str, remembered: Option<&Path>) -> Option<(PathBuf, bool)> {
    let away = |p: &PathBuf| !host.mounted(p);
    // `/media/LABEL` is a mount point too, on older systems and by hand.
    let above = |p: &PathBuf| p.parent().is_some_and(|up| up.starts_with("/media") && up != Path::new("/media") && host.mounted(up));
    if let Some(p) = removable(real, mac).filter(|p| away(p) && !above(p)) {
        return Some((p, false));
    }
    if let Some(p) = in_fstab(fstab, real).filter(away) {
        return Some((p, false));
    }
    remembered.map(Path::to_path_buf).filter(away).map(|p| (p, true))
}

struct Here;

impl Host for Here {
    fn dev(&self, p: &Path) -> Option<u64> {
        std::fs::metadata(p).ok().map(|m| crate::hostfs::MetadataExt::dev(&m))
    }

    fn mounted(&self, p: &Path) -> bool {
        // `/Volumes/Macintosh HD` is a link to `/`.
        if std::fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()) {
            return p.exists();
        }
        // A bind mount of the same file system has its parent's device: Linux lists it.
        let listed = || std::fs::read_to_string("/proc/self/mountinfo").is_ok_and(|t| in_mountinfo(&t, p));
        match (self.dev(p), p.parent().and_then(|up| self.dev(up))) {
            (None, _) => false,
            (Some(d), up) => up != Some(d) || (cfg!(target_os = "linux") && listed()),
        }
    }
}

fn in_mountinfo(text: &str, p: &Path) -> bool {
    text.lines().filter_map(|l| l.split(' ').nth(4)).any(|at| Path::new(&at.replace("\\040", " ")) == p)
}

/// `dir` with the symlinks of the part that is there resolved.
fn resolved(dir: &Path) -> PathBuf {
    dir.ancestors().find_map(|p| Some(std::fs::canonicalize(p).ok()?.join(dir.strip_prefix(p).ok()?))).unwrap_or_else(|| dir.to_path_buf())
}

/// Where the volume holding `dir` is mounted, and its device. `None` for the system's and the home
/// directory's own, which don't go away.
fn volume_of(host: &dyn Host, real: &Path) -> Option<(PathBuf, u64)> {
    let at = real.ancestors().find(|p| host.dev(p).is_some())?;
    let dev = host.dev(at)?;
    let home = std::env::var_os("HOME").and_then(|h| host.dev(Path::new(&h)));
    if host.dev(Path::new("/")) == Some(dev) || home == Some(dev) {
        return None;
    }
    let point = at.ancestors().take_while(|p| host.dev(p) == Some(dev)).last()?;
    Some((point.to_path_buf(), dev))
}

type Known = BTreeMap<PathBuf, PathBuf>;

fn read(file: &Path) -> Known {
    std::fs::read_to_string(file).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

/// Whether `dir`'s drive is away; when it is there, remembers it in `state` for the next time.
fn check(dir: &Path, state: Option<&Path>) -> Option<Missing> {
    if !cfg!(unix) {
        return None;
    }
    let real = resolved(dir);
    let file = state.map(|s| s.join(FILE));
    let mut known = file.as_deref().map(read).unwrap_or_default();
    let fstab = if cfg!(target_os = "linux") { std::fs::read_to_string("/etc/fstab").unwrap_or_default() } else { String::new() };
    // A device's directory is covered by the line of the one it is in.
    let before = known.iter().find(|(d, _)| dir.starts_with(d)).map(|(_, point)| point.clone());
    if let Some((point, remembered)) = find(&Here, &real, cfg!(target_os = "macos"), &fstab, before.as_deref()) {
        return Some(Missing { dir: dir.to_path_buf(), point, remembered_in: file.filter(|_| remembered) });
    }
    let now = volume_of(&Here, &real).map(|(point, _)| point);
    // A state directory on the same drive can't remember it: it is away with it.
    let kept = |p: &PathBuf| state.is_some_and(|s| !resolved(s).starts_with(p));
    if let (Some(file), Some(point)) = (file, now.filter(kept))
        && before.as_ref() != Some(&point)
    {
        known.insert(dir.to_path_buf(), point);
        save(&file, &known);
    }
    None
}

/// Best effort: without it, a drive only the user mounts by hand isn't known the next time.
fn save(file: &Path, known: &Known) {
    let Ok(text) = serde_json::to_string_pretty(known) else { return };
    let partial = file.with_extension(format!("{}.partial", std::process::id()));
    let made = file.parent().is_some_and(|d| std::fs::create_dir_all(d).is_ok());
    if made && (std::fs::write(&partial, text + "\n").is_err() || std::fs::rename(&partial, file).is_err()) {
        let _ = std::fs::remove_file(&partial);
    }
}

/// `dir`'s drive when it isn't mounted.
pub fn missing(dir: &Path) -> Option<Missing> {
    let own = std::env::var_os("SIMEE_STATE_DIR").filter(|v| !v.is_empty()).map(PathBuf::from);
    // The state directory itself first: nothing may be written to one whose drive is away.
    let state = crate::state_dir::state_dir().filter(|_| own.is_none_or(|s| check(&s, None).is_none()));
    check(dir, state.as_deref())
}

/// The error for the first of `options` that names a directory on a drive that isn't mounted.
pub fn refuse(options: &[&str]) -> Result<(), String> {
    for key in options {
        let Some(dir) = std::env::var_os(key).filter(|v| !v.is_empty()) else { continue };
        let dir = std::path::absolute(&dir).unwrap_or_else(|_| dir.into());
        if let Some(m) = missing(&dir) {
            return Err(m.error(key));
        }
    }
    Ok(())
}

/// The volume a running device's files are on.
#[derive(Clone, Debug)]
pub struct Watch {
    pub point: PathBuf,
    dev: u64,
}

impl Watch {
    /// `None` when `dir` is on the system's volume or the home directory's.
    pub fn of(dir: &Path) -> Option<Watch> {
        if !cfg!(unix) {
            return None;
        }
        volume_of(&Here, &resolved(dir)).map(|(point, dev)| Watch { point, dev })
    }

    /// Whether the volume is no longer there: unmounted, or on Linux its drive unplugged while the
    /// mount stays.
    pub fn gone(&self) -> bool {
        Here.dev(&self.point) != Some(self.dev) || unplugged(self.dev)
    }
}

#[cfg(target_os = "linux")]
fn unplugged(dev: u64) -> bool {
    // glibc's `major` and `minor`. Major 0 is a file system without a block device (NFS, Btrfs, tmpfs).
    let major = ((dev >> 8) & 0xfff) | ((dev >> 32) & 0xffff_f000);
    let minor = (dev & 0xff) | ((dev >> 12) & 0xffff_ff00);
    major != 0 && Path::new("/sys/dev/block").is_dir() && !Path::new(&format!("/sys/dev/block/{major}:{minor}")).exists()
}

#[cfg(not(target_os = "linux"))]
fn unplugged(_: u64) -> bool {
    false
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// A directory of the test's own, by name: Bazel runs the tests in one process.
    struct Temp(PathBuf);

    impl Temp {
        fn new(test: &str) -> Temp {
            let dir = std::env::temp_dir().join(format!("simee-mounts-{test}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("temp dir");
            Temp(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Directories and the device each is on.
    struct Fake(&'static [(&'static str, u64)]);

    impl Host for Fake {
        fn dev(&self, p: &Path) -> Option<u64> {
            self.0.iter().find(|(d, _)| Path::new(d) == p).map(|(_, dev)| *dev)
        }
    }

    fn point(host: &Fake, dir: &str, mac: bool, fstab: &str, remembered: Option<&str>) -> Option<String> {
        find(host, Path::new(dir), mac, fstab, remembered.map(Path::new)).map(|(p, _)| p.display().to_string())
    }

    #[test]
    fn a_macs_drive_is_missing_when_its_folder_is_or_is_a_plain_one() {
        let there = Fake(&[("/", 1), ("/Volumes", 1), ("/Volumes/SSD", 2)]);
        assert_eq!(point(&there, "/Volumes/SSD/avd", true, "", None), None);
        let away = Fake(&[("/", 1), ("/Volumes", 1)]);
        assert_eq!(point(&away, "/Volumes/SSD/avd", true, "", None).as_deref(), Some("/Volumes/SSD"));
        let left_over = Fake(&[("/", 1), ("/Volumes", 1), ("/Volumes/SSD", 1)]);
        assert_eq!(point(&left_over, "/Volumes/SSD/avd", true, "", None).as_deref(), Some("/Volumes/SSD"));
        assert_eq!(point(&away, "/Users/me/avd", true, "", None), None);
    }

    #[test]
    fn linux_knows_removable_drives_and_fstab() {
        let h = Fake(&[("/", 1), ("/media", 1), ("/media/me", 1), ("/data", 1), ("/srv", 3)]);
        assert_eq!(point(&h, "/media/me/SSD/avd", false, "", None).as_deref(), Some("/media/me/SSD"));
        assert_eq!(point(&h, "/run/media/me/SSD/avd", false, "", None).as_deref(), Some("/run/media/me/SSD"));
        let fstab =
            "# /old ext4\nUUID=1 / ext4 defaults 0 1\nUUID=2 /data xfs nofail 0 2\nUUID=3 /srv ext4 defaults\nUUID=4 none swap sw\n";
        assert_eq!(point(&h, "/data/avd", false, fstab, None).as_deref(), Some("/data"));
        assert_eq!(point(&h, "/srv/avd", false, fstab, None), None, "mounted");
        assert_eq!(point(&h, "/database/avd", false, fstab, None), None, "another directory");
        let by_hand = Fake(&[("/", 1), ("/media", 1), ("/media/usb", 5), ("/media/usb/a", 5)]);
        assert_eq!(point(&by_hand, "/media/usb/a/avd", false, "", None), None);
    }

    #[test]
    fn a_volume_mounted_by_hand_is_remembered() {
        let away = Fake(&[("/", 1), ("/ebs", 1)]);
        assert_eq!(point(&away, "/ebs/avd", false, "", None), None, "nothing says a drive belongs there");
        assert_eq!(find(&away, Path::new("/ebs/avd"), false, "", Some(Path::new("/ebs"))), Some(("/ebs".into(), true)));
        let back = Fake(&[("/", 1), ("/ebs", 7), ("/ebs/avd", 7)]);
        assert_eq!(point(&back, "/ebs/avd", false, "", Some("/ebs")), None);
        assert_eq!(volume_of(&back, Path::new("/ebs/avd/x.avd")), Some(("/ebs".into(), 7)));
        assert_eq!(volume_of(&away, Path::new("/ebs/avd")), None, "the system's own");
    }

    #[test]
    fn bind_mounts_and_spaces_are_read_from_mountinfo() {
        let text = "36 35 8:1 /x /data/my\\040disk rw - ext4 /dev/sda1 rw\n";
        assert!(in_mountinfo(text, Path::new("/data/my disk")) && !in_mountinfo(text, Path::new("/data")));
    }

    #[test]
    fn the_error_names_the_drive_and_starts_with_its_code() {
        let m = Missing { dir: "/ebs/avd".into(), point: "/ebs".into(), remembered_in: Some("/s/mounts.json".into()) };
        let e = m.error(AVD_ENV);
        assert!(e.starts_with("volume_missing: no drive is mounted at /ebs, and SIMEE_AVD_DIR (/ebs/avd)"), "{e}");
        assert!(e.contains("remove the lines with /ebs from /s/mounts.json"), "{e}");
        assert_eq!(crate::error_detail::classify(&e).code, "volume_missing");
    }

    #[test]
    fn a_missing_drive_gets_no_directory_and_a_plain_one_is_not_remembered() {
        let state = Temp::new("missing");
        if cfg!(target_os = "macos") {
            let dir = Path::new("/Volumes/simee-no-such-drive/avd");
            assert_eq!(check(dir, Some(&state.0)).expect("missing").point, Path::new("/Volumes/simee-no-such-drive"));
            assert!(!Path::new("/Volumes/simee-no-such-drive").exists());
        }
        let home = PathBuf::from(std::env::var_os("HOME").expect("HOME"));
        assert_eq!(check(&home.join("no-such-simee-dir"), Some(&state.0)), None);
        assert!(!state.0.join(FILE).exists());
    }

    #[test]
    fn a_remembered_mount_that_is_a_plain_directory_now_is_missing() {
        let state = Temp::new("remembered");
        let dir = state.0.join("ebs");
        std::fs::create_dir(&dir).expect("mount point");
        let avd = dir.join("avd");
        save(&state.0.join(FILE), &Known::from([(avd.clone(), dir.clone())]));
        assert_eq!(check(&avd.join("x.avd"), Some(&state.0)).expect("a device in it").point, dir);
        let m = check(&avd, Some(&state.0)).expect("missing");
        assert_eq!((m.point, m.remembered_in), (dir, Some(state.0.join(FILE))));
        assert!(!avd.exists());
    }
}
