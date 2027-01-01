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

    /// Whether any option is set.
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

/// The key bundletool signs an `.aab`'s APKs with (its own debug key when none is given).
#[derive(Clone, PartialEq, Eq)]
pub struct Keystore {
    pub path: String,
    pub alias: String,
    pub store_password: String,
    pub key_password: String,
}

/// Never the passwords.
impl std::fmt::Debug for Keystore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Keystore").field("path", &self.path).field("alias", &self.alias).finish_non_exhaustive()
    }
}

/// `install`'s `bundle` (#4780): what bundletool is told about an `.aab` or an `.apks` set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Bundle {
    pub keystore: Option<Keystore>,
    /// The dynamic feature modules to install, or `_ALL_`; none is the set's install-time ones.
    pub modules: Vec<String>,
    /// Build for testing on-demand modules without the Play Store (`--local-testing`).
    pub local_testing: bool,
}

impl Bundle {
    /// Reads `bundle: {keystore?: {path, alias, store_password, key_password?}, modules?, local_testing?}`.
    pub fn from_params(p: &Value) -> Result<Option<Bundle>, String> {
        let fields = match p.get("bundle") {
            None | Some(Value::Null) => return Ok(None),
            Some(Value::Object(fields)) => fields,
            Some(_) => return Err("`bundle` is an object: {keystore?, modules?, local_testing?}".into()),
        };
        if let Some(key) = fields.keys().find(|k| !matches!(k.as_str(), "keystore" | "modules" | "local_testing")) {
            return Err(format!("`bundle` takes keystore, modules and local_testing, not `{key}`"));
        }
        let keystore = match fields.get("keystore") {
            None | Some(Value::Null) => None,
            Some(v) => Some(keystore(v)?),
        };
        let modules = match fields.get("modules") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(names)) => names
                .iter()
                .map(|n| match n.as_str() {
                    Some(n) if !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') => Ok(n.to_owned()),
                    _ => Err(format!("`bundle.modules` is a list of module names (or `_ALL_`), not {n}")),
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err("`bundle.modules` is a list of module names (or `_ALL_`)".into()),
        };
        let local_testing = match fields.get("local_testing") {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            Some(_) => return Err("`bundle.local_testing` must be true or false".into()),
        };
        Ok(Some(Bundle { keystore, modules, local_testing }))
    }
}

fn keystore(v: &Value) -> Result<Keystore, String> {
    let text = |key: &str| match v.get(key) {
        // bundletool reads the first line of a password file, and no more.
        Some(Value::String(s)) if !s.is_empty() && !s.contains(['\n', '\r']) => Ok(Some(s.clone())),
        None | Some(Value::Null) => Ok(None),
        Some(_) => Err(format!("`bundle.keystore.{key}` is one line of text")),
    };
    let need = |key: &str| text(key)?.ok_or_else(|| format!("`bundle.keystore` needs `{key}`"));
    let store_password = need("store_password")?;
    Ok(Keystore {
        path: need("path")?,
        alias: need("alias")?,
        key_password: text("key_password")?.unwrap_or_else(|| store_password.clone()),
        store_password,
    })
}

/// `bundletool build-apks`' arguments for the device `serial`. `passwords` are the files holding the
/// keystore's two passwords (store, key): they are never on the command line, which any process of
/// this host can list.
pub fn build_apks_args(aab: &str, output: &str, adb: &str, serial: &str, bundle: &Bundle, passwords: Option<(&str, &str)>) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "build-apks".into(),
        format!("--bundle={aab}"),
        format!("--output={output}"),
        "--connected-device".into(),
        "--overwrite".into(),
        format!("--adb={adb}"),
        format!("--device-id={serial}"),
    ];
    if bundle.local_testing {
        args.push("--local-testing".into());
    }
    if let (Some(k), Some((store, key))) = (&bundle.keystore, passwords) {
        args.extend([
            format!("--ks={}", k.path),
            format!("--ks-key-alias={}", k.alias),
            format!("--ks-pass=file:{store}"),
            format!("--key-pass=file:{key}"),
        ]);
    }
    args
}

/// `bundletool install-apks`' arguments. It takes no user: it installs for every one.
pub fn install_apks_args(apks: &str, adb: &str, serial: &str, modules: &[String], options: &Options) -> Vec<String> {
    let mut args = vec!["install-apks".into(), format!("--apks={apks}"), format!("--adb={adb}"), format!("--device-id={serial}")];
    if !modules.is_empty() {
        args.push(format!("--modules={}", modules.join(",")));
    }
    for (on, flag) in [
        (options.downgrade, "--allow-downgrade"),
        (options.grant_all, "--grant-runtime-permissions"),
        (options.test_only, "--allow-test-only"),
    ] {
        if on {
            args.push(flag.into());
        }
    }
    args
}

/// What a failed bundletool run says went wrong, out of the Java stack trace it prints: `pm`'s own
/// code explained as [`explain`] does, else the first line of the error. `secrets` are masked.
pub fn bundletool_failure(output: &str, secrets: &[&str]) -> String {
    let lines = || output.lines().map(str::trim).filter(|l| !l.is_empty());
    let line = match lines().find(|l| failure_code(l).is_some()) {
        Some(l) => {
            let code = failure_code(l).unwrap_or_default();
            let said = explain(&format!("Failure [{code}]"));
            if said.starts_with("Failure [") { l.to_owned() } else { said }
        }
        None => lines()
            .find(|l| l.starts_with("[BT:") || l.starts_with("Error") || l.contains("Exception:"))
            .or_else(|| lines().next_back())
            .unwrap_or("no output")
            .to_owned(),
    };
    secrets.iter().filter(|s| !s.is_empty()).fold(line, |line, secret| line.replace(secret, "***"))
}

/// The first `INSTALL_FAILED_…` or `INSTALL_PARSE_FAILED_…` in `text`.
pub fn failure_code(text: &str) -> Option<&str> {
    let from = &text[["INSTALL_FAILED_", "INSTALL_PARSE_FAILED_"].iter().filter_map(|w| text.find(w)).min()?..];
    Some(&from[..from.find(|c: char| !(c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')).unwrap_or(from.len())])
}

/// The code of a refusal that uninstalling the app gets past: an older version code than the
/// installed one's, or another signing key. `error` is an install's error text.
pub fn uninstall_gets_past(error: &str) -> Option<&str> {
    failure_code(error).filter(|code| {
        matches!(
            *code,
            "INSTALL_FAILED_VERSION_DOWNGRADE" | "INSTALL_FAILED_UPDATE_INCOMPATIBLE" | "INSTALL_FAILED_SHARED_USER_INCOMPATIBLE"
        )
    })
}

/// `signing_sha256`: the complete set of certificates an installed app must be signed with, as
/// `app_info` lists them. Colons (`keytool`'s form) and case don't matter.
pub fn signers(p: &Value) -> Result<Option<Vec<String>>, String> {
    let list = match p.get("signing_sha256") {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Array(list)) if !list.is_empty() => list.clone(),
        Some(one @ Value::String(_)) => vec![one.clone()],
        Some(_) => return Err("`signing_sha256` is a list of certificate SHA-256 digests".into()),
    };
    let mut out = Vec::with_capacity(list.len());
    for v in &list {
        let digest = v.as_str().unwrap_or_default().replace(':', "").to_ascii_lowercase();
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(format!("`signing_sha256` takes SHA-256 digests (64 hex characters, colons allowed), not {v}"));
        }
        out.push(digest);
    }
    out.sort();
    out.dedup();
    Ok(Some(out))
}

/// Whether the installed `package`, signed by `actual`, has exactly the `expected` certificates.
pub fn check_signers(package: &str, expected: &[String], actual: &[String]) -> Result<(), String> {
    let mut actual: Vec<String> = actual.iter().map(|c| c.to_ascii_lowercase()).collect();
    actual.sort();
    actual.dedup();
    if actual.is_empty() {
        return Err(format!("the installed `{package}`'s signing certificates can't be read, so it is left as it is"));
    }
    if actual == expected {
        return Ok(());
    }
    Err(format!("the installed `{package}` is signed by {}, not {}: it is left as it is", actual.join(", "), expected.join(", ")))
}

/// The APKs among the file names of a directory of splits, the base first: `base.apk` or
/// `base-master.apk`, else the first by name.
pub fn split_files(names: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut apks: Vec<String> = names.into_iter().filter(|n| n.to_ascii_lowercase().ends_with(".apk") && !n.starts_with('.')).collect();
    apks.sort();
    if let Some(at) = apks.iter().position(|n| matches!(n.to_ascii_lowercase().as_str(), "base.apk" | "base-master.apk")) {
        let base = apks.remove(at);
        apks.insert(0, base);
    }
    apks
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
             debuggable build or a userdebug image), or `allow_destructive_recovery: true` to uninstall it, with its data, first"
        }
        "INSTALL_FAILED_TEST_ONLY" => "the app is built testOnly: pass `test: true`",
        "INSTALL_FAILED_ALREADY_EXISTS" | "INSTALL_FAILED_UPDATE_INCOMPATIBLE" | "INSTALL_FAILED_SHARED_USER_INCOMPATIBLE" => {
            "the installed app is signed with another key: uninstall it first, or pass `allow_destructive_recovery: true` to uninstall it, with its data, and install this one"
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
    fn a_bundle_is_read_whole_and_its_passwords_stay_off_the_command_line() {
        assert_eq!(Bundle::from_params(&json!({})), Ok(None));
        let b = Bundle::from_params(&json!({"bundle": {
            "keystore": {"path": "/k.jks", "alias": "up", "store_password": "s3same"}, "modules": ["maps"], "local_testing": true
        }}))
        .expect("bundle")
        .expect("given");
        assert_eq!(b.keystore.as_ref().map(|k| k.key_password.as_str()), Some("s3same"), "the key's is the store's unless given");
        let args = build_apks_args("/a.aab", "/o.apks", "/adb", "emulator-5554", &b, Some(("/s/store", "/s/key")));
        assert_eq!(args[7..], ["--local-testing", "--ks=/k.jks", "--ks-key-alias=up", "--ks-pass=file:/s/store", "--key-pass=file:/s/key"]);
        assert!(!format!("{args:?} {b:?}").contains("s3same"));
        let o = Options { downgrade: true, grant_all: true, test_only: true, user: None };
        assert_eq!(
            install_apks_args("/o.apks", "/adb", "emulator-5554", &b.modules, &o)[4..],
            ["--modules=maps", "--allow-downgrade", "--grant-runtime-permissions", "--allow-test-only"]
        );
        for (bad, why) in [
            (json!([]), "is an object"),
            (json!({"module": ["a"]}), "not `module`"),
            (json!({"modules": ["a,b"]}), "module names"),
            (json!({"local_testing": "yes"}), "true or false"),
            (json!({"keystore": {"path": "/k", "alias": "a"}}), "needs `store_password`"),
            (json!({"keystore": {"path": "/k", "alias": "a", "store_password": "a\nb"}}), "one line"),
        ] {
            let e = Bundle::from_params(&json!({"bundle": bad})).expect_err("refused");
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn a_bundletool_failure_is_its_cause_without_the_stack_trace() {
        let trace = "[BT:1.18.3] Error: Installation of the app failed: x\ncom.android.tools.build.bundletool.model.exceptions.CommandExecutionException\n\tat a.b(C.java:1)\nCaused by: com.android.ddmlib.InstallException: INSTALL_FAILED_VERSION_DOWNGRADE: Downgrade detected\n\t... 5 more\n";
        let e = bundletool_failure(trace, &[]);
        assert!(e.starts_with("downgrade refused") && uninstall_gets_past(&e) == Some("INSTALL_FAILED_VERSION_DOWNGRADE"), "{e}");
        let e = bundletool_failure("[BT:1.18.3] Error: Incorrect key password hunter2\n\tat a.b(C.java:1)\n", &["hunter2", ""]);
        assert_eq!(e, "[BT:1.18.3] Error: Incorrect key password ***");
        assert_eq!(bundletool_failure("x INSTALL_FAILED_ODD: y\n\tat z", &[]), "x INSTALL_FAILED_ODD: y");
        assert_eq!(bundletool_failure("", &[]), "no output");
    }

    #[test]
    fn only_a_downgrade_and_another_key_are_worth_an_uninstall() {
        for code in ["INSTALL_FAILED_VERSION_DOWNGRADE", "INSTALL_FAILED_UPDATE_INCOMPATIBLE"] {
            assert_eq!(uninstall_gets_past(&explain(&format!("Failure [{code}: why]"))), Some(code));
        }
        assert_eq!(uninstall_gets_past(&explain("Failure [INSTALL_FAILED_OLDER_SDK]")), None);
        assert_eq!(uninstall_gets_past("adb: device offline"), None);
    }

    #[test]
    fn the_signers_must_be_the_whole_set() {
        let (a, b) = ("ab".repeat(32), "cd".repeat(32));
        let colons = a.to_uppercase().as_bytes().chunks(2).map(|c| String::from_utf8_lossy(c).into_owned()).collect::<Vec<_>>().join(":");
        let want = signers(&json!({"signing_sha256": [b, colons, a]})).expect("digests").expect("given");
        assert_eq!(want, [a.clone(), b.clone()]);
        assert_eq!(signers(&json!({"signing_sha256": a})), Ok(Some(vec![a.clone()])));
        assert_eq!(signers(&json!({})), Ok(None));
        assert_eq!(check_signers("p", &want, &[b.clone(), a.clone()]), Ok(()));
        assert!(check_signers("p", &want, std::slice::from_ref(&a)).expect_err("a part").contains("is signed by"));
        assert!(check_signers("p", &want, &[]).expect_err("unread").contains("can't be read"));
        for bad in [json!([]), json!(["ab"]), json!([1]), json!(true)] {
            assert!(signers(&json!({"signing_sha256": bad})).is_err());
        }
    }

    #[test]
    fn a_directory_of_splits_is_installed_base_first() {
        let names = |v: &[&str]| split_files(v.iter().map(|n| (*n).to_owned()));
        assert_eq!(
            names(&["split_config.en.apk", "base.apk", "a.apk", "notes.txt", "._base.apk"]),
            ["base.apk", "a.apk", "split_config.en.apk"]
        );
        assert_eq!(names(&["z.apk", "b.apk"]), ["b.apk", "z.apk"]);
        assert!(names(&["x.aab"]).is_empty());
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
