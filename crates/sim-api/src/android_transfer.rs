//! `push_file` and `pull_file` on Android (#2475): a host file to anywhere the shell can write, a
//! device file (or an installed app's APKs, `bundle_id` with `apks: true`) to the host. Stock
//! only (#2428): the `adb` binary's `push` and `pull`, and `pm path` through `adb shell` with the
//! package name quoted; the native path (emu's shared file channel) is missing. The device paths
//! are `sim_core::device_path`'s to accept. (`push` is the FCM method; `read`/`write` are the
//! app-container methods in `android_files.rs`.)

use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device, apps::Adb};
use sim_core::device_path as dp;
use sim_core::platform::Platform;

use crate::params::{need_str, opt_bool, str_param};

/// The methods this module serves.
pub(crate) const METHODS: [&str; 2] = ["push_file", "pull_file"];

/// How long one transfer gets: a 100 MiB file over an emulator's adbd takes seconds.
const LIMIT: Duration = Duration::from_secs(600);

/// What a call needs of a device: the stock tool's operations.
pub(crate) trait Transfer {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String>;
    fn pull(&self, remote: &str, local: &Path) -> Result<(), String>;
    /// `adb shell <command>`: whether it succeeded, and what it printed.
    fn shell(&self, command: &str) -> Result<(bool, String), String>;
}

impl Transfer for Adb {
    fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
        self.push_file(local, remote, LIMIT)
    }
    fn pull(&self, remote: &str, local: &Path) -> Result<(), String> {
        self.pull_file(remote, local, LIMIT)
    }
    fn shell(&self, command: &str) -> Result<(bool, String), String> {
        self.shell_output(command, Duration::from_secs(30))
    }
}

pub(crate) fn call(android: &Android, d: &Device, method: &str, p: &Value) -> Result<Value, String> {
    // Parameters are checked before the device is touched.
    let request = Request::parse(method, p)?;
    if method == "push_file" { push_file(android, d, p, &request) } else { pull_file(android, d, p, &request) }
}

// Native, emu's shared file channel, isn't built (#2475): its closures say so, and `auto` runs stock.
fn push_file(android: &Android, d: &Device, p: &Value, request: &Request) -> Result<Value, String> {
    crate::backend::run(
        "push_file",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| -> Result<(), String> { Err("no native push_file path yet".into()) },
            |_: &mut (), ()| -> Result<Value, String> { Err("no native push_file path yet".into()) },
        ),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| request.run(&adb)),
    )
}

fn pull_file(android: &Android, d: &Device, p: &Value, request: &Request) -> Result<Value, String> {
    crate::backend::run(
        "pull_file",
        Platform::Android,
        p,
        &mut (),
        |_| None,
        (
            |_: &mut ()| -> Result<(), String> { Err("no native pull_file path yet".into()) },
            |_: &mut (), ()| -> Result<Value, String> { Err("no native pull_file path yet".into()) },
        ),
        (|_: &mut ()| d.adb_stock(android), |_: &mut (), adb| request.run(&adb)),
    )
}

/// A call's parameters, checked.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Request {
    Push { host: PathBuf, device: String },
    Pull { device: String, host: PathBuf },
    PullApks { package: String, dir: PathBuf },
}

impl Request {
    pub(crate) fn parse(method: &str, p: &Value) -> Result<Self, String> {
        let host = PathBuf::from(need_str(p, "host_path")?);
        if host.as_os_str().is_empty() {
            return Err("`host_path` is empty".into());
        }
        if method == "push_file" {
            let device = dp::validate(need_str(p, "device_path")?)?.to_owned();
            return Ok(Request::Push { host, device });
        }
        if opt_bool(p, "apks")?.unwrap_or(false) {
            let package = need_str(p, "bundle_id")?.to_owned();
            dp::pm_path_command(&package)?;
            if str_param(p, "device_path").is_some() {
                return Err("give `device_path` or `bundle_id` with `apks`, not both".into());
            }
            return Ok(Request::PullApks { package, dir: host });
        }
        Ok(Request::Pull { device: dp::validate(need_str(p, "device_path")?)?.to_owned(), host })
    }

    pub(crate) fn run(&self, t: &impl Transfer) -> Result<Value, String> {
        match self {
            Request::Push { host, device } => {
                let meta = std::fs::metadata(host).map_err(|e| format!("{}: {e}", host.display()))?;
                if !meta.is_file() {
                    return Err(format!("{} isn't a file", host.display()));
                }
                t.push(host, device)?;
                Ok(json!({"host_path": host, "device_path": device, "bytes": meta.len()}))
            }
            Request::Pull { device, host } => {
                if host.is_dir() {
                    return Err(format!(
                        "{} is a directory: give the file's path (`bundle_id` with `apks` takes a directory)",
                        host.display()
                    ));
                }
                make_parent(host)?;
                t.pull(device, host)?;
                let bytes = std::fs::metadata(host).map_err(|e| format!("{}: {e}", host.display()))?.len();
                Ok(json!({"device_path": device, "host_path": host, "bytes": bytes}))
            }
            Request::PullApks { package, dir } => {
                let (ok, out) = t.shell(&dp::pm_path_command(package)?)?;
                if !ok && !out.contains("package:") {
                    return Err(format!("`pm path {package}` failed: {}", out.trim()));
                }
                let paths = dp::parse_pm_path(&out).map_err(|e| format!("{package} isn't installed, or {e}"))?;
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                let mut apks = Vec::new();
                let mut names = std::collections::BTreeSet::new();
                for device in paths {
                    // Two APKs of one name (split installs keep them apart by directory) don't overwrite each other.
                    let mut name = dp::apk_name(&device).to_owned();
                    if !names.insert(name.clone()) {
                        name = format!("{}-{name}", apks.len());
                        names.insert(name.clone());
                    }
                    let host = dir.join(&name);
                    t.pull(&device, &host)?;
                    let bytes = std::fs::metadata(&host).map_err(|e| format!("{}: {e}", host.display()))?.len();
                    apks.push(json!({"device_path": device, "host_path": host, "bytes": bytes}));
                }
                Ok(json!({"bundle_id": package, "apks": apks}))
            }
        }
    }
}

fn make_parent(path: &Path) -> Result<(), String> {
    match path.parent().filter(|d| !d.as_os_str().is_empty()) {
        Some(dir) => std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display())),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A device with files, and the commands it was given.
    #[derive(Default)]
    struct Guest {
        files: RefCell<Vec<(String, Vec<u8>)>>,
        shells: RefCell<Vec<String>>,
        apks: String,
    }

    impl Transfer for Guest {
        fn push(&self, local: &Path, remote: &str) -> Result<(), String> {
            self.files.borrow_mut().push((remote.to_owned(), std::fs::read(local).map_err(|e| e.to_string())?));
            Ok(())
        }
        fn pull(&self, remote: &str, local: &Path) -> Result<(), String> {
            let files = self.files.borrow();
            let (_, bytes) = files.iter().find(|(p, _)| p == remote).ok_or(format!("{remote}: No such file or directory"))?;
            std::fs::write(local, bytes).map_err(|e| e.to_string())
        }
        fn shell(&self, command: &str) -> Result<(bool, String), String> {
            self.shells.borrow_mut().push(command.to_owned());
            Ok((true, self.apks.clone()))
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("simee-transfer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("dir");
        dir
    }

    #[test]
    fn parameters_are_checked_before_anything_runs() {
        let ok = Request::parse("push_file", &json!({"host_path": "/tmp/a", "device_path": "/sdcard/a"}));
        assert_eq!(ok, Ok(Request::Push { host: "/tmp/a".into(), device: "/sdcard/a".into() }));
        for p in [
            json!({"host_path": "/tmp/a", "device_path": "sdcard/a"}),
            json!({"host_path": "/tmp/a", "device_path": "/sdcard/../data"}),
            json!({"host_path": "/tmp/a"}),
            json!({"host_path": "", "device_path": "/sdcard/a"}),
        ] {
            assert!(Request::parse("push_file", &p).is_err(), "{p}");
        }
        assert!(Request::parse("pull_file", &json!({"host_path": "/tmp", "bundle_id": "a;b", "apks": true})).is_err());
        assert!(
            Request::parse("pull_file", &json!({"host_path": "/tmp", "bundle_id": "com.a", "apks": true, "device_path": "/x"})).is_err()
        );
        assert!(Request::parse("pull_file", &json!({"host_path": "/tmp/x", "device_path": "/a\nb"})).is_err());
    }

    #[test]
    fn a_file_round_trips() {
        let dir = scratch("round");
        let src = dir.join("src.bin");
        let data: Vec<u8> = (0..=255u8).cycle().take(5000).collect();
        std::fs::write(&src, &data).expect("write");
        let guest = Guest::default();
        let pushed = Request::Push { host: src.clone(), device: "/sdcard/it's $HOME.bin".into() }.run(&guest).expect("push");
        assert_eq!(pushed["bytes"], 5000);
        let back = dir.join("deep/er/back.bin");
        let pulled = Request::Pull { device: "/sdcard/it's $HOME.bin".into(), host: back.clone() }.run(&guest).expect("pull");
        assert_eq!(pulled["bytes"], 5000);
        assert_eq!(std::fs::read(back).expect("read"), data);
        assert!(guest.shells.borrow().is_empty(), "no shell for a plain file");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn push_refuses_what_is_not_a_file_and_pull_a_missing_file_says_why() {
        let dir = scratch("refuse");
        let guest = Guest::default();
        assert!(Request::Push { host: dir.clone(), device: "/sdcard/a".into() }.run(&guest).is_err());
        assert!(Request::Push { host: dir.join("none"), device: "/sdcard/a".into() }.run(&guest).is_err());
        let e = Request::Pull { device: "/sdcard/none".into(), host: dir.join("x") }.run(&guest).expect_err("a missing file is an error");
        assert!(e.contains("No such file"), "{e}");
        assert!(Request::Pull { device: "/sdcard/a".into(), host: dir.clone() }.run(&guest).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn apks_are_found_with_a_quoted_pm_path_and_pulled() {
        let dir = scratch("apks");
        let guest = Guest {
            apks: "package:/data/app/~~a/com.a-1/base.apk\npackage:/data/app/~~a/com.a-1/split_x.apk\npackage:/data/app/~~b/base.apk\n"
                .into(),
            ..Guest::default()
        };
        for (p, b) in
            [("/data/app/~~a/com.a-1/base.apk", "A"), ("/data/app/~~a/com.a-1/split_x.apk", "BB"), ("/data/app/~~b/base.apk", "CCC")]
        {
            guest.files.borrow_mut().push((p.to_owned(), b.as_bytes().to_vec()));
        }
        let out = Request::PullApks { package: "com.a".into(), dir: dir.join("out") }.run(&guest).expect("apks");
        assert_eq!(guest.shells.borrow().as_slice(), ["pm path 'com.a'"]);
        let apks = out["apks"].as_array().expect("list");
        assert_eq!(apks.len(), 3);
        assert_eq!(apks[2]["bytes"], 3);
        assert!(dir.join("out/base.apk").is_file() && dir.join("out/split_x.apk").is_file() && dir.join("out/2-base.apk").is_file());
        let none = Guest::default();
        assert!(Request::PullApks { package: "com.none".into(), dir: dir.join("o2") }.run(&none).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
