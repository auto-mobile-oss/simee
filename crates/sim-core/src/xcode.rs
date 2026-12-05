//! Which Xcode simee uses: the pure choice among the developer directories a host offers.
//!
//! `/var/db/xcode_select_link` can name an Xcode that was renamed or removed (xcodes keeps
//! `Xcode-27.2.0.app`), and then `xcode-select -p` answers with the Command Line Tools, which have
//! no SimulatorKit. [`choose`] takes what was found (the caller probes the filesystem, see
//! [`crate::xcode_host`]) and picks one, with the reason, so every place that needs Xcode agrees.
//!
//! Order: an explicit `DEVELOPER_DIR` always wins (it is a pin); then simee's own pin (a developer
//! directory saved with `tooling_xcode`, used when it still has SimulatorKit, passed over when it
//! doesn't); then the `xcode-select` link and
//! `xcode-select -p`, when they have SimulatorKit; then the newest installed Xcode that has it.
//! Equal versions break the tie the same way `scripts/xcode-env.sh` does: the app without "beta" in
//! its name (`Xcode.app`, `Xcode-27.2.0.app`) beats `Xcode-beta.app`, then the lexically smaller path.

use crate::support::Version;

/// Where a candidate developer directory came from, in the order [`choose`] prefers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// The `DEVELOPER_DIR` environment variable.
    Env,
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
    let best = candidates
        .iter()
        .filter(|c| c.source == Source::Installed && c.exists && c.simulator_kit)
        .max_by(|a, b| a.version.cmp(&b.version).then_with(|| is_beta(&b.dir).cmp(&is_beta(&a.dir))).then_with(|| b.dir.cmp(&a.dir)))?;
    Some(Choice {
        dir: best.dir.clone(),
        source: Source::Installed,
        version: best.version,
        reason: format!("the newest installed Xcode with SimulatorKit{}", skipped(best)),
    })
}

/// A beta app: "beta" in the app's name (`Xcode-beta.app`, `Xcode-28.0-Beta.app`).
fn is_beta(dir: &str) -> bool {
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
    let best = candidates
        .iter()
        .filter(|c| c.source == Source::Installed && c.exists)
        .max_by(|a, b| a.version.cmp(&b.version).then_with(|| is_beta(&b.dir).cmp(&is_beta(&a.dir))).then_with(|| b.dir.cmp(&a.dir)));
    let fix = match best.and_then(|c| crate::support::xcode_app(&c.dir)) {
        Some(app) => format!(
            "run `sudo xcode-select -s {app}`; that Xcode has no SimulatorKit, so run `xcodebuild -runFirstLaunch` after it to finish its install"
        ),
        None => "run `sudo xcode-select -s /Applications/Xcode-<version>.app`".to_owned(),
    };
    format!("no Xcode with SimulatorKit found (tried {tried}). Install Xcode, or {fix}, or set DEVELOPER_DIR")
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
