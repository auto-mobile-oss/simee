//! The directories simee writes to beside its state directory ([`crate::state_dir`]), and what sets
//! each (#5611): the cache (rebuilt when it is missing), kept downloads, and the run directory
//! (locks, network segments, short sockets). `--cache-dir`, `--download-dir` and `--run-dir` set the
//! variables here for one command and its children; `host.toml` sets them for a server.
//!
//! The run directory is apart from the cache because processes with different ones don't see each
//! other's locks: redirecting or emptying a cache must not let two emulators write one disk image.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Names the cache directory.
pub const CACHE_ENV: &str = "SIMEE_CACHE_DIR";
/// Names the directory downloaded archives are kept in.
pub const DOWNLOAD_ENV: &str = "SIMEE_DOWNLOAD_DIR";
/// Names the run directory.
pub const RUN_ENV: &str = "SIMEE_RUN_DIR";
/// Names the directory AVDs are in (#5612), over `ANDROID_AVD_HOME`.
pub const AVD_ENV: &str = "SIMEE_AVD_DIR";
/// Names the Android SDK, over `ANDROID_HOME` and `ANDROID_SDK_ROOT`.
pub const SDK_ENV: &str = "SIMEE_ANDROID_SDK_DIR";
/// Names the directory simee installs Xcodes in.
pub const XCODE_ENV: &str = "SIMEE_XCODE_DIR";

/// The longest socket directory [`short_socket_dir`] takes from the run directory: with the longest
/// name put in it the path still fits macOS's 103 bytes.
const SHORT: usize = 60;

/// `key`'s directory, made absolute against the working directory. Unset and empty are `None`.
fn named(var: &dyn Fn(&str) -> Option<OsString>, key: &str) -> Option<PathBuf> {
    let dir = PathBuf::from(var(key).filter(|v| !v.is_empty())?);
    Some(std::path::absolute(&dir).unwrap_or(dir))
}

fn env(key: &str) -> Option<OsString> {
    std::env::var_os(key)
}

/// `~/Library/Caches/simee`, on every host: where caches and locks are when nothing names a place.
fn home_cache(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    var("HOME").filter(|h| !h.is_empty()).map(|h| PathBuf::from(h).join("Library/Caches/simee"))
}

fn cache_from(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    named(var, CACHE_ENV).or_else(|| home_cache(var))
}

fn locks_from(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    named(var, RUN_ENV).or_else(|| home_cache(var))
}

/// The cache: `$SIMEE_CACHE_DIR`, else `~/Library/Caches/simee`. `None` without a home directory.
pub fn cache_dir() -> Option<PathBuf> {
    cache_from(&env)
}

/// The directory `name` of the cache, under the temporary directory when there is no cache.
pub fn cache_subdir(name: &str) -> PathBuf {
    cache_dir().unwrap_or_else(|| std::env::temp_dir().join("Library/Caches/simee")).join(name)
}

/// Where archives of kind `kind` (`sdk`, `runtimes`) are kept: under `$SIMEE_DOWNLOAD_DIR`. Unset,
/// simee keeps none.
pub fn download_dir(kind: &str) -> Option<PathBuf> {
    named(&env, DOWNLOAD_ENV).map(|d| d.join(kind))
}

/// What holds the lock directories: `$SIMEE_RUN_DIR`, else `~/Library/Caches/simee`. Never the
/// redirected cache (this module's doc says why).
pub fn locks_dir() -> Option<PathBuf> {
    locks_from(&env)
}

/// Where Xcodes are installed when `$SIMEE_XCODE_DIR` says so; it is looked in for them too.
pub fn xcode_dir() -> Option<PathBuf> {
    named(&env, XCODE_ENV)
}

/// The platform's own variables that [`AVD_ENV`] and [`SDK_ENV`] stand for, where `var` doesn't
/// have them so already: with these set, `adb`, `avdmanager` and every other child process sees the
/// devices and the SDK simee sees.
pub fn platform_vars(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<(&'static str, OsString)> {
    [(AVD_ENV, "ANDROID_AVD_HOME"), (SDK_ENV, "ANDROID_HOME"), (SDK_ENV, "ANDROID_SDK_ROOT")]
        .into_iter()
        .filter_map(|(ours, theirs)| Some((theirs, named(var, ours)?.into_os_string())))
        .filter(|(theirs, dir)| var(theirs).as_ref() != Some(dir))
        .collect()
}

/// The directory for sockets whose own place is too deep for a socket path: `$SIMEE_RUN_DIR/s`
/// when it is short enough itself, else `None` (the caller's private directory in `/tmp`).
pub fn short_socket_dir() -> Option<PathBuf> {
    short_from(&env)
}

fn short_from(var: &dyn Fn(&str) -> Option<OsString>) -> Option<PathBuf> {
    named(var, RUN_ENV).map(|d| d.join("s")).filter(|d| d.as_os_str().len() <= SHORT)
}

/// One directory as `doctor` and `identity` report it.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub struct Row {
    /// `state`, `cache`, `downloads` or `run`; `avd`, `android_sdk`, `ios_device_set` or `xcode`
    /// (`sim-api` adds those, #5612); or, only while its variable is set, a part of one
    /// that is somewhere else (`NARROWER`).
    pub name: &'static str,
    /// `None`: there is none (no home directory, or no downloads are kept).
    pub path: Option<String>,
    /// The variable that set it, or `default`.
    pub set_by: &'static str,
}

fn row(var: &dyn Fn(&str) -> Option<OsString>, name: &'static str, key: &'static str, path: Option<&Path>) -> Row {
    let set = var(key).is_some_and(|v| !v.is_empty());
    Row { name, path: path.map(|p| p.display().to_string()), set_by: if set { key } else { "default" } }
}

/// Variables that move one part of a directory above and win over it, so a caller who named the
/// directory can see that part went elsewhere: the row's name and the variable.
const NARROWER: [(&str, &str); 5] = [
    ("perf", "SIMEE_PERF_DIR"),
    ("sdk_downloads", "SIMEE_SDK_CACHE"),
    ("runtime_downloads", "SIMEE_RUNTIME_CACHE"),
    ("logs", "SIMEE_LOG_DIR"),
    ("mcp_audit", "SIMEE_MCP_AUDIT_DIR"),
];

/// `address` (`https://host/path?query`) as rows and messages show it: without its query, its
/// fragment and a user before the host. Text that isn't an address only loses what follows a `?` or `#`.
pub fn address_shown(address: &str) -> String {
    let whole = address.split(['?', '#']).next().unwrap_or(address);
    let Some((scheme, rest)) = whole.split_once("://") else { return whole.to_owned() };
    let (authority, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
    // `name:text` where a host has a port: a user, whose password may have a slash in it.
    let user = authority.rsplit_once(':').is_some_and(|(_, port)| !port.ends_with(']') && !port.bytes().all(|b| b.is_ascii_digit()));
    match rest.rsplit_once('@') {
        Some((_, host)) if user => format!("{scheme}://{host}"),
        _ if user => format!("{scheme}://...{path}"),
        _ => format!("{scheme}://{}{path}", authority.rsplit('@').next().unwrap_or(authority)),
    }
}

fn narrower(var: &dyn Fn(&str) -> Option<OsString>) -> Vec<Row> {
    let row = |(name, key): (&'static str, &'static str)| {
        let set = var(key).filter(|v| !v.is_empty())?;
        let path = match name {
            // The store ignores a relative one.
            "perf" => Some(PathBuf::from(&set)).filter(|p| p.is_absolute())?,
            // This one may be a mirror's URL or a bucket's.
            "runtime_downloads" if set.to_string_lossy().contains("://") => PathBuf::from(address_shown(&set.to_string_lossy())),
            _ => named(var, key)?,
        };
        Some(Row { name, path: Some(path.display().to_string()), set_by: key })
    };
    NARROWER.into_iter().filter_map(row).collect()
}

/// Every directory of this process and what set it.
pub fn report() -> Vec<Row> {
    let mut rows = vec![
        row(&env, "state", "SIMEE_STATE_DIR", crate::state_dir::state_dir().as_deref()),
        row(&env, "cache", CACHE_ENV, cache_dir().as_deref()),
        row(&env, "downloads", DOWNLOAD_ENV, named(&env, DOWNLOAD_ENV).as_deref()),
        row(&env, "run", RUN_ENV, locks_dir().as_deref()),
    ];
    rows.extend(narrower(&env));
    rows
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn vars(set: &'static [(&'static str, &'static str)]) -> impl Fn(&str) -> Option<OsString> {
        move |k| set.iter().find(|(n, _)| *n == k).map(|(_, v)| OsString::from(v))
    }

    #[test]
    fn the_variable_then_the_home_directory() {
        let v = vars(&[("HOME", "/h"), (CACHE_ENV, "/c"), (RUN_ENV, "/r")]);
        assert_eq!((cache_from(&v), locks_from(&v)), (Some("/c".into()), Some("/r".into())));
        let v = vars(&[("HOME", "/h"), (CACHE_ENV, ""), (RUN_ENV, "")]);
        assert_eq!(cache_from(&v), Some("/h/Library/Caches/simee".into()), "empty is unset");
        assert_eq!(locks_from(&v), cache_from(&v));
        assert_eq!(cache_from(&vars(&[])), None);
    }

    #[test]
    fn a_redirected_cache_leaves_the_locks_where_every_emulator_looks() {
        let v = vars(&[("HOME", "/h"), (CACHE_ENV, "/c")]);
        assert_eq!(locks_from(&v), Some("/h/Library/Caches/simee".into()));
    }

    #[test]
    fn the_platforms_variables_follow_simees() {
        assert!(platform_vars(&vars(&[("ANDROID_HOME", "/sdk")])).is_empty(), "nothing of ours is set");
        let v = vars(&[(AVD_ENV, "/a"), (SDK_ENV, "/s"), ("ANDROID_HOME", "/other"), ("ANDROID_SDK_ROOT", "/s")]);
        assert_eq!(platform_vars(&v), [("ANDROID_AVD_HOME", OsString::from("/a")), ("ANDROID_HOME", OsString::from("/s"))]);
    }

    #[test]
    fn a_relative_directory_is_made_absolute() {
        let dir = cache_from(&vars(&[(CACHE_ENV, "c")])).expect("a directory");
        assert!(dir.is_absolute() && dir.ends_with("c"), "{dir:?}");
    }

    #[test]
    fn a_deep_run_directory_holds_no_sockets() {
        assert_eq!(short_from(&vars(&[(RUN_ENV, "/r")])), Some("/r/s".into()));
        assert_eq!(short_from(&vars(&[(RUN_ENV, "/a/run/directory/that/is/much/too/deep/for/any/unix/socket/path")])), None);
        assert_eq!(short_from(&vars(&[("HOME", "/h")])), None);
    }

    #[test]
    fn a_narrower_variable_has_a_row_only_while_it_counts() {
        assert!(narrower(&vars(&[("SIMEE_LOG_DIR", ""), ("SIMEE_PERF_DIR", "relative")])).is_empty());
        let rows = narrower(&vars(&[("SIMEE_PERF_DIR", "/p"), ("SIMEE_RUNTIME_CACHE", "https://m.example/r")]));
        let got: Vec<_> = rows.iter().map(|r| (r.name, r.path.as_deref(), r.set_by)).collect();
        let want = [("perf", Some("/p"), "SIMEE_PERF_DIR"), ("runtime_downloads", Some("https://m.example/r"), "SIMEE_RUNTIME_CACHE")];
        assert_eq!(got, want);
    }

    #[test]
    fn an_address_is_shown_without_its_query() {
        for (address, shown) in [
            ("https://m.example/r?token=t0ken", "https://m.example/r"),
            ("https://m.example:8443/a@b#t0ken", "https://m.example:8443/a@b"),
            ("s3://farm-cache/rt", "s3://farm-cache/rt"),
            ("http://[::1]:9000/r", "http://[::1]:9000/r"),
            ("http://[::1]/r", "http://[::1]/r"),
            ("https://user@m.example/r", "https://m.example/r"),
            ("https://user:t0ken@m.example:1/r", "https://m.example:1/r"),
            ("s3://user:t0/ken@farm-cache/rt", "s3://farm-cache/rt"),
            ("https://user:t0?ken@m.example/r", "https://..."),
            ("m.example/r?token=t0ken", "m.example/r"),
        ] {
            assert_eq!(address_shown(address), shown, "{address}");
        }
        let rows = narrower(&vars(&[("SIMEE_RUNTIME_CACHE", "https://m.example/r?token=t0ken")]));
        assert_eq!(rows[0].path.as_deref(), Some("https://m.example/r"));
    }

    #[test]
    fn a_row_says_what_set_it() {
        let v = vars(&[(CACHE_ENV, "/c")]);
        assert_eq!(row(&v, "cache", CACHE_ENV, Some(Path::new("/c"))).set_by, CACHE_ENV);
        assert_eq!(row(&v, "run", RUN_ENV, None), Row { name: "run", path: None, set_by: "default" });
    }
}
