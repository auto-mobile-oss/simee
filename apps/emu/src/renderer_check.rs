//! Whether simee's own renderer (the fork's release, `emu_sdk::fork`) runs on this host, asked
//! before a boot commits to it, and Google's in its place when it doesn't (#2102).
//!
//! The asking is done in child processes. A renderer has no teardown: once its library is loaded,
//! and more so once its init failed halfway, its threads, its Vulkan instance and the environment
//! it read stay in the process, so a second renderer is never loaded after a first. It also means
//! everything a boot derives from the renderer's directory (the Vulkan driver, whether it runs
//! without GL, its feature list, its package's revision) is derived once, from the one that runs.
//!
//! Only a renderer nobody named is replaced. One named by `-renderer`, `SIMEE_RENDERER` or
//! `SIMEE_RENDERER_SOURCE` isn't checked here: it loads or it ends the boot with its error.
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use emu_avd::gpu::{Backend, System, resolve_on};
use emu_sdk::fork::{self, Preference};
use emu_sdk::renderer::{self, Choice, Source};

use crate::vkprobe::{self, Verdict};

/// `emu -probe-load <lib64>`: the child that loads a renderer and says whether it could ([`child`]).
pub const FLAG: &str = "-probe-load";

/// How long that child may take. Loading takes well under a second on an idle host; the limit only
/// has to end one that hangs.
const LOAD_TIMEOUT: Duration = Duration::from_secs(60);

/// Google's renderer, to run in place of simee's own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fallback {
    pub lib64: PathBuf,
    /// Which renderer runs and why, for stderr.
    pub notice: String,
}

/// What a [`child`] that loads a renderer found.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Load {
    Loads,
    /// It doesn't, and why: the loader's reason, or how the child died.
    Fails(String),
    /// Nothing: the child couldn't be started, or was still busy at its deadline. That is about the
    /// host, not the renderer.
    NoAnswer,
}

/// What simee's own renderer failed at, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Failure {
    Load(String),
    /// It loads and doesn't start on the host's GPU; how its probe died, when it did.
    Start(Option<String>),
}

/// Whether Google's renderer may run in place of simee's own in a boot. Not on simee's own x86 board
/// (`own_x86_board`), where Google's has never run. And not on a Linux host when `gpu` (`-gpu`) or
/// `config_gpu` (the AVD's `hw.gpu.mode`) asks for lavapipe by name: with Google's that is Google's
/// own lavapipe, which can crash emu late in boot (#4033).
pub fn google_may_run(own_x86_board: bool, gpu: Option<&str>, config_gpu: Option<&str>, host: System) -> bool {
    !own_x86_board && (host != System::Linux || resolve_on(gpu, config_gpu, host).backend != Backend::Lavapipe)
}

/// Google's renderer when a boot from `sdk_root` would load simee's own by default and that one
/// doesn't run here; `None` when the chosen renderer is to be loaded. `host_gpu`: the boot draws on
/// the host's GPU, so the renderer has to start there too, not only load.
pub fn fallback(sdk_root: &Path, host_gpu: bool) -> Option<Fallback> {
    let chosen = renderer::choose_lenient(sdk_root)?;
    let google = renderer::choose_with(sdk_root, None, Preference::Prebuilt).ok().flatten();
    let google = stand_in(&chosen, fork::named(), google)?;
    let failure = why_not(&chosen.lib64, &google.lib64, loads, host_gpu.then_some(vkprobe::moltenvk))?;
    Some(Fallback { notice: notice(&chosen, &google, &failure), lib64: google.lib64 })
}

/// The renderer that may replace `chosen`: `google`, when `chosen` is the fork's and nobody `named`
/// a source. (`google` is what loads with Google's preferred, which is the fork's again where
/// Google's isn't installed.)
fn stand_in(chosen: &Choice, named: Option<Preference>, google: Option<Choice>) -> Option<Choice> {
    google.filter(|g| named.is_none() && chosen.source == Source::Fork && matches!(g.source, Source::SdkPackage | Source::Simee))
}

/// Why `google` runs in place of `fork`; `None` keeps `fork`. `loads` loads a renderer, `starts`
/// (for a boot on the host's GPU) starts it there. Only a renderer that failed is replaced, not one
/// whose check gave no answer. `google` has to pass where `fork` failed: when both fail it is the
/// host, and changing the renderer would only hide that.
fn why_not(fork: &Path, google: &Path, loads: impl Fn(&Path) -> Load, starts: Option<impl Fn(&Path) -> Verdict>) -> Option<Failure> {
    match loads(fork) {
        Load::Loads => {}
        Load::Fails(why) => return (loads(google) == Load::Loads).then_some(Failure::Load(why)),
        Load::NoAnswer => return None,
    }
    let starts = starts?;
    let how = match starts(fork) {
        Verdict::Pass | Verdict::Unclear(_) => return None,
        Verdict::Fail => None,
        Verdict::Died(why) => Some(why),
    };
    (starts(google) == Verdict::Pass).then_some(Failure::Start(how))
}

/// The one line a fallback prints. The benchmarks fail on its first words (scripts/bench/lib.sh and
/// scripts/android-bench.sh): their numbers are simee's own renderer's.
fn notice(chosen: &Choice, google: &Choice, failure: &Failure) -> String {
    let why = match failure {
        Failure::Load(why) => {
            let install = chosen.lib64.parent().unwrap_or(&chosen.lib64).display();
            format!("didn't load: {why}. If that install is damaged, delete {install} and run emu -provision-renderer to install it again")
        }
        Failure::Start(None) => "didn't start on this host's GPU, where Google's does".to_owned(),
        Failure::Start(Some(how)) => format!("didn't start on this host's GPU, where Google's does: its probe {how}"),
    };
    format!("emu: running Google's gfxstream renderer from {} ({}), because simee's own {why}", google.lib64.display(), google.reason)
}

/// Whether the renderer in `lib64` loads, by a child of this emu. A pass is recorded, so later boots
/// don't ask again; a failure is asked again by each boot, which finds a library macOS has been told
/// to allow since.
fn loads(lib64: &Path) -> Load {
    let Ok(exe) = std::env::current_exe() else { return Load::NoAnswer };
    let mut child = Command::new(&exe);
    child.arg(FLAG).arg(lib64);
    let stamp = |p: &Path| std::fs::metadata(p).ok().map(|m| vkprobe::stamp(&m));
    let record = vkprobe::cache_dir().zip(stamp(&lib64.join(renderer::BACKEND))).map(|(d, s)| d.join(format!("renderer-load-{s}")));
    // What this emu looks up in the library is part of the answer, so the record names the emu.
    recorded(record.as_deref().zip(stamp(&exe).as_deref()), || ask(child, LOAD_TIMEOUT))
}

/// `ask`'s answer, unless the record (a file, and what it holds after a pass) already has a pass.
fn recorded(record: Option<(&Path, &str)>, ask: impl FnOnce() -> Load) -> Load {
    if record.is_some_and(|(file, passed)| std::fs::read_to_string(file).is_ok_and(|t| t == passed)) {
        return Load::Loads;
    }
    let answer = ask();
    if let (Load::Loads, Some((file, passed))) = (&answer, record) {
        vkprobe::write_whole(file, passed);
    }
    answer
}

/// Runs a [`child`] for at most `timeout`. One that dies is a failure too: a library with damaged
/// pages kills the process that loads it.
fn ask(mut child: Command, timeout: Duration) -> Load {
    let Ok((mut said, out)) = std::io::pipe() else { return Load::NoAnswer };
    child.stdin(Stdio::null()).stdout(out).stderr(Stdio::null());
    // `run` takes the command, and with it this process's writing end of the pipe.
    match vkprobe::run(child, timeout) {
        Verdict::Pass => Load::Loads,
        Verdict::Fail => {
            let mut text = String::new();
            let _ = said.read_to_string(&mut text);
            Load::Fails(text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it gave no reason").trim().to_owned())
        }
        Verdict::Died(how) => Load::Fails(format!("the process that tried {how}")),
        Verdict::Unclear(_) => Load::NoAnswer,
    }
}

/// Child side of [`loads`]: loads the renderer, finds every function emu calls in it, and says why
/// on stdout when it can't. Ends without the library's static destructors, whose crash would read
/// as the library's failure to load.
pub fn child(lib64: &Path) -> ! {
    let code = match emu_gfxstream::Renderer::load(lib64) {
        Ok(_) => 0,
        Err(e) => {
            println!("{}", e.to_string().replace('\n', " "));
            let _ = std::io::stdout().flush();
            i32::from(vkprobe::PROBE_FAILED)
        }
    };
    emu_hvf::host::exit_now(code)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    const FORK: &str = "/sdk/simee/renderer-fork/simee-1/lib64";
    const GOOGLE: &str = "/sdk/emulator/lib64";

    fn choice(source: Source) -> Choice {
        let lib64 = if source == Source::Fork { FORK } else { GOOGLE };
        Choice { lib64: lib64.into(), source, reason: "the SDK's emulator package, r37.3.10".into(), skipped: Vec::new() }
    }

    #[test]
    fn only_a_fork_nobody_named_is_replaced_and_only_by_googles() {
        let google = || Some(choice(Source::SdkPackage));
        assert_eq!(stand_in(&choice(Source::Fork), None, google()), google());
        assert_eq!(stand_in(&choice(Source::Fork), None, Some(choice(Source::Simee))), Some(choice(Source::Simee)));
        // Asked for by name: it loads or the boot fails.
        assert_eq!(stand_in(&choice(Source::Fork), Some(Preference::Fork), google()), None);
        assert_eq!(stand_in(&choice(Source::Override), None, google()), None);
        // Google's is what loads anyway.
        assert_eq!(stand_in(&choice(Source::SdkPackage), None, google()), None);
        // No Google renderer (arm64 Linux): `choose_with` answers the fork again, or nothing.
        assert_eq!(stand_in(&choice(Source::Fork), None, Some(choice(Source::Fork))), None);
        assert_eq!(stand_in(&choice(Source::Fork), None, None), None);
    }

    #[test]
    fn googles_never_runs_on_simees_own_x86_board_or_on_its_lavapipe() {
        let on = |own, gpu, config, host| google_may_run(own, gpu, config, host);
        for host in [System::Linux, System::MacOs] {
            assert!(on(false, None, None, host) && !on(true, None, None, host), "{host:?}");
        }
        // Named by the flag or the AVD, unless the flag names something else.
        assert!(!on(false, Some("lavapipe"), None, System::Linux));
        assert!(!on(false, None, Some("lavapipe"), System::Linux));
        assert!(on(false, Some("swiftshader"), Some("lavapipe"), System::Linux));
        // The other software modes run SwiftShader with Google's renderer.
        for mode in ["auto", "host", "software", "swangle", "off"] {
            assert!(on(false, Some(mode), None, System::Linux), "{mode}");
        }
        assert!(on(false, Some("lavapipe"), None, System::MacOs), "#4033 is Linux's");
    }

    /// [`why_not`] with the answers of simee's renderer and of Google's, and which were asked to start.
    fn decide(load: [Load; 2], start: Option<[Verdict; 2]>) -> (Option<Failure>, Vec<PathBuf>) {
        let started = RefCell::new(Vec::new());
        let at = |p: &Path| usize::from(p == Path::new(GOOGLE));
        let starts = start.map(|v| {
            let started = &started;
            move |p: &Path| {
                started.borrow_mut().push(p.to_path_buf());
                v[at(p)].clone()
            }
        });
        let why = why_not(Path::new(FORK), Path::new(GOOGLE), |p| load[at(p)].clone(), starts);
        (why, started.into_inner())
    }

    #[test]
    fn googles_runs_when_the_fork_fails_and_googles_does_not() {
        use Load::{Loads, NoAnswer};
        use Verdict::{Fail, Pass};
        let bad = || Load::Fails("missing symbol x".into());
        let died = || Verdict::Died("was killed by signal 11".into());
        let unclear = || Verdict::Unclear("timed out after 60.0 s; killed pid 7".into());
        let ok = || [Loads, Loads];
        let (fork, google) = (PathBuf::from(FORK), PathBuf::from(GOOGLE));
        // It runs: nothing else is asked.
        assert_eq!(decide(ok(), None), (None, vec![]));
        assert_eq!(decide(ok(), Some([Pass, Pass])), (None, vec![fork.clone()]));
        // It doesn't load: never started, and software modes check the load too.
        let failed = Some(Failure::Load("missing symbol x".into()));
        assert_eq!(decide([bad(), Loads], Some([Pass, Pass])), (failed.clone(), vec![]));
        assert_eq!(decide([bad(), Loads], None).0, failed);
        // It loads and doesn't start.
        assert_eq!(decide(ok(), Some([Fail, Pass])), (Some(Failure::Start(None)), vec![fork.clone(), google]));
        assert_eq!(decide(ok(), Some([died(), Pass])).0, Some(Failure::Start(Some("was killed by signal 11".into()))));
        // A check without an answer replaces nothing.
        assert_eq!(decide([NoAnswer, Loads], Some([Fail, Pass])), (None, vec![]));
        assert_eq!(decide(ok(), Some([unclear(), Pass])), (None, vec![fork]));
        // Google's fails too, or gives no answer: the boot goes on as it did.
        for theirs in [bad(), NoAnswer] {
            assert_eq!(decide([bad(), theirs], None).0, None);
        }
        for theirs in [Fail, died(), unclear()] {
            assert_eq!(decide(ok(), Some([Fail, theirs])).0, None);
        }
    }

    #[test]
    fn the_notice_names_the_renderer_that_runs_and_why() {
        let said = |f| notice(&choice(Source::Fork), &choice(Source::SdkPackage), &f);
        let n = said(Failure::Load("missing symbol x".into()));
        assert!(n.starts_with("emu: running Google's gfxstream renderer from /sdk/emulator/lib64 (the SDK's emulator package"), "{n}");
        assert!(n.contains("because simee's own didn't load: missing symbol x. If that install is damaged"), "{n}");
        assert!(n.contains("delete /sdk/simee/renderer-fork/simee-1 and") && !n.contains('\n'), "{n}");
        // A renderer that loads isn't a damaged install.
        for how in [None, Some("was killed by signal 11".to_owned())] {
            let n = said(Failure::Start(how));
            assert!(n.contains("didn't start on this host's GPU") && !n.contains("delete"), "{n}");
        }
    }

    fn sh(body: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(body);
        c
    }

    #[test]
    fn a_child_answers_with_its_status_and_its_last_line() {
        let fails = |why: &str| Load::Fails(why.into());
        assert_eq!(ask(sh("echo chatter"), LOAD_TIMEOUT), Load::Loads);
        let failed = format!("echo chatter; echo 'missing symbol x'; exit {}", vkprobe::PROBE_FAILED);
        assert_eq!(ask(sh(&failed), LOAD_TIMEOUT), fails("missing symbol x"));
        assert_eq!(ask(sh(&format!("exit {}", vkprobe::PROBE_FAILED)), LOAD_TIMEOUT), fails("it gave no reason"));
        // How macOS ends a process that touches a page whose signature is broken.
        assert_eq!(ask(sh("kill -KILL $$"), LOAD_TIMEOUT), fails("the process that tried was killed by signal 9"));
    }

    #[test]
    fn a_child_that_hangs_or_never_starts_is_no_answer() {
        assert_eq!(ask(sh("exec /bin/sleep 10"), Duration::from_millis(300)), Load::NoAnswer);
        assert_eq!(ask(Command::new("/nonexistent/emu"), LOAD_TIMEOUT), Load::NoAnswer);
    }

    #[test]
    fn only_a_pass_is_recorded_and_for_this_emu_alone() {
        let dir = sim_core::scratch::Scratch::new("emu-renderer-check");
        let path = dir.join("cache/renderer-load-1");
        let file = path.as_path();
        for answer in [Load::Fails("blocked".into()), Load::NoAnswer] {
            assert_eq!(recorded(Some((file, "emu-1")), || answer.clone()), answer);
            assert!(!file.exists(), "{answer:?}");
        }
        assert_eq!(recorded(Some((file, "emu-1")), || Load::Loads), Load::Loads);
        assert_eq!(recorded(Some((file, "emu-1")), || panic!("asked again")), Load::Loads);
        // Another emu looks up other functions: it asks for itself.
        assert_eq!(recorded(Some((file, "emu-2")), || Load::NoAnswer), Load::NoAnswer);
        assert_eq!(recorded(None, || Load::Loads), Load::Loads);
    }
}
