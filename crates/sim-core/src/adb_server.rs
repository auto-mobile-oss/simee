//! Whether an adb running on the host comes from a given `platform-tools` directory (#859): the
//! pure half of `tooling_inventory`'s `platform_tools.in_use`, over process facts the caller read,
//! so it tests on any host.
//!
//! An adb server's `argv[0]` is the bare word `adb` (`ps` shows `adb -L tcp:5037 fork-server
//! server ...` even from the SDK), so the command line says nothing. The executable's path does:
//! `proc_pidpath` on macOS, `/proc/<pid>/exe` on Linux. `ps`'s name column is the fallback where it
//! is a path (macOS). Both sides are canonicalized, so an adb started through a symlink
//! (`/opt/homebrew/bin/adb`) is compared by what it points at. A process whose path can't be told
//! is "can't tell", never "elsewhere".

/// One adb process's place relative to a `platform-tools` directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Runs the directory's adb.
    Here,
    /// Runs another adb.
    Elsewhere,
    /// Its path isn't known.
    Unknown,
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// The final component of a process name or path.
fn base_name(path: &str) -> &str {
    path.trim().rsplit(is_sep).next().unwrap_or("")
}

/// Whether `comm` (a `ps` name column or a path) is an adb binary.
pub fn is_adb(comm: &str) -> bool {
    matches!(base_name(comm), "adb" | "adb.exe")
}

/// Whether `path` is `dir`'s `adb`.
fn is_in(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches(is_sep);
    let Some(rest) = path.strip_prefix(dir) else { return false };
    matches!(rest.strip_prefix(is_sep), Some("adb" | "adb.exe"))
}

/// Where the adb process named `comm` runs from relative to `dir`. `exe` is its executable's path
/// (asked first: it is the truth); `canon` resolves symlinks in a path (returning it unchanged when
/// it can't).
pub fn source(comm: &str, exe: impl FnOnce() -> Option<String>, dir: &str, canon: &dyn Fn(&str) -> String) -> Source {
    let comm = comm.trim();
    let path = exe().or_else(|| comm.contains(is_sep).then(|| comm.to_owned()));
    let Some(path) = path else { return Source::Unknown };
    // A running binary replaced on disk reads `<path> (deleted)` on Linux.
    let path = path.trim().strip_suffix(" (deleted)").unwrap_or(path.trim());
    let (dir_real, path_real) = (canon(dir), canon(path));
    if is_in(path, dir) || is_in(&path_real, &dir_real) || is_in(path, &dir_real) { Source::Here } else { Source::Elsewhere }
}

/// Whether an adb from `dir` runs among `processes` (`pid`, name). `None` when the processes
/// aren't known or an adb among them has no path to compare; `Some(true)` as soon as one runs from
/// `dir`, a server or a client alike (either makes replacing the directory break it).
pub fn running_from(
    processes: Option<&[(i32, String)]>,
    exe: impl Fn(i32) -> Option<String>,
    dir: &str,
    canon: &dyn Fn(&str) -> String,
) -> Option<bool> {
    let mut unknown = false;
    for (pid, comm) in processes?.iter().filter(|(_, c)| is_adb(c)) {
        match source(comm, || exe(*pid), dir, canon) {
            Source::Here => return Some(true),
            Source::Unknown => unknown = true,
            Source::Elsewhere => {}
        }
    }
    (!unknown).then_some(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIR: &str = "/sdk/platform-tools";
    /// `ps -axo pid=,comm=` on Linux, and the adb server's real argv[0].
    const SERVER_ARGS: &str = "adb -L tcp:5037 fork-server server --reply-fd 4";

    fn ps(rows: &[(i32, &str)]) -> Option<Vec<(i32, String)>> {
        Some(rows.iter().map(|(p, c)| (*p, (*c).to_owned())).collect())
    }

    fn same(p: &str) -> String {
        p.to_owned()
    }

    /// A host where `/opt/homebrew/bin/adb` is a link to the SDK's, and the SDK is itself reached
    /// through `/Users/me/Android`.
    fn links(p: &str) -> String {
        match p {
            "/opt/homebrew/bin/adb" => "/real/sdk/platform-tools/adb".into(),
            "/Users/me/Android/platform-tools" | "/sdk/linked/platform-tools" => "/real/sdk/platform-tools".into(),
            p => p.to_owned(),
        }
    }

    #[test]
    fn the_real_server_argv_says_nothing_so_the_exe_path_decides() {
        assert!(SERVER_ARGS.starts_with("adb "), "argv[0] is the bare word");
        let p = ps(&[(1, "systemd"), (7, "adb")]);
        let exe = |pid| (pid == 7).then(|| "/sdk/platform-tools/adb".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, DIR, &same), Some(true));
        let exe = |_| Some("/usr/bin/adb".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, DIR, &same), Some(false));
    }

    #[test]
    fn a_macos_name_is_the_path_when_the_exe_is_unreadable() {
        let p = ps(&[(7, "/sdk/platform-tools/adb")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR, &same), Some(true));
        let other = ps(&[(7, "/opt/other/adb")]);
        assert_eq!(running_from(other.as_deref(), |_| None, DIR, &same), Some(false));
    }

    #[test]
    fn a_symlinked_adb_is_compared_by_its_target() {
        let p = ps(&[(7, "adb")]);
        let exe = |_| Some("/opt/homebrew/bin/adb".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, "/real/sdk/platform-tools", &links), Some(true), "a link to the SDK's adb");
        assert_eq!(running_from(p.as_deref(), exe, DIR, &links), Some(false), "not the other SDK's");
        let exe = |_| Some("/real/sdk/platform-tools/adb".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, "/Users/me/Android/platform-tools", &links), Some(true), "a linked SDK directory");
        assert_eq!(running_from(p.as_deref(), exe, "/sdk/linked/platform-tools", &links), Some(true), "another link to it");
        let exe = |_| Some("/sdk/platform-tools/adb".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, "/sdk/platform-tools/", &same), Some(true), "a trailing slash");
    }

    #[test]
    fn a_neighbouring_directory_or_binary_does_not_match() {
        let p = ps(&[(7, "adb")]);
        for a in ["/sdk/platform-tools-old/adb", "/sdk/platform-tools/adbd", "/sdk/platform-tools/sub/adb", "/sdk/platform-tools"] {
            assert_eq!(running_from(p.as_deref(), |_| Some(a.into()), DIR, &same), Some(false), "{a}");
        }
    }

    #[test]
    fn a_replaced_binary_still_names_its_directory() {
        let p = ps(&[(7, "adb")]);
        let exe = |_| Some("/sdk/platform-tools/adb (deleted)".to_owned());
        assert_eq!(running_from(p.as_deref(), exe, DIR, &same), Some(true));
    }

    #[test]
    fn a_path_that_cant_be_told_is_not_idle() {
        let p = ps(&[(7, "adb")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR, &same), None, "no exe and a bare name");
        let both = ps(&[(7, "adb"), (8, "adb")]);
        let exe = |pid| (pid == 8).then(|| "/sdk/platform-tools/adb".to_owned());
        assert_eq!(running_from(both.as_deref(), exe, DIR, &same), Some(true), "a sure yes wins");
    }

    #[test]
    fn no_adb_means_idle_and_no_listing_means_unknown() {
        let p = ps(&[(1, "launchd"), (2, "adbd-like")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR, &same), Some(false));
        assert_eq!(running_from(None, |_| None, DIR, &same), None);
    }

    #[test]
    fn windows_paths_match() {
        let dir = r"C:\sdk\platform-tools";
        assert_eq!(source("adb.exe", || Some(r"C:\sdk\platform-tools\adb.exe".into()), dir, &same), Source::Here);
        assert_eq!(source("adb.exe", || Some(r"D:\x\adb.exe".into()), dir, &same), Source::Elsewhere);
    }
}
