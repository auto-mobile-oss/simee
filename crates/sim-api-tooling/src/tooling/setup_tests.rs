//! `tooling_setup_plan` and `tooling_setup` over a fake host: a probe that changes as the recording
//! runner "installs" things. Nothing is installed and no command runs.

use std::cell::RefCell;
use std::path::Path;

use sim_apple_tooling::apple_setup::{Tool, XcodeState};
use sim_apple_tooling::xcode_releases::Channel;
use sim_core::platform::AppleOs;
use sim_core::support::Version;

use super::*;

/// A host that starts bare (no Homebrew, no Xcode) and gains what each step installs.
struct Host {
    state: sim_core::scratch::Scratch,
    probe: RefCell<Probe>,
    ran: RefCell<Vec<String>>,
    /// Step ids that fail, and with what output.
    fail: RefCell<Vec<(String, String)>>,
    /// What getting an Xcode through the browser answers instead of installing it.
    got: RefCell<Option<Result<Value, String>>>,
}

const ADDRESS: &str = "https://developer.apple.com/services-account/download?path=/Developer_Tools/Xcode_26.4/Xcode_26.4.xip";
/// A plan's steps for an Xcode that isn't there.
const ALL: [&str; 4] = ["xcode_install", "license", "first_launch", "runtime_iOS"];

impl Host {
    fn new(name: &str) -> Host {
        let state = sim_core::scratch::Scratch::new(&format!("simee-setup-{name}"));
        std::fs::create_dir_all(&state).expect("state");
        Host {
            state,
            probe: RefCell::new(Probe { arm64: true, ..Probe::default() }),
            ran: RefCell::new(Vec::new()),
            fail: RefCell::new(Vec::new()),
            got: RefCell::new(None),
        }
    }

    fn exec(&self, s: &Step) -> Exec {
        if let Some((_, out)) = self.fail.borrow().iter().find(|(id, _)| *id == s.id) {
            return Exec::Failed { status: "exit status: 1".into(), tail: out.clone() };
        }
        self.ran.borrow_mut().push(s.id.clone());
        let mut p = self.probe.borrow_mut();
        match s.id.as_str() {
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
        let releases = || {
            let address = "https://download.developer.apple.com/Developer_Tools/Xcode_26.4/Xcode_26.4.xip";
            Ok(vec![Release {
                version: Version::new(26, 4, 0),
                build: "17E192".into(),
                channel: Channel::Release,
                date: None,
                requires: None,
                download: Some(address.into()),
            }])
        };
        let get = |g: &setup::Get| {
            assert_eq!((g.download.url().as_str(), g.dir.as_str()), (ADDRESS, "/Applications"));
            if let Some(answer) = self.got.borrow().clone() {
                return answer;
            }
            self.exec(&step("xcode_install"));
            Ok(json!({"status": "installed", "note": "you can delete it"}))
        };
        let v = SetupView { state: &self.state, probe: &probe, exec: &exec, releases: &releases, get: &get };
        let o = options(&params)?;
        if method == "plan" { plan(&v, &o) } else { run(&v, &o) }
    }
}

/// A command with no arguments of its own.
fn step(id: &str) -> Step {
    Step {
        id: id.into(),
        what: String::new(),
        argv: Vec::new(),
        env: Vec::new(),
        sudo: false,
        terminal: false,
        installs: Vec::new(),
        accepts: None,
        get: None,
    }
}

/// A Mac that has xcodes, and `backend: stock` asked for.
fn stock(name: &str) -> (Host, Value) {
    let h = Host::new(name);
    h.probe.borrow_mut().xcodes = Tool { path: Some("/opt/homebrew/bin/xcodes".into()), version: Some("1".into()) };
    (h, json!({"xcode": "26.4", "runtimes": ["iOS"], "backend": "stock"}))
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
    assert_eq!(ids, ALL);
    assert_eq!(r["steps"][0]["download"], json!({"url": ADDRESS, "file": "Xcode_26.4.xip", "requires_macos": null}));
    assert!(r["steps"][0]["what"].as_str().is_some_and(|w| w.contains(ADDRESS) && w.contains("GB")), "{r}");
    assert!(r["steps"][1].get("download").is_none());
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
    assert_eq!(*h.ran.borrow(), ALL);
    assert_eq!(r["results"][0]["note"], "you can delete it");
    let lic = &r["licenses_accepted"][0];
    assert_eq!(
        (lic["name"].as_str(), lic["license_id"].as_str(), lic["version"].as_str()),
        (Some("Xcode and Apple SDKs Agreement"), Some("EA1990"), Some("26.4.0"))
    );
    let log = std::fs::read_to_string(log_path(&h.state)).expect("log");
    assert_eq!(log.lines().count(), 5, "four steps and one license:\n{log}");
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
    assert_eq!(r["results"].as_array().expect("results").iter().filter(|x| x["status"] == "already_done").count(), 2);
    assert_eq!(h.ran.borrow()[1..], ["first_launch", "runtime_iOS"]);
}

#[test]
fn a_sign_in_is_left_to_the_user() {
    let (h, want) = stock("signin");
    h.fail.borrow_mut().push(("xcode_install".into(), "Apple ID: Missing username or a password. Please try again.".into()));
    let token = h.call("plan", want.clone()).expect("plan")["plan_token"].clone();
    let r = h.call("run", with_token(want.clone(), &token)).expect("run");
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
fn a_step_new_since_the_plan_is_described() {
    let h = service_user("new-since");
    h.probe.borrow_mut().installed[0].license_accepted = Some(true);
    let ask = json!({"runtimes": []});
    let token = h.call("plan", ask.clone()).expect("plan")["plan_token"].clone();
    h.probe.borrow_mut().installed[0].license_accepted = Some(false);
    let r = h.call("run", with_token(ask, &token)).expect("run");
    assert_eq!(r["status"], "replanned", "{r}");
    let note = r["note"].as_str().expect("note");
    assert!(note.contains("(accept the Xcode and Apple SDKs Agreement for ") && !note.contains("first launch"), "{note}");
    let shown = r.to_string();
    assert!(!shown.contains("sudo /") && !shown.contains("xcodebuild -license"), "no command of root's: {r}");
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn options_parse() {
    assert_eq!(options(&json!({})).expect("defaults").request.runtimes, [AppleOs::Ios]);
    assert!(options(&json!({"platform": "android"})).is_err());
    assert!(options(&json!({"xcode": "27 beta"})).is_err());
    assert!(options(&json!({"runtimes": "iOS"})).is_err());
    assert!(options(&json!({"backend": "xcodes"})).is_err());
    assert!(options(&json!({"xcode": "26.4", "xip_sha256": "ab"})).is_err());
    assert!(options(&json!({"xip_sha256": "a".repeat(64)})).expect_err("no release").contains("`xcode`"));
    let o = options(&json!({"runtimes": ["tvos", "TVOS"], "select": true})).expect("options");
    assert_eq!((o.request.runtimes, o.request.select), (vec![AppleOs::TvOs], true));
}

#[test]
fn a_projects_digest_is_in_the_plan_and_the_plan_is_still_the_one_of_the_same_options() {
    let project = |sha: Result<Option<&str>, &str>| Wanted {
        file: "/p/.xcode-version".into(),
        pin: Ok(sim_apple_tooling::xcode_version::parse("26.4").expect("a release")),
        other: None,
        xip_sha256: sha.map(|s| s.map(|s| ("/p/.simee/tooling.toml".into(), s.to_owned()))).map_err(str::to_owned),
    };
    let (sha, other) = ("a".repeat(64), "b".repeat(64));
    let (has, unread) = (project(Ok(Some(sha.as_str()))), project(Err("it isn't valid TOML")));
    let there = || vec![Installed { dir: "/Applications/Xcode.app/Contents/Developer".into(), version: Some(Version::new(26, 4, 0)) }];
    let none = Vec::new;
    let request = |p: Value| options(&p).expect("options").request;
    let plain = request(json!({"xcode": "26.4"}));
    let mut req = plain.clone();
    pin_to_project(&mut req, Some(&has), &none).expect("pinned");
    assert_eq!((req.sha256.as_deref(), req.project_sha256.as_deref()), (None, Some(sha.as_str())));
    assert_eq!(req.canonical(), plain.canonical(), "consent compares the options of the call");
    // The call's own wins only when it is the same one.
    let mut differs = request(json!({"xcode": "26.4", "xip_sha256": other}));
    let e = pin_to_project(&mut differs, Some(&has), &none).expect_err("two digests");
    assert!(e.contains(&sha) && e.contains(&other), "{e}");
    // Another release, no release, and one that needs no .xip.
    for p in [json!({"xcode": "26.3"}), json!({})] {
        let mut req = request(p);
        pin_to_project(&mut req, Some(&unread), &none).expect("not the project's");
        assert_eq!(req.project_sha256, None);
    }
    let mut req = plain;
    assert!(pin_to_project(&mut req, Some(&unread), &none).expect_err("can't be told").contains("valid TOML"));
    pin_to_project(&mut req, Some(&unread), &there).expect("installed");
}

#[test]
fn a_download_that_takes_longer_stops_the_run_and_the_same_token_goes_on() {
    let h = Host::new("needs-download");
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let answer = json!({"status": "needs_download", "url": ADDRESS, "next": "Repeat this call."});
    *h.got.borrow_mut() = Some(Ok(answer.clone()));
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!((&r["status"], &r["complete"], &r["done"]), (&json!("needs_download"), &json!(false), &json!(0)), "{r}");
    assert_eq!(r["needs_download"], answer);
    let statuses: Vec<&str> = r["results"].as_array().expect("results").iter().filter_map(|x| x["status"].as_str()).collect();
    assert_eq!(statuses, ["needs_download", "not_run", "not_run", "not_run"]);
    assert!(r["stopped"].as_str().is_some_and(|w| w.starts_with("Repeat this call.") && w.contains("plan_token")), "{r}");
    assert!(h.ran.borrow().is_empty() && r["licenses_accepted"] == json!([]), "no license before there is an Xcode");
    *h.got.borrow_mut() = Some(Err("Xcode 26.4 was not installed: not signed by Apple".into()));
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!(r["results"][0]["status"], "failed");
    assert!(r["stopped"].as_str().is_some_and(|w| w.contains("not signed by Apple")) && h.ran.borrow().is_empty(), "{r}");
    *h.got.borrow_mut() = None;
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!((&r["complete"], r.get("status")), (&json!(true), None), "{r}");
    assert_eq!(*h.ran.borrow(), ALL);
}

#[test]
fn a_plan_reviewed_before_the_browser_runs_nothing_and_says_why() {
    let h = Host::new("old-plan");
    let req = options(&want()).expect("options").request;
    let lines = ["/opt/homebrew/bin/brew install xcodes aria2", "/opt/homebrew/bin/xcodes install 26.4"].map(str::to_owned);
    let token = setup::token(&req, &lines);
    std::fs::create_dir_all(plans_dir(&h.state)).expect("dir");
    let saved = json!({"request": req.canonical(), "lines": lines, "licenses": []});
    std::fs::write(plans_dir(&h.state).join(format!("{token}.json")), saved.to_string()).expect("saved");
    let r = h.call("run", with_token(want(), &json!(token))).expect("run");
    assert_eq!((&r["status"], &r["executed"]), (&json!("replanned"), &json!(false)));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("through your browser") && n.contains("nothing was run")), "{r}");
    assert!(h.ran.borrow().is_empty());
}

#[test]
fn stock_runs_the_users_xcodes_and_no_browser() {
    let (h, want) = stock("stock");
    *h.got.borrow_mut() = Some(Err("the browser was used".into()));
    let planned = h.call("plan", want.clone()).expect("plan");
    assert!(planned["steps"][0]["command"].as_str().is_some_and(|c| c.starts_with("/opt/homebrew/bin/xcodes install 26.4 ")), "{planned}");
    assert!(planned["steps"][0].get("download").is_none());
    assert_eq!(h.call("run", with_token(want, &planned["plan_token"])).expect("run")["complete"], true);
    assert_eq!(*h.ran.borrow(), ALL);
}

#[test]
fn a_second_run_while_one_holds_the_lock_is_refused() {
    let h = Host::new("lock");
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let held = lock_run(&h.state).expect("the first run's lock");
    let e = h.call("run", with_token(want(), &token)).expect_err("a second run");
    assert!(e.contains("another `tooling_setup` run is in progress"), "{e}");
    assert!(h.ran.borrow().is_empty(), "nothing ran");
    drop(held);
    assert_eq!(h.call("run", with_token(want(), &token)).expect("run")["complete"], true);
    // The run let go of it.
    assert!(lock_run(&h.state).is_ok());
}

#[test]
fn saved_plans_are_pruned_to_the_newest_twenty_within_a_day() {
    let h = Host::new("prune");
    let dir = plans_dir(&h.state);
    std::fs::create_dir_all(&dir).expect("dir");
    let now = SystemTime::now();
    for i in 0..25u64 {
        let f = std::fs::File::create(dir.join(format!("{i:016x}.json"))).expect("plan");
        // 0 is the newest; 24 is two days old.
        let age = if i == 24 { Duration::from_secs(2 * 86_400) } else { Duration::from_secs(i * 60) };
        f.set_modified(now - age).expect("mtime");
    }
    std::fs::write(dir.join("notes.txt"), "kept").expect("other file");
    let token = h.call("plan", want()).expect("plan")["plan_token"].as_str().expect("token").to_owned();
    let mut left: Vec<String> = std::fs::read_dir(&dir).expect("dir").flatten().filter_map(|e| e.file_name().into_string().ok()).collect();
    left.sort();
    assert!(left.contains(&format!("{token}.json")), "the new plan stays");
    assert!(left.contains(&"notes.txt".to_owned()), "only plans are pruned");
    assert_eq!(left.iter().filter(|n| n.ends_with(".json")).count(), 20, "{left:?}");
    assert!(left.contains(&format!("{:016x}.json", 0)) && left.contains(&format!("{:016x}.json", 18)));
    assert!(!left.contains(&format!("{:016x}.json", 19)) && !left.contains(&format!("{:016x}.json", 24)));
    // A plan older than a day goes even when fewer than twenty are kept.
    let f = std::fs::File::create(dir.join("ffffffffffffffff.json")).expect("plan");
    f.set_modified(now - Duration::from_secs(90_000)).expect("mtime");
    prune_plans(&dir, &token, now);
    assert!(!dir.join("ffffffffffffffff.json").exists());
}

#[cfg(unix)]
#[test]
fn the_log_is_private_and_records_a_failed_steps_exit_and_reason() {
    use sim_core::hostfs::PermissionsExt;
    let h = Host::new("log");
    h.fail.borrow_mut().push(("runtime_iOS".into(), "Error: no network\n".into()));
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let r = h.call("run", with_token(want(), &token)).expect("run");
    assert_eq!(r["complete"], false);
    let mode = |p: &Path| std::fs::metadata(p).expect("meta").permissions().mode() & 0o777;
    assert_eq!(mode(&log_path(&h.state)), 0o600);
    assert_eq!(mode(&setup_dir(&h.state)), 0o700);
    assert_eq!(mode(&plans_dir(&h.state)), 0o700);
    let log = std::fs::read_to_string(log_path(&h.state)).expect("log");
    let failed: Value = serde_json::from_str(log.lines().find(|l| l.contains("runtime_iOS")).expect("logged")).expect("json");
    assert_eq!((failed["status"].as_str(), failed["exit"].as_str()), (Some("failed"), Some("exit status: 1")), "{failed}");
    assert!(failed["reason"].as_str().is_some_and(|w| w.contains("nothing after it was run")), "{failed}");
}

#[test]
fn the_consent_names_the_request_the_step_count_and_the_licenses() {
    let h = Host::new("consent");
    h.probe.borrow_mut().installed.push(XcodeState {
        app: "/Applications/Xcode-26.4.0.app".into(),
        version: Some(Version::new(26, 4, 0)),
        build: None,
        license_accepted: Some(false),
        first_launch_done: Some(true),
        license_id: Some("EA2002".into()),
        ready: Ok(vec![AppleOs::Ios]),
        simee: false,
        selected: false,
    });
    let args = json!({"xcode": "26.4", "runtimes": ["iOS", "tvOS"], "select": true});
    let token = h.call("plan", args.clone()).expect("plan")["plan_token"].clone();
    let text = consent(Some(&h.state), &with_token(args.clone(), &token));
    for want in [
        "Xcode 26.4.0",
        "the iOS, tvOS runtimes",
        "xcode-select pointed at it",
        "target /Applications/Xcode-26.4.0.app",
        "its 3 commands run",
        "YOU ACCEPT the Xcode and Apple SDKs Agreement (EA2002)",
    ] {
        assert!(text.contains(want), "{want} in {text}");
    }
    // A download names the page that is opened.
    let new = Host::new("consent-download");
    let token_of_new = new.call("plan", want()).expect("plan")["plan_token"].clone();
    let text = consent(Some(&new.state), &with_token(want(), &token_of_new));
    assert!(text.contains(ADDRESS) && text.contains("you sign in to Apple yourself"), "{text}");
    // Another request under that token, or a token with no saved plan: said so.
    let other = consent(Some(&h.state), &with_token(json!({"xcode": "26.4"}), &token));
    assert!(other.contains("No plan with that token and these options is saved"), "{other}");
    assert!(consent(None, &with_token(args, &json!("0123456789abcdef"))).contains("YOU ACCEPT the Xcode and Apple SDKs Agreement"));
}

/// A step that leaves a grandchild ignoring SIGINT and SIGTERM: a cancel still ends both.
#[cfg(unix)]
#[test]
fn a_cancelled_step_stops_its_whole_process_group() {
    let h = Host::new("group");
    let pid_file = h.state.join("grandchild.pid");
    let script = format!(
        "/bin/sh -c 'trap \"\" INT TERM; echo $$ > {path}.tmp; mv {path}.tmp {path}; while :; do sleep 1; done' & wait",
        path = pid_file.display()
    );
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg(script);
    let started = std::time::Instant::now();
    let cancelled = || pid_file.exists() || started.elapsed() > Duration::from_secs(10);
    assert_eq!(run_command(cmd, "test", &cancelled, Duration::from_millis(200)), Exec::Cancelled);
    let pid: i32 = std::fs::read_to_string(&pid_file).expect("pid").trim().parse().expect("a pid");
    let pid = rustix::process::Pid::from_raw(pid).expect("pid");
    // Its parent (init) reaps it: gone within moments.
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while rustix::process::test_kill_process(pid).is_ok() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(rustix::process::test_kill_process(pid).is_err(), "the grandchild outlived the cancel");
}

#[cfg(unix)]
#[test]
fn a_step_that_fails_says_how_and_what_it_printed() {
    let mut cmd = std::process::Command::new("/bin/sh");
    cmd.arg("-c").arg("echo nope >&2; exit 3");
    match run_command(cmd, "test", &|| false, Duration::from_millis(200)) {
        Exec::Failed { status, tail } => {
            assert!(status.contains('3'), "{status}");
            assert_eq!(tail.trim(), "nope");
        }
        other => panic!("{other:?}"),
    }
}

/// A `sleep` in a group of its own, as a step is; the child so it can be reaped.
#[cfg(unix)]
fn sleeper(trap_term: bool) -> std::process::Child {
    use sim_core::hostfs::CommandExt;
    let mut cmd = std::process::Command::new("/bin/sh");
    // The trapping shell says `ready` once its trap is set, so a test never races it under load.
    cmd.arg("-c").arg(if trap_term { "trap '' TERM; echo ready; while :; do sleep 1; done" } else { "exec sleep 60" });
    let mut child = cmd
        .process_group(0)
        .stdin(std::process::Stdio::null())
        .stdout(if trap_term { std::process::Stdio::piped() } else { std::process::Stdio::null() })
        .spawn()
        .expect("spawn");
    if let Some(out) = child.stdout.take() {
        let mut line = String::new();
        std::io::BufRead::read_line(&mut std::io::BufReader::new(out), &mut line).expect("ready");
        assert_eq!(line.trim(), "ready");
    }
    child
}

/// Waits for every member of `group` to be gone: an orphaned member (the trapping shell's `sleep`)
/// is reaped by init in its own time, so a test polls rather than asserting at once.
#[cfg(unix)]
fn gone(group: i32) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while group_alive(group) {
        assert!(std::time::Instant::now() < deadline, "process group {group} still has members");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(unix)]
#[test]
fn a_hard_exit_signals_the_steps_group_even_when_it_ignores_sigterm() {
    let mut child = sleeper(true);
    let group = i32::try_from(child.id()).expect("pid");
    assert!(group_alive(group));
    signal_group(group, Duration::from_millis(200));
    let status = child.wait().expect("wait");
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(9), "SIGTERM was ignored, so SIGKILL ended it: {status}");
    gone(group);
    // No step, no group: nothing is signaled.
    signal_group(0, Duration::from_millis(10));
}

#[cfg(unix)]
#[test]
fn a_run_lock_naming_a_live_group_refuses_the_next_run() {
    let h = Host::new("orphan");
    let token = h.call("plan", want()).expect("plan")["plan_token"].clone();
    let mut child = sleeper(false);
    let group = child.id();
    let path = lock_path(&h.state);
    sim_core::perf::private_dir(path.parent().expect("dir")).expect("dir");
    std::fs::write(&path, format!("pid=4242 pgid={group}\n")).expect("record");
    let e = h.call("run", with_token(want(), &token)).expect_err("refused");
    assert!(
        e.contains(&format!("process group {group}")) && e.contains("simee pid 4242") && e.contains(&format!("kill -TERM -- -{group}")),
        "{e}"
    );
    assert!(h.ran.borrow().is_empty(), "nothing ran");
    // The group is left alone: it is the user's to stop.
    assert!(group_alive(i32::try_from(group).expect("pid")));
    signal_group(i32::try_from(group).expect("pid"), Duration::from_millis(200));
    child.wait().expect("reap");
    gone(i32::try_from(group).expect("pid"));
    // A record of a dead group is stale: the run goes on, and leaves the file empty.
    assert_eq!(h.call("run", with_token(want(), &token)).expect("run")["complete"], true);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "");
}

#[cfg(unix)]
#[test]
fn a_running_step_is_recorded_in_run_lock_and_cleared_when_it_ends() {
    let h = Host::new("record");
    let lock = lock_run(&h.state).expect("lock");
    let _record = Record::start(&lock);
    let path = lock_path(&h.state);
    let seen = RefCell::new(String::new());
    let mut cmd = std::process::Command::new("/bin/sleep");
    cmd.arg("30");
    let cancelled = || {
        *seen.borrow_mut() = std::fs::read_to_string(&path).unwrap_or_default();
        true
    };
    assert_eq!(run_command(cmd, "test", &cancelled, Duration::from_millis(200)), Exec::Cancelled);
    let seen = seen.into_inner();
    let (pid, group) = recorded_group(&seen).unwrap_or_else(|| panic!("a record: {seen:?}"));
    assert_eq!(pid, i32::try_from(std::process::id()).expect("pid"));
    assert!(group > 1);
    assert_eq!(std::fs::read_to_string(&path).expect("read"), "", "cleared when the step ended");
    assert_eq!(recorded_group("pid=1 pgid=0"), None);
    assert_eq!(recorded_group(""), None);
}

#[test]
fn the_directory_an_xcode_goes_to_is_made_first() {
    let dir = sim_core::scratch::Scratch::new("simee-setup-xcode-dir");
    let to = dir.join("drive/Xcodes");
    let argv = ["xcodes", "install", "26.4", "--directory", to.to_str().expect("text"), "--no-color"].map(String::from).to_vec();
    let step = |id: &str| Step { argv: argv.clone(), ..step(id) };
    assert_eq!(make_directory(&step("license")), Ok(()));
    assert!(!to.exists());
    assert_eq!(make_directory(&step("xcode_install")), Ok(()));
    assert!(to.is_dir());
    std::fs::remove_dir(&to).expect("remove");
    std::fs::write(&to, "a file").expect("write");
    assert!(make_directory(&step("xcode_install")).expect_err("in the way").contains("can't make the directory"));
}

/// A Mac whose Xcode an administrator put there, unlicensed, for a service user without sudo.
fn service_user(name: &str) -> Host {
    let h = Host::new(name);
    let mut p = h.probe.borrow_mut();
    p.can_sudo = Some(false);
    p.installed.push(XcodeState {
        app: "/Applications/Xcode-27.2.0.app".into(),
        version: Some(Version::new(27, 2, 0)),
        build: Some("27B52".into()),
        license_accepted: Some(false),
        first_launch_done: Some(false),
        license_id: Some("EA2002".into()),
        ready: Ok(Vec::new()),
        simee: true,
        selected: false,
    });
    drop(p);
    h
}

#[test]
fn a_user_without_sudo_gets_the_admins_script_then_the_same_call_goes_on() {
    let h = service_user("needs-admin");
    let ask = json!({"runtimes": ["iOS"]});
    let planned = h.call("plan", ask.clone()).expect("plan");
    assert_eq!((&planned["detected"]["can_sudo"], &planned["detected"]["xcodes"][0]["needs_root"]), (&json!(false), &json!(true)));
    let token = planned["plan_token"].clone();
    let r = h.call("run", with_token(ask.clone(), &token)).expect("run");
    assert_eq!((r["status"].as_str(), r["complete"].as_bool(), r["done"].as_u64()), (Some("needs_admin"), Some(false), Some(0)), "{r}");
    assert!(h.ran.borrow().is_empty(), "no step was tried: {:?}", h.ran.borrow());
    let statuses: Vec<&str> = r["results"].as_array().expect("results").iter().filter_map(|x| x["status"].as_str()).collect();
    assert_eq!(statuses, ["needs_admin", "not_run", "not_run"]);
    // Neither the plan nor the results give this user a command of root's.
    for s in planned["steps"].as_array().expect("steps").iter().chain(r["results"].as_array().expect("results")) {
        assert!(s["what"].is_string() && (s.get("command").is_none() || s["id"] == "runtime_iOS"), "{s}");
    }
    assert!(!r.to_string().contains("-license accept"), "{r}");
    assert_eq!(r["licenses_accepted"], json!([]), "simee accepted nothing");
    let admin = &r["needs_admin"];
    assert_eq!(admin["license"], json!({"name": "Xcode and Apple SDKs Agreement", "license_id": "EA2002"}));
    let path = admin["script"].as_str().expect("script");
    assert_eq!(Path::new(path), setup_dir(&h.state).join("xcode-prepare.sh"));
    // A path that isn't one to paste is named by a placeholder: always on Windows, for its backslashes.
    let shown = if cfg!(windows) { xcode_prepare::PLACEHOLDER } else { path };
    // What root runs is a copy this user can't change, and it is that copy that is read.
    let (copy, read, runs) = (admin["copy"].as_str(), admin["read"].as_str(), admin["run"].as_str());
    assert!(copy.is_some_and(|l| l.starts_with("sudo /usr/bin/install -o root -g wheel -m 0600 ") && l.contains(shown)), "{admin}");
    for l in [read, runs] {
        assert!(l.is_some_and(|l| l.contains(" /private/var/root/") && !l.contains(path)), "{admin}");
    }
    assert!(r["stopped"].as_str().is_some_and(|w| w.contains(shown) && w.contains("reads that copy") && w.contains("try_sudo")), "{r}");
    let text = std::fs::read_to_string(path).expect("the script is saved");
    assert!(text.contains("LICENSE_ID=EA2002") && text.contains("XCODE=/Applications/Xcode-27.2.0.app"), "{text}");
    assert!(std::fs::read_to_string(log_path(&h.state)).expect("log").contains("needs_admin"));

    // An administrator ran it: the same call goes on to the runtime, with nothing of sudo's.
    h.probe.borrow_mut().installed[0].license_accepted = Some(true);
    h.probe.borrow_mut().installed[0].first_launch_done = Some(true);
    let r = h.call("run", with_token(ask.clone(), &token)).expect("run");
    assert_eq!(r["complete"], true, "{r}");
    assert_eq!(*h.ran.borrow(), ["runtime_iOS"]);
    assert!(r.get("needs_admin").is_none());
    // And with all of it done, there is nothing to run at all.
    assert_eq!(h.call("plan", ask).expect("plan")["steps"], json!([]));
}

#[test]
fn an_xcode_outside_applications_gets_no_script() {
    let h = service_user("elsewhere");
    h.probe.borrow_mut().installed[0].app = "/no/such/Xcode-27.2.0.app".into();
    let ask = json!({"runtimes": []});
    let planned = h.call("plan", ask.clone()).expect("plan");
    let said = |v: &Value| v.as_str().is_some_and(|w| w.contains("isn't in /Applications") && w.contains("fresh copy of Xcode from Apple"));
    assert!(planned["notes"].as_array().is_some_and(|n| n.iter().any(said)), "{planned}");
    let r = h.call("run", with_token(ask, &planned["plan_token"])).expect("run");
    assert_eq!(
        (&r["status"], &r["needs_admin"]["script"], &r["needs_admin"]["run"]),
        (&json!("needs_admin"), &json!(null), &json!(null)),
        "{r}"
    );
    assert!(said(&r["stopped"]), "{r}");
    assert!(h.ran.borrow().is_empty() && !setup_dir(&h.state).join("xcode-prepare.sh").exists());
    let probe = h.probe.borrow().clone();
    let req = super::super::xcode::prepare(&json!({"prepare": "plan"})).expect("options").expect("asked");
    let r = prepare(&probe, &req).expect("prepare");
    assert!(r["script"].is_null() && said(&r["next"]) && r["steps"].as_array().is_some_and(|s| s.len() == 2), "{r}");
}

/// The script is replaced by a rename: one an administrator has open stays whole.
#[cfg(unix)]
#[test]
fn a_second_run_leaves_an_open_script_as_it_was() {
    use std::io::Read;
    let h = service_user("admin-rename");
    let ask = json!({"runtimes": []});
    let token = h.call("plan", ask.clone()).expect("plan")["plan_token"].clone();
    let first = h.call("run", with_token(ask.clone(), &token)).expect("run");
    let path = first["needs_admin"]["script"].as_str().expect("script").to_owned();
    let mut open = std::fs::File::open(&path).expect("open");
    h.probe.borrow_mut().installed[0].license_id = Some("EA2003".into());
    let token = h.call("plan", ask.clone()).expect("plan")["plan_token"].clone();
    h.call("run", with_token(ask, &token)).expect("run");
    let mut old = String::new();
    open.read_to_string(&mut old).expect("read");
    assert!(old.contains("LICENSE_ID=EA2002") && old.ends_with('\n'), "{old}");
    assert!(std::fs::read_to_string(&path).expect("new").contains("LICENSE_ID=EA2003"));
}

#[test]
fn a_user_with_a_sudo_rule_says_so_and_sudo_is_tried() {
    let h = service_user("try-sudo");
    let mut ask = json!({"runtimes": []});
    let token = h.call("plan", ask.clone()).expect("plan")["plan_token"].clone();
    ask["try_sudo"] = json!(true);
    let planned = h.call("plan", ask.clone()).expect("plan");
    assert_eq!(planned["plan_token"], token);
    assert!(planned["steps"][0]["command"].as_str().is_some_and(|c| c.starts_with("sudo ")), "what sudo is tried with: {planned}");
    let r = h.call("run", with_token(ask, &token)).expect("run");
    assert_eq!((r["complete"].as_bool(), r.get("needs_admin")), (Some(true), None), "{r}");
    assert_eq!(*h.ran.borrow(), ["license", "first_launch"]);
}

#[test]
fn a_user_without_sudo_downloads_nothing_until_it_can_be_finished() {
    let h = Host::new("admin-before-download");
    h.probe.borrow_mut().can_sudo = Some(false);
    let planned = h.call("plan", want()).expect("plan");
    assert!(planned["blocked"].as_str().is_some_and(|b| b.contains("An administrator runs")), "{planned}");
    let r = h.call("run", with_token(want(), &planned["plan_token"])).expect("run");
    assert_eq!((&r["status"], &r["executed"]), (&json!("replanned"), &json!(false)));
    assert!(r["note"].as_str().is_some_and(|n| n.contains("nothing is downloaded")), "{r}");
    assert!(h.ran.borrow().is_empty());
    // With a sudo rule it runs.
    let mut ask = want();
    ask["try_sudo"] = json!(true);
    assert!(h.call("plan", ask.clone()).expect("plan").get("blocked").is_none());
    assert_eq!(h.call("run", with_token(ask, &planned["plan_token"])).expect("run")["complete"], true);
}

#[test]
fn an_unknown_sudo_is_tried_as_before() {
    let h = service_user("sudo-unknown");
    h.probe.borrow_mut().can_sudo = None;
    let ask = json!({"runtimes": []});
    let token = h.call("plan", ask.clone()).expect("plan")["plan_token"].clone();
    assert_eq!(h.call("run", with_token(ask, &token)).expect("run")["complete"], true);
    assert_eq!(*h.ran.borrow(), ["license", "first_launch"]);
}

#[test]
fn prepare_plans_the_privileged_steps_and_runs_none() {
    let h = service_user("prepare");
    let probe = h.probe.borrow().clone();
    let req = |p: Value| super::super::xcode::prepare(&p).expect("options").expect("asked");
    let r = prepare(&probe, &req(json!({"prepare": "plan", "select": true}))).expect("prepare");
    let ids: Vec<&str> = r["steps"].as_array().expect("steps").iter().filter_map(|s| s["id"].as_str()).collect();
    assert_eq!(ids, ["license", "first_launch", "select"]);
    assert_eq!((&r["needs_root"], &r["license"]["license_id"], &r["license"]["accepted"]), (&json!(true), &json!("EA2002"), &json!(false)));
    assert!(r["script"].as_str().is_some_and(|s| s.starts_with("#!/bin/sh\n") && s.contains("xcode-select -s")), "{r}");
    assert!(h.ran.borrow().is_empty());
    let e = prepare(&probe, &req(json!({"prepare": "plan", "version": "26.4"}))).expect_err("not installed");
    assert!(e.contains("isn't installed"), "{e}");

    let mut ready = probe;
    ready.installed[0].license_accepted = Some(true);
    ready.installed[0].first_launch_done = Some(true);
    let r = prepare(&ready, &req(json!({"prepare": "plan"}))).expect("prepare");
    assert_eq!((&r["needs_root"], &r["steps"]), (&json!(false), &json!([])));
    assert!(r["next"].as_str().is_some_and(|n| n.contains("nothing needs root")));

    let options = super::super::xcode::prepare;
    assert_eq!(options(&json!({})), Ok(None));
    for bad in [json!({"prepare": "run"}), json!({"prepare": "plan", "action": "list"}), json!({"prepare": "plan", "unpin": true})] {
        assert!(options(&bad).is_err(), "{bad}");
    }
}

#[test]
fn an_xcodes_row_says_what_is_not_known() {
    let x = super::super::apple::FirstRun {
        dir: "/A.app/Contents/Developer".into(),
        app: "/A.app".into(),
        version: None,
        license_accepted: Some(true),
        first_launch_done: None,
    };
    assert_eq!(
        x.json(),
        json!({"app": "/A.app", "version": null, "license_accepted": true, "first_launch_done": null, "needs_root": null})
    );
}
