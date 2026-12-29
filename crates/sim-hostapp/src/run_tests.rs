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
    let bin = dir.join("launch");
    write_script(&bin, &format!("CONTROL=$1; RUN=${{1%control}}run\n{script}\n"));
    for f in ["app.dylib", "compiler.dylib"] {
        std::fs::write(dir.join(f), "").expect("a library");
    }
    let types = dir.join("types");
    std::fs::create_dir_all(types.join(format!("{}.simdevicetype", pure::MODEL))).expect("the device type");
    let native = Native { launcher: bin, library: dir.join("app.dylib"), compiler_library: dir.join("compiler.dylib") };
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
        work: &work,
        shader_cache: Path::new("/shaders"),
        timeout,
        output_limit: 4096,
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
#include <signal.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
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
}
"#;

    /// What the program said under the launcher built with `flags`, confined by the profile that `which` picks.
    fn said(dir: &Path, flags: &[&str], network: bool, which: &dyn Fn(pure::Profiles, &Path) -> String) -> String {
        let dir = std::fs::canonicalize(dir).expect("a real path");
        let xcode = native::xcode().expect("Xcode");
        let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, flags).expect("the launcher");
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
            run: &run,
            compiler_tmp: &run,
            shader_cache: &run,
        };
        let profile = control.join("app.sb");
        std::fs::write(&profile, which(pure::profiles(&paths, network).expect("profiles"), &program)).expect("the profile");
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
        c.arg("--confine").arg(profile).args([if network { "1" } else { "0" }, "2"]).args(env).arg("--").arg(&program);
        let out = c.output().expect("a run");
        std::io::stderr().write_all(&out.stderr).expect("stderr");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    #[test]
    fn the_app_is_stopped_from_everything_outside_its_folder() {
        let dir = Scratch::new("hostapp-sandbox");
        let no = "Operation not permitted";
        let want = format!("read: {no}\nwrite: {no}\nown folder: yes\nconnect: {no}\nstart: {no}\nsignal: {no}\n");
        assert_eq!(said(&dir, &[], false, &|p, _| p.app), want);
        // The shader compiler's allows its own program, which isn't this one.
        let compiler =
            |p: pure::Profiles, program: &Path| format!("{}(allow process-exec (literal \"{}\"))\n", p.compiler, program.display());
        assert_eq!(said(&dir, &[], false, &compiler), want, "the shader compiler");
    }

    /// The GPU service's profile, which the launcher takes for itself. It starts no program and reads none, so what tries is let in.
    fn gpu(p: pure::Profiles, program: &Path) -> String {
        let program = program.display();
        format!("{}(allow process-exec (literal \"{program}\"))\n(allow file-read* (literal \"{program}\"))\n", p.gpu)
    }

    #[test]
    fn the_gpu_service_is_stopped_from_everything_but_its_shader_cache() {
        let dir = Scratch::new("hostapp-sandbox");
        let no = "Operation not permitted";
        let want = format!("read: {no}\nwrite: {no}\nown folder: yes\nconnect: {no}\nstart: {no}\nsignal: {no}\n");
        assert_eq!(said(&dir, &[], false, &gpu), want);
    }

    #[test]
    fn without_the_sandbox_each_of_those_works() {
        let dir = Scratch::new("hostapp-sandbox");
        let all = "read: yes\nwrite: yes\nown folder: yes\nconnect: yes\nstart: yes\nsignal: yes\n";
        assert_eq!(said(&dir, &["-DSIMEE_TEST_UNCONFINED"], false, &|p, _| p.app), all);
        assert_eq!(said(&dir, &["-DSIMEE_TEST_UNCONFINED"], false, &gpu), all, "the GPU service");
    }

    #[test]
    fn the_network_switched_on_opens_nothing_else() {
        let dir = Scratch::new("hostapp-sandbox");
        let no = "Operation not permitted";
        let want = format!("read: {no}\nwrite: {no}\nown folder: yes\nconnect: yes\nstart: {no}\nsignal: {no}\n");
        assert_eq!(said(&dir, &[], true, &|p, _| p.app), want);
    }

    #[test]
    fn a_profile_that_stops_nothing_is_noticed() {
        let dir = Scratch::new("hostapp-sandbox");
        let xcode = native::xcode().expect("Xcode");
        let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, &[]).expect("the launcher");
        let profile = dir.join("open.sb");
        for (text, wants) in [
            ("(version 1)(allow default)", "unconfined a file outside the run's folder could be read"),
            ("(version 1)(allow default)(deny file-read-data)", "unconfined the network could be used"),
            (
                "(version 1)(allow default)(deny file-read-data)(deny network*)(deny process-fork)",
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
