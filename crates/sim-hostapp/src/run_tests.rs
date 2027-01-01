use sim_core::scratch::Scratch;
use sim_core::script::write_script;

use super::*;

fn runtime() -> Runtime {
    let json = serde_json::json!({"x": {"identifier": "x", "runtimeIdentifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-2",
        "platformIdentifier": "com.apple.platform.iphonesimulator", "version": "27.2", "build": "24B8117", "state": "Ready"}});
    sim_core::apple_runtime::parse_runtimes(&json.to_string()).expect("a list").remove(0)
}

/// A program for the simulator, by its headers.
fn simulator_program() -> Vec<u8> {
    let words: [u32; 14] = [0xfeed_facf, 0x0100_000c, 0, 2, 1, 24, 0, 0, 0x32, 24, 7, 0, 0, 0];
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

fn made_app(dir: &Path) -> PathBuf {
    let app = dir.join("X.app");
    std::fs::create_dir_all(&app).expect("a bundle");
    let info = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>a.b</string><key>CFBundleExecutable</key><string>X</string></dict></plist>"#;
    std::fs::write(app.join("Info.plist"), info).expect("its plist");
    std::fs::write(app.join("X"), simulator_program()).expect("its program");
    app
}

#[test]
fn an_app_is_checked_before_anything_starts() {
    let dir = Scratch::new("hostapp-app");
    let path = made_app(&dir);
    let app = check_app(&path, "27.2").expect("an app");
    assert_eq!((app.bundle.id.as_str(), app.program.ends_with("X.app/X")), ("a.b", true));

    let mut phone = simulator_program();
    phone[40] = 2;
    std::fs::write(path.join("X"), phone).expect("a phone's");
    let e = check_app(&path, "27.2").expect_err("a phone's build").to_string();
    assert!(e.contains("X.app: it is built for a device"), "{e}");

    let file = dir.join("X.ipa");
    std::fs::write(&file, "PK").expect("a file");
    assert!(check_app(&file, "27.2").expect_err("an .ipa").to_string().contains("isn't a .app directory"));
    assert!(check_app(&dir.join("none.app"), "27.2").expect_err("nothing").to_string().contains("isn't there"));
}

/// A run over a launcher that is `script`, with $CONTROL and $RUN set.
fn go(dir: &Path, script: &str, timeout: Duration) -> Result<Outcome> {
    go_fed(dir, script, timeout, None)
}

/// [`go`], for an app that stays.
fn go_fed(dir: &Path, script: &str, timeout: Duration, fed: Option<&std::fs::File>) -> Result<Outcome> {
    let bin = dir.join("launch");
    write_script(&bin, &format!("CONTROL=$1; RUN=${{1%control}}run\n{script}\n"));
    for f in ["app.dylib", "compiler.dylib"] {
        std::fs::write(dir.join(f), "").expect("a library");
    }
    let types = dir.join("types");
    std::fs::create_dir_all(types.join(format!("{}.simdevicetype", pure::MODEL))).expect("the device type");
    let native = Native {
        launcher: bin,
        library: dir.join("app.dylib"),
        compiler_library: dir.join("compiler.dylib"),
        trust_library: dir.join("trustd.dylib"),
    };
    std::fs::write(dir.join("trustd.dylib"), "").expect("a library");
    let app = check_app(&made_app(dir), "27.2").expect("an app");
    let work = dir.join("work");
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work).expect("a work directory");
    run(&Request {
        native: &native,
        runtime: &runtime(),
        files: &Files { root: "/rt".into(), shared_cache: "/rt/cache".into() },
        device_types: &types,
        app: &app,
        steps: &[Step::Observe, Step::Screenshot(None)],
        network: false,
        dns: None,
        fed,
        sandbox: true,
        work: &work,
        shader_cache: Path::new("/shaders"),
        timeout,
        output_limit: 4096,
        on_start: &|_| {},
        canceled: &|| false,
    })
}

const LONG: Duration = Duration::from_secs(60);

#[test]
fn a_run_gives_the_launcher_its_files_and_reads_what_was_written() {
    let dir = Scratch::new("hostapp-run");
    let script = r#"cat "$RUN/steps.jsonl"; ls "$CONTROL"; env | sort; echo "$@"
echo '{"event":"started","pid":7,"bundle_id":"a.b"}' > "$RUN/results.jsonl"
echo png > "$RUN/step-1.png"; echo 'exit 0' > "$CONTROL/ended""#;
    let out = go(&dir, script, LONG).expect("a run");
    let said = String::from_utf8_lossy(&out.output);
    assert!(said.contains(r#"{"do":"observe"}"#) && said.contains("run/step-1.png"), "{said}");
    assert!(said.contains("app.sb") && said.contains("compiler.sb") && said.contains("gpu.sb"), "{said}");
    assert!(!said.contains("\nHOME="), "the launcher has none of this process's environment: {said}");
    assert!(said.contains(" 0 DYLD_ROOT_PATH=/rt") && said.contains("X.app/X"), "{said}");
    assert_eq!((out.end, out.report.started.map(|s| s.pid)), (Some(End::Exit(0)), Some(7)));
    assert_eq!(read_picture(&dir.join("work"), 1).expect("a picture"), b"png\n");
}

/// Without that the app has no standard input to read, and isn't told to stay.
#[test]
fn an_app_that_stays_is_told_so_and_gets_its_steps_from_the_pipe() {
    let dir = Scratch::new("hostapp-run");
    let script = r#"echo "$@" | grep -c SIMEE_KEPT=1; cat; echo 'exit 0' > "$CONTROL/ended""#;
    let (theirs, ours) = emu_hostart::feed::pipe().expect("a pipe");
    assert!(emu_hostart::feed::send(&ours, "a step", &|| false).expect("sent"));
    drop(ours);
    let out = go_fed(&dir, script, LONG, Some(&theirs)).expect("a run");
    assert_eq!(String::from_utf8_lossy(&out.output), "1\na step\n");
    let out = go(&dir, script, LONG).expect("a run");
    assert_eq!(String::from_utf8_lossy(&out.output), "0\n");
    let work = Path::new("/w");
    assert_eq!(results(work), Path::new("/w/run/results.jsonl"));
    assert!(step_line(work, 7, &Step::Screenshot(None)).contains("/w/run/step-7.png"));
}

#[test]
fn the_shader_compilers_cache_is_in_its_own_folder_whatever_the_app_is_called() {
    let dir = Scratch::new("hostapp-run");
    go(&dir, "echo 'exit 0' > \"$CONTROL/ended\"", LONG).expect("a run");
    let link = |work: &Path, id: &str| work.join("run/Library/Caches").join(id).join("com.apple.metalfe");
    let to = std::fs::read_link(link(&dir.join("work"), "a.b")).expect("a link");
    assert_eq!(to, std::fs::canonicalize(dir.join("work")).expect("the run's").join("compiler/com.apple.metalfe"));
    assert!(to.is_dir());

    let other = dir.join("other");
    for id in ["../../../../out", "..", ".hidden", "a/b", "a b"] {
        module_cache(&other.join("run"), &other.join("compiler"), id).expect("left out");
        assert!(!other.exists() && !dir.join("out").exists(), "{id}");
    }
}

#[test]
fn a_missing_name_and_a_broken_sandbox_are_errors_that_say_so() {
    let dir = Scratch::new("hostapp-run");
    let of = |script: &str| go(&dir, script, LONG).expect_err("no run");
    let e = of("echo 'unavailable init_with_xpc_connection' > \"$CONTROL/ended\"");
    assert!(matches!(&e, Error::Unavailable(t) if t.contains("`init_with_xpc_connection`") && t.contains("iOS 27.2 (24B8117)")), "{e}");
    let e = of("echo 'unconfined the network could be used' > \"$CONTROL/ended\"");
    assert!(matches!(&e, Error::Unconfined(t) if t == "the network could be used"), "{e}");
    let e = of(r#"echo '{"event":"unavailable","name":"-[CAContext x]"}' > "$RUN/results.jsonl"; echo 'exit 0' > "$CONTROL/ended""#);
    assert!(matches!(&e, Error::Unavailable(t) if t.contains("this iOS has no `-[CAContext x]`")), "{e}");
}

/// What the app did before stays in the answer.
#[test]
fn a_run_that_failed_after_the_app_started_keeps_its_steps() {
    let dir = Scratch::new("hostapp-run");
    let failed = "echo 'failed the runtime'\\''s shader compiler didn'\\''t answer' > \"$CONTROL/ended\"; exit 1";
    let e = go(&dir, failed, LONG).expect_err("not started").to_string();
    assert!(e.contains("the app didn't start: the runtime's shader compiler didn't answer"), "{e}");
    let started = r#"printf '{"event":"started","pid":7}\n{"event":"step","ok":true,"texts":["a"]}\n' > "$RUN/results.jsonl""#;
    let out = go(&dir, &format!("{started}\n{failed}"), LONG).expect("what it did");
    assert_eq!((out.report.steps.len(), out.report.status(&out.ending, out.end.as_ref(), 2)), (1, "crash"));
    let e = out.report.error(&out.ending, out.end.as_ref(), &["observe".into(), "tap B".into()]).expect("why");
    assert_eq!(e, "the run was ended in step 2 (`tap B`): the runtime's shader compiler didn't answer");
}

/// A process that isn't the one the launcher wrote down is left alone, whatever its PID.
#[test]
fn only_the_process_that_was_written_down_is_ended() {
    let mut other = Command::new("sleep").arg("60").spawn().expect("sleep");
    let pid = i32::try_from(other.id()).expect("a pid");
    for named in ["".to_owned(), "x y".into(), pid.to_string(), format!("{pid} 1"), "0 0".into(), "-1 0".into()] {
        end_app(&named);
    }
    std::thread::sleep(Duration::from_millis(100));
    assert!(other.try_wait().expect("asked").is_none());
    if let Some(start) = start_of(pid) {
        end_app(&format!("{pid} {start}"));
    } else {
        other.kill().expect("killed");
    }
    assert!(!other.wait().expect("reaped").success());
}

#[test]
fn a_deadline_ends_the_processes() {
    let dir = Scratch::new("hostapp-run");
    let out = go(&dir, "sleep 60", Duration::from_millis(300)).expect("a run");
    assert!(matches!(out.ending, Ending::TimedOut { .. }), "{:?}", out.ending);
    assert_eq!(out.report.status(&out.ending, out.end.as_ref(), 2), "timeout");
}

#[test]
fn a_link_left_as_a_picture_isnt_followed() {
    let dir = Scratch::new("hostapp-run");
    let out = go(&dir, "ln -s /etc/hosts \"$RUN/step-1.png\"; echo 'exit 0' > \"$CONTROL/ended\"", LONG);
    out.expect("a run");
    assert!(read_picture(&dir.join("work"), 1).is_err());
}

/// The launcher's own sandbox (`native/launch.c`), over a program that tries what a hostile app would. Each thing it is stopped
/// from is tried again with a launcher built to confine nothing, so that a check that can't fail is seen.
#[cfg(target_os = "macos")]
mod sandbox {
    use std::io::Write as _;

    use super::*;
    use crate::native;

    /// Says of each thing whether it could do it.
    const TRIES: &str = r#"
#include <arpa/inet.h>
#include <errno.h>
#include <fcntl.h>
#include <libproc.h>
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/sysctl.h>
#include <unistd.h>
static void say(const char *what, int could) { printf("%s: %s\n", what, could ? "yes" : strerror(errno)); }
int main(void) {
  say("read", open(getenv("SECRET"), O_RDONLY) >= 0);
  say("write", open(getenv("OUTSIDE"), O_WRONLY | O_CREAT, 0600) >= 0);
  say("own folder", open(getenv("INSIDE"), O_WRONLY | O_CREAT, 0600) >= 0);
  struct sockaddr_in to = {.sin_len = sizeof to, .sin_family = AF_INET, .sin_port = htons(atoi(getenv("PORT")))};
  to.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  say("connect", !connect(socket(AF_INET, SOCK_STREAM, 0), (struct sockaddr *)&to, sizeof to));
  pid_t p; char *args[] = {"/usr/bin/true", 0}, *none[] = {0};
  errno = posix_spawn(&p, args[0], 0, 0, args, none);
  say("start", !errno);
  say("signal", !kill(getppid(), 0));
  say("leave its group", !setpgid(0, 0));
  size_t n = 0;
  int all[] = {CTL_KERN, KERN_PROC, KERN_PROC_ALL}, me[] = {CTL_KERN, KERN_PROC, KERN_PROC_PID, getpid()};
  char path[4096];
  say("list processes", !sysctl(all, 3, 0, &n, 0, 0) && n);
  say("look at a process", proc_pidpath(getppid(), path, sizeof path) > 0);
  say("look at itself", !sysctl(me, 4, 0, &n, 0, 0) && proc_pidpath(getpid(), path, sizeof path) > 0);
}
"#;

    /// What the program said under the launcher with these `changes`, confined by the profile that `which` picks.
    fn said(dir: &Path, changes: &[(&str, &str)], mode: &str, which: &dyn Fn(pure::Profiles, &Path) -> String) -> String {
        let dir = std::fs::canonicalize(dir).expect("a real path");
        let xcode = native::xcode().expect("Xcode");
        let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, changes).expect("the launcher");
        let (source, program) = (dir.join("tries.c"), dir.join("tries"));
        std::fs::write(&source, TRIES).expect("source");
        let built = (xcode.xcrun)().args(["--sdk", "macosx", "clang", "-o"]).arg(&program).arg(&source).status().expect("clang");
        assert!(built.success());
        let (run, control) = (dir.join("run"), dir.join("control"));
        std::fs::create_dir_all(&run).expect("the run's folder");
        std::fs::create_dir_all(&control).expect("the launcher's folder");
        let paths = Paths {
            runtime: Path::new("/usr/lib"),
            shared_cache: Path::new("/usr/lib"),
            device_types: Path::new("/usr/lib"),
            app: &program,
            program: &program,
            library: &program,
            compiler_library: &program,
            trust_library: &program,
            trust_home: &run,
            run: &run,
            compiler_tmp: &run,
            shader_cache: &run,
        };
        let profile = control.join("app.sb");
        std::fs::write(&profile, which(pure::profiles(&paths, mode == "1").expect("profiles"), &program)).expect("the profile");
        std::fs::write(dir.join("secret"), "x").expect("a file outside");
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("its address").port();
        let env = [
            format!("SECRET={}", dir.join("secret").display()),
            format!("OUTSIDE={}", dir.join("outside").display()),
            format!("INSIDE={}", run.join("inside").display()),
            format!("PORT={port}"),
        ];
        // 2: where it says why it doesn't start the program.
        let mut c = Command::new(launcher);
        c.arg("--confine").arg(profile).args([mode, "2"]).args(env).arg("--").arg(&program);
        let out = c.output().expect("a run");
        std::io::stderr().write_all(&out.stderr).expect("stderr");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    /// What it says when each thing it may not do answers `no`.
    fn stopped(no: &str) -> String {
        format!(
            "read: {no}\nwrite: {no}\nown folder: yes\nconnect: {no}\nstart: {no}\nsignal: {no}\nleave its group: {no}\nlist processes: {no}\nlook at a process: {no}\nlook at itself: yes\n"
        )
    }

    #[test]
    fn the_app_is_stopped_from_everything_outside_its_folder() {
        let dir = Scratch::new("hostapp-sandbox");
        let want = stopped("Operation not permitted");
        assert_eq!(said(&dir, &[], "0", &|p, _| p.app), want);
        // The shader compiler's allows its own program, which isn't this one.
        let compiler =
            |p: pure::Profiles, program: &Path| format!("{}(allow process-exec (literal \"{}\"))\n", p.compiler, program.display());
        assert_eq!(said(&dir, &[], "0", &compiler), want, "the shader compiler");
    }

    /// The GPU service's profile, which the launcher takes for itself. It starts no program and reads none, so what tries is let in.
    fn gpu(p: pure::Profiles, program: &Path) -> String {
        let program = program.display();
        format!("{}(allow process-exec (literal \"{program}\"))\n(allow file-read* (literal \"{program}\"))\n", p.gpu)
    }

    #[test]
    fn the_gpu_service_is_stopped_from_everything_but_its_shader_cache() {
        let dir = Scratch::new("hostapp-sandbox");
        let want = stopped("Operation not permitted");
        assert_eq!(said(&dir, &[], "0", &gpu), want);
    }

    #[test]
    fn without_the_sandbox_each_of_those_works() {
        let dir = Scratch::new("hostapp-sandbox");
        let all = stopped("yes");
        assert_eq!(said(&dir, &native::UNCONFINED, "0", &|p, _| p.app), all);
        assert_eq!(said(&dir, &native::UNCONFINED, "0", &gpu), all, "the GPU service");
    }

    /// What a caller that runs the app without its sandbox gets (`pure::launch_mode`).
    #[test]
    fn an_app_run_without_its_sandbox_reads_outside_its_folder() {
        let dir = Scratch::new("hostapp-sandbox");
        assert_eq!(said(&dir, &[], "open", &|p, _| p.app), stopped("yes"));
        let offline = stopped("yes").replace("connect: yes", "connect: Operation not permitted");
        assert_eq!(said(&dir, &[], "offline", &|_, _| pure::OFFLINE.into()), offline);
    }

    #[test]
    fn the_network_switched_on_opens_nothing_else() {
        let dir = Scratch::new("hostapp-sandbox");
        let want = stopped("Operation not permitted").replace("connect: Operation not permitted", "connect: yes");
        assert_eq!(said(&dir, &[], "1", &|p, _| p.app), want);
    }

    /// The launcher's own five tries, each with a profile that stops the ones before it. What else a profile has to stop
    /// (`stopped` above) isn't tried at a run.
    #[test]
    fn a_profile_that_leaves_one_of_the_launchers_tries_open_is_noticed() {
        let dir = Scratch::new("hostapp-sandbox");
        let xcode = native::xcode().expect("Xcode");
        let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, &[]).expect("the launcher");
        let profile = dir.join("open.sb");
        for (text, wants) in [
            ("(version 1)(allow default)", "unconfined a file outside the run's folder could be read"),
            ("(version 1)(allow default)(deny file-read-data)", "unconfined a file outside the run's folder could be written"),
            ("(version 1)(allow default)(deny file-read-data)(deny file-write*)", "unconfined the network could be used"),
            (
                "(version 1)(allow default)(deny file-read-data)(deny file-write*)(deny network*)",
                "unconfined another program could be started",
            ),
            (
                "(version 1)(allow default)(deny file-read-data)(deny file-write*)(deny network*)(deny process-fork)",
                "unconfined the process that started it could be signaled",
            ),
            ("(version 1)(no such thing)", "unconfined the profile didn't load"),
        ] {
            std::fs::write(&profile, text).expect("a profile");
            let mut c = Command::new(&launcher);
            c.arg("--confine").arg(&profile).args(["0", "2", "A=b", "--", "/usr/bin/true"]);
            let err = String::from_utf8_lossy(&c.output().expect("a run").stderr).into_owned();
            assert!(err.contains(wants), "{text}: {err}");
        }
    }
}
