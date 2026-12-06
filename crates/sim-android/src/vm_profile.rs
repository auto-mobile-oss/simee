//! The whole-system profiler's device side (#186): emu's console `profile` samples the vCPUs and
//! writes the raw stacks (`sim_core::profile::raw`) to the AVD's state directory; the guest
//! kernel's symbols come from `/proc/kallsyms` over adb, as root.
//!
//! `kptr_restrict` is 2 on Android images, so kallsyms shows root all-zero addresses: the read
//! lowers it to 0 for the one `cat` and puts the old value back in the same shell, on every path
//! after it changed it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::apps::Adb;
use crate::files::Allow;
use crate::{Device, console};

/// Reads kallsyms with `kptr_restrict` lowered for the read only; exits with `cat`'s status.
pub(crate) const KALLSYMS_SCRIPT: &str = "old=$(cat /proc/sys/kernel/kptr_restrict) || exit 1; \
     echo 0 > /proc/sys/kernel/kptr_restrict; cat /proc/kallsyms; s=$?; \
     echo \"$old\" > /proc/sys/kernel/kptr_restrict; exit $s";

/// How long a kallsyms read (a few MB of text) may take.
const KALLSYMS_LIMIT: Duration = Duration::from_secs(60);
/// How long past its duration a profile may take to be written.
const WRITE_GRACE: Duration = Duration::from_secs(15);

impl Adb {
    /// The guest kernel's `/proc/kallsyms`, read as root (adbd as root, or `su 0`; never `adb
    /// root`, which restarts adbd). A user build has neither: the error says so.
    pub fn kallsyms(&self) -> Result<String, String> {
        let access = self
            .root(Allow::default())
            .map_err(|why| format!("the guest kernel's symbols need root ({why}): a google_apis (userdebug) image has `su 0`"))?;
        match self.run(&["shell", &access.wrap(KALLSYMS_SCRIPT)], KALLSYMS_LIMIT)? {
            (true, text) => Ok(text),
            (false, text) => Err(format!("reading /proc/kallsyms failed: {}", text.lines().last().unwrap_or("").trim())),
        }
    }
}

/// A profile emu wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    pub path: PathBuf,
    /// `sim_core::profile::raw`'s text.
    pub text: String,
}

/// The path in `profile start`'s answer (`running <path>`).
pub(crate) fn started(lines: &[String]) -> Result<PathBuf, String> {
    lines
        .iter()
        .find_map(|l| l.strip_prefix("running "))
        .map(PathBuf::from)
        .ok_or_else(|| format!("emu's `profile start` answered {:?}: boot the device with this build's emu", lines.join(" | ")))
}

/// What `profile status` says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Running,
    Done,
    Failed(String),
    Other(String),
}

pub(crate) fn status(lines: &[String]) -> Status {
    let line = lines.first().map(String::as_str).unwrap_or("");
    match line.split_once(' ').map_or((line, ""), |(a, b)| (a, b)) {
        ("running", _) => Status::Running,
        ("done", _) => Status::Done,
        ("failed", why) => Status::Failed(why.to_owned()),
        _ => Status::Other(line.to_owned()),
    }
}

impl Device {
    /// Samples every vCPU at `rate_hz` for `window` (emu's console `profile`), and reads back
    /// what emu wrote. simee's emu only: the stock emulator has no such command.
    pub fn vm_profile(&self, rate_hz: u32, window: Duration) -> Result<Captured, String> {
        let port = self.running_simee("the whole-system profiler")?.console_port;
        let seconds = window.as_secs().max(1);
        let path = started(&console::send(port, &[format!("profile start {rate_hz} {seconds}")])?)?;
        let deadline = Instant::now() + Duration::from_secs(seconds) + WRITE_GRACE;
        std::thread::sleep(Duration::from_secs(seconds));
        loop {
            match status(&console::send(port, &["profile status".to_owned()])?) {
                Status::Done => break,
                Status::Failed(why) => return Err(format!("the profile failed: {why}")),
                Status::Other(line) => return Err(format!("emu's `profile status` answered {line:?}")),
                Status::Running if Instant::now() >= deadline => {
                    let _ = console::send(port, &["profile stop".to_owned()]);
                    return Err(format!("the profile wasn't written {}s after it was due", WRITE_GRACE.as_secs()));
                }
                Status::Running => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        let text = std::fs::read_to_string(&path).map_err(|e| format!("reading the profile {}: {e}", path.display()))?;
        Ok(Captured { path, text })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(l: &[&str]) -> Vec<String> {
        l.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn console_answers_read_as_a_path_and_a_status() {
        assert_eq!(started(&lines(&["running /a/b/profile-1-0.samples"])), Ok(PathBuf::from("/a/b/profile-1-0.samples")));
        assert!(started(&lines(&["what"])).expect_err("old emu").contains("this build's emu"));
        assert_eq!(status(&lines(&["running /a"])), Status::Running);
        assert_eq!(status(&lines(&["done /a samples=4 rounds=1"])), Status::Done);
        assert_eq!(status(&lines(&["failed writing the profile: disk full"])), Status::Failed("writing the profile: disk full".into()));
        assert_eq!(status(&lines(&["none"])), Status::Other("none".into()));
        assert_eq!(status(&[]), Status::Other(String::new()));
    }

    #[test]
    fn the_kallsyms_read_restores_kptr_restrict_after_the_cat_whatever_it_returned() {
        let s = KALLSYMS_SCRIPT;
        let (save, lower, cat, restore) = (
            s.find("old=$(cat /proc/sys/kernel/kptr_restrict) || exit 1").expect("saved first"),
            s.find("echo 0 >").expect("lowered"),
            s.find("cat /proc/kallsyms; s=$?").expect("read, status kept"),
            s.find("echo \"$old\" > /proc/sys/kernel/kptr_restrict; exit $s").expect("restored"),
        );
        assert!(save < lower && lower < cat && cat < restore, "{s}");
    }

    #[cfg(unix)]
    #[test]
    fn kallsyms_reads_as_root_through_su_and_says_why_without_root() {
        let rig = crate::testing::AdbRig::new("kallsyms");
        let text = rig.adb("emulator-5554").kallsyms().expect("su 0");
        assert!(text.contains("T _text"), "{text}");
        assert!(rig.fake.calls().iter().any(|c| c.contains("su 0 sh -c") && c.contains("/proc/kallsyms")), "{:?}", rig.fake.calls());
        rig.fake.wear("noroot", "emulator-5554", "");
        let e = rig.adb("emulator-5554").kallsyms().expect_err("no root");
        assert!(e.contains("need root") && e.contains("su 0"), "{e}");
    }
}
