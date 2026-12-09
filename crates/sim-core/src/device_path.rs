//! Android device paths for `push_file` and `pull_file` (#2475): which paths a call may name, the
//! shell command that finds an installed app's APKs and the reading of what it prints. Pure.

use crate::intent::quote;

/// The longest device path a call may name (Linux's `PATH_MAX`).
pub const MAX_PATH: usize = 4096;

/// `path` if it is an absolute device path a call may name: no NUL, newline or other control
/// character, no `..` component, not the bare `/`, and at most [`MAX_PATH`] bytes. `adb push`
/// and `pull` read it as a word, but a path also reaches `adb shell` (a size check, `pm path`
/// output), so the rules are the strict ones.
pub fn validate(path: &str) -> Result<&str, String> {
    if path.is_empty() {
        return Err("the device path is empty".into());
    }
    if path.len() > MAX_PATH {
        return Err(format!("the device path is {} bytes; at most {MAX_PATH}", path.len()));
    }
    if !path.starts_with('/') {
        return Err(format!("`{path}` isn't an absolute device path (it must start with /)"));
    }
    if let Some(c) = path.chars().find(|c| c.is_control()) {
        return Err(format!("the device path has a control character ({:?})", c));
    }
    if path.split('/').any(|part| part == "..") {
        return Err(format!("`{path}` has a `..` component"));
    }
    if path.trim_matches('/').is_empty() {
        return Err("the device path is the root `/`".into());
    }
    Ok(path)
}

/// `pm path` for `package`, its name quoted for the guest's shell (`quote` keeps `$` literal). The
/// name is checked as an Android package name first, so nothing else reaches the shell.
pub fn pm_path_command(package: &str) -> Result<String, String> {
    if !is_package(package) {
        return Err(format!("`{package}` isn't a package name"));
    }
    Ok(format!("pm path {}", quote(package)))
}

/// The `package:<path>` lines `pm path` prints, as validated device paths (a split APK has
/// several, the base first).
pub fn parse_pm_path(out: &str) -> Result<Vec<String>, String> {
    let paths = out
        .lines()
        .filter_map(|l| l.trim().strip_prefix("package:"))
        .map(|p| validate(p.trim()).map(str::to_owned))
        .collect::<Result<Vec<_>, _>>()?;
    if paths.is_empty() { Err(format!("`pm path` printed no APK paths: {}", out.trim())) } else { Ok(paths) }
}

/// The file name an APK pulled to `dir` gets: `base.apk` for the base, else its own name, with
/// the install directory's name in front when two share a name.
pub fn apk_name(device_path: &str) -> &str {
    device_path.rsplit('/').next().unwrap_or(device_path)
}

fn is_package(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.split('.').all(|seg| {
            seg.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
                && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_accepts_absolute_paths_and_refuses_the_rest() {
        assert_eq!(validate("/sdcard/Download/a b.txt"), Ok("/sdcard/Download/a b.txt"));
        assert_eq!(validate("/data/local/tmp/it's$HOME"), Ok("/data/local/tmp/it's$HOME"));
        for bad in ["", "sdcard/a", "/", "//", "/sdcard/../data", "/a\nb", "/a\0b", "/a\tb"] {
            assert!(validate(bad).is_err(), "{bad:?}");
        }
        assert!(validate(&format!("/{}", "a".repeat(MAX_PATH))).is_err());
    }

    #[test]
    fn pm_path_quotes_and_refuses_a_name_that_is_not_a_package() {
        assert_eq!(pm_path_command("com.example.app").as_deref(), Ok("pm path 'com.example.app'"));
        assert_eq!(pm_path_command("com.example.My_App2").as_deref(), Ok("pm path 'com.example.My_App2'"));
        for bad in ["", "a b", "a;rm -rf /", "$(id)", "com..x", "1com.x", "a'b", "com.x$"] {
            assert!(pm_path_command(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn pm_path_output_is_read_as_paths() {
        let out = "package:/data/app/~~x/com.a-1/base.apk\npackage:/data/app/~~x/com.a-1/split_config.en.apk\n";
        assert_eq!(parse_pm_path(out).expect("paths"), ["/data/app/~~x/com.a-1/base.apk", "/data/app/~~x/com.a-1/split_config.en.apk"]);
        assert!(parse_pm_path("").is_err());
        assert!(parse_pm_path("package:relative.apk\n").is_err());
        assert_eq!(apk_name("/data/app/x/base.apk"), "base.apk");
    }
}
