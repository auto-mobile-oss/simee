//! Finding programs the way each host's shell does: on Windows a program's file carries an
//! extension (`adb.exe`, `bundletool.bat`) and `PATH` is split on `;`; on unix the file is the
//! bare name and `PATH` is split on `:`.
//!
//! Every function takes the [`Os`] it answers for, so the Windows rules are tested on any host;
//! [`Os::HOST`] is the one this build runs on.

use std::path::{Path, PathBuf};

/// The rules a host's program lookup follows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Os {
    Unix,
    Windows,
}

impl Os {
    /// The host this build runs on.
    pub const HOST: Os = if cfg!(windows) { Os::Windows } else { Os::Unix };

    /// What separates the directories of a `PATH` value.
    pub fn path_separator(self) -> char {
        match self {
            Os::Unix => ':',
            Os::Windows => ';',
        }
    }
}

/// What `PATHEXT` is when it isn't set: the extensions `cmd.exe` runs without being told.
pub const DEFAULT_PATHEXT: &str = ".COM;.EXE;.BAT;.CMD";

/// The program and arguments that end process `pid` on `os`: `kill -TERM|-KILL <pid>` on unix;
/// `taskkill /PID <pid>` on Windows (a close request: windowed programs quit, console ones may
/// refuse), with `/F` when `force` (`TerminateProcess`). The caller runs it and waits.
pub fn terminate_command(os: Os, pid: u32, force: bool) -> (&'static str, Vec<String>) {
    match os {
        Os::Unix => ("kill", vec![(if force { "-KILL" } else { "-TERM" }).to_owned(), pid.to_string()]),
        Os::Windows => {
            let mut args = vec!["/PID".to_owned(), pid.to_string()];
            if force {
                args.push("/F".to_owned());
            }
            ("taskkill", args)
        }
    }
}

/// The file name of program `name` in a directory the host's tools install it in: `adb.exe` on
/// Windows, `adb` elsewhere. A name that already ends in `.exe` (any case) is kept.
pub fn file_name(name: &str, os: Os) -> String {
    match os {
        Os::Windows if !name.to_ascii_lowercase().ends_with(".exe") => format!("{name}.exe"),
        _ => name.to_owned(),
    }
}

/// Program `name` in `dir`, with the host's extension (`<sdk>/platform-tools/adb.exe`).
pub fn in_dir(dir: &Path, name: &str, os: Os) -> PathBuf {
    dir.join(file_name(name, os))
}

/// The paths whose directories hold what came with the program at `exe`: `exe` as it was invoked, then
/// what it links to when that is in another directory (a release unpacked in a versioned directory and
/// linked from a `bin/`). macOS's `current_exe` answers the link; Linux's its target.
pub fn invoked_and_linked(exe: &Path) -> Vec<PathBuf> {
    let mut out = vec![exe.to_owned()];
    if let Ok(real) = std::fs::canonicalize(exe) {
        // Compared resolved: a link higher up (`/tmp` on macOS) leaves the two in one directory.
        let dir = exe.parent().and_then(|d| std::fs::canonicalize(d).ok());
        if dir.as_deref() != real.parent() {
            out.push(real);
        }
    }
    out
}

/// The directories of a `PATH` value, in order, empty entries dropped. On Windows an entry may be
/// quoted (`"C:\Program Files\x";C:\y`), as `cmd.exe` allows; the quotes are not part of it.
pub fn split_path(path: &str, os: Os) -> Vec<PathBuf> {
    path.split(os.path_separator())
        .map(|d| if os == Os::Windows { d.trim_matches('"') } else { d })
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .collect()
}

/// The file names that run as program `name`: itself on unix; on Windows, `name` followed by each
/// extension of `pathext` (`PATHEXT`, else [`DEFAULT_PATHEXT`]), or `name` alone when it already
/// has one of them.
pub fn candidates(name: &str, os: Os, pathext: Option<&str>) -> Vec<String> {
    if os == Os::Unix {
        return vec![name.to_owned()];
    }
    let exts: Vec<&str> = pathext.filter(|p| !p.is_empty()).unwrap_or(DEFAULT_PATHEXT).split(';').filter(|e| !e.is_empty()).collect();
    let lower = name.to_ascii_lowercase();
    if exts.iter().any(|e| lower.ends_with(&e.to_ascii_lowercase())) {
        return vec![name.to_owned()];
    }
    exts.iter().map(|e| format!("{name}{}", e.to_ascii_lowercase())).collect()
}

/// The first file that runs as `name` on `path` (a `PATH` value), asking `is_file` of each
/// candidate in order: every candidate of one directory before the next directory, as the
/// host's shell searches.
pub fn find_on(name: &str, path: &str, os: Os, pathext: Option<&str>, is_file: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let names = candidates(name, os, pathext);
    split_path(path, os).into_iter().flat_map(|dir| names.iter().map(move |n| dir.join(n))).find(|p| is_file(p))
}

/// Program `name` on this host's `PATH`, as its shell would find it. The value is split by std
/// (`split_paths`, the host's own rules) rather than as text, so a directory whose name isn't
/// UTF-8 is still searched.
pub fn find(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let pathext = std::env::var("PATHEXT").ok();
    let names = candidates(name, Os::HOST, pathext.as_deref());
    std::env::split_paths(&path)
        .filter(|d| !d.as_os_str().is_empty())
        .flat_map(|dir| names.iter().map(move |n| dir.join(n)))
        .find(|p| p.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// #6027: what came with a linked program is beside the link's target; around a link further up
    /// the path there is one directory, looked in once.
    #[cfg(unix)]
    #[test]
    fn a_linked_program_is_looked_for_beside_the_link_then_beside_its_target() {
        let root = crate::scratch::Scratch::new("simee-6027");
        let root = root.canonicalize().expect("a real path");
        for dir in ["v1", "bin"] {
            std::fs::create_dir_all(root.join(dir)).expect("a folder");
        }
        let (real, link) = (root.join("v1/simee"), root.join("bin/simee"));
        std::fs::write(&real, "").expect("a file");
        std::os::unix::fs::symlink(&real, &link).expect("a link");
        std::os::unix::fs::symlink(root.join("v1"), root.join("current")).expect("a link");
        assert_eq!(invoked_and_linked(&link), [link.clone(), real.clone()]);
        assert_eq!(invoked_and_linked(&real), std::slice::from_ref(&real));
        assert_eq!(invoked_and_linked(&root.join("current/simee")), [root.join("current/simee")]);
        assert_eq!(invoked_and_linked(&root.join("gone")), [root.join("gone")]);
        // The iOS agent and the Android template, which come in a directory of their own.
        let agents = crate::prototype_agent::candidates(None, Some(&link));
        assert!(agents.iter().any(|p| p.starts_with(root.join("bin"))) && agents.iter().any(|p| p.starts_with(root.join("v1"))));
        let kind = crate::prototype_template::choose(&[]).expect("a kind");
        let templates = crate::prototype_template::candidates(kind, None, Some(&link));
        assert!(templates.contains(&root.join("v1/prototype-template").join(kind.apk)), "{templates:?}");
    }

    #[test]
    fn ending_a_process_is_kill_on_unix_and_taskkill_on_windows() {
        assert_eq!(terminate_command(Os::Unix, 42, false), ("kill", vec!["-TERM".to_owned(), "42".to_owned()]));
        assert_eq!(terminate_command(Os::Unix, 42, true), ("kill", vec!["-KILL".to_owned(), "42".to_owned()]));
        assert_eq!(terminate_command(Os::Windows, 42, false), ("taskkill", vec!["/PID".to_owned(), "42".to_owned()]));
        assert_eq!(terminate_command(Os::Windows, 42, true), ("taskkill", vec!["/PID".to_owned(), "42".to_owned(), "/F".to_owned()]));
    }

    #[test]
    fn program_files_carry_exe_on_windows_only() {
        assert_eq!(file_name("adb", Os::Windows), "adb.exe");
        assert_eq!(file_name("adb.EXE", Os::Windows), "adb.EXE");
        assert_eq!(file_name("adb", Os::Unix), "adb");
        assert_eq!(in_dir(Path::new("sdk/platform-tools"), "adb", Os::Windows), Path::new("sdk/platform-tools/adb.exe"));
        assert_eq!(in_dir(Path::new("sdk/platform-tools"), "adb", Os::Unix), Path::new("sdk/platform-tools/adb"));
    }

    #[test]
    fn path_splits_on_the_hosts_separator() {
        assert_eq!(
            split_path(r#"C:\a;"C:\Program Files\b";;C:\c"#, Os::Windows),
            [r"C:\a", r"C:\Program Files\b", r"C:\c"].map(PathBuf::from)
        );
        assert_eq!(split_path("/usr/bin::/opt/x", Os::Unix), ["/usr/bin", "/opt/x"].map(PathBuf::from));
        // A drive letter's colon is not a separator on Windows.
        assert_eq!(split_path(r"C:\tools", Os::Windows), [PathBuf::from(r"C:\tools")]);
        assert!(split_path("", Os::Unix).is_empty());
    }

    #[test]
    fn windows_tries_each_pathext_extension() {
        assert_eq!(candidates("bundletool", Os::Windows, None), ["bundletool.com", "bundletool.exe", "bundletool.bat", "bundletool.cmd"]);
        assert_eq!(candidates("bundletool", Os::Windows, Some(".EXE;.CMD")), ["bundletool.exe", "bundletool.cmd"]);
        assert_eq!(candidates("tool.cmd", Os::Windows, None), ["tool.cmd"], "already has an extension");
        assert_eq!(candidates("tool", Os::Windows, Some("")), candidates("tool", Os::Windows, None), "empty PATHEXT is unset");
        assert_eq!(candidates("tool", Os::Unix, Some(".EXE")), ["tool"]);
    }

    #[test]
    fn lookup_goes_directory_by_directory() {
        // Joined as this host joins, so the test runs on any host.
        let (a, b) = (Path::new(r"C:\a"), Path::new(r"C:\b"));
        let have = [b.join("qemu-system-x86_64.exe"), a.join("adb.cmd"), b.join("adb.exe")];
        let is_file = |p: &Path| have.iter().any(|h| h == p);
        let path = r"C:\a;C:\b";
        assert_eq!(find_on("qemu-system-x86_64", path, Os::Windows, None, is_file), Some(b.join("qemu-system-x86_64.exe")));
        assert_eq!(find_on("adb", path, Os::Windows, None, is_file), Some(a.join("adb.cmd")), "first directory wins");
        assert_eq!(find_on("adb", "/a:/b", Os::Unix, None, |p| p == Path::new("/b/adb")), Some(PathBuf::from("/b/adb")));
        assert_eq!(find_on("missing", path, Os::Windows, None, is_file), None);
    }
}
