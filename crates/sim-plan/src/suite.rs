//! A folder of plans as a suite (#4118): which files it holds and in what order, the result each
//! ends with, and the command that reruns one. Pure: `sim-api`'s `plan_suite` runs them.

use std::path::{Path, PathBuf};

/// One plan file in a suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The file's path as `discover` found it under the directory.
    pub path: PathBuf,
    /// The path below the directory with `/` separators; what `filter` matches and reports name.
    pub rel: String,
}

/// How one plan of a suite ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Result {
    Passed,
    Skipped,
    Failed,
    Canceled,
    Interrupted,
    /// The plan never ran: its file doesn't parse or map, or the run couldn't start.
    Error,
    /// Left out after a failure with `fail_fast`, or after a cancel.
    NotRun,
}

impl Result {
    pub fn name(self) -> &'static str {
        match self {
            Result::Passed => "passed",
            Result::Skipped => "skipped",
            Result::Failed => "failed",
            Result::Canceled => "canceled",
            Result::Interrupted => "interrupted",
            Result::Error => "error",
            Result::NotRun => "not_run",
        }
    }

    /// Maps a plan run's status (`passed`, `failed`, ...) to a result; an unknown one is an error.
    pub fn from_status(status: &str) -> Result {
        match status {
            "passed" => Result::Passed,
            "skipped" => Result::Skipped,
            "failed" => Result::Failed,
            "canceled" => Result::Canceled,
            "interrupted" => Result::Interrupted,
            _ => Result::Error,
        }
    }

    /// Whether the suite's exit code is non-zero for it: everything but passed and skipped.
    pub fn is_failure(self) -> bool {
        !matches!(self, Result::Passed | Result::Skipped)
    }
}

/// The plan files under `dir`, ordered by their relative path, so a run's order doesn't depend on
/// the file system. `.yaml` and `.yml` files count; a name starting with `.` or `_` is a fragment
/// for `include:` and is left out. `recursive` reads the subdirectories too. `filter` keeps the
/// files whose relative path contains it (case-sensitive).
pub fn discover(dir: &Path, recursive: bool, filter: Option<&str>) -> std::result::Result<Vec<Entry>, String> {
    let mut found = Vec::new();
    walk(dir, "", recursive, &mut found)?;
    found.retain(|e| filter.is_none_or(|f| e.rel.contains(f)));
    found.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(found)
}

fn walk(dir: &Path, prefix: &str, recursive: bool, out: &mut Vec<Entry>) -> std::result::Result<(), String> {
    let read = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    for entry in read {
        let entry = entry.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.starts_with('_') {
            continue;
        }
        let rel = format!("{prefix}{name}");
        let kind = entry.file_type().map_err(|e| format!("{}: {e}", entry.path().display()))?;
        // A symlink is followed to a file but not into a directory, so a loop can't recurse.
        let is_file = kind.is_file() || (kind.is_symlink() && entry.path().is_file());
        if is_file && matches!(Path::new(&name).extension().and_then(|e| e.to_str()), Some("yaml" | "yml")) {
            out.push(Entry { path: entry.path(), rel });
        } else if kind.is_dir() && recursive {
            walk(&entry.path(), &format!("{rel}/"), recursive, out)?;
        }
    }
    Ok(())
}

/// `arg` quoted for a POSIX shell: left as it is when it only has safe characters.
pub fn shell_quote(arg: &str) -> String {
    let safe = !arg.is_empty() && arg.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./=:@%+,".contains(&b));
    if safe { arg.to_owned() } else { format!("'{}'", arg.replace('\'', "'\\''")) }
}

/// The command that reruns `plan` on `device`. A parameter named in `secret` is left out, so the
/// command is safe to print in CI logs; the caller supplies it again.
pub fn rerun_command(device: &str, plan: &Path, params: &[(String, String)], secret: &[String]) -> String {
    let mut cmd = format!("simee plan-run {} {}", shell_quote(device), shell_quote(&plan.to_string_lossy()));
    for (k, v) in params.iter().filter(|(k, _)| !secret.contains(k)) {
        cmd.push_str(&format!(" --param {}", shell_quote(&format!("{k}={v}"))));
    }
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree(files: &[&str]) -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "sim-plan-suite-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        for f in files {
            let p = dir.join(f);
            std::fs::create_dir_all(p.parent().expect("ok")).expect("ok");
            std::fs::write(p, "name: x\nsteps: []\n").expect("ok");
        }
        dir
    }

    fn rels(es: Vec<Entry>) -> Vec<String> {
        es.into_iter().map(|e| e.rel).collect()
    }

    #[test]
    fn discover_orders_by_name_and_leaves_out_fragments_and_other_files() {
        let d = tree(&["b.yaml", "a.yml", "_login.yaml", ".hidden.yaml", "notes.txt", "sub/c.yaml"]);
        assert_eq!(rels(discover(&d, false, None).expect("ok")), ["a.yml", "b.yaml"]);
        assert_eq!(rels(discover(&d, true, None).expect("ok")), ["a.yml", "b.yaml", "sub/c.yaml"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn discover_filters_on_the_relative_path() {
        let d = tree(&["smoke_a.yaml", "smoke_b.yaml", "full.yaml", "sub/smoke_c.yaml"]);
        assert_eq!(rels(discover(&d, true, Some("smoke")).expect("ok")), ["smoke_a.yaml", "smoke_b.yaml", "sub/smoke_c.yaml"]);
        assert_eq!(rels(discover(&d, true, Some("sub/")).expect("ok")), ["sub/smoke_c.yaml"]);
        assert!(discover(&d, true, Some("none")).expect("ok").is_empty());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn discover_names_a_missing_directory() {
        let e = discover(Path::new("/nonexistent/plans-dir"), false, None).expect_err("err");
        assert!(e.contains("/nonexistent/plans-dir"), "{e}");
    }

    #[test]
    fn only_passed_and_skipped_are_not_failures() {
        for s in ["passed", "skipped"] {
            assert!(!Result::from_status(s).is_failure(), "{s}");
        }
        for s in ["failed", "canceled", "interrupted", "weird"] {
            assert!(Result::from_status(s).is_failure(), "{s}");
        }
        assert!(Result::Error.is_failure() && Result::NotRun.is_failure());
        assert_eq!(Result::from_status("failed").name(), "failed");
    }

    #[test]
    fn rerun_command_quotes_and_leaves_secrets_out() {
        let params = vec![("user".to_owned(), "a b".to_owned()), ("pin".to_owned(), "1234".to_owned())];
        let cmd = rerun_command("emulator-5554", Path::new("/p/my plan.yaml"), &params, &["pin".to_owned()]);
        assert_eq!(cmd, "simee plan-run emulator-5554 '/p/my plan.yaml' --param 'user=a b'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }
}
