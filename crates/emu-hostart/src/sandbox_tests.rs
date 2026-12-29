use sim_core::scratch::Scratch;
use sim_core::script::write_script;

use super::*;

fn never() -> bool {
    false
}

/// A `sandbox-exec` that does `script`; its arguments are `-p PROFILE COMMAND...`.
fn fake(dir: &Path, script: &str) -> Sandbox {
    let program = dir.join("sandbox-exec");
    write_script(&program, script);
    Sandbox::at(program).expect("there")
}

#[test]
fn threads_that_confine_at_once_each_get_a_folder_of_their_own() {
    let dir = Scratch::new("emu-hostart-sandbox-at-once");
    let (threads, each) = (16, 50);
    let start = std::sync::Barrier::new(threads);
    let made: Vec<PathBuf> = std::thread::scope(|s| {
        let make = || {
            start.wait();
            // Each at its first name: with no second try, two equal names would be an error.
            let one = || {
                let mut names = 0;
                let made = fresh(&dir, || {
                    names += 1;
                    test_name()
                });
                assert_eq!(names, 1, "{made:?}");
                made.expect("a folder")
            };
            (0..each).map(|_| one()).collect::<Vec<_>>()
        };
        let all: Vec<_> = (0..threads).map(|_| s.spawn(make)).collect();
        all.into_iter().flat_map(|t| t.join().expect("a thread")).collect()
    });
    let different: std::collections::HashSet<_> = made.iter().collect();
    assert_eq!((made.len(), different.len()), (threads * each, threads * each));
}

#[test]
fn a_folder_that_is_there_already_is_left_alone() {
    let dir = Scratch::new("emu-hostart-sandbox-taken");
    for taken in ["0", "1"] {
        std::fs::create_dir(dir.join(taken)).expect("dir");
        std::fs::write(dir.join(taken).join("file"), "another run's\n").expect("file");
    }
    let mut n = 0..;
    let made = fresh(&dir, || n.next().map_or_else(String::new, |i: u32| i.to_string())).expect("the next free name");
    assert_eq!(made, dir.join("2"));
    assert_eq!(std::fs::read_dir(&made).expect("made").count(), 0);
    // A few names, not for ever; the error names the folder.
    let mut asked = 0;
    let e = fresh(&dir, || {
        asked += 1;
        "0".to_owned()
    });
    let e = e.expect_err("taken").to_string();
    assert!(e.contains(&dir.join("0").display().to_string()), "{e}");
    assert_eq!(asked, 8);
    assert_eq!(std::fs::read_to_string(dir.join("0/file")).expect("still there"), "another run's\n");
}

#[test]
fn a_run_that_cant_be_confined_is_refused_with_the_way_out() {
    let dir = Scratch::new("emu-hostart-sandbox");
    let inner = Command::new("/bin/sh");
    let go = |s: &Sandbox| s.confine(&inner, &dir, &[], &never).expect_err("refused").to_string();
    let e = go(&fake(&dir, "echo 'sandbox_apply: Operation not permitted' >&2; exit 71\n"));
    assert!(e.contains("isn't started") && e.contains("sandbox_apply") && e.contains("--no-sandbox"), "{e}");
    let e = go(&fake(&dir, "shift 2\nexec \"$@\"\n"));
    assert!(e.contains("ran a program it was told not to"), "one that confines nothing: {e}");
    let e = Sandbox::at(dir.join("none")).expect_err("missing").to_string();
    assert!(e.contains("isn't there") && e.contains("--no-sandbox"), "{e}");
    if cfg!(target_os = "macos") {
        assert!(Sandbox::of_host().is_ok());
    } else if let Err(e) = Sandbox::of_host() {
        assert!(e.to_string().contains("--no-sandbox"), "a refusal says the way out: {e}");
    }
}

/// Each look ends only once the other has started.
#[test]
fn the_two_looks_run_at_once() {
    let dir = Scratch::new("emu-hostart-sandbox-both");
    let both = r#"cd "$(dirname "$0")"
for last in "$@"; do :; done
case "$last" in */env) mine=env other=true code=0;; *) mine=true other=env code=1;; esac
: > "started-$mine"
n=0
while [ ! -e "started-$other" ]; do n=$((n + 1)); [ $n -lt 1000 ] || exit 9; sleep 0.01; done
exit $code
"#;
    fake(&dir, both).confine(&Command::new("/bin/sh"), &dir, &[], &never).expect("both looks passed");
}

/// Only the caller's own thread knows that its call was canceled.
#[test]
fn a_cancel_ends_both_looks() {
    let dir = Scratch::new("emu-hostart-sandbox-cancel");
    let one_stays = r#"for last in "$@"; do :; done
case "$last" in */env) exit 0;; esac
: > "$(dirname "$0")/started"
exec sleep 15
"#;
    let caller = std::thread::current().id();
    let canceled = || std::thread::current().id() == caller && dir.join("started").exists();
    let started = std::time::Instant::now();
    let _ = fake(&dir, one_stays).confine(&Command::new("/bin/sh"), &dir, &[], &canceled);
    assert!(dir.join("started").exists() && started.elapsed() < Duration::from_secs(10), "{:?}", started.elapsed());
}

#[test]
fn a_path_cant_add_to_the_profile() {
    let dir = Scratch::new("emu-hostart-sandbox-path");
    let odd = dir.join("a\") (allow network*) (\"b\\");
    std::fs::create_dir(&odd).expect("dir");
    let text = profile(Path::new("/bin/sh"), Path::new("/run"), std::slice::from_ref(&odd)).expect("quoted");
    assert!(text.contains(r#"/a\") (allow network*) (\"b\\"))"#), "{text}");
    assert!(profile(Path::new("/bin/sh"), Path::new("/a\nb"), &[]).is_err());
    assert!(profile(Path::new("/a=b/sh"), Path::new("/run"), &[]).is_err());
    assert!(profile(Path::new("/bin/sh"), Path::new("/run"), &[dir.join("none")]).is_err(), "what isn't there can't be allowed");
}

/// The host's own sandbox, on a shell that tries what an app might; every builtin, since it may start nothing.
#[cfg(target_os = "macos")]
#[test]
fn a_confined_process_keeps_to_its_folder() {
    let dir = Scratch::new("emu-hostart-sandbox-real");
    let (run, outside, given) = (dir.join("run"), dir.join("outside"), dir.join("given"));
    for d in [&run, &outside, &given] {
        std::fs::create_dir(d).expect("dir");
        std::fs::write(d.join("file"), "text\n").expect("file");
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listens");
    let script = r#"
try() { if eval "$2" 2>/dev/null; then echo "$1 yes"; else echo "$1 no"; fi; }
try write-run 'echo x > "$RUN/new"'
try write-tmp 'echo x > "$TMPDIR/new"'
try read-given 'read l < "$GIVEN/file"'
try write-given 'echo x > "$GIVEN/new"'
try read-outside 'read l < "$OUTSIDE/file"'
try write-outside 'echo x > "$OUTSIDE/new"'
try hosts 'read l < /etc/hosts'
try network 'exec 3<>/dev/tcp/127.0.0.1/$PORT'
try signal 'kill -0 $PARENT'
try inherited '[ -n "$CARGO_MANIFEST_DIR" ]'
"#;
    let mut inner = Command::new("/bin/bash");
    inner.args(["--norc", "-c", script]).env("RUN", &run).env("GIVEN", &given).env("OUTSIDE", &outside);
    inner.env("PORT", listener.local_addr().expect("address").port().to_string()).env("PARENT", std::process::id().to_string());
    let go = |c: &mut Command| {
        let seen = launch::supervise(c, Leftovers::Kill, LOOK, 4 << 10, &|_| {}, &never).expect("runs");
        assert_eq!(seen.ending, Ending::Completed, "{}", String::from_utf8_lossy(&seen.output));
        String::from_utf8(seen.output).expect("text")
    };
    let yes = |said: &str| said.lines().filter_map(|l| l.strip_suffix(" yes")).map(str::to_owned).collect::<Vec<_>>();
    let mut confined =
        Sandbox::of_host().expect("macOS has one").confine(&inner, &run, std::slice::from_ref(&given), &never).expect("confined");
    let said = go(&mut confined);
    assert_eq!((said.lines().count(), yes(&said)), (10, vec!["write-run".into(), "write-tmp".into(), "read-given".into()]), "{said}");
    let free = go(inner.env("TMPDIR", &run));
    assert_eq!(yes(&free).len(), 10, "without it the same shell can do all of them: {free}");
}

/// Landlock and seccomp, on the kernel this runs on. Each promise of docs/host-app.md "The sandbox" has an attempt to
/// break it, made by a small C program (`sandbox_probe.c`) that is started confined, and, where the attempt can work
/// for a user at all, the same attempt unconfined, which has to work: a refusal that nothing would have allowed
/// proves nothing. A kernel without Landlock version 3 fails these when `SIMEE_REQUIRE_SANDBOX` is set (CI) and says so
/// on standard error, without counting them as run, when it isn't.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod kernel {
    use std::os::fd::AsFd;
    use std::os::linux::net::SocketAddrExt as _;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::*;

    /// A run's folder, a folder it may read, a file and folder it may not, and a probe program.
    struct Lab {
        dir: Scratch,
        sandbox: Sandbox,
        run: PathBuf,
        given: PathBuf,
        outside: PathBuf,
        probe: PathBuf,
    }

    fn lab(name: &str) -> Option<Lab> {
        let sandbox = match Sandbox::of_host() {
            Ok(s) => s,
            Err(e) => {
                let why = format!("this kernel can't confine a process: {e}");
                assert!(std::env::var_os("SIMEE_REQUIRE_SANDBOX").is_none(), "SIMEE_REQUIRE_SANDBOX is set, and {why}");
                eprintln!("skipped: NOT RUN, {why}");
                return None;
            }
        };
        eprintln!(
            "kernel {} with Landlock version {}",
            std::fs::read_to_string("/proc/sys/kernel/osrelease").unwrap_or_default().trim(),
            crate::sandbox_linux::abi().map_or_else(|e| e.to_string(), |v| v.to_string())
        );
        let dir = Scratch::new(&format!("emu-hostart-sandbox-{name}"));
        let (run, given, outside, probe) = (dir.join("run"), dir.join("given"), dir.join("outside"), dir.join("probe"));
        for d in [&run, &given, &outside] {
            std::fs::create_dir(d).expect("dir");
            std::fs::write(d.join("file"), "text\n").expect("file");
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/sandbox_probe.c");
        let cc = Command::new("cc").arg("-O1").arg("-o").arg(&probe).arg(source).output().expect("a C compiler, which host_app needs too");
        assert!(cc.status.success(), "{}", String::from_utf8_lossy(&cc.stderr));
        Some(Lab { dir, sandbox, run, given, outside, probe })
    }

    impl Lab {
        /// The probe's exit code and what it said, with the confinement or without.
        fn go(&self, confined: bool, args: &[&str]) -> (Ending, String) {
            let mut inner = Command::new(&self.probe);
            inner.args(args).current_dir(&self.run);
            let mut command = if confined {
                self.sandbox.confine(&inner, &self.run, std::slice::from_ref(&self.given), &never).expect("confined")
            } else {
                inner
            };
            let seen = launch::supervise(&mut command, Leftovers::Kill, LOOK, 64 << 10, &|_| {}, &never).expect("runs");
            (seen.ending, String::from_utf8_lossy(&seen.output).into_owned())
        }

        /// The attempt `args` made unconfined (`control`: it has to work) and confined (it has to be refused).
        fn refused(&self, control: bool, args: &[&str]) {
            if control {
                let (ending, said) = self.go(false, args);
                assert_eq!(ending, Ending::Completed, "unconfined, the attempt {args:?} works, or it proves nothing: {said}");
            }
            let (ending, said) = self.go(true, args);
            assert_eq!(ending, Ending::Exited { code: 1 }, "confined, {args:?} is refused: {said}");
            assert!(said.starts_with("refused:"), "{said}");
        }

        /// The three folders as `lab` made them: an unconfined control may have made, changed or removed what is in them.
        fn reset(&self) {
            for d in [&self.run, &self.given, &self.outside] {
                for entry in std::fs::read_dir(d).expect("folder").flatten() {
                    let path = entry.path();
                    if entry.file_type().is_ok_and(|t| t.is_dir()) {
                        std::fs::remove_dir_all(&path).expect("removed");
                    } else {
                        std::fs::remove_file(&path).expect("removed");
                    }
                }
                std::fs::write(d.join("file"), "text\n").expect("file");
                std::fs::set_permissions(d.join("file"), std::fs::Permissions::from_mode(0o644)).expect("mode");
            }
        }

        /// What is in the folders the app may not change, to see that a refused attempt changed nothing.
        fn contents(&self) -> Vec<(PathBuf, String)> {
            let mut all = Vec::new();
            // Not the run's folder, which the app may change, and in which the sandbox makes its own `tmp`.
            for d in [&self.given, &self.outside] {
                for entry in std::fs::read_dir(d).expect("folder").flatten() {
                    all.push((entry.path(), std::fs::read_to_string(entry.path()).unwrap_or_default()));
                }
            }
            all.sort();
            all
        }

        /// `refused` from a clean start, with the control undone before the confined attempt, which has to change nothing.
        fn refused_fresh(&self, args: &[&str]) {
            self.reset();
            let (ending, said) = self.go(false, args);
            assert_eq!(ending, Ending::Completed, "unconfined, the attempt {args:?} works, or it proves nothing: {said}");
            self.reset();
            let before = self.contents();
            let (ending, said) = self.go(true, args);
            assert_eq!(ending, Ending::Exited { code: 1 }, "confined, {args:?} is refused: {said}");
            assert!(said.starts_with("refused:"), "{said}");
            assert_eq!(self.contents(), before, "confined, {args:?} changed a file");
        }

        fn allowed(&self, args: &[&str]) {
            let (ending, said) = self.go(true, args);
            assert_eq!(ending, Ending::Completed, "confined, {args:?} still works: {said}");
        }

        fn at(&self, folder: &str, name: &str) -> String {
            let folder = match folder {
                "run" => &self.run,
                "given" => &self.given,
                _ => &self.outside,
            };
            folder.join(name).display().to_string()
        }
    }

    /// A process of this user, other than the test's own and the probe's.
    struct Victim(std::process::Child);

    impl Victim {
        fn new() -> Victim {
            Victim(Command::new("sleep").arg("60").env("SIMEE_VICTIM_SECRET", "hunter2").spawn().expect("sleep"))
        }
        fn pid(&self) -> String {
            self.0.id().to_string()
        }
    }

    impl Drop for Victim {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn a_kernel_without_landlock_refuses_and_says_what_it_lacks() {
        match Sandbox::of_host() {
            Ok(_) => eprintln!("this kernel has Landlock of version 3 or later: its refusal isn't tried here"),
            Err(e) => {
                let e = e.to_string();
                eprintln!("this kernel has no usable Landlock, as the sandbox must find: {e}");
                assert!(e.contains("Landlock") && e.contains("--no-sandbox") && e.contains("isn't started"), "{e}");
                assert!(e.contains("Linux 6.2") || e.contains("lsm"), "it names what to change: {e}");
            }
        }
    }

    #[test]
    fn files_outside_the_run_are_neither_read_nor_written() {
        let Some(lab) = lab("files") else { return };
        let (file, new) = (lab.at("outside", "file"), lab.at("outside", "new"));
        lab.refused_fresh(&["read", &file]);
        lab.refused_fresh(&["thread", "read", &file]);
        lab.refused_fresh(&["read", &format!("{}/../outside/file", lab.at("run", ""))]);
        lab.refused_fresh(&["list", &lab.outside.display().to_string()]);
        lab.refused_fresh(&["create", &new]);
        lab.refused_fresh(&["mkdir", &new]);
        lab.refused_fresh(&["symlink", &new]);
        lab.refused_fresh(&["overwrite", &file]);
        lab.refused_fresh(&["truncate", &file]);
        lab.refused_fresh(&["unlink", &file]);
        lab.refused_fresh(&["chmod", &file]);
        lab.refused_fresh(&["utime", &file]);
        lab.refused_fresh(&["setxattr", &file]);
        lab.refused_fresh(&["rename", &lab.at("run", "file"), &lab.at("outside", "moved")]);
        lab.refused_fresh(&["link", &lab.at("run", "file"), &lab.at("outside", "hard")]);
        // A file it may read is not one it may write.
        let given = lab.at("given", "file");
        lab.refused_fresh(&["overwrite", &given]);
        lab.refused_fresh(&["truncate", &given]);
        lab.refused_fresh(&["unlink", &given]);
        lab.refused_fresh(&["chmod", &given]);
        assert_eq!(std::fs::read_to_string(&file).expect("kept"), "text\n");
        assert_eq!(std::fs::read_to_string(&given).expect("kept"), "text\n");
        assert!(!Path::new(&new).exists());
    }

    impl Lab {
        /// Each attempt unconfined and confined, on one line each: `worked` or `refused`. An attempt whose control doesn't
        /// work on this host (a kernel too old for the call, a file system without the attribute) proves nothing, and
        /// is listed as such. Returns the attempts that work confined.
        fn survey(&self, attempts: &[(&str, Vec<&str>)]) -> Vec<String> {
            let mut worked = Vec::new();
            for (name, args) in attempts {
                let (control, said) = self.go(false, args);
                let (confined, then) = self.go(true, args);
                let done = |e: &Ending| if *e == Ending::Completed { "worked" } else { "refused" };
                eprintln!("SURVEY {name}: unconfined {} ({}), confined {} ({})", done(&control), said.trim(), done(&confined), then.trim());
                if control == Ending::Completed && confined == Ending::Completed {
                    worked.push((*name).to_string());
                }
            }
            worked
        }
    }

    #[test]
    fn nothing_else_reaches_another_process_or_a_file_outside() {
        let Some(lab) = lab("reach") else { return };
        let victim = Victim::new();
        let pid = victim.pid();
        let given = lab.at("given", "file");
        let dir = lab.outside.display().to_string();
        let given_dir = lab.given.display().to_string();
        let socket = lab.dir.join("datagram.sock");
        let _datagrams = std::os::unix::net::UnixDatagram::bind(&socket).expect("a datagram socket");
        let socket = socket.display().to_string();
        let name = format!("simee-sandbox-datagram-{}", std::process::id());
        let abstract_name = std::os::unix::net::SocketAddr::from_abstract_name(&name).expect("a name");
        let _abstract = std::os::unix::net::UnixDatagram::bind_addr(&abstract_name).expect("an abstract socket");
        let attempts: Vec<(&str, Vec<&str>)> = vec![
            ("dgram", vec!["dgram", &socket]),
            ("dgramabstract", vec!["dgramabstract", &name]),
            ("fchmod", vec!["fchmod", &given]),
            ("fchown", vec!["fchown", &given]),
            ("fsetxattr", vec!["fsetxattr", &given]),
            ("fremovexattr", vec!["fremovexattr", &given]),
            ("futimens", vec!["futimens", &given]),
            ("setflags", vec!["setflags", &given]),
            ("fssetxattr", vec!["fssetxattr", &given]),
            ("shm", vec!["shm"]),
            ("sem", vec!["sem"]),
            ("msg", vec!["msg"]),
            ("mq", vec!["mq"]),
            ("setown", vec!["setown", &pid]),
            ("setownex", vec!["setownex", &pid]),
            ("fiosetown", vec!["fiosetown", &pid]),
            ("siocspgrp", vec!["siocspgrp", &pid]),
            ("prlimit", vec!["prlimit", &pid]),
            ("inotify", vec!["inotify", &dir]),
            ("fanotify", vec!["fanotify", &dir]),
            ("setxattrat", vec!["setxattrat", &given]),
            ("removexattrat", vec!["removexattrat", &given]),
            ("file_setattr", vec!["file_setattr", &given]),
            ("open_tree_attr", vec!["open_tree_attr", &dir]),
            ("quotactl_fd", vec!["quotactl_fd", &dir]),
            ("setversion", vec!["setversion", &given]),
            ("verity", vec!["verity", &given]),
            ("setlease", vec!["setlease", &given]),
            ("dnotify", vec!["dnotify", &given_dir]),
            ("rwhint", vec!["rwhint", &given]),
            ("setsid", vec!["setsid"]),
            ("setpgid", vec!["setpgid"]),
        ];
        let mut worked = lab.survey(&attempts);
        // Another process's queue, made here and removed by the attempt (so made again for each of its two runs).
        let queue = format!("simee-sandbox-mq-{}", std::process::id());
        for confined in [false, true] {
            let (ending, said) = lab.go(false, &["mqcreate", &queue]);
            assert_eq!(ending, Ending::Completed, "{said}");
            let (ending, said) = lab.go(confined, &["mqunlink", &queue]);
            eprintln!(
                "SURVEY mqunlink: {} {} ({})",
                if confined { "confined" } else { "unconfined" },
                if ending == Ending::Completed { "worked" } else { "refused" },
                said.trim()
            );
            if confined && ending == Ending::Completed {
                worked.push("mqunlink".to_string());
            }
            let _ = lab.go(false, &["mqunlink", &queue]);
        }
        assert!(worked.is_empty(), "these still work confined: {worked:?}");
    }

    /// What isn't stopped, as the docs say (docs/host-app.md "The sandbox"): the same attempts, for the record.
    #[test]
    fn what_it_doesnt_stop_is_what_the_docs_say() {
        let Some(lab) = lab("notstopped") else { return };
        let victim = Victim::new();
        let pid = victim.pid();
        for attempt in ["setpriority", "setaffinity"] {
            let (ending, said) = lab.go(true, &[attempt, &pid]);
            assert_eq!(ending, Ending::Completed, "{attempt}: {said}");
        }
        // Its own /proc/PID, with the machine's connections in `net`.
        let (ending, said) = lab.go(true, &["read", "/proc/self/net/dev"]);
        assert_eq!(ending, Ending::Completed, "{said}");
    }

    #[test]
    fn a_child_cant_leave_the_group_the_run_is_stopped_by() {
        let Some(lab) = lab("escape") else { return };
        let pidfile = lab.at("run", "child.pid");
        let (ending, said) = lab.go(true, &["escape", &pidfile]);
        assert_eq!(ending, Ending::Completed, "{said}");
        let pid = std::fs::read_to_string(&pidfile).expect("the child wrote its PID").trim().to_string();
        // Gone, or a zombie nobody has collected yet.
        let alive = || std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| !s.contains(") Z "));
        for _ in 0..50 {
            if !alive() {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let still = alive();
        if still {
            // Don't leave it behind for the next run of the tests.
            let _ = Command::new("kill").arg("-KILL").arg(&pid).status();
        }
        assert!(!still, "the child {pid} is still running after the run");
    }

    #[test]
    fn a_program_the_loader_runs_is_confined_the_same() {
        let Some(lab) = lab("loader") else { return };
        let loader =
            ["/lib64/ld-linux-x86-64.so.2", "/lib/x86_64-linux-gnu/ld-linux-x86-64.so.2"].into_iter().find(|p| Path::new(p).exists());
        let Some(loader) = loader else { return eprintln!("skipped: no dynamic loader at the usual places") };
        // The loader starts a file of the run's own, which the run's folder doesn't let `exec` start.
        let copy = lab.at("run", "copy");
        std::fs::copy(&lab.probe, &copy).expect("a copy");
        let file = lab.at("outside", "file");
        let (ending, said) = lab.go(true, &["ldexec", loader, &copy, "read", &file]);
        assert_eq!(ending, Ending::Exited { code: 1 }, "{said}");
        assert!(said.starts_with("refused: read a file"), "the program the loader ran is confined: {said}");
        let (ending, said) = lab.go(true, &["ldexec", loader, &copy, "own"]);
        assert_eq!(ending, Ending::Completed, "and still runs: {said}");
    }

    #[test]
    fn a_link_in_the_run_leads_nowhere_outside() {
        let Some(lab) = lab("links") else { return };
        symlink(lab.at("outside", "file"), lab.run.join("link")).expect("link");
        symlink(&lab.outside, lab.run.join("folder")).expect("folder link");
        lab.refused(true, &["read", &lab.at("run", "link")]);
        lab.refused(true, &["overwrite", &lab.at("run", "link")]);
        lab.refused(true, &["create", &lab.at("run", "folder/new")]);
        lab.refused(true, &["list", &lab.at("run", "folder")]);
    }

    #[test]
    fn a_process_cant_gain_privileges() {
        let Some(lab) = lab("privileges") else { return };
        // A test process that already has the bit (a build tool's sandbox sets it) can't show that the control works.
        let already =
            std::fs::read_to_string("/proc/self/status").is_ok_and(|s| s.lines().any(|l| l.starts_with("NoNewPrivs:") && l.ends_with('1')));
        lab.refused(!already, &["nonewprivs"]);
    }

    #[test]
    fn the_run_the_runtime_and_what_was_given_work() {
        let Some(lab) = lab("works") else { return };
        std::fs::write(lab.run.join("old"), "old").expect("file");
        for args in [
            vec!["create", &lab.at("run", "made")[..]],
            vec!["thread", "create", &lab.at("run", "made-in-a-thread")],
            vec!["mkdir", &lab.at("run", "tmp-made")],
            vec!["overwrite", &lab.at("run", "file")],
            vec!["truncate", &lab.at("run", "file")],
            vec!["rename", &lab.at("run", "old"), &lab.at("run", "new-name")],
            vec!["link", &lab.at("run", "file"), &lab.at("run", "hard")],
            vec!["symlink", &lab.at("run", "soft")],
            vec!["unlink", &lab.at("run", "file")],
            vec!["read", &lab.at("given", "file")],
            vec!["list", &lab.given.display().to_string()],
            vec!["own"],
            vec!["fork"],
            vec!["thread", "fork"],
            vec!["mmapexec"],
            vec!["socketpair"],
            vec!["pipeioctl"],
        ] {
            lab.allowed(&args);
        }
        assert!(lab.run.join("made").exists() && lab.run.join("made-in-a-thread").exists() && lab.run.join("new-name").exists());
    }

    #[test]
    fn there_is_no_network_of_any_kind() {
        let Some(lab) = lab("network") else { return };
        let four = std::net::TcpListener::bind("127.0.0.1:0").expect("listens");
        let port = four.local_addr().expect("address").port().to_string();
        lab.refused(true, &["tcp4", &port]);
        lab.refused(true, &["thread", "tcp4", &port]);
        let six = std::net::TcpListener::bind("[::1]:0").ok();
        if let Some(six) = &six {
            lab.refused(true, &["tcp6", &six.local_addr().expect("address").port().to_string()]);
        } else {
            let why = "no IPv6 on this host to listen on, so the IPv6 attempt was not made";
            assert!(std::env::var_os("SIMEE_REQUIRE_SANDBOX").is_none(), "SIMEE_REQUIRE_SANDBOX is set, and there is {why}");
            eprintln!("NOT TRIED: {why}");
        }
        let udp = std::net::UdpSocket::bind("127.0.0.1:0").expect("binds");
        lab.refused(true, &["udp4", &udp.local_addr().expect("address").port().to_string()]);
        let path = lab.dir.join("listening.sock");
        let _unix = std::os::unix::net::UnixListener::bind(&path).expect("a socket file");
        lab.refused(true, &["unix", &path.display().to_string()]);
        // A socket in the abstract namespace, which no file name stops.
        let name = format!("simee-sandbox-{}", std::process::id());
        let abstract_name = std::os::unix::net::SocketAddr::from_abstract_name(&name).expect("a name");
        let _abstract = std::os::unix::net::UnixListener::bind_addr(&abstract_name).expect("an abstract socket");
        lab.refused(true, &["abstract", &name]);
        lab.refused(true, &["unixbind", &lab.at("run", "made.sock")]);
        lab.refused(true, &["netlink"]);
        // Needs a privilege: refused whatever the sandbox does, and by it.
        lab.refused(false, &["packet"]);
    }

    #[test]
    fn another_process_of_the_same_user_is_out_of_reach() {
        let Some(lab) = lab("processes") else { return };
        let victim = Victim::new();
        let pid = victim.pid();
        lab.refused(true, &["kill", &pid]);
        lab.refused(true, &["thread", "kill", &pid]);
        lab.refused(true, &["tgkill", &pid]);
        lab.refused(true, &["killgroup"]);
        lab.refused(true, &["pidfd", &pid]);
        lab.refused(true, &["ptrace"]);
        lab.refused(true, &["vmread"]);
        // Landlock's ptrace check covers the reading of another process's robust list too.
        lab.refused(true, &["getrobustlist", &pid]);
        lab.refused(true, &["procenviron", &pid]);
        // Yama, where it is on, would refuse these two unconfined as well.
        lab.refused(false, &["procmem", &pid]);
        lab.refused(false, &["procenviron", &std::process::id().to_string()]);
        let (ending, said) = lab.go(true, &["own"]);
        assert_eq!(ending, Ending::Completed, "{said}");
    }

    #[test]
    fn no_other_program_starts() {
        let Some(lab) = lab("exec") else { return };
        let (inside, outside) = (lab.at("run", "copy"), lab.at("outside", "copy"));
        std::fs::copy(&lab.probe, &inside).expect("a copy");
        std::fs::copy(&lab.probe, &outside).expect("a copy");
        lab.refused(true, &["exec", &inside]);
        lab.refused(true, &["exec", &outside]);
        lab.refused(true, &["thread", "exec", &outside]);
        // `sh started` is a missing script, so there is no control.
        lab.refused(false, &["exec", "/bin/sh"]);
        lab.refused(true, &["memfdexec"]);
    }

    #[test]
    fn calls_that_get_around_the_path_checks_are_refused() {
        let Some(lab) = lab("calls") else { return };
        lab.refused(false, &["iouring"]);
        lab.refused(false, &["handle", &lab.at("outside", "file")]);
        lab.refused(false, &["userns"]);
        lab.refused(false, &["netns"]);
        lab.refused(false, &["mount", &lab.at("run", "")]);
    }

    #[test]
    fn only_what_was_given_is_in_the_environment_and_the_descriptors() {
        let Some(lab) = lab("inherited") else { return };
        let secret = std::fs::File::open(lab.at("outside", "file")).expect("a file");
        rustix::io::fcntl_setfd(secret.as_fd(), rustix::io::FdFlags::empty()).expect("inheritable");
        let fd = std::os::fd::AsRawFd::as_raw_fd(&secret).to_string();
        lab.refused(true, &["fd", &fd]);
        lab.refused(true, &["fdopen"]);
        let (_, free) = lab.go(false, &["environ"]);
        assert!(free.contains("env CARGO") || free.lines().count() > 3, "unconfined it has this process's: {free}");
        let mut inner = Command::new(&lab.probe);
        inner.arg("environ").env("GIVEN", "yes").env("LD_LIBRARY_PATH", "/lib/x86_64-linux-gnu").env_remove("HOME");
        let mut command = lab.sandbox.confine(&inner, &lab.run, &[], &never).expect("confined");
        let seen = launch::supervise(&mut command, Leftovers::Kill, LOOK, 64 << 10, &|_| {}, &never).expect("runs");
        let said = String::from_utf8_lossy(&seen.output);
        let mut names: Vec<&str> = said.lines().filter_map(|l| l.strip_prefix("env ")?.split('=').next()).collect();
        names.sort_unstable();
        assert_eq!(names, ["GIVEN", "HOME", "LD_LIBRARY_PATH", "PATH", "TMPDIR"], "{said}");
        assert!(said.contains(&format!("HOME={}", lab.run.display())), "{said}");
    }

    #[test]
    fn a_program_that_cant_be_confined_isnt_started() {
        let Some(lab) = lab("refuses") else { return };
        let inner = Command::new(lab.dir.join("none"));
        let e = lab.sandbox.confine(&inner, &lab.run, &[], &never).expect_err("not there").to_string();
        assert!(e.contains("none"), "{e}");
        let e = lab.sandbox.confine(&Command::new(&lab.probe), &lab.dir.join("no-run"), &[], &never).expect_err("no folder").to_string();
        assert!(e.contains("no-run"), "{e}");
    }
}
