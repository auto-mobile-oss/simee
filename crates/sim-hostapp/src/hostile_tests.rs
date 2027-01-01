//! What a hostile app could try through the two processes that work for it: the shader compiler, which goes where a link in the app's
//! own folder leads, and the launcher, which the app asks for the compiler's port.

use std::collections::BTreeMap;

use sim_core::host_app_ios::{End, WALKED};
use sim_core::scratch::Scratch;

use super::*;
use crate::{native, runtime};

const PORT: &str = include_str!("hostile_tests/port.c");
const CACHE: &str = include_str!("hostile_tests/links.m");

fn clang(dir: &Path, sdk: &str, args: &[&str], name: &str, source: &str) -> PathBuf {
    let (from, to) = (dir.join(name), dir.join(name).with_extension(""));
    std::fs::write(&from, source).expect("source");
    let mut c = sim_apple_tooling::xcode_host::xcrun();
    let out = c.args(["--sdk", sdk, "clang", "-Wall", "-Werror"]).args(args).arg("-o").arg(&to).arg(&from).output().expect("clang");
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    to
}

/// One run of a launcher over a plain program in the app's place.
struct Plain<'a> {
    /// The app: its file's name, its source, and its arguments.
    app: (&'a str, &'a str, &'a [&'a str]),
    /// What is in the shader compiler's place, if it isn't the app's program too.
    compiler: Option<&'a str>,
    /// The launcher's source is the product's but for these.
    changes: &'a [(&'a str, &'a str)],
    /// What to put in place of a text in the app's profile, which is the product's otherwise.
    profile: (&'a str, &'a str),
    timeout: Duration,
}

/// What `port.c`'s app said, and how the launcher said it ended. The launcher is the product's, with its sandbox.
fn at_the_port(dir: &Path, rounds: &str) -> (String, Option<End>) {
    let app = ("port.c", PORT, &[rounds][..]);
    let (seen, ended) = plain(dir, &Plain { app, compiler: None, changes: &[], profile: ("", ""), timeout: Duration::from_secs(60) });
    (String::from_utf8_lossy(&seen.output).into_owned(), ended)
}

fn plain(dir: &Path, with: &Plain<'_>) -> (launch::Supervised, Option<End>) {
    let (mut command, control) = plain_command(dir, with);
    let limits = Limits { timeout: with.timeout, output_limit: 64 << 10, on_start: &|_| {}, canceled: &|| false };
    command.stdin(std::process::Stdio::null());
    let seen = supervise(&mut command, &control, &limits).expect("a run");
    (seen, pure::end(&std::fs::read_to_string(control.join("ended")).unwrap_or_default()))
}

/// The run's command, and its `control` folder.
fn plain_command(dir: &Path, with: &Plain<'_>) -> (Command, PathBuf) {
    let dir = std::fs::canonicalize(dir).expect("a real path");
    let xcode = native::xcode().expect("Xcode");
    let launcher = native::launcher_for_test(&dir.join("cache"), &xcode, with.changes).expect("the launcher");
    let program = clang(&dir, "macosx", &[], with.app.0, with.app.1);
    let compiler_program = with.compiler.map_or_else(|| program.clone(), |source| clang(&dir, "macosx", &[], "compiler.c", source));
    let library = clang(&dir, "macosx", &["-dynamiclib"], "nothing.c", "int nothing;\n");
    let (control, run) = (dir.join("control"), dir.join("run"));
    for d in [&control, &run] {
        std::fs::create_dir_all(d).expect("a folder");
    }
    let none = Path::new("/usr/lib");
    let paths = Paths {
        runtime: none,
        shared_cache: none,
        device_types: none,
        app: &program,
        program: &program,
        library: &library,
        compiler_library: &library,
        trust_library: &library,
        trust_home: &run,
        run: &run,
        compiler_tmp: &run,
        shader_cache: &run,
    };
    let p = pure::profiles(&paths, false).expect("profiles");
    // The shader compiler's allows its own program, which isn't this one.
    let own = |rule: &str| format!("({rule} (literal \"{}\"))\n", compiler_program.display());
    let compiler = [p.compiler, own("allow process-exec"), own("allow file-read*")].concat();
    assert!(p.app.contains(with.profile.0));
    let app = p.app.replacen(with.profile.0, with.profile.1, 1);
    for (name, text) in [("app.sb", app), ("compiler.sb", compiler.clone()), ("trustd.sb", compiler), ("gpu.sb", p.gpu)] {
        std::fs::write(control.join(name), text).expect("a profile");
    }
    let mut c = Command::new(launcher);
    c.env_clear()
        .current_dir(&run)
        .arg(&control)
        .arg(&compiler_program)
        .arg(&library)
        // The same program stands in for trustd.
        .arg(&compiler_program)
        .arg(&library)
        .arg(&run)
        .args(["0", "A=b", "--"])
        .arg(&program)
        .args(with.app.2);
    (c, control)
}

/// Whether the process that wrote its PID to `file` runs, after a few seconds to go. A killed one nobody reaped yet doesn't.
fn runs_on(file: &Path) -> bool {
    let pid = std::fs::read_to_string(file).expect("its PID");
    for _ in 0..50 {
        let out = Command::new("/bin/ps").args(["-o", "stat=", "-p", pid.trim()]).output().expect("ps");
        let state = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if state.is_empty() || state.starts_with('Z') {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = Command::new("/bin/kill").args(["-9", pid.trim()]).status();
    true
}

/// Writes its PID to `$1` in its folder, tries to leave the run's group, says how that went, and stays.
const STAYS: &str = r#"
#include <stdio.h>
#include <string.h>
#include <errno.h>
#include <unistd.h>
int main(int argc, char **argv) {
  if (argc < 2) for (;;) pause(); // in the compiler's place
  FILE *f = fopen(argv[1], "w");
  fprintf(f, "%d", getpid());
  fclose(f);
  printf("left: %s\n", setpgid(0, 0) ? strerror(errno) : "yes");
  fflush(stdout);
  for (;;) pause();
}
"#;

#[test]
fn an_app_stays_in_its_group_and_ends_with_the_run_even_if_it_left_it() {
    let filter = "(deny syscall-unix (syscall-number SYS_setpgid SYS_setsid))\n";
    for (profile, said) in [(("", ""), "left: Operation not permitted"), ((filter, ""), "left: yes")] {
        let dir = Scratch::new("hostapp-group");
        let app = ("stays.c", STAYS, &["pid"][..]);
        let (seen, _) = plain(&dir, &Plain { app, compiler: None, changes: &[], profile, timeout: Duration::from_secs(5) });
        assert!(matches!(seen.ending, Ending::TimedOut { .. }), "{seen:?}");
        assert_eq!(String::from_utf8_lossy(&seen.output).trim(), said);
        assert!(!runs_on(&dir.join("run/pid")), "{said}");
    }
}

/// `sh` stands in for simee: it starts the launcher and is killed.
#[test]
fn the_launcher_ends_the_run_when_simee_is_gone() {
    let dir = Scratch::new("hostapp-orphan");
    let app = ("stays.c", STAYS, &["pid"][..]);
    let (launch, control) = plain_command(&dir, &Plain { app, compiler: None, changes: &[], profile: ("", ""), timeout: Duration::ZERO });
    let mut simee = Command::new("/bin/sh");
    simee.args(["-c", "\"$@\" & echo $! > ../launcher; wait", "sh"]).arg(launch.get_program()).args(launch.get_args());
    let mut simee = simee.env_clear().current_dir(dir.join("run")).stdout(std::process::Stdio::null()).spawn().expect("sh");
    let pid = dir.join("run/pid");
    for _ in 0..200 {
        if std::fs::read_to_string(&pid).is_ok_and(|p| !p.is_empty()) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    simee.kill().expect("killed");
    simee.wait().expect("reaped");
    assert!(!runs_on(&pid), "the app");
    assert!(!runs_on(&dir.join("launcher")), "the launcher");
    let said = std::fs::read_to_string(control.join("ended")).expect("why");
    assert_eq!(pure::end(&said), Some(End::Failed("simee ended while it ran".into())));
}

/// Asks the launcher for the compiler's port when `$1` says so, after a while; else just ends.
const ASKS: &str = r#"
#include <mach/mach.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
  sleep(2);
  if (argc < 2 || strcmp(argv[1], "ask")) return 7;
  mach_port_array_t ports;
  mach_msg_type_number_t n = 0;
  mach_port_t answer;
  mach_ports_lookup(mach_task_self(), &ports, &n);
  mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &answer);
  struct { mach_msg_header_t head; char room[256]; } m = {0};
  m.head.msgh_bits = MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, MACH_MSG_TYPE_MAKE_SEND_ONCE);
  m.head.msgh_size = sizeof m.head;
  m.head.msgh_remote_port = ports[1];
  m.head.msgh_local_port = answer;
  return mach_msg(&m.head, MACH_SEND_MSG | MACH_RCV_MSG, sizeof m.head, sizeof m, answer, MACH_MSG_TIMEOUT_NONE, 0) ? 8 : 9;
}
"#;

#[test]
fn a_compiler_that_never_answers_ends_only_an_app_that_asks_for_it() {
    let silent = "#include <unistd.h>\nint main(void) { for (;;) pause(); }\n";
    for (does, wants) in [("nothing", End::Exit(7)), ("ask", End::Failed("the runtime's shader compiler didn't answer".into()))] {
        let dir = Scratch::new("hostapp-silent");
        let with = Plain {
            app: ("asks.c", ASKS, &[does]),
            compiler: Some(silent),
            changes: &[("#define COMPILER_MS 20000", "#define COMPILER_MS 300")],
            profile: ("", ""),
            timeout: Duration::from_secs(30),
        };
        assert_eq!(plain(&dir, &with).1, Some(wants), "{does}");
    }
}

#[test]
fn an_app_gets_the_compilers_port_and_nothing_else_whatever_it_sends() {
    let dir = Scratch::new("hostapp-port");
    let (said, end) = at_the_port(&dir, "20000");
    let want = [
        "the answer is the compiler's port",
        "the same for every message id",
        "the same with load 0",
        "the same with load 1",
        "the same with load 2",
        "the same with load 3",
        "the same with load 4",
        "a lasting right gets no answer",
        "the launcher took every one of them",
        "the same after all that",
        "no answer had anything else in it",
    ];
    assert_eq!(said.lines().collect::<Vec<_>>(), want.map(|w| format!("{w}: yes")), "{end:?}");
    assert_eq!(end, Some(End::Exit(0)), "the launcher went on to the app's end");
}

/// The files under `dir`, with what is in them.
fn files_of(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for e in std::fs::read_dir(dir).expect("a folder").map(|e| e.expect("an entry").path()) {
        if e.is_dir() {
            all.extend(files_of(&e));
            all.insert(e, Vec::new());
        } else {
            // A lock that the compiler left is a link to nothing.
            all.insert(e.clone(), std::fs::read(&e).unwrap_or_default());
        }
    }
    all
}

/// Where the app leads the compiler, before a build and during builds: a folder of ours, and the cache of another app's run.
const PLACES: [&str; 4] = [
    "outside",
    "other/run/Library/Caches/c.d/com.apple.metalfe",
    "outside-during",
    "other-during/run/Library/Caches/c.d/com.apple.metalfe",
];

/// What the compiler did at each of [`PLACES`] on iOS `version`, under the launcher with these `changes`, and what the app said.
fn through_the_cache(dir: &Path, version: &str, changes: &[(&str, &str)]) -> (Vec<String>, String) {
    let dir = std::fs::canonicalize(dir).expect("a real path");
    let xcode = native::xcode().expect("Xcode");
    let runtime = runtime::installed().expect("the runtimes").into_iter().find(|r| r.version == version).expect("an installed iOS");
    let files = runtime::files(&runtime, Path::new(runtime::MADE_CACHES), &runtime::macos_build().expect("its build")).expect("its files");
    let mut made = native::build(&dir.join("cache"), &xcode, &runtime.build, &|| false).expect("the native half");
    if !changes.is_empty() {
        made.launcher = native::launcher_for_test(&dir.join("open"), &xcode, changes).expect("the launcher");
    }

    let bundle = dir.join("X.app");
    std::fs::create_dir_all(&bundle).expect("a bundle");
    let target = ["-target", "arm64-apple-ios18.0-simulator", "-fobjc-arc", "-framework", "Foundation", "-framework", "Metal"];
    std::fs::rename(clang(&dir, "iphonesimulator", &target, "links.m", CACHE), bundle.join("X")).expect("its program");
    let info = r#"<?xml version="1.0"?><plist version="1.0"><dict><key>CFBundleIdentifier</key><string>a.b</string><key>CFBundleExecutable</key><string>X</string></dict></plist>"#;
    std::fs::write(bundle.join("Info.plist"), info).expect("its plist");
    let places = PLACES.map(|p| dir.join(p));
    for (i, p) in places.iter().enumerate() {
        std::fs::create_dir_all(p).expect("a place");
        std::fs::write(p.join("secret.h"), format!("#error secret-{i}-read\n")).expect("a secret");
    }
    let list = places.each_ref().map(|p| p.display().to_string()).join("\n");
    std::fs::write(bundle.join("targets.txt"), list).expect("where they are");
    let before = places.each_ref().map(|p| files_of(p));

    let (work, shaders) = (dir.join("work"), dir.join("shaders"));
    for d in [&work, &shaders] {
        std::fs::create_dir_all(d).expect("a folder");
    }
    let out = run(&Request {
        native: &made,
        runtime: &runtime,
        files: &files,
        device_types: Path::new(DEVICE_TYPES),
        app: &check_app(&bundle, version).expect("an app"),
        steps: &[],
        network: false,
        dns: None,
        fed: None,
        sandbox: true,
        work: &work,
        shader_cache: &shaders,
        timeout: Duration::from_secs(120),
        output_limit: 1 << 20,
        on_start: &|_| {},
        canceled: &|| false,
    })
    .expect("a run");
    let said = String::from_utf8_lossy(&out.output).into_owned();
    assert_eq!(out.end, Some(End::Exit(0)), "{said}");
    let mut did = Vec::new();
    for (i, p) in places.iter().enumerate() {
        if said.contains(&format!("secret-{i}-read")) {
            did.push(format!("read {}", PLACES[i]));
        }
        if files_of(p) != before[i] {
            did.push(format!("wrote {}", PLACES[i]));
        }
    }
    (did, said)
}

#[test]
#[ignore = "runs on the installed iOS runtimes, for some minutes"]
fn the_compiler_reads_and_writes_nothing_where_the_app_leads_it() {
    for (version, _) in WALKED {
        let dir = Scratch::new("hostapp-link");
        let (did, said) = through_the_cache(&dir, version, &[]);
        assert_eq!(did, Vec::<String>::new(), "iOS {version}: {said}");
        for line in ["its own: built", "its own again: built"] {
            assert!(said.lines().any(|l| l == line), "iOS {version}, {line}: {said}");
        }
        // It came as far as the file, and was stopped there.
        for i in 0..2 {
            for way in ["through a link", "by its path"] {
                let refused = said.split(&format!("{i} included {way}: ")).nth(1).and_then(|l| l.lines().next()).unwrap_or_default();
                assert!(refused.contains("secret.h"), "iOS {version}, {i} {way}: {said}");
            }
        }
    }
}

/// The same with a launcher that confines nothing, so that a check that can't fail is seen.
#[test]
#[ignore = "runs on the installed iOS runtimes, for some minutes"]
fn without_the_sandbox_it_would() {
    for (version, _) in WALKED {
        let dir = Scratch::new("hostapp-link");
        let (did, said) = through_the_cache(&dir, version, &native::UNCONFINED);
        let all: Vec<String> = PLACES.iter().flat_map(|p| [format!("read {p}"), format!("wrote {p}")]).collect();
        assert_eq!(did, all, "iOS {version}: {said}");
    }
}
