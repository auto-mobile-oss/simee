//! `install` with options (#2441): downgrade, grant all, test-only, a user, several APKs
//! (`install-multiple`) and `install-existing`, on the two paths the API's `backend` picks.
//! Stock runs `adb install` / `install-multiple` / `pm install-existing` through the binary.
//! Native streams each file into `cmd package` over simee's own adb client, as `adb install`
//! does (#4387): `install -r -S` for one file, one session (`install-create`, `install-write`,
//! `install-commit`) for splits. A device that can't stream (Android 6 and older) gets the files
//! pushed and `pm install -r` or `install-write` from the pushed path. No adb binary on the host.
//! The argument building and the error text are `sim_guest::android_install`'s.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sim_guest::android_install::{self as plan, Bundle, Options};

use crate::adb::AdbOps;
use crate::adb::native::NativeAdb;
use crate::apps::{Adb, package_name, shell_quote};

impl Adb {
    /// The `.apk` files `files` names, each checked to exist: what both install paths take. An
    /// `.aab` goes through [`Adb::install`] alone, which takes no options.
    pub fn apk_files(files: &[PathBuf]) -> Result<Vec<String>, String> {
        if files.is_empty() {
            return Err("install needs an .apk: `path`, or `paths` for the APKs of one app (a base and its splits)".into());
        }
        files
            .iter()
            .map(|f| {
                if !f.is_file() {
                    return Err(format!("{} isn't a file", f.display()));
                }
                match f.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
                    Some("apk") => Ok(f.to_string_lossy().into_owned()),
                    _ => Err(format!("{} isn't an .apk: options and several files install APKs (an .aab takes neither)", f.display())),
                }
            })
            .collect()
    }

    /// Stock: `adb install -r [flags] <apk>` (`install-multiple` for several) through the binary.
    pub fn install_stock(&self, files: &[PathBuf], options: &Options) -> Result<(), String> {
        let files = Self::apk_files(files)?;
        let args = plan::adb_args(options, &files);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let (ok, text) = self.run_binary(&args, self.deadlines.install)?;
        finish(ok, &text, "adb")
    }

    /// Stock: `adb shell pm install-existing [--user u] <package>` through the binary.
    pub fn install_existing_stock(&self, package: &str, user: Option<&str>) -> Result<(), String> {
        let command = plan::existing_command(package_name(package)?, user);
        let (ok, text) = self.run_binary(&["shell", &command], self.deadlines.install)?;
        finish_existing(ok, &text)
    }

    /// Whether the native path can run on this device: it has simee's own adb client.
    pub fn native_client(&self) -> Result<&NativeAdb, String> {
        self.native
            .as_ref()
            .ok_or_else(|| "this device has no simee adb client (it is not simee's emu, or `SIMEE_ADB=binary` is set)".to_owned())
    }

    /// Native: the files pushed and one `pm` session committed, over simee's own adb client.
    pub fn install_native(&self, files: &[PathBuf], options: &Options) -> Result<(), String> {
        let files = Self::apk_files(files)?;
        install_session(self.native_client()?, &files, options, self.deadlines.install)
    }

    /// Native: `pm install-existing` over simee's own adb client.
    pub fn install_existing_native(&self, package: &str, user: Option<&str>) -> Result<(), String> {
        let command = plan::existing_command(package_name(package)?, user);
        let ran = self.native_client()?.shell(&command, self.deadlines.install).map_err(crate::adb::OpError::message)?;
        finish_existing(ran.ok, &ran.text)
    }
}

/// An APK set (`.apks`) ready to install: the caller's own, or one built from an `.aab` in a scratch
/// directory of its own (calls can run at once on one device), which goes when this does.
#[derive(Debug)]
pub struct ApkSet {
    pub apks: PathBuf,
    scratch: Option<PathBuf>,
}

impl ApkSet {
    /// The set at `apks`, left where it is.
    pub fn given(apks: &Path) -> ApkSet {
        ApkSet { apks: apks.to_owned(), scratch: None }
    }
}

impl Drop for ApkSet {
    fn drop(&mut self) {
        if let Some(dir) = &self.scratch {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

/// `text` in a new file at `path` that only this user can read.
fn private_file(path: &Path, text: &str) -> Result<(), String> {
    use std::io::Write as _;
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    o.open(path).and_then(|mut f| f.write_all(text.as_bytes())).map_err(|e| format!("{}: {e}", path.display()))
}

impl Adb {
    fn bundletool(&self, args: &[String], secrets: &[&str]) -> Result<(), String> {
        let tool = self.bundletool.as_ref().ok_or(
            "installing an .aab or .apks needs `bundletool` on the PATH (https://developer.android.com/tools/bundletool); an .apk installs \
             without it",
        )?;
        let what = format!("bundletool {}", args[0]);
        match crate::apps::output_within(std::process::Command::new(tool).args(args), self.deadlines.install, &what)? {
            (true, ..) => Ok(()),
            (false, stdout, stderr) => Err(format!("{what} failed: {}", plan::bundletool_failure(&format!("{stderr}\n{stdout}"), secrets))),
        }
    }

    /// Builds the APK set of the `.aab` at `bundle` for this device (`bundletool build-apks`).
    pub fn build_apks(&self, bundle: &Path, with: &Bundle) -> Result<ApkSet, String> {
        static SCRATCH: AtomicU64 = AtomicU64::new(0);
        if !bundle.is_file() {
            return Err(format!("{} isn't a file", bundle.display()));
        }
        let n = SCRATCH.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("simee-aab-{}-{}-{n}", std::process::id(), self.serial));
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let set = ApkSet { apks: dir.join("app.apks"), scratch: Some(dir.clone()) };
        let (store, key) = (dir.join("store"), dir.join("key"));
        let mut secrets = Vec::new();
        if let Some(k) = &with.keystore {
            private_file(&store, &k.store_password)?;
            private_file(&key, &k.key_password)?;
            secrets.extend([k.store_password.as_str(), k.key_password.as_str()]);
        }
        let (adb, store, key) = (self.binary()?.display().to_string(), store.display().to_string(), key.display().to_string());
        let args = plan::build_apks_args(
            &bundle.display().to_string(),
            &set.apks.display().to_string(),
            &adb,
            &self.serial,
            with,
            Some((&store, &key)),
        );
        self.bundletool(&args, &secrets)?;
        Ok(set)
    }

    /// Installs the APK set at `apks` (`bundletool install-apks`), which picks this device's splits.
    pub fn install_apks(&self, apks: &Path, modules: &[String], options: &Options) -> Result<(), String> {
        if !apks.is_file() {
            return Err(format!("{} isn't a file", apks.display()));
        }
        let adb = self.binary()?.display().to_string();
        self.bundletool(&plan::install_apks_args(&apks.display().to_string(), &adb, &self.serial, modules, options), &[])
    }
}

/// The outcome of an install: pm's `Success`, or its failure explained.
fn finish(ok: bool, text: &str, tool: &str) -> Result<(), String> {
    if plan::succeeded(text) {
        return Ok(());
    }
    let line = text
        .lines()
        .rev()
        .find(|l| l.contains("Failure") || l.contains("Error"))
        .or_else(|| text.lines().rev().find(|l| !l.trim().is_empty()));
    match line {
        Some(l) => Err(format!("{tool} failed: {}", plan::explain(l.trim()))),
        None if ok => Err(format!("no `Success` in: {}", text.trim())),
        None => Err(format!("{tool} failed: no output")),
    }
}

fn finish_existing(ok: bool, text: &str) -> Result<(), String> {
    if plan::existing_succeeded(text) {
        return Ok(());
    }
    let line = text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output").trim();
    Err(format!("pm install-existing failed{}: {}", if ok { "" } else { " (non-zero exit)" }, plan::explain(line)))
}

/// One install over `ops`. Where `ops` streams ([`AdbOps::package_stream`], #4387) each file goes
/// straight into `cmd package` as `adb install` sends it: one file is `install -r -S <bytes>`,
/// several are one session (`install-create`, an `install-write` per file, `install-commit`).
/// Elsewhere each file is pushed to a scratch directory first, then `pm install -r` (one file) or
/// `install-write` from that path, and the directory is removed. A failed step abandons the
/// session. `ops` is simee's adb client, or a fake in tests.
pub fn install_session(ops: &dyn AdbOps, files: &[String], options: &Options, limit: Duration) -> Result<(), String> {
    static N: AtomicU64 = AtomicU64::new(0);
    let run = |command: &str| -> Result<String, String> {
        let ran = ops.shell(command, limit).map_err(crate::adb::OpError::message)?;
        if ran.ok {
            Ok(ran.text)
        } else {
            Err(plan::explain(ran.text.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output").trim()))
        }
    };
    let mut sizes = Vec::new();
    for f in files {
        sizes.push(std::fs::metadata(f).map_err(|e| format!("{f}: {e}"))?.len());
    }
    let dir = format!("/data/local/tmp/simee-install-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed));
    let names = plan::session_names(files);
    let mut session = None;
    // Whether the scratch directory was made: only a push needs it.
    let made = std::cell::Cell::new(false);
    // `file` pushed into the scratch directory as `name`: its path on the device.
    let push = |file: &str, name: &str| -> Result<String, String> {
        if !made.get() {
            run(&format!("mkdir -p {dir}"))?;
            made.set(true);
        }
        let remote = format!("{dir}/{name}");
        let pushed = ops.push(Path::new(file), &remote, limit).map_err(crate::adb::OpError::message)?;
        if !pushed.ok {
            return Err(format!("pushing {file} failed: {}", pushed.text.trim()));
        }
        Ok(remote)
    };
    let stream = |args: Vec<String>, file: &str| -> Result<Option<String>, String> {
        Ok(ops.package_stream(&args, Path::new(file), limit).map_err(crate::adb::OpError::message)?.map(|ran| ran.text))
    };
    let result = (|| -> Result<(), String> {
        if let ([file], [size]) = (files, sizes.as_slice()) {
            if let Some(out) = stream(plan::stream_install_args(options, *size), file)? {
                return finish(true, &out, "pm");
            }
            // One file: `pm install -r` with the flags, the route a plain install has always used.
            let remote = push(file, &names[0])?;
            let ran = ops.shell(&plan::install_command(options, &shell_quote(&remote)), limit).map_err(crate::adb::OpError::message)?;
            return finish(ran.ok, &ran.text, "pm");
        }
        let id = plan::session_id(&run(&plan::create_command(options, sizes.iter().sum()))?)?;
        session = Some(id);
        for ((file, name), size) in files.iter().zip(&names).zip(&sizes) {
            let out = match stream(plan::stream_write_args(id, name, *size), file)? {
                Some(out) => out,
                None => run(&plan::write_command(id, name, *size, &shell_quote(&push(file, name)?)))?,
            };
            if !plan::succeeded(&out) {
                return Err(plan::explain(out.trim()));
            }
        }
        let out = run(&plan::commit_command(id))?;
        if plan::succeeded(&out) {
            Ok(())
        } else {
            Err(plan::explain(out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("no output").trim()))
        }
    })();
    // Best effort: neither hides the install's own result.
    if result.is_err()
        && let Some(id) = session
    {
        let _ = ops.shell(&plan::abandon_command(id), limit);
    }
    if made.get() {
        let _ = ops.shell(&format!("rm -rf {dir}"), limit);
    }
    result.map_err(|e| format!("native install failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adb::{OpError, Ran};
    use std::cell::RefCell;

    /// A device that records what it is asked and answers the install session's commands. One
    /// that `streams` takes files on `cmd package`'s input; one that doesn't (Android 6 and older)
    /// takes them pushed.
    struct FakeOps {
        log: RefCell<Vec<String>>,
        commit: &'static str,
        streams: bool,
    }

    impl FakeOps {
        fn new(commit: &'static str) -> FakeOps {
            FakeOps { log: RefCell::new(Vec::new()), commit, streams: false }
        }

        fn streaming(commit: &'static str) -> FakeOps {
            FakeOps { streams: true, ..FakeOps::new(commit) }
        }
    }

    impl AdbOps for FakeOps {
        fn shell(&self, command: &str, _: Duration) -> Result<Ran, OpError> {
            self.log.borrow_mut().push(format!("shell {command}"));
            let text = if command.starts_with("pm install-create") {
                "Success: created install session [42]\n"
            } else if command.starts_with("pm install-write") {
                "Success: streamed 2 bytes\n"
            } else if command.starts_with("pm install -r") {
                "Success\n"
            } else if command.starts_with("pm install-commit") {
                self.commit
            } else {
                ""
            };
            Ok(Ran { ok: true, text: text.into() })
        }
        fn push(&self, local: &Path, remote: &str, _: Duration) -> Result<Ran, OpError> {
            self.log.borrow_mut().push(format!("push {} {remote}", local.file_name().expect("name").to_string_lossy()));
            Ok(Ran { ok: true, text: String::new() })
        }
        fn pull(&self, _: &str, _: &Path, _: Duration) -> Result<Ran, OpError> {
            unreachable!("install never pulls")
        }
        fn install(&self, _: &Path, _: Duration) -> Result<Ran, OpError> {
            unreachable!("a session never calls install")
        }
        fn package_stream(&self, args: &[String], local: &Path, _: Duration) -> Result<Option<Ran>, OpError> {
            if !self.streams {
                return Ok(None);
            }
            let name = local.file_name().expect("name").to_string_lossy().into_owned();
            self.log.borrow_mut().push(format!("stream {} < {name}", args.join(" ")));
            let text = match args.first().map(String::as_str) {
                // A single install's outcome is the commit's.
                Some("install") => self.commit,
                Some("install-write") => "Success: streamed 2 bytes\n",
                _ => "",
            };
            Ok(Some(Ran { ok: true, text: text.into() }))
        }
    }

    fn apks(tag: &str, names: &[&str]) -> (PathBuf, Vec<String>) {
        let root = PathBuf::from("/tmp").join(format!("sa-install-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&root).expect("dir");
        let files = names
            .iter()
            .map(|n| {
                std::fs::write(root.join(n), b"PK").expect("apk");
                root.join(n).to_string_lossy().into_owned()
            })
            .collect();
        (root, files)
    }

    #[test]
    fn a_native_session_creates_writes_and_commits_with_the_options() {
        let (root, files) = apks("session", &["base.apk", "split_en.apk"]);
        let ops = FakeOps::new("Success\n");
        let options = Options { downgrade: true, grant_all: true, test_only: true, user: Some("10".into()) };
        assert_eq!(install_session(&ops, &files, &options, Duration::from_secs(1)), Ok(()));
        let log = ops.log.borrow();
        assert_eq!(log[0], "shell pm install-create -r -d -g -t --user 10 -S 4");
        let dir = log[1].strip_prefix("shell mkdir -p ").expect("mkdir before the first push").to_owned();
        assert_eq!(log[2], format!("push base.apk {dir}/0-base.apk"));
        assert_eq!(log[3], format!("shell pm install-write -S 2 42 0-base.apk '{dir}/0-base.apk'"));
        assert_eq!(log[4], format!("push split_en.apk {dir}/1-split_en.apk"));
        assert_eq!(log[5], format!("shell pm install-write -S 2 42 1-split_en.apk '{dir}/1-split_en.apk'"));
        assert_eq!(log[6], "shell pm install-commit 42");
        assert_eq!(log[7], format!("shell rm -rf {dir}"));
        assert_eq!(log.len(), 8);
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn one_file_is_pm_install_with_the_flags_and_not_a_session() {
        let (root, files) = apks("single", &["a.apk"]);
        let ops = FakeOps::new("Success\n");
        let options = Options { downgrade: true, user: Some("10".into()), ..Options::default() };
        assert_eq!(install_session(&ops, &files, &options, Duration::from_secs(1)), Ok(()));
        let log = ops.log.borrow();
        let dir = log[0].strip_prefix("shell mkdir -p ").expect("mkdir first").to_owned();
        assert_eq!(log[1], format!("push a.apk {dir}/0-a.apk"));
        assert_eq!(log[2], format!("shell pm install -r -d --user 10 '{dir}/0-a.apk'"));
        assert_eq!(log[3], format!("shell rm -rf {dir}"));
        assert_eq!(log.len(), 4, "no session: {log:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn one_file_streams_into_cmd_package_install_with_no_scratch_file() {
        let (root, files) = apks("stream-one", &["a.apk"]);
        let ops = FakeOps::streaming("Success\n");
        let options = Options { downgrade: true, user: Some("10".into()), ..Options::default() };
        assert_eq!(install_session(&ops, &files, &options, Duration::from_secs(1)), Ok(()));
        assert_eq!(*ops.log.borrow(), ["stream install -r -d --user 10 -S 2 < a.apk"], "no mkdir, push or rm");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_streamed_refusal_is_explained() {
        let (root, files) = apks("stream-refused", &["a.apk"]);
        let ops = FakeOps::streaming("Failure [INSTALL_FAILED_VERSION_DOWNGRADE]\n");
        let err = install_session(&ops, &files, &Options::default(), Duration::from_secs(1)).expect_err("refused");
        assert!(err.starts_with("native install failed: pm failed: downgrade refused"), "{err}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn splits_stream_into_one_session() {
        let (root, files) = apks("stream-splits", &["base.apk", "split_en.apk"]);
        let ops = FakeOps::streaming("Success\n");
        assert_eq!(install_session(&ops, &files, &Options::default(), Duration::from_secs(1)), Ok(()));
        assert_eq!(
            *ops.log.borrow(),
            [
                "shell pm install-create -r -S 4",
                "stream install-write -S 2 42 0-base.apk - < base.apk",
                "stream install-write -S 2 42 1-split_en.apk - < split_en.apk",
                "shell pm install-commit 42",
            ]
        );
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn a_refused_commit_abandons_the_session_and_explains_the_failure() {
        let (root, files) = apks("refused", &["a.apk", "b.apk"]);
        let ops = FakeOps::new("Failure [INSTALL_FAILED_VERSION_DOWNGRADE]\n");
        let err = install_session(&ops, &files, &Options::default(), Duration::from_secs(1)).expect_err("refused");
        assert!(err.contains("downgrade refused") && err.contains("`downgrade: true`"), "{err}");
        let log = ops.log.borrow();
        assert!(log.iter().any(|l| l == "shell pm install-abandon 42"), "{log:?}");
        assert!(log.last().expect("last").starts_with("shell rm -rf /data/local/tmp/simee-install-"), "{log:?}");
        std::fs::remove_dir_all(&root).ok();
    }

    #[cfg(unix)]
    #[test]
    fn stock_runs_adb_install_with_the_flags_and_explains_a_refusal() {
        let rig = crate::testing::AdbRig::new("stock");
        let adb = rig.adb("emulator-5554");
        let (root, files) = apks("stock", &["a.apk", "b.apk", "downgrade.apk"]);
        let p = |i: usize| PathBuf::from(&files[i]);
        let o = Options { downgrade: true, grant_all: true, test_only: false, user: Some("10".into()) };
        assert_eq!(adb.install_stock(&[p(0)], &o), Ok(()));
        assert_eq!(adb.install_stock(&[p(0), p(1)], &Options::default()), Ok(()));
        assert_eq!(
            rig.fake.calls(),
            [format!("install -r -d -g --user 10 {}", files[0]), format!("install-multiple -r {} {}", files[0], files[1]),]
        );
        let e = adb.install_stock(&[p(2)], &Options::default()).expect_err("downgrade");
        assert!(e.contains("downgrade refused") && e.contains("`downgrade: true`"), "{e}");
        assert_eq!(adb.install_existing_stock("com.example.app", Some("10")), Ok(()));
        assert_eq!(rig.fake.calls().last().map(String::as_str), Some("shell pm install-existing --user 10 com.example.app"));
        let e = adb.install_existing_stock("com.missing.app", None).expect_err("unknown");
        assert!(e.contains("Unknown package"), "{e}");
        assert!(adb.install_existing_stock("a b", None).is_err(), "a package name is checked");
        assert!(adb.install_native(&[p(0)], &Options::default()).expect_err("no client").contains("no simee adb client"));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn files_are_checked_before_anything_runs() {
        assert!(Adb::apk_files(&[]).expect_err("none").contains("needs an .apk"));
        assert!(Adb::apk_files(&[PathBuf::from("/tmp/absent-simee.apk")]).expect_err("absent").ends_with("isn't a file"));
        let (root, files) = apks("check", &["a.apk", "b.txt"]);
        assert!(Adb::apk_files(&[PathBuf::from(&files[1])]).expect_err("ext").contains("isn't an .apk"));
        assert_eq!(Adb::apk_files(&[PathBuf::from(&files[0])]), Ok(vec![files[0].clone()]));
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn outcomes_name_the_reason() {
        assert_eq!(finish(true, "Performing Streamed Install\nSuccess\n", "adb"), Ok(()));
        let e = finish(false, "adb: failed to install a.apk: Failure [INSTALL_FAILED_TEST_ONLY: installPackageLI]\n", "adb")
            .expect_err("test only");
        assert!(e.contains("`test: true`"), "{e}");
        assert!(finish_existing(true, "Package com.a installed for user: 0\n").is_ok());
        let e = finish_existing(true, "Error: java.lang.IllegalArgumentException: Unknown package: com.a\n").expect_err("unknown");
        assert!(e.contains("Unknown package"), "{e}");
    }
}
