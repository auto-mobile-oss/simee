//! The folder of one run on host ART, removed with everything in it when the run ends. What runs in it is an app's own
//! code, which may have closed a folder or locked a file there, and simee may be killed before it removes anything. So
//! [`remove`] opens what the app closed, and [`WorkDir::new`] removes what killed processes left.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

const NAME: &str = "simee-host-test-";

/// A scratch directory of one call, removed with everything in it when the call ends.
pub struct WorkDir(pub PathBuf, #[expect(dead_code, reason = "open for its lock")] Option<std::fs::File>);

impl WorkDir {
    /// A new one under `root`, for this user alone, with a name nobody can know before.
    pub fn new(root: &Path) -> Result<WorkDir, String> {
        static SWEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
        let mut swept = SWEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if !swept.iter().any(|r| r == root) {
            swept.push(root.to_owned());
            let root = root.to_owned();
            // Beside the run: it can be gigabytes. What a short process doesn't get to is the next one's.
            let _ = std::thread::Builder::new()
                .name("old-runs".into())
                .spawn(move || sweep(&root, &|pid| i32::try_from(pid).is_ok_and(emu_avd::pid_alive)));
        }
        drop(swept);
        std::fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
        let part = sim_core::entropy::hex(8).map_err(|e| e.to_string())?;
        WorkDir::at(root.join(format!("{NAME}{}-{part}", std::process::id())))
    }

    /// The directory `dir`, made here: one that is there already is somebody else's, and an error.
    pub fn at(dir: PathBuf) -> Result<WorkDir, String> {
        #[cfg(unix)]
        let made = std::os::unix::fs::DirBuilderExt::mode(&mut std::fs::DirBuilder::new(), 0o700).create(&dir);
        // Windows gives a new folder its parent's access list, and the user's own temporary folder is closed to others.
        #[cfg(not(unix))]
        let made = std::fs::create_dir(&dir);
        made.map_err(|e| format!("{}: {e}", dir.display()))?;
        let held = hold(&dir);
        Ok(WorkDir(dir, held))
    }

    /// Whether `dir` is named as one that the process `pid` made.
    pub fn is_of(dir: &Path, pid: u32) -> bool {
        owner(dir) == Some(pid)
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        if let Err(e) = remove(&self.0) {
            eprintln!("simee: the folder of a run is left behind: {}: {e}", self.0.display());
        }
    }
}

/// The process a folder is named after, when it is named exactly as [`WorkDir::new`] does, or did up to simee 0.7.0: with a
/// counter after the PID.
fn owner(dir: &Path) -> Option<u32> {
    let (pid, n) = dir.file_name()?.to_str()?.strip_prefix(NAME)?.split_once('-')?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let random = |s: &str| s.len() == 16 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    (number(pid) && (number(n) || random(n))).then(|| pid.parse().ok())?
}

/// A lock on the folder for as long as its process lives: a PID says nothing of a process in another container that shares
/// the folder. None where it can't be had, and then the PID has to do.
#[cfg(unix)]
fn hold(dir: &Path) -> Option<std::fs::File> {
    let file = std::fs::File::open(dir).ok()?;
    file.try_lock().ok()?;
    Some(file)
}

/// Windows has no lock on a folder, and nothing that runs in one.
#[cfg(not(unix))]
fn hold(_dir: &Path) -> Option<std::fs::File> {
    None
}

/// Removes the folders in `root` that this user's processes made and left: the process isn't `alive`, and nobody holds the lock.
#[cfg(unix)]
fn sweep(root: &Path, alive: &dyn Fn(u32) -> bool) {
    use std::os::unix::fs::MetadataExt;
    let me = rustix::process::geteuid().as_raw();
    for entry in std::fs::read_dir(root).into_iter().flatten().flatten() {
        let dir = entry.path();
        let Some(pid) = owner(&dir) else { continue };
        let mine = std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir() && m.uid() == me);
        if !mine || alive(pid) {
            continue;
        }
        if let Some(_held) = hold(&dir)
            && let Err(e) = remove(&dir)
        {
            eprintln!("simee: the folder of an earlier run is left behind: {}: {e}", dir.display());
        }
    }
}

#[cfg(not(unix))]
fn sweep(_root: &Path, _alive: &dyn Fn(u32) -> bool) {}

/// Removes a run's folder, whatever its app did to it.
pub fn remove(dir: &Path) -> std::io::Result<()> {
    let gone = || match std::fs::remove_dir_all(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        done => done,
    };
    if gone().is_ok() {
        return Ok(());
    }
    open(dir);
    if cfg!(target_os = "macos") && gone().is_err() {
        // A file or folder the app marked as not to be changed (`chflags`). `-P`: no link is followed.
        let _ =
            std::process::Command::new("/usr/bin/chflags").args(["-R", "-P", "0"]).arg(dir).stderr(std::process::Stdio::null()).status();
        open(dir);
    }
    gone()
}

/// Lets this user list and empty `dir` and each folder in it. No link is followed.
#[cfg(unix)]
fn open(dir: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let mut left = vec![dir.to_owned()];
    while let Some(dir) = left.pop() {
        if !std::fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
            continue;
        }
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        let inside = std::fs::read_dir(&dir).into_iter().flatten().flatten();
        left.extend(inside.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()));
    }
}

#[cfg(not(unix))]
fn open(_dir: &Path) {}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use sim_core::scratch::Scratch;

    use super::*;

    fn close(dir: &Path, mode: u32) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).expect("mode");
    }

    #[test]
    fn a_run_leaves_nothing_whatever_its_app_closed() {
        let root = Scratch::new("simee-run-folder");
        let outside = root.join("outside");
        std::fs::create_dir(&outside).expect("folder");
        std::fs::write(outside.join("file"), "stays").expect("file");
        close(&outside, 0o500);
        let run = WorkDir::new(&root).expect("folder");
        let dir = run.0.clone();
        for (at, mode) in [
            ("app/lib-compressed", 0o500),
            ("app/none/deeper", 0o000),
            ("app/none", 0o000),
            ("data/a/b/c", 0o500),
            ("data/a/b", 0o500),
            ("data/a", 0o500),
        ] {
            std::fs::create_dir_all(dir.join(at)).expect("folder");
            if mode != 0 {
                std::fs::write(dir.join(at).join("library.so"), "x").expect("file");
            }
            close(&dir.join(at), mode);
        }
        std::os::unix::fs::symlink(&outside, dir.join("app/link")).expect("link");
        #[cfg(target_os = "macos")]
        {
            std::fs::write(dir.join("locked"), "x").expect("file");
            let done = std::process::Command::new("/usr/bin/chflags").arg("uchg").arg(dir.join("locked")).status();
            assert!(done.expect("chflags").success());
        }
        drop(run);
        assert!(!dir.exists());
        assert_eq!(std::fs::metadata(&outside).expect("folder").permissions().mode() & 0o777, 0o500, "a link isn't followed");
        close(&outside, 0o700);
        assert_eq!(std::fs::read_to_string(outside.join("file")).expect("file"), "stays");
    }

    #[test]
    fn what_a_killed_process_left_goes_and_nothing_else() {
        let root = Scratch::new("simee-run-folders");
        let make = |name: &str| {
            let dir = root.join(name);
            std::fs::create_dir_all(dir.join("app")).expect("folder");
            close(&dir.join("app"), 0o500);
            dir
        };
        let left = [make("simee-host-test-7001-0"), make("simee-host-test-7001-12"), make("simee-host-test-7001-0123456789abcdef")];
        let kept = [
            make("simee-host-test-7002-0"),
            make("simee-host-test-7001"),
            make("simee-host-test-7001-0-x"),
            make("simee-host-test-7001-0123456789abcde"),
            make("simee-host-test-7001-FEDCBA9876543210"),
            make("simee-host-test-bazel-7001"),
            make("another-7001-0"),
        ];
        let held = make("simee-host-test-7003-0");
        let lock = hold(&held).expect("the lock");
        std::os::unix::fs::symlink(&kept[0], root.join("simee-host-test-7001-3")).expect("link");
        sweep(&root, &|pid| pid == 7002);
        assert!(left.iter().all(|d| !d.exists()));
        assert!(kept.iter().all(|d| d.join("app").exists()));
        assert!(held.exists(), "its process is where its PID isn't seen");
        drop(lock);
        // Somebody else may hold a folder for a moment: a child that another test is just starting has a copy of the lock
        // until it runs its program, and `WorkDir::new` sweeps too, beside its caller.
        let goes = |dir: &Path, alive: &dyn Fn(u32) -> bool| {
            (0..100).any(|_| {
                sweep(&root, alive);
                !dir.exists() || {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    false
                }
            })
        };
        assert!(goes(&held, &|pid| pid == 7002));
        let mine = WorkDir::new(&root).expect("folder");
        assert!(goes(&kept[0], &|_| false), "its process is gone by now");
        assert!(mine.0.exists(), "this process holds it");
        for dir in &kept[1..] {
            close(&dir.join("app"), 0o700);
        }
    }
}
