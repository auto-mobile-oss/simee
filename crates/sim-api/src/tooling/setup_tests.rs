//! `tooling_setup_plan` and `tooling_setup` over a fake host: a probe that changes as the recording
//! runner "installs" things. Nothing is installed and no command runs.

use std::cell::RefCell;
use std::path::PathBuf;

use sim_core::apple_setup::{Tool, XcodeState};
use sim_core::platform::AppleOs;
use sim_core::support::Version;

use super::*;

/// A host that starts bare (no Homebrew, no Xcode) and gains what each step installs.
struct Host {
    state: PathBuf,
    probe: RefCell<Probe>,
    ran: RefCell<Vec<String>>,
    /// Step ids that fail, and with what output.
    fail: RefCell<Vec<(String, String)>>,
}

impl Host {
    fn new(name: &str) -> Host {
        let state = std::env::temp_dir().join(format!("simee-setup-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        std::fs::create_dir_all(&state).expect("state");
        Host {
            state,
            probe: RefCell::new(Probe { arm64: true, ..Probe::default() }),
            ran: RefCell::new(Vec::new()),
            fail: RefCell::new(Vec::new()),
        }
    }

    fn exec(&self, s: &Step) -> Exec {
        if let Some((_, out)) = self.fail.borrow().iter().find(|(id, _)| *id == s.id) {
            return Exec::Failed { status: "exit status: 1".into(), tail: out.clone() };
        }
        self.ran.borrow_mut().push(s.id.clone());
        let mut p = self.probe.borrow_mut();
        let found = |name: &str| Tool { path: Some(format!("/opt/homebrew/bin/{name}")), version: Some("1".into()) };
        match s.id.as_str() {
            "homebrew" => p.brew = found("brew"),
            "brew_install" => {
                p.xcodes = found("xcodes");
                p.aria2 = found("aria2c");
            }
            "xcode_install" => p.installed.push(XcodeState {
                app: "/Applications/Xcode-26.4.0.app".into(),
                version: Some(Version::new(26, 4, 0)),
                build: Some("17E192".into()),
                license_accepted: Some(false),
                first_launch_done: Some(false),
                license_id: Some("EA1990".into()),
                ready: Ok(Vec::new()),
                simee: false,
                selected: false,
            }),
            "license" => p.installed[0].license_accepted = Some(true),
            "first_launch" => p.installed[0].first_launch_done = Some(true),
            "runtime_iOS" => p.installed[0].ready = Ok(vec![AppleOs::Ios]),
            _ => {}
        }
        Exec::Done
    }

    fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let probe = || Ok(self.probe.borrow().clone());
        let exec = |s: &Step| self.exec(s);
        let v = SetupView { state: &self.state, probe: &probe, exec: &exec };
        let o = options(&params)?;
        if method == "plan" { plan(&v, &o) } else { run(&v, &o) }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.state);
    }
}

fn want() -> Value {
    json!({"xcode": "26.4", "runtimes": ["iOS"]})
}

fn with_token(mut p: Value, token: &Value) -> Value {
    p["plan_token"] = token.clone();
    p
}

#[test]
fn the_plan_lists_commands_and_licenses_and_runs_nothing() {
    let h = Host::new("plan");
    let r = h.call("plan", want()).expect("plan");
    let ids: Vec<&str> = r["steps"].as_array().expect("steps").iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["homebrew", "brew_install", "xcode_install", "license", "first_launch", "runtime_iOS"]);
    assert!(
        r["licenses"].as_array().expect("licenses").iter().any(|l| l["name"] == "Xcode and Apple SDKs Agreement" && l["step"] == "license")
    );
    assert_eq!(r["detected"]["helpers"][0]["found"], false);
    assert!(r["next"].as_str().is_some_and(|n| n.contains("accepts every license")), "{r}");
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn a_run_needs_a_token() {
    let h = Host::new("no-token");
    assert!(h.call("run", want()).expect_err("no token").contains("tooling_setup_plan"));
    let r = h.call("run", with_token(want(), &json!("0123456789abcdef"))).expect("run");
    assert_eq!((r["status"].as_str(), r["executed"].as_bool()), (Some("replanned"), Some(false)), "{r}");
    assert!(h.ran.borrow().is_empty(), "an unknown token runs nothing");
}

#[test]
fn the_plans_token_runs_every_step_and_logs_the_license() {
    let h = Host::new("run");
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!(r["complete"], true, "{r}");
    assert_eq!(*h.ran.borrow(), ["homebrew", "brew_install", "xcode_install", "license", "first_launch", "runtime_iOS"]);
    let lic = &r["licenses_accepted"][0];
    assert_eq!(
        (lic["name"].as_str(), lic["license_id"].as_str(), lic["version"].as_str()),
        (Some("Xcode and Apple SDKs Agreement"), Some("EA1990"), Some("26.4.0"))
    );
    let log = std::fs::read_to_string(log_path(&h.state)).expect("log");
    assert_eq!(log.lines().count(), 7, "six steps and one license:\n{log}");
    assert!(log.contains("\"license_accepted\""));
    // Done now: a plan of nothing.
    assert!(h.call("plan", want()).expect("plan")["steps"].as_array().expect("steps").is_empty());
}

#[test]
fn a_sudo_password_stops_the_run_and_the_same_token_finishes_it() {
    let h = Host::new("sudo");
    h.fail.borrow_mut().push(("license".into(), "sudo: a password is required\n".into()));
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!(r["complete"], false);
    let license = r["results"].as_array().expect("results").iter().find(|x| x["id"] == "license").expect("license").clone();
    assert_eq!(license["status"], "needs_terminal");
    assert!(license["reason"].as_str().is_some_and(|w| w.contains("sudo /Applications/Xcode-26.4.0.app")), "{license}");
    assert!(r["results"].as_array().expect("results").iter().any(|x| x["id"] == "first_launch" && x["status"] == "not_run"));
    assert!(r["licenses_accepted"].as_array().expect("accepted").is_empty());
    // The user ran it in their terminal; the same consent finishes the rest.
    h.fail.borrow_mut().clear();
    h.probe.borrow_mut().installed[0].license_accepted = Some(true);
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!(r["complete"], true, "{r}");
    assert_eq!(r["results"].as_array().expect("results").iter().filter(|x| x["status"] == "already_done").count(), 4);
    assert_eq!(h.ran.borrow()[3..], ["first_launch", "runtime_iOS"]);
}

#[test]
fn a_sign_in_is_left_to_the_user() {
    let h = Host::new("signin");
    h.fail.borrow_mut().push(("xcode_install".into(), "Apple ID: Missing username or a password. Please try again.".into()));
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let r = h.call("run", with_token(want(), &token)).expect("run");
    let x = r["results"].as_array().expect("results").iter().find(|x| x["id"] == "xcode_install").expect("install").clone();
    assert_eq!(x["status"], "needs_sign_in");
    assert!(x["reason"].as_str().is_some_and(|w| w.contains("xcodes signin")));
    assert!(!h.ran.borrow().contains(&"license".to_owned()), "no license accepted after a stop");
}

#[test]
fn a_step_the_consent_didnt_cover_runs_nothing() {
    let h = Host::new("new-step");
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    // The same token with another runtime asked for: a different request, so not that plan.
    let more = with_token(json!({"xcode": "26.4", "runtimes": ["iOS", "tvOS"]}), &token);
    let r = h.call("run", more).expect("run");
    assert_eq!(r["status"], "replanned", "{r}");
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn options_parse() {
    assert_eq!(options(&json!({})).expect("defaults").request.runtimes, [AppleOs::Ios]);
    assert!(options(&json!({"platform": "android"})).is_err());
    assert!(options(&json!({"xcode": "27 beta"})).is_err());
    assert!(options(&json!({"runtimes": "iOS"})).is_err());
    let o = options(&json!({"runtimes": ["tvos", "TVOS"], "select": true})).expect("options");
    assert_eq!((o.request.runtimes, o.request.select), (vec![AppleOs::TvOs], true));
}
