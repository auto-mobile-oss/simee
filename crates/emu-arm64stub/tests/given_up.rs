//! A fork given up before its new process exists (simee#6234). arm64 Linux only. One test in a program of its own: it
//! looks at every child this process has.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use std::time::{Duration, Instant};

use simee_emu_arm64stub::stub::{Config, Ram, Stub};

/// The state and parent of each process, by `/proc/<pid>/stat`.
fn children() -> Vec<(u32, char)> {
    let me = std::process::id();
    let mut found = Vec::new();
    for entry in std::fs::read_dir("/proc").expect("proc").flatten() {
        let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else { continue };
        // The name, in parentheses, may hold anything.
        let Some((_, rest)) = stat.rsplit_once(") ") else { continue };
        let mut fields = rest.split(' ');
        let state = fields.next().and_then(|s| s.chars().next()).expect("state");
        if fields.next() == Some(&me.to_string()) {
            found.push((pid, state));
        }
    }
    found
}

#[test]
fn a_process_that_starts_after_its_fork_was_given_up_ends_by_itself() {
    let ram = Ram::new(1 << 20).expect("ram");
    let mut parent = Stub::spawn(&ram, Config::default()).expect("a stub");
    let pid = parent.pid();
    let signal = |signal| {
        // SAFETY: integers only, to a child of this process.
        assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
    };
    signal(libc::SIGSTOP);
    assert_eq!(parent.fork_given_up().expect("asked"), None, "no process yet");
    signal(libc::SIGCONT);
    let start = Instant::now();
    loop {
        let others: Vec<(u32, char)> = children().into_iter().filter(|c| c.0 != pid).collect();
        if let [(_, 'Z')] = others[..] {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(10), "{others:?}");
        std::thread::sleep(Duration::from_millis(10));
    }
}
