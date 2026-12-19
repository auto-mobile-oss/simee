//! Android `install` options (#2441): the arguments of both paths, built without touching a
//! device. Stock is `adb install` / `adb install-multiple` / `pm install-existing`; native is
//! `cmd package install -r -S` with the same flags for one streamed file, `pm install-create`,
//! a streamed `install-write` and `install-commit` for splits, over simee's own adb client (a
//! device that can't stream takes pushed files: `pm install -r <path>`, `install-write <path>`).
//! Also the error mapping: `pm`'s `Failure [CODE]` into what to do about it.

use serde_json::Value;

/// What the caller asked for beyond "install these over what is there".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// `-d`: accept an older version code than the installed app's.
    pub downgrade: bool,
    /// `-g`: grant every permission the manifest requests.
    pub grant_all: bool,
    /// `-t`: accept an app built `android:testOnly` (an IDE's debug build).
    pub test_only: bool,
    /// `--user`: a user id, `current` or `all`; `None` is the device's default.
    pub user: Option<String>,
}

impl Options {
    /// Reads `downgrade`, `grant_all`, `test` and `user` from a call's parameters.
    pub fn from_params(p: &Value) -> Result<Options, String> {
        let flag = |key: &str| match p.get(key) {
            None | Some(Value::Null) => Ok(false),
            Some(Value::Bool(b)) => Ok(*b),
            Some(_) => Err(format!("`{key}` must be true or false")),
        };
        let user = match p.get("user") {
            None | Some(Value::Null) => None,
            Some(Value::String(u)) => Some(check_user(u)?),
            // A bare user id (`10`) is as natural as `"10"`.
            Some(Value::Number(n)) if n.as_u64().is_some() => Some(n.to_string()),
            Some(_) => return Err("`user` is a user id (`10`), `current` or `all`".into()),
        };
        Ok(Options { downgrade: flag("downgrade")?, grant_all: flag("grant_all")?, test_only: flag("test")?, user })
    }

    /// Whether any option is set (an `.aab` through bundletool takes none of them).
    pub fn any(&self) -> bool {
        self.downgrade || self.grant_all || self.test_only || self.user.is_some()
    }

    /// The flags `adb install` and `pm install-create` share, after the replace flag: `-d`, `-g`,
    /// `-t`, `--user <u>`.
    fn flags(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.downgrade {
            out.push("-d".into());
        }
        if self.grant_all {
            out.push("-g".into());
        }
        if self.test_only {
            out.push("-t".into());
        }
        if let Some(u) = &self.user {
            out.push("--user".into());
            out.push(u.clone());
        }
        out
    }
}

/// A user id, `current` or `all`: the values `adb install --user` and `pm` take.
pub fn check_user(user: &str) -> Result<String, String> {
    let user = user.trim();
    if matches!(user, "current" | "all") || (!user.is_empty() && user.bytes().all(|b| b.is_ascii_digit())) {
        Ok(user.to_owned())
    } else {
        Err(format!("`user` is a user id (`10`), `current` or `all`, not `{user}`"))
    }
}

/// `adb install -r [-d] [-g] [-t] [--user u] <apk>`, or `install-multiple` for several (the
/// arguments after `-s <serial>`).
pub fn adb_args(options: &Options, files: &[String]) -> Vec<String> {
    let mut args = vec![if files.len() > 1 { "install-multiple" } else { "install" }.to_owned(), "-r".into()];
    args.extend(options.flags());
    args.extend(files.iter().cloned());
    args
}

/// `pm install-existing [--user u] <package>`: the app another user has, for this one.
pub fn existing_command(package: &str, user: Option<&str>) -> String {
    match user {
        Some(u) => format!("pm install-existing --user {u} {package}"),
        None => format!("pm install-existing {package}"),
    }
}

/// `pm install -r [-d] [-g] [-t] [--user u] <remote path>`: one file already on the device, the
/// form `adb install` itself falls back to and the one a plain install has always used.
pub fn install_command(options: &Options, remote: &str) -> String {
    let mut parts = vec!["pm install -r".to_owned()];
    parts.extend(options.flags());
    parts.push(remote.to_owned());
    parts.join(" ")
}

/// The arguments after `cmd package` that install one APK streamed on the command's input, as
/// `adb install` does (#4387): `install -r [-d] [-g] [-t] [--user u] -S <bytes>`. No file lands
/// in `/data/local/tmp` and the device copies the APK once, into the install session.
pub fn stream_install_args(options: &Options, bytes: u64) -> Vec<String> {
    let mut args = vec!["install".to_owned(), "-r".into()];
    args.extend(options.flags());
    args.extend(["-S".into(), bytes.to_string()]);
    args
}

/// The arguments after `cmd package` that write one file of a session from the command's input:
/// `install-write -S <bytes> <session> <name> -`, what `adb install-multiple` streams.
pub fn stream_write_args(session: u64, name: &str, bytes: u64) -> Vec<String> {
    ["install-write", "-S", &bytes.to_string(), &session.to_string(), name, "-"].map(String::from).to_vec()
}

/// `pm install-create -r [-d] [-g] [-t] [--user u] -S <total bytes>`.
pub fn create_command(options: &Options, total_bytes: u64) -> String {
    let mut parts = vec!["pm install-create -r".to_owned()];
    parts.extend(options.flags());
    parts.push(format!("-S {total_bytes}"));
    parts.join(" ")
}

/// The session id in `Success: created install session [1234]`.
pub fn session_id(out: &str) -> Result<u64, String> {
    out.split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .and_then(|(id, _)| id.trim().parse().ok())
        .filter(|_| out.contains("created install session"))
        .ok_or_else(|| format!("pm install-create gave no session: {}", out.trim()))
}

/// `pm install-write -S <bytes> <session> <name> <remote path>`: one file of the session. `name`
/// is `base.apk` or the split's file name.
pub fn write_command(session: u64, name: &str, bytes: u64, remote: &str) -> String {
    format!("pm install-write -S {bytes} {session} {name} {remote}")
}

/// `pm install-commit <session>`.
pub fn commit_command(session: u64) -> String {
    format!("pm install-commit {session}")
}

/// `pm install-abandon <session>`: after a failed write, so the session doesn't linger.
pub fn abandon_command(session: u64) -> String {
    format!("pm install-abandon {session}")
}

/// Names for a session's files: unique, ending `.apk`, from the host files' names (two files can
/// share a name in different directories).
pub fn session_names(files: &[String]) -> Vec<String> {
    files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let base = f.rsplit(['/', '\\']).next().unwrap_or(f);
            let clean: String =
                base.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
            format!("{i}-{clean}")
        })
        .collect()
}

/// The error text for a failed install or `install-existing`: pm's `Failure [CODE: detail]`
/// with what to do about the codes callers hit, the raw line otherwise.
pub fn explain(failure: &str) -> String {
    if failure.contains("timed out") {
        return format!(
            "{failure} (an install that takes this long is usually a wedged guest: check `adb devices` and boot state, then retry)"
        );
    }
    let code = failure.split_once('[').and_then(|(_, rest)| rest.split([':', ']']).next()).unwrap_or("").trim();
    let hint = match code {
        "INSTALL_FAILED_VERSION_DOWNGRADE" => {
            "downgrade refused: the installed app has a newer version code; pass `downgrade: true` (a non-debuggable app needs a \
             debuggable build or a userdebug image), or uninstall it first"
        }
        "INSTALL_FAILED_TEST_ONLY" => "the app is built testOnly: pass `test: true`",
        "INSTALL_FAILED_ALREADY_EXISTS" | "INSTALL_FAILED_UPDATE_INCOMPATIBLE" | "INSTALL_FAILED_SHARED_USER_INCOMPATIBLE" => {
            "the installed app is signed with another key: uninstall it first"
        }
        "INSTALL_FAILED_INSUFFICIENT_STORAGE" => "the device is out of storage",
        "INSTALL_FAILED_OLDER_SDK" => "the app needs a newer Android than this device runs",
        "INSTALL_FAILED_MISSING_SPLIT" => "a split the app needs is missing: pass every APK of the app in `paths`",
        "INSTALL_FAILED_USER_RESTRICTED" => "the user may not install apps",
        _ => return failure.to_owned(),
    };
    format!("{hint} ({code})")
}

/// Whether `text` (an install's output) is `pm`'s success: a `Success` line and no `Failure`.
pub fn succeeded(text: &str) -> bool {
    text.lines().any(|l| l.trim().starts_with("Success")) && !text.contains("Failure")
}

/// The outcome of `pm install-existing`: `Package <p> installed for user: <u>`.
pub fn existing_succeeded(text: &str) -> bool {
    text.contains("installed for user") && !text.contains("Failure") && !text.contains("Error")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| (*x).to_owned()).collect()
    }

    #[test]
    fn the_plain_call_is_install_r() {
        assert_eq!(adb_args(&Options::default(), &s(&["a.apk"])), s(&["install", "-r", "a.apk"]));
        assert!(!Options::default().any());
    }

    #[test]
    fn every_option_is_its_flag_in_a_fixed_order() {
        let o = Options::from_params(&json!({"downgrade": true, "grant_all": true, "test": true, "user": 10})).expect("options");
        assert_eq!(adb_args(&o, &s(&["a.apk"])), s(&["install", "-r", "-d", "-g", "-t", "--user", "10", "a.apk"]));
        assert_eq!(install_command(&o, "'/data/local/tmp/a.apk'"), "pm install -r -d -g -t --user 10 '/data/local/tmp/a.apk'");
        assert_eq!(install_command(&Options::default(), "/x.apk"), "pm install -r /x.apk");
        assert_eq!(stream_install_args(&o, 42), s(&["install", "-r", "-d", "-g", "-t", "--user", "10", "-S", "42"]));
        assert_eq!(stream_install_args(&Options::default(), 7), s(&["install", "-r", "-S", "7"]));
        assert_eq!(stream_write_args(3, "0-base.apk", 42), s(&["install-write", "-S", "42", "3", "0-base.apk", "-"]));
        assert_eq!(create_command(&o, 99), "pm install-create -r -d -g -t --user 10 -S 99");
    }

    #[test]
    fn several_files_are_install_multiple() {
        let o = Options { grant_all: true, ..Options::default() };
        assert_eq!(adb_args(&o, &s(&["base.apk", "split.apk"])), s(&["install-multiple", "-r", "-g", "base.apk", "split.apk"]));
    }

    #[test]
    fn a_user_is_an_id_current_or_all() {
        for ok in ["0", "10", "current", "all"] {
            assert_eq!(check_user(ok).as_deref(), Ok(ok));
        }
        for bad in ["", "-1", "me", "1 0", "10; rm"] {
            assert!(check_user(bad).is_err(), "{bad}");
        }
        assert!(Options::from_params(&json!({"user": true})).is_err());
        assert!(Options::from_params(&json!({"downgrade": "yes"})).expect_err("flag").contains("true or false"));
    }

    #[test]
    fn install_existing_names_the_user_when_given() {
        assert_eq!(existing_command("com.a.b", None), "pm install-existing com.a.b");
        assert_eq!(existing_command("com.a.b", Some("10")), "pm install-existing --user 10 com.a.b");
        assert!(existing_succeeded("Package com.a.b installed for user: 10"));
        assert!(!existing_succeeded("Error: Package com.a.b doesn't exist"));
    }

    #[test]
    fn a_session_is_created_written_and_committed() {
        assert_eq!(session_id("Success: created install session [1234]\n"), Ok(1234));
        assert!(session_id("Failure [INSTALL_FAILED_INVALID_URI]").is_err());
        assert_eq!(
            write_command(7, "0-base.apk", 12, "/data/local/tmp/x/0-base.apk"),
            "pm install-write -S 12 7 0-base.apk /data/local/tmp/x/0-base.apk"
        );
        assert_eq!(commit_command(7), "pm install-commit 7");
        assert_eq!(abandon_command(7), "pm install-abandon 7");
        assert_eq!(session_names(&s(&["/a/base.apk", "/b/base.apk", "/c/we ird.apk"])), s(&["0-base.apk", "1-base.apk", "2-we_ird.apk"]));
    }

    #[test]
    fn a_refused_downgrade_says_how_to_allow_it() {
        let e = explain("adb: failed to install a.apk: Failure [INSTALL_FAILED_VERSION_DOWNGRADE]");
        assert!(
            e.starts_with("downgrade refused") && e.contains("`downgrade: true`") && e.ends_with("(INSTALL_FAILED_VERSION_DOWNGRADE)"),
            "{e}"
        );
        assert!(explain("Failure [INSTALL_FAILED_TEST_ONLY]").contains("`test: true`"));
        assert!(explain("`adb -s emulator-5554 install -r a.apk` timed out after 300s; stopped it").contains("wedged guest"));
        assert_eq!(explain("Failure [SOMETHING_NEW: x]"), "Failure [SOMETHING_NEW: x]");
        assert_eq!(explain("error: device offline"), "error: device offline");
    }

    #[test]
    fn success_needs_a_success_line_and_no_failure() {
        assert!(succeeded("Performing Streamed Install\nSuccess\n"));
        assert!(succeeded("Success: streamed 1 file\n"));
        assert!(!succeeded("Success\nFailure [X]"));
        assert!(!succeeded(""));
    }
}
