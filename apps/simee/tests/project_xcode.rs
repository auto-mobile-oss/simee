//! A project's `.xcode-version` selects the Xcode of the `simee` run there (#3662), with fake Xcode
//! folders in a home of its own: no real Xcode, no device.
#![cfg(target_os = "macos")]

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::Value;

/// A home with Xcode 990.1 and 990.3 (releases no Mac has) and projects beside it.
struct Home {
    dir: sim_core::scratch::Scratch,
}

/// A server that ends with the test.
struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

impl Home {
    fn new(tag: &str) -> Home {
        let home = Home { dir: sim_core::scratch::Scratch::new(tag) };
        std::fs::create_dir_all(home.dir.join("tmp")).expect("tmp");
        for version in ["990.1", "990.3"] {
            let contents = home.app(version).join("Contents");
            let kit = contents.join("SharedFrameworks/SimulatorKit.framework");
            std::fs::create_dir_all(&kit).expect("kit");
            std::fs::create_dir_all(contents.join("Developer")).expect("developer");
            std::fs::write(kit.join("SimulatorKit"), "").expect("kit");
            let plist = format!(
                "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleShortVersionString</key><string>{version}</string></dict></plist>"
            );
            std::fs::write(contents.join("version.plist"), plist).expect("plist");
        }
        home
    }

    fn app(&self, version: &str) -> PathBuf {
        self.dir.join(format!("Applications/Xcode-{version}.app"))
    }

    fn project(&self, name: &str, xcode_version: Option<&str>) -> PathBuf {
        let dir = self.dir.join(name);
        std::fs::create_dir_all(dir.join("src")).expect("project");
        if let Some(v) = xcode_version {
            std::fs::write(dir.join(".xcode-version"), v).expect("pin");
        }
        dir
    }

    fn simee(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_simee"));
        cmd.args(args).current_dir(cwd).env("HOME", &*self.dir).env("SIMEE_STATE_DIR", self.dir.join("state"));
        // `build_app` never removes its lock: it goes with the home.
        cmd.env("TMPDIR", self.dir.join("tmp"));
        cmd.env("SIMEE_AUTOSTART", "0").env_remove("DEVELOPER_DIR").env_remove("SIMEE_XCODE_DIR");
        cmd
    }

    /// `simee tooling xcode`'s `in_use`, and stderr.
    fn in_use(&self, cwd: &Path, socket: &str) -> (Value, String) {
        let out = self.simee(cwd, &["tooling", "xcode", "--json"]).env("SIMEE_SOCKET", socket).output().expect("simee");
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        assert!(out.status.success(), "{err}");
        let answer: Value = serde_json::from_slice(&out.stdout).expect("json");
        (answer["in_use"].clone(), err)
    }
}

#[test]
fn the_callers_project_selects_its_xcode_also_beside_a_server_that_runs_elsewhere() {
    let home = Home::new("simee-pxc");
    let (exact, older) = (home.project("exact", Some("990.1\n")), home.project("older", Some("990.2\n")));
    let (gone, plain) = (home.project("gone", Some("989.1\n")), home.project("plain", None));
    let socket = home.dir.join("s.sock");
    let socket = socket.to_str().expect("utf-8");
    let mut serve = home.simee(&plain, &["serve", "--socket", socket]);
    let _server = Server(serve.stdout(Stdio::null()).stderr(Stdio::null()).spawn().expect("serve"));
    let start = Instant::now();
    while std::os::unix::net::UnixStream::connect(socket).is_err() {
        assert!(start.elapsed() < Duration::from_secs(20), "the server didn't start");
        std::thread::sleep(Duration::from_millis(50));
    }

    // The server takes this directory's commands, so the answers below aren't the caller's for want of one.
    let mut forwarded = home.simee(&exact, &["call", "help", "{}"]);
    let forwarded = forwarded.env("SIMEE_SOCKET", socket).env("SIMEE_REQUIRE_SERVER", "1").output().expect("simee");
    assert!(forwarded.status.success(), "{}", String::from_utf8_lossy(&forwarded.stderr));

    let (x, err) = home.in_use(&exact.join("src"), socket);
    assert!(x["dir"].as_str().is_some_and(|d| d.contains("Xcode-990.1.app")), "{x}");
    assert_eq!(x["source"], "project file");
    assert!(x["reason"].as_str().is_some_and(|r| r.contains("exact/.xcode-version")), "{x}");
    assert!(!err.contains(".xcode-version"), "nothing to warn of: {err}");

    let (x, err) = home.in_use(&older, socket);
    assert!(x["dir"].as_str().is_some_and(|d| d.contains("Xcode-990.3.app")), "{x}");
    assert_eq!(err.matches("older/.xcode-version pins Xcode 990.2").count(), 1, "one warning a run: {err}");

    let (x, err) = home.in_use(&gone, socket);
    assert_ne!(x["source"], "project file", "{x}");
    assert!(err.contains("gone/.xcode-version pins Xcode 989.1"), "{err}");

    let (x, err) = home.in_use(&plain, socket);
    assert_ne!(x["source"], "project file", "{x}");
    assert!(!err.contains(".xcode-version"), "{err}");
}

#[test]
fn a_removal_is_refused_for_the_projects_stand_in_and_for_the_xcode_used_outside_it() {
    let home = Home::new("simee-pxr");
    let (exact, older) = (home.project("exact", Some("990.1\n")), home.project("older", Some("990.2\n")));
    // A dry run in every case: nothing is moved whatever the answer is.
    let refused = |cwd: &Path| {
        let out = home.simee(cwd, &["--in-process", "tooling", "xcode", "remove", "990.3", "--dry-run"]).output().expect("simee");
        assert!(!out.status.success(), "{}", String::from_utf8_lossy(&out.stdout));
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    let err = refused(&older);
    assert!(err.contains("the release ") && err.contains("older/.xcode-version names"), "{err}");
    // simee's pin is what counts outside the project, whose file picks 990.1.
    let pinned = home.app("990.3").join("Contents/Developer");
    std::fs::create_dir_all(home.dir.join("state")).expect("state");
    std::fs::write(home.dir.join("state/xcode-pin"), pinned.to_str().expect("utf-8")).expect("pin");
    let err = refused(&exact);
    assert!(err.contains("outside this project"), "{err}");
}

#[test]
fn a_build_uses_the_xcode_of_the_project_it_builds() {
    let home = Home::new("simee-pxb");
    let (built, caller) = (home.project("built", Some("990.1\n")), home.project("caller", Some("990.3\n")));
    std::fs::create_dir_all(built.join("App.xcodeproj")).expect("xcodeproj");
    let (xcrun, seen) = (home.dir.join("xcrun"), home.dir.join("seen"));
    sim_core::script::write_script(&xcrun, &format!("#!/bin/sh\nprintf %s \"$DEVELOPER_DIR\" > '{}'\nexit 1\n", seen.display()));
    let args = ["--in-process", "build-app", built.to_str().expect("utf-8"), "--scheme", "App"];
    let out = home.simee(&caller, &args).env("SIMEE_XCRUN", &xcrun).output().expect("simee");
    let dir = std::fs::read_to_string(&seen).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&out.stderr)));
    assert!(dir.contains("Xcode-990.1.app"), "{dir}");
}
