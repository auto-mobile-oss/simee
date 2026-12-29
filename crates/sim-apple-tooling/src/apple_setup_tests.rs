use super::*;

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
        installer: INSTALLER.into(),
        can_sudo: Some(true),
    }
}

/// A Mac with nothing: no Homebrew, no Xcode.
fn bare() -> Probe {
    Probe { arm64: true, installer: INSTALLER.into(), ..Probe::default() }
}

const INSTALLER: &str = "/state/tooling/setup/homebrew-install.sh";

fn ios() -> Request {
    Request { xcode: None, runtimes: vec![AppleOs::Ios], select: false }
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
    let req = Request { xcode: Some(Version::new(26, 6, 0)), runtimes: vec![AppleOs::TvOs], select: true };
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
fn a_new_xcode_on_a_bare_mac_installs_everything_in_order() {
    let req = Request { xcode: Some(Version::new(26, 4, 0)), ..ios() };
    let p = plan(&bare(), &req);
    assert_eq!(ids(&p), ["homebrew_download", "homebrew", "brew_install", "xcode_install", "license", "first_launch", "runtime_iOS"]);
    // Downloaded to a file first (curl's exit is checked), then run.
    assert_eq!(
        p.steps[0].command(),
        "/usr/bin/curl -fsSL -o /state/tooling/setup/homebrew-install.sh https://raw.githubusercontent.com/Homebrew/install/HEAD/install.sh"
    );
    assert_eq!(p.steps[1].command(), "NONINTERACTIVE=1 /bin/bash /state/tooling/setup/homebrew-install.sh");
    assert_eq!(p.steps[2].command(), "/opt/homebrew/bin/brew install xcodes aria2");
    assert_eq!(
        p.steps[3].command(),
        "/opt/homebrew/bin/xcodes install 26.4 --directory /Applications --aria2 /opt/homebrew/bin/aria2c --experimental-unxip --no-superuser --no-color"
    );
    assert_eq!(p.steps[4].argv[0], "/Applications/Xcode-26.4.0.app/Contents/Developer/usr/bin/xcodebuild");
    // The CLT under Homebrew's installer, and the new Xcode's agreement (its version unknown until installed).
    assert_eq!(
        p.licenses.iter().map(|l| (l.step.as_str(), l.license_id.clone())).collect::<Vec<_>>(),
        [("homebrew", None), ("license", None)]
    );
    assert!(p.notes.iter().any(|n| n.contains("xcodes signin")));
}

#[test]
fn only_missing_formulae_are_installed_and_homebrew_ask_is_answered() {
    let mut probe = full();
    probe.aria2 = Tool::default();
    probe.homebrew_ask = true;
    probe.arm64 = false;
    let p = plan(&probe, &Request { xcode: Some(Version::new(26, 4, 1)), ..ios() });
    assert_eq!(ids(&p)[..2], ["brew_install", "xcode_install"]);
    assert_eq!(p.steps[0].command(), "HOMEBREW_NO_ASK=1 /opt/homebrew/bin/brew install aria2");
    // aria2 isn't there yet: xcodes is pointed at where this brew puts it, whatever the CPU.
    assert!(
        p.steps[1].command().contains("install 26.4.1 --directory /Applications --aria2 /opt/homebrew/bin/aria2c"),
        "{}",
        p.steps[1].command()
    );
}

#[test]
fn helpers_go_where_the_installed_brew_is_not_where_the_cpu_suggests() {
    // An Intel Homebrew (Rosetta) on Apple silicon: its prefix is /usr/local.
    let mut probe = bare();
    probe.brew = tool("/usr/local/bin/brew", "4.5.2");
    let p = plan(&probe, &Request { xcode: Some(Version::new(26, 4, 0)), ..ios() });
    assert_eq!(ids(&p)[..2], ["brew_install", "xcode_install"]);
    assert_eq!(p.steps[0].command(), "/usr/local/bin/brew install xcodes aria2");
    assert!(p.steps[1].command().starts_with("/usr/local/bin/xcodes install 26.4 "), "{}", p.steps[1].command());
    assert!(p.steps[1].command().contains("--aria2 /usr/local/bin/aria2c"), "{}", p.steps[1].command());
    // And an arm64 Homebrew on an Intel-built simee: /opt/homebrew.
    let mut probe = bare();
    probe.arm64 = false;
    probe.brew = tool("/opt/homebrew/bin/brew", "4.5.2");
    let p = plan(&probe, &Request { xcode: Some(Version::new(26, 4, 0)), ..ios() });
    assert!(p.steps[1].command().starts_with("/opt/homebrew/bin/xcodes install"), "{}", p.steps[1].command());
    // No brew: where its installer puts it on this CPU.
    let mut probe = bare();
    probe.arm64 = false;
    let p = plan(&probe, &Request { xcode: Some(Version::new(26, 4, 0)), ..ios() });
    assert_eq!(p.steps[2].command(), "/usr/local/bin/brew install xcodes aria2");
    assert_eq!(p.steps[1].installs, ["Homebrew (in /usr/local)"]);
}

#[test]
fn homebrew_without_a_place_for_its_installer_is_blocked() {
    let probe = Probe { arm64: true, ..Probe::default() };
    let p = plan(&probe, &Request { xcode: Some(Version::new(26, 4, 0)), ..ios() });
    assert!(p.blocked.is_some() && p.steps.is_empty(), "{p:?}");
}

#[test]
fn helpers_are_not_installed_when_no_xcode_is() {
    let mut probe = full();
    probe.xcodes = Tool::default();
    probe.aria2 = Tool::default();
    probe.brew = Tool::default();
    assert!(plan(&probe, &ios()).steps.is_empty());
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
fn the_token_binds_the_request_and_every_command() {
    let req = Request { xcode: Some(Version::new(26, 4, 0)), ..ios() };
    let p = plan(&bare(), &req);
    let t = token(&req, &p.lines());
    assert!(is_token(&t), "{t}");
    assert_eq!(t, token(&req, &p.lines()));
    assert_ne!(t, token(&Request { select: true, ..req.clone() }, &p.lines()));
    assert_ne!(t, token(&req, &p.lines()[1..]));
    let mut other = bare();
    other.homebrew_ask = true;
    assert_ne!(t, token(&req, &plan(&other, &req).lines()), "a changed command is a changed plan");
}

#[test]
fn reconcile_runs_what_is_left_and_refuses_what_wasnt_reviewed() {
    let req = Request { xcode: Some(Version::new(26, 4, 0)), ..ios() };
    let reviewed = plan(&bare(), &req).lines();
    // Homebrew and the formulae are in now: only the rest runs; those were done since.
    let mut later = bare();
    later.brew = tool("/opt/homebrew/bin/brew", "7.0.18");
    later.xcodes = tool("/opt/homebrew/bin/xcodes", "2.2.1");
    later.aria2 = tool("/opt/homebrew/bin/aria2c", "1.37.0");
    let fresh = plan(&later, &req);
    let run = reconcile(&reviewed, &fresh).expect("a part of the reviewed plan");
    assert_eq!(run.iter().map(|s| s.id.as_str()).collect::<Vec<_>>(), ["xcode_install", "license", "first_launch", "runtime_iOS"]);
    assert_eq!(already_done(&reviewed, &fresh).len(), 3, "the download, the installer and the formulae");
    // A step the reviewed plan didn't list (another runtime) refuses the whole run.
    let more = Request { runtimes: vec![AppleOs::Ios, AppleOs::TvOs], ..req };
    let unreviewed = reconcile(&reviewed, &plan(&later, &more)).expect_err("a new step");
    assert_eq!(unreviewed, ["/Applications/Xcode-26.4.0.app/Contents/Developer/usr/bin/xcodebuild -downloadPlatform tvOS"]);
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
