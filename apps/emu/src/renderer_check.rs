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

/// Google's renderer when a boot from `sdk_root` would load simee's own by default and that one
/// doesn't run here; `None` when the chosen renderer is to be loaded. `host_gpu`: the boot draws on
/// the host's GPU, so the renderer has to start there too, not only load.
pub fn fallback(sdk_root: &Path, host_gpu: bool) -> Option<Fallback> {
    let chosen = renderer::choose_lenient(sdk_root)?;
    let google = renderer::choose_with(sdk_root, None, Preference::Prebuilt).ok().flatten();
    let google = stand_in(&chosen, fork::named(), google)?;
    let why = why_not(&chosen.lib64, &google.lib64, loads, host_gpu.then_some(vkprobe::moltenvk))?;
    Some(Fallback { notice: notice(&chosen, &google, &why), lib64: google.lib64 })
}

/// The renderer that may replace `chosen`: `google`, when `chosen` is the fork's and nobody `named`
/// a source. (`google` is what loads with Google's preferred, which is the fork's again where
/// Google's isn't installed.)
fn stand_in(chosen: &Choice, named: Option<Preference>, google: Option<Choice>) -> Option<Choice> {
    google.filter(|g| named.is_none() && chosen.source == Source::Fork && matches!(g.source, Source::SdkPackage | Source::Simee))
}

/// Why `google` runs in place of `fork`; `None` keeps `fork`. `loads` loads a renderer, `starts`
/// (for a boot on the host's GPU) starts it there. `google` has to pass where `fork` failed: when
/// both fail it is the host, and changing the renderer would only hide that.
fn why_not(
    fork: &Path,
    google: &Path,
    loads: impl Fn(&Path) -> Result<(), String>,
    starts: Option<impl Fn(&Path) -> Verdict>,
) -> Option<String> {
    if let Err(why) = loads(fork) {
        return loads(google).is_ok().then(|| format!("didn't load: {why}"));
    }
    let starts = starts?;
    let why = match starts(fork) {
        Verdict::Pass => return None,
        Verdict::Fail => "didn't start on this host's GPU, where Google's does".to_owned(),
        Verdict::Unclear(why) => format!("didn't start on this host's GPU, where Google's does: its probe {why}"),
    };
    (starts(google) == Verdict::Pass).then_some(why)
}

/// The one line a fallback prints.
fn notice(chosen: &Choice, google: &Choice, why: &str) -> String {
    let install = chosen.lib64.parent().unwrap_or(&chosen.lib64).display();
    format!(
        "emu: running Google's gfxstream renderer from {} ({}), because simee's own {why}. To install simee's again, delete {install} \
         and run emu -provision-renderer; {}=prebuilt keeps Google's without this check",
        google.lib64.display(),
        google.reason,
        fork::SOURCE_ENV
    )
}

/// Whether the renderer in `lib64` loads, by a child of this emu; the error says why not. A pass is
/// recorded, so later boots don't ask again; a failure is asked again by each boot, which finds a
/// library macOS has been told to allow since.
fn loads(lib64: &Path) -> Result<(), String> {
    // Without its own path emu has no child to ask, and the boot finds out.
    let Ok(exe) = std::env::current_exe() else { return Ok(()) };
    let mut child = Command::new(&exe);
    child.arg(FLAG).arg(lib64);
    let stamp = |p: &Path| std::fs::metadata(p).ok().map(|m| vkprobe::stamp(&m));
    let record = vkprobe::cache_dir().zip(stamp(&lib64.join(renderer::BACKEND))).map(|(d, s)| d.join(format!("renderer-load-{s}")));
    // What this emu looks up in the library is part of the answer, so the record names the emu.
    recorded(record.as_deref().zip(stamp(&exe).as_deref()), || ask(child, LOAD_TIMEOUT))
}

/// `ask`'s answer, unless the record (a file, and what it holds after a pass) already has a pass.
fn recorded(record: Option<(&Path, &str)>, ask: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    if record.is_some_and(|(file, passed)| std::fs::read_to_string(file).is_ok_and(|t| t == passed)) {
        return Ok(());
    }
    ask()?;
    if let Some((file, passed)) = record {
        vkprobe::write_whole(file, passed);
    }
    Ok(())
}

/// Runs a [`child`] for at most `timeout`. The error is the reason it printed, or how it ended: a
/// library with damaged pages kills the process that loads it.
fn ask(mut child: Command, timeout: Duration) -> Result<(), String> {
    let Ok((mut said, out)) = std::io::pipe() else { return Ok(()) };
    child.stdin(Stdio::null()).stdout(out).stderr(Stdio::null());
    // `run` takes the command, and with it this process's writing end of the pipe.
    match vkprobe::run(child, timeout) {
        Verdict::Pass => Ok(()),
        Verdict::Fail => {
            let mut text = String::new();
            let _ = said.read_to_string(&mut text);
            Err(text.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("it gave no reason").trim().to_owned())
        }
        Verdict::Unclear(why) => Err(format!("the process that tried {why}")),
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

    /// [`why_not`] with each renderer's answers, and which of them were asked to start.
    fn decide(load: [Result<(), &str>; 2], start: Option<[Verdict; 2]>) -> (Option<String>, Vec<PathBuf>) {
        let started = RefCell::new(Vec::new());
        let at = |p: &Path| usize::from(p == Path::new(GOOGLE));
        let starts = start.map(|v| {
            let started = &started;
            move |p: &Path| {
                started.borrow_mut().push(p.to_path_buf());
                v[at(p)].clone()
            }
        });
        let why = why_not(Path::new(FORK), Path::new(GOOGLE), |p| load[at(p)].map_err(str::to_owned), starts);
        (why, started.into_inner())
    }

    #[test]
    fn googles_runs_when_the_fork_fails_and_googles_does_not() {
        use Verdict::{Fail, Pass};
        let unclear = || Verdict::Unclear("was killed by signal 11".into());
        let ok = [Ok(()), Ok(())];
        let (fork, google) = (PathBuf::from(FORK), PathBuf::from(GOOGLE));
        // It runs: nothing else is asked.
        assert_eq!(decide(ok, None), (None, vec![]));
        assert_eq!(decide(ok, Some([Pass, Pass])), (None, vec![fork.clone()]));
        // It doesn't load: never started.
        let (why, started) = decide([Err("missing symbol stream_renderer_init"), Ok(())], Some([Pass, Pass]));
        assert_eq!((why.as_deref(), started), (Some("didn't load: missing symbol stream_renderer_init"), vec![]));
        assert!(decide([Err("bad"), Ok(())], None).0.is_some(), "software modes check the load too");
        // It loads and doesn't start.
        assert_eq!(decide(ok, Some([Fail, Pass])).1, [fork, google]);
        assert!(decide(ok, Some([Fail, Pass])).0.is_some_and(|w| w.contains("didn't start")));
        assert!(decide(ok, Some([unclear(), Pass])).0.is_some_and(|w| w.contains("signal 11")));
        // Google's fails too: the host's fault, and the boot goes on as it did.
        assert_eq!(decide([Err("bad"), Err("bad")], None).0, None);
        for theirs in [Fail, unclear()] {
            assert_eq!(decide(ok, Some([Fail, theirs])).0, None);
        }
    }

    #[test]
    fn the_notice_names_the_renderer_that_runs_and_why() {
        let n = notice(&choice(Source::Fork), &choice(Source::SdkPackage), "didn't load: missing symbol x");
        assert!(n.starts_with("emu: running Google's gfxstream renderer from /sdk/emulator/lib64 (the SDK's emulator package"), "{n}");
        assert!(n.contains("because simee's own didn't load: missing symbol x."), "{n}");
        assert!(n.contains("delete /sdk/simee/renderer-fork/simee-1 and") && !n.contains('\n'), "{n}");
    }

    fn sh(body: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.arg("-c").arg(body);
        c
    }

    #[test]
    fn a_child_answers_with_its_status_and_its_last_line() {
        assert_eq!(ask(sh("echo chatter"), LOAD_TIMEOUT), Ok(()));
        let failed = format!("echo chatter; echo 'missing symbol x'; exit {}", vkprobe::PROBE_FAILED);
        assert_eq!(ask(sh(&failed), LOAD_TIMEOUT), Err("missing symbol x".into()));
        assert_eq!(ask(sh(&format!("exit {}", vkprobe::PROBE_FAILED)), LOAD_TIMEOUT), Err("it gave no reason".into()));
        // How macOS ends a process that touches a page whose signature is broken.
        let killed = ask(sh("kill -KILL $$"), LOAD_TIMEOUT).expect_err("killed");
        assert!(killed.contains("signal 9"), "{killed}");
        let hung = ask(sh("exec /bin/sleep 10"), Duration::from_millis(300)).expect_err("hung");
        assert!(hung.contains("timed out"), "{hung}");
    }

    #[test]
    fn a_pass_is_recorded_for_this_emu_and_a_failure_never_is() {
        let dir = sim_core::scratch::Scratch::new("emu-renderer-check");
        let path = dir.join("cache/renderer-load-1");
        let file = path.as_path();
        let never = || -> Result<(), String> { panic!("asked again") };
        assert_eq!(recorded(Some((file, "emu-1")), || Err("blocked".into())), Err("blocked".into()));
        assert!(!file.exists());
        assert_eq!(recorded(Some((file, "emu-1")), || Ok(())), Ok(()));
        assert_eq!(recorded(Some((file, "emu-1")), never), Ok(()));
        // Another emu looks up other functions: it asks for itself.
        assert_eq!(recorded(Some((file, "emu-2")), || Err("missing symbol y".into())), Err("missing symbol y".into()));
        assert_eq!(recorded(None, || Ok(())), Ok(()));
    }
}
