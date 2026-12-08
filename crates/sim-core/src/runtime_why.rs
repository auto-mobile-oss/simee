//! Why an Apple runtime is installed but unavailable, and what to do about it (#2379).
//!
//! CoreSimulator says why (`-[SimRuntime isAvailableWithError:]`, the `availabilityError` of
//! `simctl list runtimes -j`); its messages (from CoreSimulator's own strings):
//!
//! - `runtime profile not found using "System" match policy`: the Xcode in use doesn't know the
//!   runtime. Another installed Xcode may: listing the runtimes with its developer directory says.
//! - `The iOS 15.0 simulator runtime is not supported on hosts after macOS 14.99`, `... prior to
//!   macOS ...`, `... is not supported on macOS 26.0`: this macOS can't run it.
//! - `The iOS 27.2 simulator runtime disk image is installed but could not be mounted.`, or a disk
//!   image `simctl runtime list` calls something other than `Ready` (`Unusable`): the image.
//!
//! Pure: sim-coresim reads the reason, sim-api runs the `simctl` listings and hands them here.

use serde_json::Value;

use crate::apple_tooling::Runtime as Image;
use crate::boot_watch::RESTART_SERVICE;
use crate::device::RuntimeInfo;

/// What went wrong, from Apple's reason and the runtime's disk image.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    /// The Xcode in use has no profile for the runtime: a newer Xcode may run it.
    NoProfile,
    /// This macOS is too new or too old for the runtime.
    HostOs,
    /// The runtime's disk image isn't mounted, or simctl says it isn't `Ready`.
    Image,
    /// A reason not recognized, or none.
    Other,
}

/// The cause Apple's `reason` names; an image in a state other than `Ready` wins (another Xcode
/// can't mount it either).
pub fn cause(reason: Option<&str>, image_state: Option<&str>) -> Cause {
    if image_state.is_some_and(|s| !s.eq_ignore_ascii_case("ready")) {
        return Cause::Image;
    }
    let r = reason.unwrap_or_default().to_ascii_lowercase();
    if r.contains("could not be mounted") || r.contains("disk image") {
        Cause::Image
    } else if r.contains("profile not found") {
        Cause::NoProfile
    } else if r.contains("not supported on") && r.contains("macos") {
        Cause::HostOs
    } else {
        Cause::Other
    }
}

/// One runtime as `simctl list runtimes -j` lists it with one Xcode's developer directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Listed {
    pub identifier: String,
    pub build: String,
    pub available: bool,
    /// `availabilityError`: Apple's reason, when it is unavailable.
    pub error: Option<String>,
}

/// `simctl list runtimes -j`: `{"runtimes": [{identifier, buildversion, isAvailable,
/// availabilityError?}, ...]}`. Older simctls print `availability: "(unavailable, <reason>)"`
/// instead of the two fields; both are read.
pub fn parse_list_runtimes(json: &str) -> Result<Vec<Listed>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("simctl list runtimes -j: {e}"))?;
    let list = v.get("runtimes").and_then(Value::as_array).ok_or("simctl list runtimes -j: no `runtimes` array")?;
    let text = |r: &Value, k: &str| r.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Ok(list
        .iter()
        .map(|r| {
            let legacy = text(r, "availability");
            let legacy_unavailable = legacy.as_deref().is_some_and(|a| a.contains("unavailable"));
            let available = r.get("isAvailable").and_then(Value::as_bool).unwrap_or(legacy.is_none() || !legacy_unavailable);
            let error = text(r, "availabilityError").or_else(|| {
                legacy.filter(|_| legacy_unavailable).map(|a| {
                    let a = a.trim_start_matches('(').trim_end_matches(')');
                    a.strip_prefix("unavailable").unwrap_or(a).trim_start_matches([',', ' ']).to_owned()
                })
            });
            Listed {
                identifier: text(r, "identifier").unwrap_or_default(),
                build: text(r, "buildversion").unwrap_or_default(),
                available,
                error: error.map(|e| unprefixed(&e).to_owned()).filter(|e| !e.is_empty()),
            }
        })
        .collect())
}

/// Apple's reason without simctl's `unavailable, ` prefix.
fn unprefixed(reason: &str) -> &str {
    let r = reason.trim();
    r.strip_prefix("unavailable,").map_or(r, str::trim_start)
}

/// What the host offers beyond the runtime itself: its disk images (`simctl runtime list -j`)
/// and, for each other installed Xcode (its app path), the runtimes it can run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hints {
    pub images: Vec<Image>,
    pub others: Vec<(String, Vec<Listed>)>,
}

/// The OS word of a runtime, as `simee tooling setup --runtime` takes it: `iOS` for `iOS 27.2`.
fn os_word(r: &RuntimeInfo) -> &str {
    r.name.split_whitespace().next().filter(|w| !w.is_empty()).unwrap_or("iOS")
}

/// The disk image a runtime comes from: the same identifier and build, else the same identifier.
fn image_of<'a>(r: &RuntimeInfo, images: &'a [Image]) -> Option<&'a Image> {
    let same = |i: &&Image| i.runtime_id.eq_ignore_ascii_case(&r.identifier);
    images.iter().filter(same).find(|i| i.build == r.build).or_else(|| images.iter().find(same))
}

/// The next step for a runtime whose disk image isn't mounted or isn't `Ready`: restart the
/// service, then download it again.
pub fn image_fix(os: &str) -> String {
    format!(
        "restart the simulator service (`{RESTART_SERVICE}`); if it stays unavailable, download it again with `simee tooling setup --runtime {os}`"
    )
}

/// The next step for `r`, an unavailable runtime: the image when that's the trouble, else an
/// installed Xcode that runs it, else what Apple's reason calls for.
pub fn fix(r: &RuntimeInfo, hints: &Hints) -> String {
    let os = os_word(r);
    let image = image_of(r, &hints.images);
    let reason = r.availability_error.as_deref();
    match cause(reason, image.map(|i| i.state.as_str())) {
        Cause::Image => {
            let what = match image.map(|i| i.state.as_str()).filter(|s| !s.eq_ignore_ascii_case("ready")) {
                Some(s) => format!("its disk image is {s}"),
                None => "its disk image isn't mounted".to_owned(),
            };
            return format!("{what}: {}", image_fix(os));
        }
        Cause::HostOs => {
            return format!(
                "this macOS can't run it: use a runtime made for it (`simee tooling setup --runtime {os}` downloads the one this Xcode pairs with)"
            );
        }
        Cause::NoProfile | Cause::Other => {}
    }
    let runs = |l: &Listed| l.available && l.identifier.eq_ignore_ascii_case(&r.identifier) && (l.build.is_empty() || l.build == r.build);
    if let Some((app, _)) = hints.others.iter().find(|(_, listed)| listed.iter().any(runs)) {
        return format!("{app} runs it: `simee tooling xcode {app}` makes simee use that Xcode");
    }
    format!(
        "no installed Xcode runs it: a newer Xcode may (`simee tooling setup --xcode <release>` installs one), or `simee tooling setup --runtime {os}` downloads the runtime this Xcode pairs with"
    )
}

/// Sets `availability_fix` on every unavailable runtime.
pub fn annotate(runtimes: &mut [RuntimeInfo], hints: &Hints) {
    for r in runtimes.iter_mut().filter(|r| !r.available) {
        r.availability_fix = Some(fix(r, hints));
    }
}

/// Apple's reason for `r`, or that it gave none.
pub fn reason(r: &RuntimeInfo) -> &str {
    r.availability_error.as_deref().map_or("CoreSimulator gives no reason", unprefixed)
}

/// `iOS 27.2 (com.apple...iOS-27-2) [unavailable: <Apple's reason>; <the fix>]`: an unavailable
/// runtime in a list of runtimes.
pub fn describe(r: &RuntimeInfo) -> String {
    let fix = r.availability_fix.clone().unwrap_or_else(|| fix(r, &Hints::default()));
    format!("{} ({}) [unavailable: {}; {fix}]", r.name, r.identifier, reason(r))
}

/// Why a platform has no runtime to offer (the desktop's New device sheet): the installed but
/// unavailable ones of `runtimes`, each with its reason and fix, or that none is installed and
/// the command that downloads one. `label` names the platform (`iOS`).
pub fn none_usable(runtimes: &[RuntimeInfo], label: &str) -> String {
    let off: Vec<&RuntimeInfo> = runtimes.iter().filter(|r| !r.available).collect();
    if off.is_empty() {
        return format!("No {label} runtimes are installed: `simee tooling setup --runtime {label}` downloads one");
    }
    let items: Vec<String> = off
        .iter()
        .map(|r| {
            let fix = r.availability_fix.clone().unwrap_or_else(|| fix(r, &Hints::default()));
            format!("{}: {} ({fix})", r.name, reason(r).trim_end_matches('.'))
        })
        .collect();
    let n = if off.len() == 1 { "1 runtime is".to_owned() } else { format!("{} runtimes are", off.len()) };
    format!("{n} installed but unavailable: {}", items.join("; "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::Platform;

    fn rt(name: &str, id: &str, build: &str, error: Option<&str>) -> RuntimeInfo {
        RuntimeInfo {
            identifier: id.into(),
            name: name.into(),
            version: name.rsplit(' ').next().unwrap_or_default().into(),
            build: build.into(),
            available: error.is_none(),
            platform: Platform::Ios,
            availability_error: error.map(str::to_owned),
            availability_fix: None,
        }
    }

    fn image(id: &str, build: &str, state: &str) -> Image {
        Image {
            image_id: "6F1C0B8E-0000-0000-0000-000000000000".into(),
            runtime_id: id.into(),
            os: None,
            version: String::new(),
            build: build.into(),
            state: state.into(),
            deletable: true,
            bytes: None,
            last_used_unix: None,
        }
    }

    const IOS27: &str = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
    const NO_PROFILE: &str = "runtime profile not found using \"System\" match policy";

    #[test]
    fn causes_from_apple_reasons() {
        assert_eq!(cause(Some(NO_PROFILE), None), Cause::NoProfile);
        assert_eq!(cause(Some("unavailable, runtime profile not found"), Some("Ready")), Cause::NoProfile);
        assert_eq!(cause(Some("The iOS 15.0 simulator runtime is not supported on hosts after macOS 14.99."), None), Cause::HostOs);
        assert_eq!(cause(Some("The iOS 17.0 simulator runtime is not supported on hosts prior to macOS 13.5."), None), Cause::HostOs);
        assert_eq!(cause(Some("The iOS 27.2 simulator runtime disk image is installed but could not be mounted."), None), Cause::Image);
        assert_eq!(cause(Some(NO_PROFILE), Some("Unusable")), Cause::Image, "an unusable image wins");
        assert_eq!(cause(Some("something new"), None), Cause::Other);
        assert_eq!(cause(None, None), Cause::Other);
    }

    #[test]
    fn parses_simctl_list_runtimes() {
        let json = r#"{"runtimes": [
            {"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-27-2", "buildversion": "24C5089c", "isAvailable": false,
             "availabilityError": "unavailable, runtime profile not found using \"System\" match policy", "name": "iOS 27.2"},
            {"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-26-5", "buildversion": "23F77", "isAvailable": true, "name": "iOS 26.5"},
            {"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-15-0", "buildversion": "19A339",
             "availability": "(unavailable, The iOS 15.0 simulator runtime is not supported on hosts after macOS 14.99.)"},
            {"identifier": "com.apple.CoreSimulator.SimRuntime.iOS-16-0", "buildversion": "20A360", "availability": "(available)"}
        ]}"#;
        let l = parse_list_runtimes(json).expect("parses");
        assert_eq!(l.len(), 4);
        assert!(!l[0].available);
        assert_eq!(l[0].build, "24C5089c");
        assert_eq!(l[0].error.as_deref(), Some(NO_PROFILE), "simctl's prefix goes");
        assert!(l[1].available && l[1].error.is_none());
        assert!(!l[2].available);
        assert_eq!(l[2].error.as_deref(), Some("The iOS 15.0 simulator runtime is not supported on hosts after macOS 14.99."));
        assert!(l[3].available && l[3].error.is_none());
        assert!(parse_list_runtimes("{}").is_err());
        assert!(parse_list_runtimes("not json").is_err());
    }

    #[test]
    fn another_xcode_that_runs_it_is_named() {
        let r = rt("iOS 27.2", IOS27, "24C5089c", Some(NO_PROFILE));
        let other = |available: bool, build: &str| Listed { identifier: IOS27.into(), build: build.into(), available, error: None };
        let hints = Hints {
            images: vec![image(IOS27, "24C5089c", "Ready")],
            others: vec![
                ("/Applications/Xcode-26.6.0.app".into(), vec![other(false, "24C5089c")]),
                ("/Applications/Xcode-27.2.0.app".into(), vec![other(true, "24C5089c")]),
            ],
        };
        let f = fix(&r, &hints);
        assert_eq!(
            f,
            "/Applications/Xcode-27.2.0.app runs it: `simee tooling xcode /Applications/Xcode-27.2.0.app` makes simee use that Xcode"
        );
        // Another build of the same runtime doesn't count.
        let hints = Hints { others: vec![("/Applications/Xcode-27.2.0.app".into(), vec![other(true, "24A1")])], ..hints };
        let f = fix(&r, &hints);
        assert!(f.starts_with("no installed Xcode runs it") && f.contains("--runtime iOS"), "{f}");
    }

    #[test]
    fn an_image_that_isnt_ready_says_restart_or_download() {
        let r = rt("watchOS 27.2", "com.apple.CoreSimulator.SimRuntime.watchOS-27-2", "24R1", Some(NO_PROFILE));
        let hints = Hints {
            images: vec![image("com.apple.CoreSimulator.SimRuntime.watchOS-27-2", "24R1", "Unusable")],
            others: vec![("/Applications/Xcode-27.2.0.app".into(), vec![])],
        };
        let f = fix(&r, &hints);
        assert!(f.starts_with("its disk image is Unusable: restart"), "{f}");
        assert!(f.contains(RESTART_SERVICE) && f.contains("simee tooling setup --runtime watchOS"), "{f}");
        let mounted = rt("iOS 27.2", IOS27, "b", Some("The iOS 27.2 simulator runtime disk image is installed but could not be mounted."));
        assert!(fix(&mounted, &Hints::default()).starts_with("its disk image isn't mounted"));
    }

    #[test]
    fn a_runtime_too_old_for_this_macos_says_so() {
        let r = rt(
            "iOS 15.0",
            "com.apple.CoreSimulator.SimRuntime.iOS-15-0",
            "19A339",
            Some("The iOS 15.0 simulator runtime is not supported on hosts after macOS 14.99."),
        );
        let f = fix(&r, &Hints::default());
        assert!(f.starts_with("this macOS can't run it") && f.contains("--runtime iOS"), "{f}");
    }

    #[test]
    fn describe_and_annotate() {
        let mut list = vec![rt("iOS 26.5", "id.26", "a", None), rt("iOS 27.2", IOS27, "b", Some(&format!("unavailable, {NO_PROFILE}")))];
        annotate(&mut list, &Hints::default());
        assert!(list[0].availability_fix.is_none(), "an available runtime gets none");
        let d = describe(&list[1]);
        assert!(d.starts_with(&format!("iOS 27.2 ({IOS27}) [unavailable: {NO_PROFILE}; no installed Xcode runs it")), "{d}");
        let quiet = rt("iOS 27.2", IOS27, "b", Some(""));
        let quiet = RuntimeInfo { availability_error: None, ..quiet };
        assert!(describe(&quiet).contains("[unavailable: CoreSimulator gives no reason; "), "{}", describe(&quiet));
    }

    #[test]
    fn none_usable_names_the_unavailable_or_the_download() {
        assert_eq!(none_usable(&[], "iOS"), "No iOS runtimes are installed: `simee tooling setup --runtime iOS` downloads one");
        let mut one = vec![rt("iOS 27.2", IOS27, "b", Some(NO_PROFILE))];
        annotate(
            &mut one,
            &Hints {
                images: vec![],
                others: vec![(
                    "/Applications/Xcode-27.2.0.app".into(),
                    vec![Listed { identifier: IOS27.into(), build: "b".into(), available: true, error: None }],
                )],
            },
        );
        let m = none_usable(&one, "iOS");
        assert!(m.starts_with("1 runtime is installed but unavailable: iOS 27.2: runtime profile not found"), "{m}");
        assert!(m.contains("`simee tooling xcode /Applications/Xcode-27.2.0.app`"), "{m}");
        let two = vec![
            one[0].clone(),
            rt("tvOS 27.0", "id.tv", "c", Some("The tvOS 27.0 simulator runtime disk image is installed but could not be mounted.")),
        ];
        let m = none_usable(&two, "iOS");
        assert!(m.starts_with("2 runtimes are installed but unavailable: iOS 27.2: "), "{m}");
        assert!(m.contains("; tvOS 27.0: The tvOS 27.0 simulator runtime disk image is installed but could not be mounted (its disk image isn't mounted"), "{m}");
    }
}
