use super::*;
use crate::xcode_download;
use crate::xcode_releases::{Channel, Release};

fn tool(path: &str, version: &str) -> Tool {
    Tool { path: Some(path.into()), version: Some(version.into()) }
}

fn xcode(app: &str, v: Version, ready: &[AppleOs]) -> XcodeState {
    XcodeState {
        app: app.into(),
        version: Some(v),
        build: Some("27B52".into()),
        license_accepted: Some(true),
        first_launch_done: Some(true),
        license_id: Some("EA2002".into()),
        ready: Ok(ready.to_vec()),
        simee: false,
        selected: false,
    }
}

/// A Mac with Homebrew, xcodes, aria2 and two ready Xcodes (simee uses 27.2).
fn full() -> Probe {
    let mut new = xcode("/Applications/Xcode-27.2.0.app", Version::new(27, 2, 0), &[AppleOs::Ios, AppleOs::TvOs]);
    new.simee = true;
    Probe {
        brew: tool("/opt/homebrew/bin/brew", "7.0.18"),
        xcodes: tool("/opt/homebrew/bin/xcodes", "2.2.1"),
        aria2: tool("/opt/homebrew/bin/aria2c", "1.37.0"),
        installed: vec![xcode("/Applications/Xcode-26.6.0.app", Version::new(26, 6, 0), &[AppleOs::Ios]), new],
        xcode_select: Some("/Library/Developer/CommandLineTools".into()),
        homebrew_ask: false,
        arm64: true,
        download: None,
        can_sudo: Some(true),
    }
}

/// Where Apple has `v`.
fn download(v: Version) -> Download {
    let name = format!("Xcode_{v}");
    let address = format!("https://download.developer.apple.com/Developer_Tools/{name}/{name}.xip");
    let release = Release {
        version: v,
        build: "17E192".into(),
        channel: Channel::Release,
        date: None,
        requires: Some("15.6".into()),
        download: Some(address),
    };
    xcode_download::find(&[release], v, true).expect("an address")
}

/// A Mac with nothing: no Homebrew, no Xcode. 26.4 is asked for.
fn bare() -> Probe {
    Probe { arm64: true, download: Some(Ok(download(V))), ..Probe::default() }
}

const V: Version = Version::new(26, 4, 0);
const ADDRESS: &str = "https://developer.apple.com/services-account/download?path=/Developer_Tools/Xcode_26.4/Xcode_26.4.xip";

fn new_xcode() -> Request {
    Request { xcode: Some(V), ..ios() }
}

fn ios() -> Request {
    Request { runtimes: vec![AppleOs::Ios], ..Request::default() }
}

fn ids(p: &Plan) -> Vec<&str> {
    p.steps.iter().map(|s| s.id.as_str()).collect()
}

#[test]
fn a_ready_mac_plans_nothing() {
    let p = plan(&full(), &ios());
    assert!(p.steps.is_empty(), "{p:?}");
    assert!(p.licenses.is_empty());
    let t = p.target.expect("target");
    assert_eq!((t.app.as_str(), t.installed, t.why.as_str()), ("/Applications/Xcode-27.2.0.app", true, "the Xcode simee uses"));
}

#[test]
fn a_missing_runtime_is_downloaded_with_that_xcodes_xcodebuild() {
    let req = Request { runtimes: vec![AppleOs::Ios, AppleOs::WatchOs], ..ios() };
    let p = plan(&full(), &req);
    assert_eq!(ids(&p), ["runtime_watchOS"]);
    assert_eq!(p.steps[0].command(), "/Applications/Xcode-27.2.0.app/Contents/Developer/usr/bin/xcodebuild -downloadPlatform watchOS");
    assert!(!p.steps[0].sudo);
}

#[test]
fn an_unaccepted_license_is_accepted_with_sudo_and_named() {
    let mut probe = full();
    probe.installed[1].license_accepted = Some(false);
    probe.installed[1].first_launch_done = None;
    let p = plan(&probe, &ios());
    assert_eq!(ids(&p), ["license", "first_launch"]);
    assert_eq!(p.steps[0].command(), "sudo /Applications/Xcode-27.2.0.app/Contents/Developer/usr/bin/xcodebuild -license accept");
    assert_eq!(p.steps[0].accepts.as_deref(), Some(XCODE_LICENSE));
    assert_eq!(p.steps[1].command(), "sudo /Applications/Xcode-27.2.0.app/Contents/Developer/usr/bin/xcodebuild -runFirstLaunch");
    assert_eq!(p.licenses.len(), 1);
    assert_eq!((p.licenses[0].name.as_str(), p.licenses[0].license_id.as_deref()), (XCODE_LICENSE, Some("EA2002")));
}

#[test]
fn a_named_installed_xcode_is_the_target() {
    let req = Request { xcode: Some(Version::new(26, 6, 0)), runtimes: vec![AppleOs::TvOs], select: true, ..Request::default() };
    let p = plan(&full(), &req);
    assert_eq!(p.target.as_ref().map(|t| t.app.as_str()), Some("/Applications/Xcode-26.6.0.app"));
    assert_eq!(ids(&p), ["select", "runtime_tvOS"]);
    assert_eq!(p.steps[0].command(), "sudo /usr/bin/xcode-select -s /Applications/Xcode-26.6.0.app/Contents/Developer");
}

#[test]
fn select_is_skipped_when_already_selected() {
    let mut probe = full();
    probe.xcode_select = Some("/Applications/Xcode-27.2.0.app/Contents/Developer/".into());
    let p = plan(&probe, &Request { select: true, ..ios() });
    assert!(p.steps.is_empty(), "{p:?}");
}

#[test]
fn a_new_xcode_on_a_bare_mac_comes_through_the_browser_and_installs_no_helper() {
    let p = plan(&bare(), &new_xcode());
    assert_eq!(ids(&p), ["xcode_install", "license", "first_launch", "runtime_iOS"]);
    let get = &p.steps[0];
    assert_eq!(get.command(), "simee tooling xcode install 26.4 --dir /Applications");
    assert_eq!(get.line(), format!("{} # {ADDRESS}", get.command()));
    // The address, the size and what the release needs are in what the user reads before saying yes.
    for want in [ADDRESS, "2.0 GB", "macOS 15.6", "Downloads", "you sign in there"] {
        assert!(get.what.contains(want), "{want}: {}", get.what);
    }
    assert_eq!(p.steps[1].argv[0], "/Applications/Xcode-26.4.0.app/Contents/Developer/usr/bin/xcodebuild");
    assert_eq!(p.licenses.iter().map(|l| (l.step.as_str(), l.license_id.clone())).collect::<Vec<_>>(), [("license", None)]);
    assert!(p.notes.iter().any(|n| n.contains("never sees your account") && n.contains("needs_download")));
    let shown = format!("{p:?}").to_lowercase();
    assert!(!shown.contains("brew") && !shown.contains("xcodes"), "{shown}");
    // The same with every helper installed: they are not asked for.
    let probe = Probe { download: bare().download, ..full() };
    let both = plan(&probe, &new_xcode());
    assert_eq!(both.steps, p.steps);
    // One who has xcodes hears of the other way.
    assert!(both.notes.iter().any(|n| n.contains("--backend stock")), "{:?}", both.notes);
}

#[test]
fn xcodes_installs_only_when_asked_for_and_there() {
    let stock = Request { backend: Requested::Stock, ..new_xcode() };
    let p = plan(&full(), &stock);
    assert_eq!(ids(&p), ["xcode_install", "license", "first_launch", "runtime_iOS"]);
    assert_eq!(
        p.steps[0].command(),
        "/opt/homebrew/bin/xcodes install 26.4 --directory /Applications --aria2 /opt/homebrew/bin/aria2c --experimental-unxip --no-superuser --no-color"
    );
    assert!(p.steps[0].get.is_none() && p.notes.iter().any(|n| n.contains("xcodes signin")));
    let no_aria2 = Probe { aria2: Tool::default(), ..full() };
    assert!(!plan(&no_aria2, &stock).steps[0].command().contains("aria2"));
    let p = plan(&bare(), &stock);
    assert!(p.steps.is_empty() && p.blocked.as_deref().is_some_and(|b| b.contains("isn't installed") && b.contains("browser")), "{p:?}");
    let pinned = Request { sha256: Some("a".repeat(64)), ..stock };
    assert!(plan(&full(), &pinned).blocked.is_some_and(|b| b.contains("xip_sha256")));
}

#[test]
fn without_an_address_nothing_is_planned() {
    let mut probe = bare();
    probe.download = Some(Err("the release list has no final Xcode 26.4".into()));
    let p = plan(&probe, &new_xcode());
    assert_eq!((p.steps.len(), p.blocked.as_deref()), (0, Some("the release list has no final Xcode 26.4")));
}

#[test]
fn a_user_who_cannot_finish_is_stopped_before_the_download() {
    let mut probe = bare();
    let blocked = |probe: &Probe, req: &Request| {
        let mut p = plan(probe, req);
        stop_without_admin(&mut p, probe);
        p.blocked
    };
    for can in [Some(true), None] {
        probe.can_sudo = can;
        assert_eq!(blocked(&probe, &new_xcode()), None);
    }
    probe.can_sudo = Some(false);
    let why = blocked(&probe, &new_xcode()).expect("blocked");
    for want in
        ["nothing is downloaded", "simee tooling xcode install 26.4 --dir /Applications", "prepare --xcode 26.4 --print", "try_sudo"]
    {
        assert!(why.contains(want), "{want}: {why}");
    }
    // One that is installed goes on: the run hands its script to an administrator.
    let mut here = full();
    here.can_sudo = Some(false);
    here.installed[1].license_accepted = Some(false);
    assert_eq!(blocked(&here, &ios()), None);
}

#[test]
fn no_xcode_and_none_named_is_blocked() {
    let p = plan(&bare(), &ios());
    assert!(p.steps.is_empty());
    assert!(p.blocked.as_deref().is_some_and(|b| b.contains("`xcode`")), "{p:?}");
}

#[test]
fn unreadable_pairings_download_with_a_note() {
    let mut probe = full();
    probe.installed[1].ready = Err("simctl failed".into());
    let p = plan(&probe, &ios());
    assert_eq!(ids(&p), ["runtime_iOS"]);
    assert!(p.notes[0].contains("simctl failed"));
}

#[test]
fn the_token_binds_the_request_and_every_line() {
    let req = new_xcode();
    let p = plan(&bare(), &req);
    let t = token(&req, &p.lines());
    assert!(is_token(&t), "{t}");
    assert_eq!(t, token(&req, &p.lines()));
    assert_ne!(t, token(&Request { select: true, ..req.clone() }, &p.lines()));
    assert_ne!(t, token(&req, &p.lines()[1..]));
    // Release, address, digest and backend each.
    let of = |probe: &Probe, req: &Request| token(req, &plan(probe, req).lines());
    let moved = Probe { download: Some(Ok(download(Version::new(26, 4, 1)))), ..bare() };
    let digest = Request { sha256: Some("a".repeat(64)), ..req.clone() };
    let native = Request { backend: Requested::Native, ..req.clone() };
    let project = Request { project_sha256: Some("b".repeat(64)), ..req.clone() };
    let get = plan(&bare(), &project).steps[0].get.clone().and_then(|g| g.sha256);
    assert_eq!(get, project.project_sha256, "the project's digest is the install's");
    for other in [of(&moved, &req), of(&bare(), &digest), of(&bare(), &native), of(&bare(), &project)] {
        assert_ne!(t, other, "a changed line is a changed plan");
    }
    let command = plan(&bare(), &Request { backend: Requested::Native, ..digest }).steps[0].command();
    assert!(command.ends_with(&format!("--backend native --xip-sha256 {}", "a".repeat(64))), "{command}");
}

#[test]
fn a_token_from_before_the_browser_still_names_the_same_plan() {
    let mut probe = full();
    probe.installed[1].license_accepted = Some(false);
    let xcodebuild = "/Applications/Xcode-27.2.0.app/Contents/Developer/usr/bin/xcodebuild";
    let old = [format!("sudo {xcodebuild} -license accept")];
    let req = ios();
    assert_eq!(req.canonical(), "xcode=-;runtimes=iOS;select=false");
    assert_eq!(plan(&probe, &req).lines(), old);
}

#[test]
fn reconcile_runs_what_is_left_and_refuses_what_wasnt_reviewed() {
    let req = new_xcode();
    let reviewed = plan(&bare(), &req).lines();
    // The Xcode is in now, unlicensed: only the rest runs.
    let mut later = bare();
    let mut x = xcode("/Applications/Xcode-26.4.0.app", V, &[]);
    (x.license_accepted, x.first_launch_done) = (Some(false), Some(false));
    later.installed.push(x);
    let fresh = plan(&later, &req);
    let run = reconcile(&reviewed, &fresh).expect("a part of the reviewed plan");
    assert_eq!(run.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["license", "first_launch", "runtime_iOS"]);
    assert_eq!(already_done(&reviewed, &fresh), reviewed[..1]);
    // A step the reviewed plan didn't list (another runtime) refuses the whole run.
    let more = Request { runtimes: vec![AppleOs::Ios, AppleOs::TvOs], ..req.clone() };
    let unreviewed = reconcile(&reviewed, &plan(&later, &more)).expect_err("a new step");
    assert_eq!(unreviewed, ["/Applications/Xcode-26.4.0.app/Contents/Developer/usr/bin/xcodebuild -downloadPlatform tvOS"]);
    // So does a plan from when Homebrew's xcodes installed the Xcode.
    let mut old = vec!["/opt/homebrew/bin/brew install xcodes aria2".to_owned(), "/opt/homebrew/bin/xcodes install 26.4".into()];
    old.extend_from_slice(&reviewed[1..]);
    assert_eq!(reconcile(&old, &plan(&bare(), &req)).expect_err("the browser wasn't reviewed"), reviewed[..1]);
}

#[test]
fn requests_parse() {
    assert_eq!(parse_xcode("26.4"), Ok(Version::new(26, 4, 0)));
    assert!(parse_xcode("27.0 Beta 2").is_err());
    assert!(parse_xcode("99.9").expect_err("not a release").contains("isn't a release"));
    assert!(check_xcode_major(Version::new(27, 2, 0), 2026).is_ok());
    assert!(check_xcode_major(Version::new(28, 0, 0), 2026).is_err());
    assert_eq!(parse_runtime("ios"), Ok(AppleOs::Ios));
    assert_eq!(parse_runtime("visionOS"), Ok(AppleOs::VisionOs));
    assert!(parse_runtime("android").expect_err("not a runtime").contains("iOS, watchOS, tvOS, visionOS"));
    assert_eq!(Request { xcode: Some(Version::new(26, 4, 1)), ..ios() }.canonical(), "xcode=26.4.1;runtimes=iOS;select=false");
}

#[test]
fn outputs_are_classified() {
    assert!(sudo_needs_password("sudo: a password is required\n"));
    assert!(sudo_needs_password("sudo: a terminal is required to read the password"));
    assert!(!sudo_needs_password("xcodebuild: error: something else"));
    assert!(needs_sign_in("Apple ID: \nMissing username or a password. Please try again."));
    assert!(!needs_sign_in("Downloading Xcode 26.4 (17E192): 12%"));
}

#[test]
fn versions_parse() {
    assert_eq!(parse_brew_version("Homebrew 7.0.18-29-g7196f3c\n").as_deref(), Some("7.0.18-29-g7196f3c"));
    assert_eq!(parse_aria2_version("aria2 version 1.37.0\nCopyright (C) 2006, 2019 Tatsuhiro Tsujikawa").as_deref(), Some("1.37.0"));
    assert_eq!(parse_xcodes_version("2.2.1\n").as_deref(), Some("2.2.1"));
    assert_eq!(parse_xcodes_version("Error: no"), None);
    let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>licenseID</key>
	<string>EA2002</string>
	<key>licenseType</key>
	<string>GM</string>
</dict>
</plist>"#;
    assert_eq!(license_id(plist).as_deref(), Some("EA2002"));
}

#[test]
fn a_user_without_sudo_is_told_before_the_run() {
    let mut p = full();
    p.can_sudo = Some(false);
    assert_eq!(plan(&p, &ios()).notes, Vec::<String>::new(), "nothing needs root");
    p.installed[1].first_launch_done = Some(false);
    let notes = plan(&p, &ios()).notes;
    assert!(notes.len() == 1 && notes[0].contains("needs_admin") && notes[0].contains("prepare --print"), "{notes:?}");
    p.can_sudo = Some(true);
    assert_eq!(plan(&p, &ios()).notes, Vec::<String>::new());
}
