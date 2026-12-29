//! Which version of a crate the build uses, as pure functions over text: `build.rs` includes this file (`#[path]`),
//! and the tests below run in the crate's own test build. The version is the one `Cargo.lock` names, never the newest
//! one that happens to be unpacked in a registry.

use std::path::PathBuf;

/// The version `Cargo.lock` gives `name`: an error that says why when it has none or several, as a build can't tell which
/// of two the program links.
#[allow(dead_code, reason = "build.rs uses it where it builds the decoder; the tests everywhere")]
pub fn locked(lock: &str, name: &str) -> Result<String, String> {
    let mut found = Vec::new();
    for package in lock.split("[[package]]").skip(1) {
        let field =
            |key: &str| package.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix(" = \"")?.strip_suffix('"')).map(str::to_owned);
        if field("name").as_deref() == Some(name) {
            found.extend(field("version"));
        }
    }
    match found.as_slice() {
        [one] => Ok(one.clone()),
        [] => Err(format!("Cargo.lock names no {name}")),
        many => Err(format!("Cargo.lock names {name} {}: which one is linked can't be told here", many.join(" and "))),
    }
}

/// The folder of exactly `version` among the registry's unpacked `(version, folder)`: never another, however much newer.
#[allow(dead_code, reason = "build.rs uses it where it builds the decoder; the tests everywhere")]
pub fn exact(found: &[(String, PathBuf)], version: &str) -> Option<PathBuf> {
    found.iter().find(|(v, _)| v == version).map(|(_, dir)| dir.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "version = 4\n\n[[package]]\nname = \"iced-x86\"\nversion = \"1.22.0\"\nsource = \"registry+x\"\n\n\
        [[package]]\nname = \"lazy_static\"\nversion = \"1.5.1\"\n\n[[package]]\nname = \"nom\"\nversion = \"7.1.3\"\n\n\
        [[package]]\nname = \"nom\"\nversion = \"8.0.0\"\n";

    #[test]
    fn the_lock_names_one_version() {
        assert_eq!(locked(LOCK, "iced-x86").as_deref(), Ok("1.22.0"));
        assert_eq!(locked(LOCK, "lazy_static").as_deref(), Ok("1.5.1"));
    }

    #[test]
    fn no_version_or_two_is_an_error_that_says_so() {
        assert_eq!(locked(LOCK, "absent"), Err("Cargo.lock names no absent".to_owned()));
        assert!(locked(LOCK, "nom").is_err_and(|e| e.contains("7.1.3 and 8.0.0")));
    }

    #[test]
    fn the_locked_version_is_taken_when_a_newer_one_is_unpacked() {
        let there: Vec<_> =
            ["1.20.0", "1.22.0", "1.23.1"].iter().map(|v| (v.to_string(), PathBuf::from(format!("iced-x86-{v}")))).collect();
        assert_eq!(exact(&there, "1.22.0"), Some(PathBuf::from("iced-x86-1.22.0")));
        assert_eq!(exact(&there, "1.21.0"), None, "an absent version is not replaced by another");
    }
}
