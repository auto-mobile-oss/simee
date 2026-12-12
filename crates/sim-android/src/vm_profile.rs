//! The whole-system profiler's device side (#186): emu's console `profile` samples the vCPUs and
//! writes the raw stacks (`sim_trace::profile::raw`) to the AVD's state directory; the guest
//! kernel's symbols come from `/proc/kallsyms` over adb, as root.
//!
//! `kptr_restrict` is 2 on Android images, so kallsyms shows root all-zero addresses: the read
//! lowers it to 0 for the one `cat` and puts the old value back from the same shell's `EXIT` trap,
//! so even a killed shell restores it.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use crate::apps::Adb;
use crate::files::Allow;
use crate::{Device, console};

/// Reads kallsyms with `kptr_restrict` lowered for the read only; exits with `cat`'s status.
///
/// The old value is put back by an `EXIT` trap, so it is restored when the shell is killed
/// (adb dropped, simee gone, the read timed out) as well as when the read ends: the signals that
/// end a shell run `exit`, which runs the trap. The lock (a directory under /data/local/tmp holding the shell's pid and the value to put back; `mkdir` is atomic) keeps a second read from saving the
/// lowered 0 as the old value; a lock whose shell is gone is taken over, restoring the value it
/// saved. A read that finds one running fails rather than waiting.
///
/// The trap's function isn't named `r`: mksh (Android's `sh`) predefines `r` as an alias for
/// `fc -e -`, which the trap would run instead.
pub(crate) const KALLSYMS_SCRIPT: &str = "l=/data/local/tmp/simee-kptr.lock; \
     if ! mkdir $l 2>/dev/null; then p=$(cat $l/pid 2>/dev/null); \
     if [ -n \"$p\" ] && kill -0 $p 2>/dev/null; then echo \"another kallsyms read is running\" >&2; exit 1; fi; \
     stale=$(cat $l/old 2>/dev/null); rm -rf $l; mkdir $l || exit 1; fi; \
     old=$(cat /proc/sys/kernel/kptr_restrict) || { rm -rf $l; exit 1; }; \
     if [ -n \"$stale\" ]; then old=$stale; fi; echo $$ > $l/pid; echo \"$old\" > $l/old; \
     simee_restore() { echo \"$old\" > /proc/sys/kernel/kptr_restrict; rm -rf $l; }; \
     trap simee_restore EXIT; trap \"exit 1\" HUP INT TERM PIPE; \
     echo 0 > /proc/sys/kernel/kptr_restrict; cat /proc/kallsyms; exit $?";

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

/// The most profile bytes read back: 256 MiB. emu keeps a session to a fraction of that
/// (`MAX_SAMPLES`), so a larger file isn't one of its.
pub const MAX_PROFILE: u64 = 256 << 20;

/// The text of `path`, refused past `max` bytes.
fn read_capped(path: &std::path::Path, max: u64) -> Result<String, String> {
    use std::io::Read as _;
    let shown = path.display();
    let file = std::fs::File::open(path).map_err(|e| format!("reading the profile {shown}: {e}"))?;
    let mut text = String::new();
    // One byte past the cap tells a file of exactly `max` from a longer one.
    file.take(max + 1).read_to_string(&mut text).map_err(|e| format!("reading the profile {shown}: {e}"))?;
    if text.len() as u64 > max {
        return Err(format!("the profile {shown} is larger than {} MiB: lower the rate or the seconds", max >> 20));
    }
    Ok(text)
}

/// A profile emu wrote.
#[derive(Clone, Debug, PartialEq)]
pub struct Captured {
    pub path: PathBuf,
    /// `sim_trace::profile::raw`'s text.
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
        let text = read_capped(&path, MAX_PROFILE)?;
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
    fn the_kallsyms_read_restores_kptr_restrict_from_a_trap_set_before_it_is_lowered() {
        let s = KALLSYMS_SCRIPT;
        let at = |needle: &str| s.find(needle).unwrap_or_else(|| panic!("{needle:?} missing from {s}"));
        let (lock, save, trap, kill_traps, lower, cat) = (
            at("mkdir $l"),
            at("old=$(cat /proc/sys/kernel/kptr_restrict) || {"),
            at("trap simee_restore EXIT"),
            at("trap \"exit 1\" HUP INT TERM PIPE"),
            at("echo 0 > /proc/sys/kernel/kptr_restrict"),
            at("cat /proc/kallsyms"),
        );
        assert!(lock < save && save < trap && trap < lower && kill_traps < lower && lower < cat, "{s}");
        // The restore is the trap's function, and the lock goes with it; it isn't after the cat.
        assert!(s.contains("simee_restore() { echo \"$old\" > /proc/sys/kernel/kptr_restrict; rm -rf $l; }"), "{s}");
        assert!(!s[cat..].contains("kptr_restrict;"), "{s}");
        assert!(s.contains("exit $?") && s.contains("/data/local/tmp/simee-kptr.lock"), "{s}");
        // A single quote would end the `sh -c '...'` it is wrapped in.
        assert!(!s.contains('\''), "{s}");
    }

    #[test]
    fn the_profile_read_is_capped() {
        let dir = std::env::temp_dir().join(format!("vm-profile-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let path = dir.join("p.samples");
        std::fs::write(&path, "0123456789").expect("write");
        assert_eq!(read_capped(&path, 10).as_deref(), Ok("0123456789"));
        let e = read_capped(&path, 9).expect_err("one byte over");
        assert!(e.contains("larger than"), "{e}");
        assert!(read_capped(&dir.join("none"), 10).expect_err("missing").contains("reading the profile"));
        let _ = std::fs::remove_dir_all(&dir);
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
