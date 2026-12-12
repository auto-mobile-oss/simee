//! The profile files in an AVD's state directory (#2141): emu's raw `profile-<pid>-<n>.samples`
//! (and its `.tmp` while it is written), and the `.folded` and `.perfetto-trace` that
//! `profile_vm` writes beside it. One session is the files sharing a `profile-<pid>-<n>` stem;
//! [`prune`] keeps the newest few so a farm's profiles don't grow without end. Nothing else in the
//! directory is touched.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// How many profile sessions an AVD's state directory keeps.
pub const KEEP_SESSIONS: usize = 5;

/// The extensions a session's files carry.
const EXTENSIONS: [&str; 4] = ["samples", "folded", "perfetto-trace", "tmp"];

/// The session stem (`profile-<pid>-<n>`) of a profile file's name, or `None` for any other file.
pub fn session_of(name: &str) -> Option<&str> {
    let (stem, ext) = name.split_once('.')?;
    let (pid, n) = stem.strip_prefix("profile-")?.split_once('-')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (EXTENSIONS.contains(&ext) && digits(pid) && digits(n)).then_some(stem)
}

/// Removes every profile session in `dir` but the `keep` newest (by their newest file's
/// modification time) and `current`, the stem of a session being written, which is neither
/// counted nor removed. Returns the files removed. Files that aren't a profile session's are
/// left alone; a file that can't be removed is skipped.
pub fn prune(dir: &Path, keep: usize, current: Option<&str>) -> std::io::Result<Vec<PathBuf>> {
    let mut sessions: HashMap<String, (SystemTime, Vec<PathBuf>)> = HashMap::new();
    for entry in std::fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let name = entry.file_name();
        let Some(stem) = name.to_str().and_then(session_of) else { continue };
        if Some(stem) == current || !entry.file_type().is_ok_and(|t| t.is_file()) {
            continue;
        }
        let modified = entry.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
        let session = sessions.entry(stem.to_owned()).or_insert((SystemTime::UNIX_EPOCH, Vec::new()));
        session.0 = session.0.max(modified);
        session.1.push(entry.path());
    }
    let mut sessions: Vec<_> = sessions.into_iter().collect();
    // Newest first; the stem breaks ties so the order is the same on every run.
    sessions.sort_by(|a, b| b.1.0.cmp(&a.1.0).then_with(|| b.0.cmp(&a.0)));
    let mut removed = Vec::new();
    for (_, (_, files)) in sessions.into_iter().skip(keep) {
        for f in files {
            if std::fs::remove_file(&f).is_ok() {
                removed.push(f);
            }
        }
    }
    removed.sort();
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_session_is_a_profile_stem_with_one_of_its_extensions() {
        assert_eq!(session_of("profile-123-0.samples"), Some("profile-123-0"));
        assert_eq!(session_of("profile-123-14.folded"), Some("profile-123-14"));
        assert_eq!(session_of("profile-9-2.perfetto-trace"), Some("profile-9-2"));
        assert_eq!(session_of("profile-9-2.tmp"), Some("profile-9-2"));
        for other in [
            "profile-9-2.txt",
            "profile-9.samples",
            "profile-a-2.samples",
            "profile--2.samples",
            "profile-9-2",
            "console.log",
            "emu.log",
            "frames-1-0.shm",
            "myprofile-1-0.samples",
            "profile-1-0.samples.bak",
        ] {
            assert_eq!(session_of(other), None, "{other}");
        }
    }

    #[test]
    fn prune_keeps_the_newest_sessions_and_the_current_one_and_nothing_else_is_touched() {
        let dir = std::env::temp_dir().join(format!("sim-core-profile-prune-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        let base = SystemTime::now() - Duration::from_secs(3600);
        let write = |name: &str, age_s: u64| {
            let path = dir.join(name);
            std::fs::write(&path, name).expect("write");
            let f = std::fs::File::options().write(true).open(&path).expect("open");
            f.set_modified(base + Duration::from_secs(age_s)).expect("mtime");
        };
        // Seven sessions, oldest first; pids aren't in time order (an emu restart).
        for (i, stem) in ["profile-900-0", "profile-900-1", "profile-12-0", "profile-12-1", "profile-12-2", "profile-12-3", "profile-12-4"]
            .iter()
            .enumerate()
        {
            let t = i as u64 * 10;
            write(&format!("{stem}.samples"), t);
            write(&format!("{stem}.folded"), t + 1);
            write(&format!("{stem}.perfetto-trace"), t + 2);
        }
        // An older session whose symbolized files were written late counts by its newest file.
        write("profile-1-0.samples", 0);
        write("profile-1-0.folded", 65);
        // Files that aren't a session's, and the session being written.
        for other in ["console.log", "emu.log", "display.sock", "profile-notes.txt", "profile-12-9.tmp"] {
            write(other, 0);
        }
        let removed = prune(&dir, 3, Some("profile-12-9")).expect("prune");
        let names = |v: &[PathBuf]| {
            let mut n: Vec<String> = v.iter().map(|p| p.file_name().expect("a name").to_string_lossy().into_owned()).collect();
            n.sort();
            n
        };
        let gone = names(&removed);
        assert_eq!(gone.len(), 15, "{gone:?}");
        for stem in ["profile-900-0", "profile-900-1", "profile-12-0", "profile-12-1", "profile-12-2"] {
            assert!(gone.iter().any(|g| g.starts_with(&format!("{stem}."))), "{stem} pruned: {gone:?}");
        }
        let left: Vec<PathBuf> = std::fs::read_dir(&dir).expect("read").map(|e| e.expect("entry").path()).collect();
        let left = names(&left);
        assert_eq!(
            left,
            [
                "console.log",
                "display.sock",
                "emu.log",
                "profile-1-0.folded",
                "profile-1-0.samples",
                "profile-12-3.folded",
                "profile-12-3.perfetto-trace",
                "profile-12-3.samples",
                "profile-12-4.folded",
                "profile-12-4.perfetto-trace",
                "profile-12-4.samples",
                "profile-12-9.tmp",
                "profile-notes.txt",
            ]
        );
        // Under the limit: nothing more goes.
        assert_eq!(prune(&dir, 3, Some("profile-12-9")).expect("again"), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
