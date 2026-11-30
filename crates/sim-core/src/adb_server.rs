//! Whether an adb running on the host comes from a given `platform-tools` directory (#859): the
//! pure half of `tooling_inventory`'s `platform_tools.in_use`, over process facts the caller read
//! (`ps`'s name column, a command line), so it tests on any host.
//!
//! macOS's `ps` names a process by its full path, Linux's by its bare name; the command line's
//! first word is the path an adb server was started by (it re-runs itself by absolute path), unless
//! it was typed relative. A process whose path can't be told is "can't tell", never "elsewhere".

/// One adb process's place relative to a `platform-tools` directory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Started from the directory.
    Here,
    /// Started from somewhere else.
    Elsewhere,
    /// Its path isn't known (a bare name and no command line, or a relative one).
    Unknown,
}

fn is_sep(c: char) -> bool {
    c == '/' || c == '\\'
}

/// The final component of a process name or path.
fn base_name(path: &str) -> &str {
    path.trim().rsplit(is_sep).next().unwrap_or("")
}

/// Whether `comm` (a `ps` name column) is an adb binary.
pub fn is_adb(comm: &str) -> bool {
    matches!(base_name(comm), "adb" | "adb.exe")
}

/// Whether `path` is `dir`'s `adb` exactly: the string ends there or a space follows (arguments).
fn is_in(path: &str, dir: &str) -> bool {
    let dir = dir.trim_end_matches(is_sep);
    let Some(rest) = path.strip_prefix(dir) else { return false };
    let Some(rest) = rest.strip_prefix(is_sep) else { return false };
    let Some(rest) = rest.strip_prefix("adb") else { return false };
    let rest = rest.strip_prefix(".exe").unwrap_or(rest);
    rest.is_empty() || rest.starts_with(char::is_whitespace)
}

fn is_absolute(path: &str) -> bool {
    path.starts_with(is_sep) || path.as_bytes().get(1) == Some(&b':')
}

/// Where the adb process named `comm` runs from relative to `dir`. `args` is its command line,
/// asked only when the name carries no path.
pub fn source(comm: &str, args: impl FnOnce() -> Option<String>, dir: &str) -> Source {
    let comm = comm.trim();
    let named = if comm.contains(is_sep) { Some(comm.to_owned()) } else { args().map(|a| a.trim().to_owned()).filter(|a| is_absolute(a)) };
    match named {
        Some(p) if is_in(&p, dir) => Source::Here,
        Some(_) => Source::Elsewhere,
        None => Source::Unknown,
    }
}

/// Whether an adb from `dir` runs among `processes` (`pid`, name). `None` when the processes
/// aren't known or an adb among them has no path to compare; `Some(true)` as soon as one runs from
/// `dir`, a server or a client alike (either makes replacing the directory break it).
pub fn running_from(processes: Option<&[(i32, String)]>, args: impl Fn(i32) -> Option<String>, dir: &str) -> Option<bool> {
    let mut unknown = false;
    for (pid, comm) in processes?.iter().filter(|(_, c)| is_adb(c)) {
        match source(comm, || args(*pid), dir) {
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

    fn ps(rows: &[(i32, &str)]) -> Option<Vec<(i32, String)>> {
        Some(rows.iter().map(|(p, c)| (*p, (*c).to_owned())).collect())
    }

    #[test]
    fn a_macos_name_is_the_path() {
        let p = ps(&[(1, "/sbin/launchd"), (7, "/sdk/platform-tools/adb")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR), Some(true));
        let other = ps(&[(7, "/opt/homebrew/bin/adb")]);
        assert_eq!(running_from(other.as_deref(), |_| None, DIR), Some(false));
    }

    #[test]
    fn a_bare_name_is_told_by_its_command_line() {
        let p = ps(&[(7, "adb")]);
        let args = |_| Some("/sdk/platform-tools/adb -L tcp:5037 fork-server server --reply-fd 4".to_owned());
        assert_eq!(running_from(p.as_deref(), args, DIR), Some(true));
        let args = |_| Some("/usr/bin/adb -L tcp:5037 fork-server server".to_owned());
        assert_eq!(running_from(p.as_deref(), args, DIR), Some(false));
    }

    #[test]
    fn a_path_with_spaces_and_a_trailing_slash_still_match() {
        let dir = "/Users/a b/sdk/platform-tools/";
        let p = ps(&[(7, "adb")]);
        assert_eq!(running_from(p.as_deref(), |_| Some("/Users/a b/sdk/platform-tools/adb server".into()), dir), Some(true));
    }

    #[test]
    fn a_neighbouring_directory_or_binary_does_not_match() {
        let p = ps(&[(7, "adb")]);
        for a in ["/sdk/platform-tools-old/adb server", "/sdk/platform-tools/adbd", "/sdk/platform-tools/adb2 x", "/sdk/platform-tools"] {
            assert_eq!(running_from(p.as_deref(), |_| Some(a.into()), DIR), Some(false), "{a}");
        }
    }

    #[test]
    fn a_path_that_cant_be_told_is_not_idle() {
        let p = ps(&[(7, "adb")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR), None, "gone before its command line was read");
        assert_eq!(running_from(p.as_deref(), |_| Some("adb server".into()), DIR), None, "typed relative");
        let both = ps(&[(7, "adb"), (8, "/sdk/platform-tools/adb.exe")]);
        assert_eq!(running_from(both.as_deref(), |_| None, DIR), Some(true), "a sure yes wins");
    }

    #[test]
    fn no_adb_means_idle_and_no_listing_means_unknown() {
        let p = ps(&[(1, "launchd"), (2, "adbd-like")]);
        assert_eq!(running_from(p.as_deref(), |_| None, DIR), Some(false));
        assert_eq!(running_from(None, |_| None, DIR), None);
    }

    #[test]
    fn windows_paths_match() {
        assert_eq!(source(r"C:\sdk\platform-tools\adb.exe", || None, r"C:\sdk\platform-tools"), Source::Here);
        assert_eq!(source("adb.exe", || Some(r"D:\x\adb.exe".into()), r"C:\sdk\platform-tools"), Source::Elsewhere);
    }
}
