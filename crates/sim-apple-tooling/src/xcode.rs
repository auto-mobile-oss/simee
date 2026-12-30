//! Which Xcode simee uses: the pure choice among the developer directories a host offers.
//!
//! `/var/db/xcode_select_link` can name an Xcode that was renamed or removed (xcodes keeps
//! `Xcode-27.2.0.app`), and then `xcode-select -p` answers with the Command Line Tools, which have
//! no SimulatorKit. [`choose`] takes what was found (the caller probes the filesystem, see
//! [`crate::xcode_host`]) and picks one, with the reason, so every place that needs Xcode agrees.
//!
//! Order: an explicit `DEVELOPER_DIR` always wins (it is a pin); then the Xcode the project's file
//! names ([`crate::project_xcode`], decided before [`choose`]); then simee's own pin (a developer
//! directory saved with `tooling_xcode`, used when it still has SimulatorKit, passed over when it
//! doesn't); then the `xcode-select` link and
//! `xcode-select -p`, when they have SimulatorKit; then the newest installed Xcode that has it.
//! Equal versions break the tie the same way `scripts/xcode-env.sh` does: the app without "beta" in
//! its name (`Xcode.app`, `Xcode-27.2.0.app`) beats `Xcode-beta.app`, then the lexically smaller path.

use sim_core::support::Version;

/// Where a candidate developer directory came from, in the order [`choose`] prefers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The `DEVELOPER_DIR` environment variable.
    Env,
    /// The Xcode a project's `.xcode-version` or `.simee/tooling.toml` selects ([`crate::project_xcode`]).
    Project,
    /// The developer directory simee's own pin names (`tooling_xcode`): simee and its children use
    /// it without `xcode-select` or `DEVELOPER_DIR` changing for anyone else.
    Pinned,
    /// The directory `/var/db/xcode_select_link` names.
    Link,
    /// What `xcode-select -p` prints.
    XcodeSelect,
    /// An Xcode app found in `/Applications` or `~/Applications`.
    Installed,
}

impl Source {
    /// How a report names who chose the directory.
    pub fn label(self) -> &'static str {
        match self {
            Source::Env => "DEVELOPER_DIR",
            Source::Project => "project file",
            Source::Pinned => "simee pin",
            Source::Link => "xcode-select",
            Source::XcodeSelect => "xcode-select -p",
            Source::Installed => "installed Xcode",
        }
    }
}

/// One developer directory a host offers, with what the probe learned about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub dir: String,
    pub source: Source,
    /// The directory exists.
    pub exists: bool,
    /// SimulatorKit is inside it (see [`simulator_kit_paths`]).
    pub simulator_kit: bool,
    /// The Xcode's version, when its `version.plist` could be read.
    pub version: Option<Version>,
}

/// The directory chosen and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    pub dir: String,
    pub source: Source,
    pub version: Option<Version>,
    /// A sentence for logs and `doctor`: why this one, and what was passed over.
    pub reason: String,
}

/// SimulatorKit inside a frameworks directory.
pub const SIMULATOR_KIT: &str = "SimulatorKit.framework/SimulatorKit";

/// Where SimulatorKit may be for a developer directory, in the order to try: Xcode 27 ships it in
/// the app's `Contents/SharedFrameworks`, earlier Xcodes in `Contents/Developer/Library/
/// PrivateFrameworks`. A developer directory that isn't an app's `Contents/Developer` (the
/// Command Line Tools, which have none) gets only the second.
pub fn simulator_kit_paths(developer_dir: &str) -> Vec<String> {
    let dir = developer_dir.trim_end_matches('/');
    let shared = dir.strip_suffix("/Contents/Developer").map(|app| format!("{app}/Contents/SharedFrameworks/{SIMULATOR_KIT}"));
    shared.into_iter().chain([format!("{dir}/Library/PrivateFrameworks/{SIMULATOR_KIT}")]).collect()
}

/// Picks the developer directory to use, or `None` when no candidate qualifies.
pub fn choose(candidates: &[Candidate]) -> Option<Choice> {
    if let Some(c) = candidates.iter().find(|c| c.source == Source::Env) {
        return Some(Choice { dir: c.dir.clone(), source: Source::Env, version: c.version, reason: "DEVELOPER_DIR is set".to_owned() });
    }
    // The pin is a preference, not an order: a pinned Xcode that was removed or lost its SimulatorKit
    // is reported and passed over, as a dangling link is.
    let skipped = |upto: &Candidate| -> String {
        let passed: Vec<String> = candidates
            .iter()
            .take_while(|c| !std::ptr::eq(*c, upto))
            .filter(|c| c.source != Source::Installed)
            .map(|c| format!("{} {} ({})", c.source.label(), c.dir, why_not(c)))
            .collect();
        if passed.is_empty() { String::new() } else { format!("; passed over {}", passed.join(", ")) }
    };
    if let Some(c) = candidates.iter().find(|c| c.source != Source::Installed && c.exists && c.simulator_kit) {
        return Some(Choice {
            dir: c.dir.clone(),
            source: c.source,
            version: c.version,
            reason: format!("{} names {}{}", c.source.label(), c.dir, skipped(c)),
        });
    }
    let best = newest_installed(candidates, true)?;
    Some(Choice {
        dir: best.dir.clone(),
        source: Source::Installed,
        version: best.version,
        reason: format!("the newest installed Xcode with SimulatorKit{}", skipped(best)),
    })
}

/// The best installed Xcode in `candidates` (with SimulatorKit, when `kit`): the newest, then the
/// app without "beta" in its name, then the lexically smaller path.
pub fn newest_installed(candidates: &[Candidate], kit: bool) -> Option<&Candidate> {
    candidates
        .iter()
        .filter(|c| c.source == Source::Installed && c.exists && (c.simulator_kit || !kit))
        .max_by(|a, b| a.version.cmp(&b.version).then_with(|| is_beta(&b.dir).cmp(&is_beta(&a.dir))).then_with(|| b.dir.cmp(&a.dir)))
}

/// A beta app: "beta" in the app's name (`Xcode-beta.app`, `Xcode-28.0-Beta.app`).
pub(crate) fn is_beta(dir: &str) -> bool {
    dir.split("/Contents/").next().and_then(|app| app.rsplit('/').next()).is_some_and(|n| n.to_ascii_lowercase().contains("beta"))
}

fn why_not(c: &Candidate) -> &'static str {
    if !c.exists { "missing" } else { "no SimulatorKit" }
}

/// The error for a host where [`choose`] found nothing: what was tried, and the fix.
pub fn not_found(candidates: &[Candidate]) -> String {
    let tried: Vec<String> = candidates.iter().map(|c| format!("{} {} ({})", c.source.label(), c.dir, why_not(c))).collect();
    let tried = if tried.is_empty() { "nothing was selected and no Xcode*.app is installed".to_owned() } else { tried.join("; ") };
    // `choose` found no Xcode with SimulatorKit, so the best one to name is the best installed
    // Xcode (the order `choose` uses), which lacks it.
    let best = newest_installed(candidates, false);
    let fix = match best.and_then(|c| sim_core::support::xcode_app(&c.dir)) {
        Some(app) => format!(
            "run `sudo xcode-select -s {app}`; that Xcode has no SimulatorKit, so run `xcodebuild -runFirstLaunch` after it to finish its install"
        ),
        None => "run `sudo xcode-select -s /Applications/Xcode-<version>.app`".to_owned(),
    };
    format!(
        "no Xcode with SimulatorKit found (tried {tried}). Install Xcode ({SETUP} gets one through your browser and prepares it), or {fix}, or set DEVELOPER_DIR"
    )
}

/// The command that installs and prepares an Xcode.
const SETUP: &str = "`simee tooling setup`";

/// The Command Line Tools' developer directory.
pub const COMMAND_LINE_TOOLS: &str = "/Library/Developer/CommandLineTools";

/// The error for a developer directory whose SimulatorKit didn't load: `dir` came from `source`,
/// `tried` are the paths tried, `installed` the installed Xcodes. A `DEVELOPER_DIR` without
/// SimulatorKit (the Command Line Tools, usually) is named as the cause, with the installed Xcode
/// that would work; anything else keeps the setup hint.
pub fn no_simulator_kit(dir: &str, source: Source, tried: &[String], installed: &[Candidate]) -> String {
    let tried = tried.join(", ");
    if source != Source::Env {
        return format!(
            "cannot load SimulatorKit (tried {tried}). Check `xcode-select -p` / DEVELOPER_DIR and that Xcode is installed ({SETUP} installs and prepares one)"
        );
    }
    let dir = dir.trim_end_matches('/');
    let clt = if dir == COMMAND_LINE_TOOLS { " (the Command Line Tools have none)" } else { "" };
    let fix = match newest_installed(installed, true) {
        Some(c) => {
            let app = sim_core::support::xcode_app(&c.dir).unwrap_or(&c.dir);
            format!("unset it, or set it to {}; with it unset, `simee tooling xcode {app}` pins that Xcode for simee alone", c.dir)
        }
        None => format!("unset it, and install an Xcode: {SETUP} gets one through your browser and prepares it"),
    };
    format!("DEVELOPER_DIR={dir} has no SimulatorKit{clt} (tried {tried}): {fix}")
}

/// The command that installs the system components (CoreSimulator among them) of the Xcode at
/// `developer_dir`; `sudo xcodebuild` when none is known.
fn first_launch(developer_dir: Option<&str>) -> String {
    match developer_dir {
        Some(dir) => format!("`sudo {}/usr/bin/xcodebuild -runFirstLaunch`", dir.trim_end_matches('/')),
        None => "`sudo xcodebuild -runFirstLaunch`".to_owned(),
    }
}

/// What to do when the running CoreSimulatorService is the wrong one for the selected Xcode.
pub const RESTART_SERVICE: &str = "`killall -9 com.apple.CoreSimulator.CoreSimulatorService`";

/// The error for a framework Xcode installs (CoreSimulator) that didn't load: Xcode's system
/// components aren't installed (its first launch never ran), or the Xcode in use isn't the
/// installed one. `developer_dir` is the Xcode simee uses, when known.
pub fn framework_missing(path: &str, developer_dir: Option<&str>) -> String {
    format!(
        "cannot load {path}: Xcode's system components aren't installed. Run {} for the Xcode in use, or {SETUP} (installs and prepares one); if `xcode-select -p` / DEVELOPER_DIR names a different Xcode than you meant, fix that first",
        first_launch(developer_dir)
    )
}

/// The service's own `connect` error with what usually fixes it: CoreSimulator older than the
/// selected Xcode (an upgrade or switch without first launch) or a CoreSimulatorService left over
/// from the old one.
pub fn connect_failed(message: &str, developer_dir: Option<&str>) -> String {
    format!(
        "{message}. CoreSimulator may be older than the selected Xcode: run {} and retry; if it persists, restart the service with {RESTART_SERVICE}",
        first_launch(developer_dir)
    )
}

/// What a missing-API message says about the host: the Xcode in use and the installed ones.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ApiHost {
    /// The developer directory in use, when one was chosen.
    pub developer_dir: Option<String>,
    /// Its Xcode's version, when known.
    pub xcode: Option<Version>,
    /// CoreSimulator's `CFBundleShortVersionString` (`1174.21`), when it could be read.
    pub core_simulator: Option<String>,
    /// The installed Xcodes.
    pub installed: Vec<Candidate>,
}

/// The advice after a missing class, method or symbol: which Xcode and CoreSimulator lack it, the
/// Xcodes simee is tested with, and the tested ones installed here to pin. A missing API is a
/// version simee doesn't know, not a broken selection, so it says nothing about `xcode-select`.
pub fn api_hint(host: &ApiHost) -> String {
    use sim_core::support::{XCODE_TESTED, XCODE_TESTED_NEWEST, xcode_tested};
    let xcode = host.xcode.map_or_else(|| "version unknown".to_owned(), |v| v.to_string());
    let core = host.core_simulator.as_deref().unwrap_or("unknown");
    let range = format!("Xcode {XCODE_TESTED} to {XCODE_TESTED_NEWEST}");
    let current = host.developer_dir.as_deref().map(|d| d.trim_end_matches('/'));
    if host.xcode.is_some_and(xcode_tested) {
        return format!(
            "This Xcode ({xcode}, CoreSimulator {core}) lacks it, though simee is tested with {range}: update simee, or file an issue with this message"
        );
    }
    let tested: Vec<String> = host
        .installed
        .iter()
        .filter(|c| c.exists && c.simulator_kit && Some(c.dir.as_str()) != current)
        .filter(|c| c.version.is_some_and(xcode_tested))
        .map(|c| sim_core::support::xcode_app(&c.dir).unwrap_or(&c.dir).to_owned())
        .collect();
    let pin = if tested.is_empty() {
        format!("Pin a tested one with `simee tooling xcode <path>` (none is installed; {SETUP} installs one)")
    } else {
        format!("Pin a tested one with `simee tooling xcode <path>` (installed: {})", tested.join(", "))
    };
    format!("This Xcode ({xcode}, CoreSimulator {core}) lacks it; simee is tested with {range}. {pin}, or update simee")
}

/// `CFBundleShortVersionString` of a bundle's XML `Info.plist` (CoreSimulator's: `1174.21`).
pub fn bundle_version(plist: &str) -> Option<String> {
    let (_, rest) = plist.split_once("<key>CFBundleShortVersionString</key>")?;
    let value = rest.trim_start().strip_prefix("<string>")?.split_once("</string>")?.0.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn c(dir: &str, source: Source, exists: bool, kit: bool, version: Option<(u32, u32, u32)>) -> Candidate {
        Candidate { dir: dir.to_owned(), source, exists, simulator_kit: kit, version: version.map(|(a, b, c)| Version::new(a, b, c)) }
    }

    const CLT: &str = "/Library/Developer/CommandLineTools";
    const X27: &str = "/Applications/Xcode-27.2.0.app/Contents/Developer";
    const X26: &str = "/Applications/Xcode-26.6.app/Contents/Developer";

    #[test]
    fn env_pin_wins_even_without_simulator_kit() {
        let cs = [c(CLT, Source::Env, true, false, None), c(X27, Source::Installed, true, true, Some((27, 2, 0)))];
        let got = choose(&cs).unwrap();
        assert_eq!((got.dir.as_str(), got.source), (CLT, Source::Env));
    }

    #[test]
    fn the_pin_beats_the_link_and_a_newer_installed_xcode_but_not_the_environment() {
        let pin = c(X26, Source::Pinned, true, true, Some((26, 6, 0)));
        let cs = [pin.clone(), c(X27, Source::Link, true, true, Some((27, 2, 0))), c(X27, Source::Installed, true, true, Some((27, 2, 0)))];
        let got = choose(&cs).unwrap();
        assert_eq!((got.dir.as_str(), got.source), (X26, Source::Pinned));
        assert_eq!(got.reason, format!("simee pin names {X26}"));
        let cs = [c(CLT, Source::Env, true, false, None), pin];
        assert_eq!(choose(&cs).unwrap().source, Source::Env);
    }

    #[test]
    fn a_missing_or_kitless_pin_is_passed_over_never_an_error() {
        for (exists, kit) in [(false, false), (true, false)] {
            let cs = [c(X26, Source::Pinned, exists, kit, None), c(X27, Source::Link, true, true, Some((27, 2, 0)))];
            let got = choose(&cs).unwrap();
            assert_eq!((got.dir.as_str(), got.source), (X27, Source::Link));
            assert!(got.reason.contains(&format!("simee pin {X26} (")), "{}", got.reason);
        }
        let msg = not_found(&[c(X26, Source::Pinned, false, false, None)]);
        assert!(msg.contains(&format!("simee pin {X26} (missing)")), "{msg}");
    }

    #[test]
    fn a_working_link_beats_a_newer_installed_xcode() {
        let cs = [c(X26, Source::Link, true, true, Some((26, 6, 0))), c(X27, Source::Installed, true, true, Some((27, 2, 0)))];
        assert_eq!(choose(&cs).unwrap().dir, X26);
    }

    #[test]
    fn a_dangling_link_and_clt_fall_back_to_the_newest_installed() {
        let cs = [
            c("/Applications/Xcode.app/Contents/Developer", Source::Link, false, false, None),
            c(CLT, Source::XcodeSelect, true, false, None),
            c(X26, Source::Installed, true, true, Some((26, 6, 0))),
            c(X27, Source::Installed, true, true, Some((27, 2, 0))),
            c("/Applications/Xcode-28.0-beta.app/Contents/Developer", Source::Installed, true, false, Some((28, 0, 0))),
        ];
        let got = choose(&cs).unwrap();
        assert_eq!((got.dir.as_str(), got.source, got.version), (X27, Source::Installed, Some(Version::new(27, 2, 0))));
        assert!(got.reason.contains("missing") && got.reason.contains("no SimulatorKit"), "{}", got.reason);
    }

    #[test]
    fn version_orders_numerically_and_unknown_is_oldest() {
        let cs = [
            c("/a/Xcode-9.app/Contents/Developer", Source::Installed, true, true, Some((9, 4, 1))),
            c("/a/Xcode-16.app/Contents/Developer", Source::Installed, true, true, Some((16, 0, 0))),
            c("/a/Xcode.app/Contents/Developer", Source::Installed, true, true, None),
        ];
        assert_eq!(choose(&cs).unwrap().dir, "/a/Xcode-16.app/Contents/Developer");
    }

    #[test]
    fn equal_versions_prefer_the_non_beta_app_then_the_smaller_path() {
        let beta = "/Applications/Xcode-beta.app/Contents/Developer";
        let rel = "/Applications/Xcode.app/Contents/Developer";
        let other = "/Users/u/Applications/Xcode.app/Contents/Developer";
        let v = Some((27, 2, 0));
        let cs = [
            c(beta, Source::Installed, true, true, v),
            c(other, Source::Installed, true, true, v),
            c(rel, Source::Installed, true, true, v),
        ];
        assert_eq!(choose(&cs).unwrap().dir, rel);
        let cs = [c(beta, Source::Installed, true, true, v), c(rel, Source::Installed, true, true, v)];
        assert_eq!(choose(&cs).unwrap().dir, rel);
        let cs = [c(other, Source::Installed, true, true, v), c(rel, Source::Installed, true, true, v)];
        assert_eq!(choose(&cs).unwrap().dir, rel);
        assert!(is_beta(beta) && !is_beta(rel));
    }

    #[test]
    fn xcode_select_p_is_used_when_the_link_is_absent() {
        let cs = [c(X26, Source::XcodeSelect, true, true, Some((26, 6, 0))), c(X27, Source::Installed, true, true, Some((27, 2, 0)))];
        assert_eq!(choose(&cs).unwrap().source, Source::XcodeSelect);
    }

    #[test]
    fn nothing_usable_is_none_and_the_error_says_what_was_tried() {
        let cs = [
            c("/Applications/Xcode.app/Contents/Developer", Source::Link, false, false, None),
            c(CLT, Source::XcodeSelect, true, false, None),
            c(X27, Source::Installed, true, false, Some((27, 2, 0))),
        ];
        assert_eq!(choose(&cs), None);
        let msg = not_found(&cs);
        assert!(msg.contains("Xcode.app/Contents/Developer (missing)"), "{msg}");
        assert!(msg.contains(&format!("{CLT} (no SimulatorKit)")), "{msg}");
    }

    const RUN_FIRST_LAUNCH: &str = "xcodebuild -runFirstLaunch";

    #[test]
    fn the_hint_keeps_the_placeholder_only_when_no_xcode_is_installed() {
        let msg = not_found(&[c(CLT, Source::XcodeSelect, true, false, None)]);
        assert!(msg.contains("sudo xcode-select -s /Applications/Xcode-<version>.app"), "{msg}");
        assert!(!msg.contains(RUN_FIRST_LAUNCH), "{msg}");
        // A dangling install isn't an Xcode to name either.
        let msg = not_found(&[c(X27, Source::Installed, false, false, None)]);
        assert!(msg.contains("Xcode-<version>.app") && !msg.contains(RUN_FIRST_LAUNCH), "{msg}");
        assert!(not_found(&[]).contains("sudo xcode-select -s /Applications/Xcode-<version>.app"));
    }

    #[test]
    fn the_hint_names_the_one_installed_xcode_and_says_it_lacks_simulator_kit() {
        let cs = [c(CLT, Source::XcodeSelect, true, false, None), c(X27, Source::Installed, true, false, Some((27, 2, 0)))];
        assert_eq!(choose(&cs), None);
        let msg = not_found(&cs);
        assert!(msg.contains("sudo xcode-select -s /Applications/Xcode-27.2.0.app`"), "{msg}");
        assert!(msg.contains("no SimulatorKit") && msg.contains(RUN_FIRST_LAUNCH), "{msg}");
        assert!(!msg.contains("<version>"), "{msg}");
    }

    #[test]
    fn the_hint_names_the_best_of_several_xcodes_without_simulator_kit() {
        let beta = "/Applications/Xcode-28.0-beta.app/Contents/Developer";
        let cs = [
            c(X26, Source::Installed, true, false, Some((26, 6, 0))),
            c(beta, Source::Installed, true, false, Some((28, 0, 0))),
            c(X27, Source::Installed, true, false, Some((27, 2, 0))),
        ];
        assert_eq!(choose(&cs), None);
        // The newest wins, as `choose` would order them, beta or not.
        let msg = not_found(&cs);
        assert!(msg.contains("sudo xcode-select -s /Applications/Xcode-28.0-beta.app`") && msg.contains(RUN_FIRST_LAUNCH), "{msg}");
        let msg = not_found(&[cs[0].clone(), cs[2].clone()]);
        assert!(msg.contains("sudo xcode-select -s /Applications/Xcode-27.2.0.app`") && !msg.contains("Xcode-26.6.app`"), "{msg}");
    }

    #[test]
    fn no_xcode_names_simee_tooling_setup() {
        let msg = not_found(&[c(CLT, Source::XcodeSelect, true, false, None)]);
        assert!(msg.contains("`simee tooling setup` gets one through your browser and prepares it"), "{msg}");
        assert!(not_found(&[]).contains("`simee tooling setup`"));
    }

    fn kit_paths(dir: &str) -> Vec<String> {
        simulator_kit_paths(dir)
    }

    #[test]
    fn developer_dir_on_the_command_line_tools_names_the_cause_and_a_working_xcode() {
        let installed = [
            c(X26, Source::Installed, true, true, Some((26, 6, 0))),
            c(X27, Source::Installed, true, true, Some((27, 2, 0))),
            c("/Applications/Xcode-28.0-beta.app/Contents/Developer", Source::Installed, true, false, Some((28, 0, 0))),
        ];
        let msg = no_simulator_kit(&format!("{CLT}/"), Source::Env, &kit_paths(CLT), &installed);
        assert!(msg.starts_with(&format!("DEVELOPER_DIR={CLT} has no SimulatorKit (the Command Line Tools have none)")), "{msg}");
        assert!(msg.contains(&format!("set it to {X27}")), "the newest with SimulatorKit: {msg}");
        assert!(msg.contains("`simee tooling xcode /Applications/Xcode-27.2.0.app`"), "{msg}");
        assert!(!msg.contains("xcode-select -p"), "{msg}");
        // Another directory without SimulatorKit isn't called the Command Line Tools.
        let msg = no_simulator_kit("/opt/dev", Source::Env, &kit_paths("/opt/dev"), &installed);
        assert!(msg.starts_with("DEVELOPER_DIR=/opt/dev has no SimulatorKit (tried "), "{msg}");
    }

    #[test]
    fn developer_dir_without_any_installed_xcode_points_at_tooling_setup() {
        let kitless = [c(X27, Source::Installed, true, false, Some((27, 2, 0)))];
        for installed in [&[][..], &kitless[..]] {
            let msg = no_simulator_kit(CLT, Source::Env, &kit_paths(CLT), installed);
            assert!(msg.contains("unset it, and install an Xcode: `simee tooling setup` gets one"), "{msg}");
            assert!(!msg.contains("Xcode-27.2.0.app"), "{msg}");
        }
    }

    #[test]
    fn a_kit_that_fails_to_load_elsewhere_keeps_the_setup_hint() {
        let msg = no_simulator_kit(X27, Source::Installed, &kit_paths(X27), &[]);
        assert!(msg.starts_with("cannot load SimulatorKit (tried /Applications/Xcode-27.2.0.app/Contents/SharedFrameworks/"), "{msg}");
        assert!(msg.contains("Check `xcode-select -p` / DEVELOPER_DIR") && msg.contains("`simee tooling setup`"), "{msg}");
    }

    #[test]
    fn a_missing_framework_keeps_the_setup_hint() {
        let msg = framework_missing("/Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator", Some(X27));
        assert!(msg.starts_with("cannot load /Library/Developer/PrivateFrameworks/CoreSimulator.framework/CoreSimulator:"), "{msg}");
        assert!(msg.contains("system components aren't installed"), "{msg}");
        assert!(msg.contains(&format!("`sudo {X27}/usr/bin/xcodebuild -runFirstLaunch`")), "{msg}");
        assert!(msg.contains("xcode-select -p") && msg.contains("`simee tooling setup`"), "{msg}");
        assert!(framework_missing("/x", None).contains("`sudo xcodebuild -runFirstLaunch`"));
    }

    #[test]
    fn a_failed_connect_names_first_launch_then_the_service_restart() {
        let msg = connect_failed("failed to connect: CoreSimulator is out of date", Some(&format!("{X27}/")));
        assert!(msg.starts_with("failed to connect: CoreSimulator is out of date. "), "{msg}");
        let first = msg.find(&format!("`sudo {X27}/usr/bin/xcodebuild -runFirstLaunch`")).expect(&msg);
        let restart = msg.find("`killall -9 com.apple.CoreSimulator.CoreSimulatorService`").expect(&msg);
        assert!(first < restart && msg.contains("if it persists"), "{msg}");
    }

    #[test]
    fn a_missing_api_on_an_untested_xcode_lists_the_tested_ones_installed() {
        let x28 = "/Applications/Xcode-28.0.app/Contents/Developer";
        let host = ApiHost {
            developer_dir: Some(x28.into()),
            xcode: Some(Version::new(28, 0, 0)),
            core_simulator: Some("1200.1".into()),
            installed: vec![
                c(X26, Source::Installed, true, true, Some((26, 6, 0))),
                c(X27, Source::Installed, true, true, Some((27, 2, 0))),
                c(x28, Source::Installed, true, true, Some((28, 0, 0))),
                c("/Applications/Xcode-25.app/Contents/Developer", Source::Installed, true, true, Some((25, 0, 0))),
                c("/Applications/Xcode-26.0.app/Contents/Developer", Source::Installed, true, false, Some((26, 0, 0))),
            ],
        };
        let hint = api_hint(&host);
        assert_eq!(
            hint,
            "This Xcode (28, CoreSimulator 1200.1) lacks it; simee is tested with Xcode 26 to 27.2. Pin a tested one with \
             `simee tooling xcode <path>` (installed: /Applications/Xcode-26.6.app, /Applications/Xcode-27.2.0.app), or update simee"
        );
        assert!(!hint.contains("xcode-select"), "{hint}");
        let alone = ApiHost { installed: Vec::new(), xcode: None, core_simulator: None, ..host };
        let hint = api_hint(&alone);
        assert!(hint.starts_with("This Xcode (version unknown, CoreSimulator unknown) lacks it;"), "{hint}");
        assert!(hint.contains("(none is installed; `simee tooling setup` installs one)"), "{hint}");
    }

    #[test]
    fn a_patch_release_of_the_newest_tested_xcode_is_tested() {
        let host = ApiHost {
            developer_dir: Some(X27.into()),
            xcode: Some(Version::new(27, 2, 1)),
            core_simulator: Some("1174.21".into()),
            installed: vec![],
        };
        assert!(api_hint(&host).contains("though simee is tested with"), "{}", api_hint(&host));
    }

    #[test]
    fn a_missing_api_on_a_tested_xcode_says_update_simee() {
        let host = ApiHost {
            developer_dir: Some(X27.into()),
            xcode: Some(Version::new(27, 2, 0)),
            core_simulator: Some("1174.21".into()),
            installed: vec![],
        };
        let hint = api_hint(&host);
        assert!(
            hint.starts_with("This Xcode (27.2, CoreSimulator 1174.21) lacks it, though simee is tested with Xcode 26 to 27.2"),
            "{hint}"
        );
        assert!(hint.contains("update simee") && !hint.contains("tooling xcode"), "{hint}");
    }

    #[test]
    fn bundle_version_reads_core_simulators_info_plist() {
        let plist = "<plist version=\"1.0\"><dict><key>CFBundleName</key><string>CoreSimulator</string>\n\t<key>CFBundleShortVersionString</key>\n\t<string>1174.21</string><key>X</key><array><string>a</string></array></dict></plist>";
        assert_eq!(bundle_version(plist).as_deref(), Some("1174.21"));
        assert_eq!(bundle_version("<plist><dict></dict></plist>"), None);
    }

    #[test]
    fn simulator_kit_paths_follow_the_xcode_layout() {
        let kit = SIMULATOR_KIT;
        assert_eq!(
            simulator_kit_paths("/Applications/Xcode-27.2.0.app/Contents/Developer/"),
            [
                format!("/Applications/Xcode-27.2.0.app/Contents/SharedFrameworks/{kit}"),
                format!("/Applications/Xcode-27.2.0.app/Contents/Developer/Library/PrivateFrameworks/{kit}"),
            ]
        );
        assert_eq!(simulator_kit_paths(CLT), [format!("{CLT}/Library/PrivateFrameworks/{kit}")]);
    }
}
