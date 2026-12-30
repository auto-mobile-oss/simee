//! Every directory simee writes to can be redirected (#5611), with the real binary: the flags, the
//! variables, and a run with all of them set that leaves the home and temporary directories empty.
#![cfg(unix)]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const DIRS: [(&str, &str, &str); 4] = [
    ("state", "--state-dir", "SIMEE_STATE_DIR"),
    ("cache", "--cache-dir", "SIMEE_CACHE_DIR"),
    ("downloads", "--download-dir", "SIMEE_DOWNLOAD_DIR"),
    ("run", "--run-dir", "SIMEE_RUN_DIR"),
];

struct Root(PathBuf);

impl Root {
    fn new(tag: &str) -> Root {
        let dir = PathBuf::from("/tmp").join(format!("ss-dirs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["home", "tmp", "xdg"] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        Root(dir)
    }

    fn at(&self, name: &str) -> String {
        self.0.join(name).display().to_string()
    }

    /// `simee args` with its home, temporary and XDG directories in this folder and no `SIMEE_*` set.
    fn simee(&self, args: &[&str]) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_simee"));
        for (k, _) in std::env::vars_os().filter(|(k, _)| k.to_string_lossy().starts_with("SIMEE_")) {
            c.env_remove(k);
        }
        c.args(args).env("HOME", self.at("home")).env("TMPDIR", self.at("tmp")).stdin(Stdio::null());
        for k in ["XDG_STATE_HOME", "XDG_CACHE_HOME", "XDG_CONFIG_HOME", "XDG_RUNTIME_DIR"] {
            c.env(k, self.at("xdg"));
        }
        c.env("ANDROID_HOME", self.at("sdk")).env("ANDROID_AVD_HOME", self.at("avd")).env("ANDROID_USER_HOME", self.at("android"));
        c.env_remove("ANDROID_SDK_ROOT");
        // No `adb`: it makes an empty `$HOME/.android` whatever `ANDROID_USER_HOME` says.
        c.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
        c
    }

    fn json(&self, c: &mut Command) -> Value {
        let out = c.output().unwrap();
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        serde_json::from_slice(&out.stdout).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// `(path, set_by)` of directory `name` in a `doctor` or `identity` answer.
fn row<'a>(v: &'a Value, name: &str) -> (&'a Value, &'a Value) {
    let d = v["directories"].as_array().unwrap().iter().find(|d| d["name"] == name).unwrap();
    (&d["path"], &d["set_by"])
}

/// Every file and directory under `dir`.
fn tree(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
    entries.flat_map(|e| std::iter::once(e.path()).chain(if e.path().is_dir() { tree(&e.path()) } else { Vec::new() })).collect()
}

#[test]
fn each_flag_beats_its_variable_and_identity_says_so() {
    let root = Root::new("flags");
    let mut args = Vec::new();
    for (name, flag, _) in DIRS {
        args.extend([flag.to_owned(), root.at(name)]);
    }
    args.extend(["--in-process".into(), "call".into(), "identity".into()]);
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let id = root.json(root.simee(&args).envs(DIRS.map(|(_, _, var)| (var, root.at("other")))));
    for (name, _, var) in DIRS {
        assert_eq!(row(&id, name), (&json!(root.at(name)), &json!(var)));
    }
}

#[test]
fn without_options_nothing_has_moved() {
    let root = Root::new("defaults");
    let id = root.json(&mut root.simee(&["--in-process", "call", "identity"]));
    let old = root.0.join("home/Library/Caches/simee");
    assert_eq!(row(&id, "cache"), (&json!(old), &json!("default")));
    assert_eq!(row(&id, "run"), (&json!(old), &json!("default")));
    assert_eq!(row(&id, "downloads"), (&Value::Null, &json!("default")));
}

/// #5612: simee's own variables and flags win over the platform's, and the devices in the named
/// directory are the ones simee has.
#[test]
fn devices_and_the_sdk_are_where_simees_options_say() {
    let root = Root::new("devices");
    let (avds, sdk) = (root.at("my avds"), root.at("my-sdk"));
    std::fs::create_dir_all(root.0.join("my avds/box.avd")).unwrap();
    std::fs::write(root.0.join("my avds/box.ini"), format!("path={avds}/box.avd\npath.rel=avd/box.avd\ntarget=android-36\n")).unwrap();
    std::fs::write(root.0.join("my avds/box.avd/config.ini"), "AvdId=box\nabi.type=arm64-v8a\n").unwrap();
    let listed = |c: &mut Command| root.json(c).to_string().contains("box");
    let list = ["--in-process", "call", "devices", r#"{"platform": "android"}"#];
    assert!(!listed(&mut root.simee(&list)), "not in the platform's own AVD home");
    assert!(listed(root.simee(&list).env("SIMEE_AVD_DIR", &avds)));
    assert!(listed(&mut root.simee(&[&["--avd-dir", &avds][..], &list].concat())));

    let id = root.json(root.simee(&["--android-sdk-dir", &sdk, "--in-process", "call", "identity"]).env("SIMEE_AVD_DIR", &avds));
    assert_eq!(row(&id, "avd"), (&json!(avds), &json!("SIMEE_AVD_DIR")));
    assert_eq!(row(&id, "android_sdk"), (&json!(sdk), &json!("SIMEE_ANDROID_SDK_DIR")));
    let id = root.json(&mut root.simee(&["--in-process", "call", "identity"]));
    assert_eq!(row(&id, "avd"), (&json!(root.at("avd")), &json!("ANDROID_AVD_HOME")));

    // What another shell needs to see them.
    let out = root.simee(&["--in-process", "--avd-dir", &avds, "doctor"]).output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(text.contains(&format!("other tools: export ANDROID_AVD_HOME='{avds}'\n")), "{text}");
}

/// A server and its clients with every directory redirected: what they write is under those
/// directories, and the home, temporary and XDG directories stay empty.
#[test]
fn a_redirected_simee_writes_nowhere_else() {
    let root = Root::new("only");
    let vars = DIRS.map(|(name, _, var)| (var, root.at(name)));
    let _server = Server(root.simee(&["serve"]).envs(vars.clone()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap());
    let socket = root.0.join("state/simee.sock");
    let until = Instant::now() + Duration::from_secs(60);
    while sim_api::call(&socket, "identity", json!({})).is_err() {
        assert!(Instant::now() < until, "no server on {}", socket.display());
        std::thread::sleep(Duration::from_millis(20));
    }
    for (method, params) in [("farm_ceiling", r#"{"ceiling": 3}"#), ("doctor", "{}"), ("devices", r#"{"platform": "android"}"#)] {
        let out = root.simee(&["call", method, params]).envs(vars.clone()).output().unwrap();
        assert!(out.status.success(), "{method}: {}", String::from_utf8_lossy(&out.stderr));
    }
    assert!(tree(&root.0.join("state")).len() > 1, "the state directory was used");
    for d in ["home", "tmp", "xdg"] {
        assert_eq!(tree(&root.0.join(d)), Vec::<PathBuf>::new(), "written under {d}");
    }
}
