//! Keeping the host awake while its devices are in use (#5563): the operating system sees no keyboard
//! or display activity on a farm host, so it would sleep under a running test.
//!
//! One process of the user holds the host at a time, the first long-lived one to see a use: it has a
//! place in the farm's directory (an OS file lock, freed however the process ends, and a text beside
//! it that `farm_status` reads from any process) and an [`Assertion`] that ends with it. When it lets
//! go, another process that still sees a use takes the place at its next look.
//!
//! Only idle sleep is held off. The display still sleeps, and closing the lid, an explicit sleep or a
//! shutdown still happen; no power setting is changed.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::process::{Child, Command, Stdio};

use crate::farm::Farm;

const LOCK: &str = "sleep-hold.lock";
const TEXT: &str = "sleep-hold";
/// Present: the user said `never`.
const NEVER: &str = "sleep-hold-never";

/// How long after a failure the hold is tried again.
pub const RETRY_MS: u64 = 60_000;

/// Whether simee may keep the host awake.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Setting {
    /// While a device is in use.
    #[default]
    Auto,
    Never,
}

impl Setting {
    pub fn parse(s: &str) -> Option<Setting> {
        [Setting::Auto, Setting::Never].into_iter().find(|x| x.as_str() == s)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Setting::Auto => "auto",
            Setting::Never => "never",
        }
    }
}

/// The setting every process with this farm directory follows.
pub fn setting(farm: &Farm) -> Setting {
    if farm.dir().join(NEVER).exists() { Setting::Never } else { Setting::Auto }
}

pub fn set_setting(farm: &Farm, setting: Setting) -> io::Result<()> {
    let _held = farm.lock()?;
    let path = farm.dir().join(NEVER);
    match setting {
        Setting::Never => fs::write(path, ""),
        Setting::Auto => match fs::remove_file(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        },
    }
}

/// Holds off the host's idle sleep until it drops.
pub trait Assertion: Send {
    /// Why it ended on its own, once it has.
    fn ended(&mut self) -> Option<String>;
}

/// What takes an [`Assertion`]: the host's own tool ([`Tool`]), or a test's fake.
pub trait Backend: Send {
    fn take(&mut self) -> Result<Box<dyn Assertion>, String>;
}

/// macOS's `caffeinate`, systemd's `systemd-inhibit`: a child process that holds the assertion and
/// ends with this one, crash or not (`-w` follows our pid; `cat` ends when our side of its pipe does).
pub struct Tool;

/// The program and arguments that keep a host running `os` awake as long as process `pid` runs.
fn tool(os: &str, pid: u32) -> Option<(&'static str, Vec<String>)> {
    let args = |a: &[&str]| a.iter().map(|s| (*s).to_owned()).collect();
    match os {
        "macos" => Some(("/usr/bin/caffeinate", args(&["-i", "-w", &pid.to_string()]))),
        "linux" => {
            Some(("systemd-inhibit", args(&["--what=idle:sleep", "--who=simee", "--why=a device is in use", "--mode=block", "cat"])))
        }
        _ => None,
    }
}

impl Backend for Tool {
    fn take(&mut self) -> Result<Box<dyn Assertion>, String> {
        let (program, args) = tool(std::env::consts::OS, std::process::id()).ok_or("simee keeps only a Mac or a Linux host awake")?;
        Ok(Box::new(Running::start(program, &args)?))
    }
}

struct Running {
    program: String,
    child: Child,
}

impl Running {
    fn start(program: &str, args: &[String]) -> Result<Running, String> {
        let child = Command::new(program)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("can't run `{program}`: {e}"))?;
        Ok(Running { program: program.to_owned(), child })
    }
}

impl Assertion for Running {
    fn ended(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(format!("`{}` ended ({status})", self.program)),
            Err(e) => Some(format!("`{}`: {e}", self.program)),
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.child.stdin.take());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The process that keeps the host awake, or tries to.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub pid: u32,
    /// Since when (Unix milliseconds); `None` when it couldn't.
    pub since_ms: Option<u64>,
    /// Why it couldn't.
    pub error: Option<String>,
}

impl Status {
    fn render(&self) -> String {
        let mut s = format!("pid={}\n", self.pid);
        if let Some(at) = self.since_ms {
            s.push_str(&format!("since_ms={at}\n"));
        }
        if let Some(e) = &self.error {
            s.push_str(&format!("error={}\n", e.replace('\n', " ")));
        }
        s
    }

    fn parse(text: &str) -> Status {
        let field = |k: &str| text.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('='));
        Status {
            pid: field("pid").and_then(|v| v.parse().ok()).unwrap_or(0),
            since_ms: field("since_ms").and_then(|v| v.parse().ok()),
            error: field("error").map(str::to_owned),
        }
    }
}

/// Who keeps the host awake now, whichever process it is.
pub fn status(farm: &Farm) -> io::Result<Option<Status>> {
    if !farm.dir().join(LOCK).exists() {
        return Ok(None);
    }
    // Under the farm's lock, as `Place::take` is: this look at the place never makes a taker miss it.
    let _held = farm.lock()?;
    let f = OpenOptions::new().read(true).write(true).open(farm.dir().join(LOCK))?;
    match f.try_lock() {
        Ok(()) => {
            let _ = f.unlock();
            Ok(None)
        }
        Err(TryLockError::WouldBlock) => Ok(fs::read_to_string(farm.dir().join(TEXT)).ok().map(|t| Status::parse(&t))),
        Err(TryLockError::Error(e)) => Err(e),
    }
}

/// The one place to keep the host awake from, held until it drops.
struct Place {
    farm: Farm,
    lock: File,
}

impl Place {
    /// `None` while another process has it.
    fn take(farm: &Farm) -> io::Result<Option<Place>> {
        let _held = farm.lock()?;
        let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(farm.dir().join(LOCK))?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Place { farm: farm.clone(), lock })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }

    /// Says what this process does with it. A text that can't be written only hides the hold.
    fn say(&self, status: &Status) {
        let tmp = self.farm.dir().join(format!("{TEXT}.{}", std::process::id()));
        let _ = fs::write(&tmp, status.render()).and_then(|()| fs::rename(&tmp, self.farm.dir().join(TEXT)));
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.farm.dir().join(TEXT));
        let _ = self.lock.unlock();
    }
}

/// This process's part: [`Keeper::look`] now and then, with how many uses it sees.
pub struct Keeper {
    farm: Farm,
    backend: Box<dyn Backend>,
    held: Option<Held>,
}

struct Held {
    /// Dropped first: whoever takes the place next finds this process's assertion gone.
    assertion: Option<Box<dyn Assertion>>,
    /// When to try again, without one.
    retry_ms: u64,
    place: Place,
}

impl Keeper {
    pub fn new(farm: Farm, backend: Box<dyn Backend>) -> Keeper {
        Keeper { farm, backend, held: None }
    }

    /// Holds the host awake while `uses` (devices leased, streams, recordings) is above 0: the first
    /// use takes the assertion and the last one's end drops it. Whether this process holds it now.
    pub fn look(&mut self, uses: usize, now_ms: u64) -> io::Result<bool> {
        if uses == 0 || setting(&self.farm) == Setting::Never {
            self.held = None;
            return Ok(false);
        }
        if self.held.is_none() {
            let Some(place) = Place::take(&self.farm)? else { return Ok(false) };
            self.held = Some(Held { assertion: None, retry_ms: now_ms, place });
        }
        let Some(held) = &mut self.held else { return Ok(false) };
        let error = match &mut held.assertion {
            Some(a) => match a.ended() {
                None => return Ok(true),
                Some(why) => why,
            },
            None if now_ms < held.retry_ms => return Ok(false),
            None => match self.backend.take() {
                Ok(a) => {
                    held.assertion = Some(a);
                    held.place.say(&Status { pid: std::process::id(), since_ms: Some(now_ms), error: None });
                    return Ok(true);
                }
                Err(why) => why,
            },
        };
        held.assertion = None;
        held.retry_ms = now_ms.saturating_add(RETRY_MS);
        held.place.say(&Status { pid: std::process::id(), since_ms: None, error: Some(error) });
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Default)]
    struct State {
        taken: usize,
        live: usize,
        refuse: Option<String>,
        died: bool,
    }

    #[derive(Clone, Default)]
    struct Fake(Arc<Mutex<State>>);

    impl Fake {
        fn state(&self) -> std::sync::MutexGuard<'_, State> {
            self.0.lock().expect("state")
        }

        fn counts(&self) -> (usize, usize) {
            let s = self.state();
            (s.taken, s.live)
        }
    }

    struct FakeAssertion(Fake);

    impl Assertion for FakeAssertion {
        fn ended(&mut self) -> Option<String> {
            self.0.state().died.then(|| "it was killed".to_owned())
        }
    }

    impl Drop for FakeAssertion {
        fn drop(&mut self) {
            self.0.state().live -= 1;
        }
    }

    impl Backend for Fake {
        fn take(&mut self) -> Result<Box<dyn Assertion>, String> {
            let mut s = self.state();
            if let Some(why) = &s.refuse {
                return Err(why.clone());
            }
            s.taken += 1;
            s.live += 1;
            s.died = false;
            drop(s);
            Ok(Box::new(FakeAssertion(self.clone())))
        }
    }

    fn farm(tag: &str) -> (sim_core::scratch::Scratch, Farm) {
        let dir = sim_core::scratch::Scratch::new(&format!("simee-sleep-hold-{tag}"));
        let farm = Farm::at(dir.join("farm"));
        (dir, farm)
    }

    #[test]
    fn the_first_use_takes_it_the_others_share_it_and_the_last_one_drops_it() {
        let ((_dir, farm), fake) = (farm("share"), Fake::default());
        let mut k = Keeper::new(farm.clone(), Box::new(fake.clone()));
        assert!(!k.look(0, 0).expect("look"));
        assert_eq!((fake.counts(), status(&farm).expect("status")), ((0, 0), None));
        for (uses, now) in [(1, 1_000), (2, 2_000), (1, 3_000)] {
            assert!(k.look(uses, now).expect("look"));
            assert_eq!(fake.counts(), (1, 1), "one assertion for {uses}");
            let want = Status { pid: std::process::id(), since_ms: Some(1_000), error: None };
            assert_eq!(status(&farm).expect("status"), Some(want));
        }
        assert!(!k.look(0, 4_000).expect("look"));
        assert_eq!((fake.counts(), status(&farm).expect("status")), ((1, 0), None));
        // The next use takes a new one.
        assert!(k.look(1, 5_000).expect("look"));
        drop(k);
        assert_eq!((fake.counts(), status(&farm).expect("status")), ((2, 0), None), "gone with its keeper");
    }

    #[test]
    fn one_process_holds_it_and_the_next_takes_over() {
        let ((_dir, farm), one, two) = (farm("two"), Fake::default(), Fake::default());
        let mut a = Keeper::new(farm.clone(), Box::new(one.clone()));
        let mut b = Keeper::new(farm.clone(), Box::new(two.clone()));
        assert!(a.look(1, 1_000).expect("a"));
        assert!(!b.look(1, 1_000).expect("b"), "held already");
        assert!(!a.look(0, 2_000).expect("a"));
        assert!(b.look(1, 3_000).expect("b"));
        assert_eq!((one.counts(), two.counts()), ((1, 0), (1, 1)));
        assert_eq!(status(&farm).expect("status").and_then(|s| s.since_ms), Some(3_000));
    }

    #[test]
    fn what_a_crashed_process_left_is_no_hold() {
        let ((_dir, farm), fake) = (farm("crash"), Fake::default());
        fs::create_dir_all(farm.dir()).expect("dir");
        // Its text and lock file are still there; the kernel freed the lock.
        fs::write(farm.dir().join(TEXT), "pid=1\nsince_ms=5\n").expect("text");
        fs::write(farm.dir().join(LOCK), "").expect("lock");
        assert_eq!(status(&farm).expect("status"), None);
        let mut k = Keeper::new(farm.clone(), Box::new(fake));
        assert!(k.look(1, 1_000).expect("look"));
        assert_eq!(status(&farm).expect("status").map(|s| s.pid), Some(std::process::id()));
    }

    #[test]
    fn never_drops_it_at_once_for_every_process() {
        let ((_dir, farm), fake) = (farm("never"), Fake::default());
        let mut k = Keeper::new(farm.clone(), Box::new(fake.clone()));
        assert!(k.look(1, 0).expect("look"));
        assert_eq!(setting(&farm), Setting::Auto);
        set_setting(&farm, Setting::Never).expect("never");
        assert_eq!(setting(&Farm::at(farm.dir())), Setting::Never);
        assert!(!k.look(1, 1_000).expect("look"));
        assert_eq!(fake.counts(), (1, 0));
        for _ in 0..2 {
            set_setting(&farm, Setting::Auto).expect("auto");
        }
        assert!(k.look(1, 2_000).expect("look"));
        assert_eq!(
            [Setting::parse("auto"), Setting::parse("never"), Setting::parse("on")],
            [Some(Setting::Auto), Some(Setting::Never), None]
        );
    }

    #[test]
    fn a_failure_is_reported_and_tried_again_a_minute_later() {
        let ((_dir, farm), fake) = (farm("fails"), Fake::default());
        fake.state().refuse = Some("no such\nprogram".into());
        let mut k = Keeper::new(farm.clone(), Box::new(fake.clone()));
        assert!(!k.look(1, 0).expect("look"));
        let failed = status(&farm).expect("status").expect("says why");
        assert_eq!((failed.since_ms, failed.error.as_deref()), (None, Some("no such program")));
        fake.state().refuse = None;
        assert!(!k.look(1, RETRY_MS - 1).expect("look"), "not yet");
        assert!(k.look(1, RETRY_MS).expect("look"));
        assert_eq!(status(&farm).expect("status").and_then(|s| s.error), None);
        // One that ends on its own is taken again.
        fake.state().died = true;
        assert!(!k.look(1, RETRY_MS + 1).expect("look"));
        assert_eq!(status(&farm).expect("status").and_then(|s| s.error).as_deref(), Some("it was killed"));
        assert!(k.look(1, 2 * RETRY_MS + 1).expect("look"));
        assert_eq!(fake.counts(), (2, 1));
    }

    #[test]
    fn the_tools_hold_off_idle_sleep_and_follow_this_process() {
        let (program, args) = tool("macos", 42).expect("a Mac");
        assert_eq!((program, args.join(" ")), ("/usr/bin/caffeinate", "-i -w 42".to_owned()), "never -d: the display may sleep");
        let (program, args) = tool("linux", 42).expect("Linux");
        assert!(program == "systemd-inhibit" && args[0] == "--what=idle:sleep" && args.last().is_some_and(|a| a == "cat"), "{args:?}");
        assert_eq!(tool("windows", 42), None);
    }

    /// Holds with a real child (`cat`, as `systemd-inhibit` runs it) until it is killed.
    #[cfg(unix)]
    struct Cat(std::path::PathBuf);

    #[cfg(unix)]
    impl Backend for Cat {
        fn take(&mut self) -> Result<Box<dyn Assertion>, String> {
            let held = Running::start("cat", &[])?;
            fs::write(self.0.join("tmp"), held.child.id().to_string())
                .and_then(|()| fs::rename(self.0.join("tmp"), self.0.join("cat")))
                .map_err(|e| e.to_string())?;
            Ok(Box::new(held))
        }
    }

    /// The child half of the next test; a test of its own only when that one starts it.
    #[cfg(unix)]
    #[test]
    fn a_child_keeper_for_the_kill_test() {
        let Some(dir) = std::env::var_os("SIMEE_SLEEP_HOLD_CHILD").map(std::path::PathBuf::from) else { return };
        let mut k = Keeper::new(Farm::at(dir.join("farm")), Box::new(Cat(dir)));
        assert!(k.look(1, 1_000).expect("look"));
        // The parent kills this process; should it not, this ends by itself.
        std::thread::sleep(std::time::Duration::from_secs(60));
    }

    #[cfg(unix)]
    #[test]
    fn a_killed_process_lets_go_and_its_child_ends() {
        let (dir, farm) = farm("killed");
        let mut child = Command::new(std::env::current_exe().expect("exe"))
            .args(["--exact", "sleep_hold::tests::a_child_keeper_for_the_kill_test"])
            .env("SIMEE_SLEEP_HOLD_CHILD", dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("child");
        let wait = |what: &str, done: &dyn Fn() -> bool| {
            let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
            while !done() {
                assert!(std::time::Instant::now() < until, "timed out waiting for {what}");
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let holder = || status(&farm).expect("status").map(|s| s.pid);
        wait("the child to hold", &|| holder() == Some(child.id()));
        let cat = fs::read_to_string(dir.join("cat")).expect("cat's pid");
        child.kill().expect("SIGKILL");
        child.wait().expect("reaped");
        assert_eq!(holder(), None, "the kernel freed its place");
        let alive = || Command::new("kill").args(["-0", &cat]).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        wait("cat to end", &|| !alive());
        // Another process takes over at its next look.
        let mut k = Keeper::new(farm.clone(), Box::new(Fake::default()));
        assert!(k.look(1, 2_000).expect("look"));
    }

    #[cfg(unix)]
    #[test]
    fn a_child_holds_until_it_drops_or_ends() {
        let mut held = Running::start("cat", &[]).expect("cat");
        assert_eq!(held.ended(), None);
        // Our side of its pipe closed, as when this process dies: it ends by itself.
        drop(held.child.stdin.take());
        assert!(held.child.wait().expect("ends").success());
        assert!(held.ended().is_some_and(|why| why.starts_with("`cat` ended")));
        assert!(Running::start("/no/such/program", &[]).is_err());
    }
}
