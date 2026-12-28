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
    assert_eq!(Sandbox::of_host().is_ok(), cfg!(target_os = "macos"));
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
