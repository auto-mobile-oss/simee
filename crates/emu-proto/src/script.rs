//! Fake executables for tests: [`write_script`], the one way a test writes a `/bin/sh` script it
//! then runs. Unix only; the module is compiled for this crate's tests and for other crates'
//! through the `testing` feature (`sim_core::script` re-exports it).

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// Writes `body` as an executable `/bin/sh` script at `path`, ready to run: written under a
/// temporary name and renamed into place, then run once (a probe the script answers by exiting)
/// until Linux stops refusing it as busy. Another test thread's fork while the file was open for
/// writing holds it open in that child until the child's exec, and an exec of the script in that
/// window fails with ETXTBSY ("Text file busy"); once one exec succeeds, no process can still
/// hold it open for writing. `body` carries no `#!` line: this adds it.
///
/// # Panics
/// When the script can't be written or run: it is test code.
pub fn write_script(path: &Path, body: &str) {
    use std::os::unix::fs::PermissionsExt;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().expect("script name").to_string_lossy();
    let temp = path.with_file_name(format!(".{name}.{}.{}.tmp", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&temp, format!("#!/bin/sh\n[ -n \"$SIMEE_FAKE_PROBE\" ] && exit 0\n{body}")).expect("script");
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    std::fs::rename(&temp, path).expect("rename script");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match std::process::Command::new(path).env("SIMEE_FAKE_PROBE", "1").status() {
            Ok(_) => return,
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5))
            }
            Err(e) => panic!("couldn't run {}: {e}", path.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_written_script_runs_its_body_and_a_probe_runs_nothing() {
        let dir = std::env::temp_dir().join(format!("simee-script-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("dir");
        let script = dir.join("say");
        write_script(&script, "echo \"hi $1\"\n");
        let out = std::process::Command::new(&script).arg("there").output().expect("run");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "hi there\n");
        let probe = std::process::Command::new(&script).env("SIMEE_FAKE_PROBE", "1").output().expect("probe");
        assert!(probe.stdout.is_empty());
        // Rewriting replaces the file in place and leaves no temporary behind.
        write_script(&script, "echo again\n");
        let out = std::process::Command::new(&script).output().expect("rerun");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "again\n");
        assert_eq!(std::fs::read_dir(&dir).expect("ls").count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
