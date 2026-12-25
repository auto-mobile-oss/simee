//! Android setup over a fake Windows host whose state changes as steps "run": nothing is
//! installed, elevated or restarted.

use std::cell::{Cell, RefCell};

use sim_core::android_setup::Item;
use sim_core::support::HostOs;
use sim_core::whpx::{Report, State};

use super::*;

struct Host {
    state: sim_core::scratch::Scratch,
    whpx: Cell<State>,
    have: Cell<bool>,
    ran: RefCell<Vec<String>>,
    /// The elevated step's failure output, when it fails.
    elevate_fails: RefCell<Option<String>>,
}

impl Host {
    fn new(name: &str, whpx: State) -> Host {
        let state = sim_core::scratch::Scratch::new(&format!("simee-android-setup-{name}"));
        std::fs::create_dir_all(&state).expect("state");
        Host { state, whpx: Cell::new(whpx), have: Cell::new(false), ran: RefCell::new(Vec::new()), elevate_fails: RefCell::new(None) }
    }

    fn facts(&self) -> Facts {
        Facts {
            os: HostOs::Windows,
            arch: "x86_64".into(),
            abi: "x86_64".into(),
            whpx: Some(Report { state: self.whpx.get(), reason: self.whpx.get().as_str().into() }),
            items: vec![Item { id: "platform-tools", have: self.have.get() }, Item { id: "system-image", have: self.have.get() }],
        }
    }

    fn elevate(&self, script: &str) -> Exec {
        assert!(script.contains("Enable-WindowsOptionalFeature"), "{script}");
        if let Some(out) = self.elevate_fails.borrow().clone() {
            return Exec::Failed { status: "exit code: 1".into(), tail: out };
        }
        self.ran.borrow_mut().push("elevated".into());
        // The feature is on; the hypervisor starts at the restart.
        self.whpx.set(State::RestartPending);
        Exec::Done
    }

    fn install(&self, p: &Value) -> Result<Value, String> {
        assert_eq!(p["confirm"], true, "the token is the downloads' confirmation");
        let item = p["items"][0].as_str().expect("item").to_owned();
        self.ran.borrow_mut().push(item.clone());
        if item == "system-image" {
            self.have.set(true);
        }
        Ok(json!({"results": [{"id": item, "status": "installed"}]}))
    }

    fn restart(&self) {
        if self.whpx.get() == State::RestartPending {
            self.whpx.set(State::Enabled);
        }
    }
}

fn with<T>(h: &Host, f: impl FnOnce(&AndroidSetupView) -> T) -> T {
    let facts = |_: &Request| Ok(h.facts());
    let elevate = |s: &str| h.elevate(s);
    let install = |p: &Value| h.install(p);
    f(&AndroidSetupView { state: &h.state, facts: &facts, elevate: &elevate, install: &install })
}

fn statuses(r: &Value) -> Vec<(String, String)> {
    r["results"]
        .as_array()
        .expect("results")
        .iter()
        .map(|i| {
            (i["id"].as_str().unwrap_or(i["command"].as_str().unwrap_or("?")).to_owned(), i["status"].as_str().expect("status").to_owned())
        })
        .collect()
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect()
}

#[test]
fn options_take_the_image_and_refuse_apples() {
    let (req, token) = options(&json!({"platform": "android", "api": 35, "tag": "google_apis_playstore", "plan_token": "x"})).expect("ok");
    assert_eq!((req.api.as_str(), req.tag.as_str(), token.as_deref()), ("35", "google_apis_playstore", Some("x")));
    assert_eq!(options(&json!({"platform": "android"})).expect("defaults").0, Request::default());
    assert!(options(&json!({"platform": "android", "xcode": "26.4"})).expect_err("apple's").contains("`xcode` is Apple's"));
    assert!(options(&json!({"platform": "android", "api": "../36"})).is_err());
    assert!(is_android(&json!({"platform": "android"})) && !is_android(&json!({})));
}

/// Feature off: one UAC prompt, the downloads right after it, then the stop for the restart; the
/// same token after the restart finishes with nothing more to run.
#[test]
fn one_prompt_then_downloads_then_needs_restart_and_the_same_token_resumes() {
    let h = Host::new("resume", State::FeatureOff);
    let req = Request::default();
    let p = with(&h, |v| plan(v, &req)).expect("plan");
    assert_eq!(p["prompts"], 1);
    let ids: Vec<&str> = p["steps"].as_array().expect("steps").iter().map(|s| s["id"].as_str().expect("id")).collect();
    assert_eq!(ids, ["enable_hypervisor_platform", "platform-tools", "system-image", "restart"]);
    assert!(p["consent"].as_str().is_some_and(|c| c.contains("1 UAC prompt")), "{p}");
    let token = p["plan_token"].as_str().expect("token").to_owned();

    let r = with(&h, |v| run(v, &req, Some(&token))).expect("run");
    assert_eq!(r["status"], "needs_restart", "{r}");
    assert_eq!(r["complete"], false);
    assert_eq!(*h.ran.borrow(), ["elevated", "platform-tools", "system-image"], "downloads don't wait for the restart");
    assert_eq!(
        statuses(&r),
        pairs(&[
            ("enable_hypervisor_platform", "done"),
            ("platform-tools", "done"),
            ("system-image", "done"),
            ("restart", "needs_restart")
        ])
    );
    assert!(r["stopped"].as_str().is_some_and(|s| s.contains("same `plan_token`")), "{r}");

    // Before the restart, the same token only says the restart is still needed.
    let again = with(&h, |v| run(v, &req, Some(&token))).expect("again");
    assert_eq!(again["status"], "needs_restart");
    assert_eq!(h.ran.borrow().len(), 3, "nothing ran twice");

    h.restart();
    let resumed = with(&h, |v| run(v, &req, Some(&token))).expect("resumed");
    assert_eq!(resumed["status"], "complete", "{resumed}");
    assert_eq!(resumed["complete"], true);
    assert!(statuses(&resumed).iter().all(|(_, s)| s == "already_done"), "{resumed}");
    assert_eq!(h.ran.borrow().len(), 3);
    let log = std::fs::read_to_string(log_path(&h.state)).expect("log");
    assert!(log.contains("\"status\":\"needs_restart\"") && log.contains("\"platform\":\"android\""), "{log}");
}

#[test]
fn a_declined_prompt_stops_before_any_download() {
    let h = Host::new("declined", State::FeatureOff);
    *h.elevate_fails.borrow_mut() = Some("Start-Process : This operation was canceled by the user.".into());
    let req = Request::default();
    let token = with(&h, |v| plan(v, &req)).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let r = with(&h, |v| run(v, &req, Some(&token))).expect("run");
    assert_eq!(r["status"], "declined", "{r}");
    assert!(h.ran.borrow().is_empty());
    assert_eq!(
        statuses(&r),
        pairs(&[
            ("enable_hypervisor_platform", "declined"),
            ("platform-tools", "not_run"),
            ("system-image", "not_run"),
            ("restart", "not_run")
        ])
    );
}

/// A download whose license isn't accepted stops the run with `needs_license`; setup never
/// accepts it on the caller's behalf.
#[test]
fn an_unaccepted_license_stops_with_needs_license() {
    let h = Host::new("license", State::Enabled);
    let req = Request::default();
    let token = with(&h, |v| plan(v, &req)).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let facts = |_: &Request| Ok(h.facts());
    let elevate = |s: &str| h.elevate(s);
    let install = |p: &Value| {
        assert!(p.get("accept_android_sdk_license").is_none(), "{p}");
        Ok(json!({"results": [{"id": p["items"][0], "status": "needs_license", "reason": "the Android SDK License isn't accepted"}]}))
    };
    let v = AndroidSetupView { state: &h.state, facts: &facts, elevate: &elevate, install: &install };
    let r = run(&v, &req, Some(&token)).expect("run");
    assert_eq!(r["status"], "needs_license", "{r}");
    assert!(r["stopped"].as_str().is_some_and(|s| s.contains("accept_android_sdk_license: true")), "{r}");
    assert!(r["stopped"].as_str().is_some_and(|s| s.contains("`--accept-android-sdk-license`")), "{r}");
    assert_eq!(statuses(&r), pairs(&[("platform-tools", "needs_license"), ("system-image", "not_run")]));
}

#[test]
fn firmware_off_is_blocked_and_runs_nothing() {
    let h = Host::new("firmware", State::FirmwareOff);
    let req = Request::default();
    let p = with(&h, |v| plan(v, &req)).expect("plan");
    assert_eq!(p["blocked"], "firmware_off");
    assert!(p["steps"].as_array().expect("steps").is_empty());
    let token = p["plan_token"].as_str().expect("token").to_owned();
    let r = with(&h, |v| run(v, &req, Some(&token))).expect("run");
    assert_eq!((r["status"].as_str(), r["executed"].as_bool()), (Some("replanned"), Some(false)));
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn a_token_for_another_plan_runs_nothing_and_a_run_needs_one() {
    let h = Host::new("other", State::Enabled);
    let req = Request::default();
    assert!(with(&h, |v| run(v, &req, None)).expect_err("no token").contains("tooling_setup_plan"));
    let r = with(&h, |v| run(v, &req, Some("0123456789abcdef"))).expect("run");
    assert_eq!(r["status"], "replanned");
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn the_consent_lists_the_saved_plan() {
    let h = Host::new("consent", State::FeatureOff);
    let req = Request::default();
    let token = with(&h, |v| plan(v, &req)).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let c = consent(Some(&h.state), &json!({"platform": "android", "plan_token": token}));
    assert!(c.contains("Enable-WindowsOptionalFeature") && c.contains("restart Windows") && c.contains("UAC"), "{c}");
    let unknown = consent(Some(&h.state), &json!({"platform": "android", "plan_token": "0123456789abcdef"}));
    assert!(unknown.contains("No plan with that token"), "{unknown}");
}
