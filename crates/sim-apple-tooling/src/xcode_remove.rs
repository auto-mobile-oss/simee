//! Removing an installed Xcode (#3662): the decision, and the move to the Trash.
//!
//! [`decide`] is pure. It takes what the host says (the Xcode in use, simee's pin, the project's
//! pins, the booted devices and the Xcode running the simulator service) and answers with every
//! reason to refuse, each naming where it came from, so a caller never hears about them one at a
//! time. Nothing is deleted outright: [`trash`] moves the app to `~/.Trash`, on macOS.

use std::path::{Path, PathBuf};

use sim_core::support::{Version, xcode_app};

use crate::project_pins::FoundPins;
use crate::xcode_version::{FoundPin, XcodePin};

/// One installed Xcode, as the remove decision sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Installed {
    /// Its developer directory (`/Applications/Xcode.app/Contents/Developer`).
    pub dir: String,
    pub version: Option<Version>,
}

/// What the host says, gathered by the caller.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    /// The developer directory simee and its children use now, and why.
    pub in_use: Option<(String, String)>,
    /// The project's file, when it is what decides `in_use`.
    pub in_use_file: Option<PathBuf>,
    /// The one used outside this project, when the project's file decides `in_use`, and why.
    pub in_use_elsewhere: Option<(String, String)>,
    /// The developer directory simee's own pin names (`tooling_xcode`).
    pub simee_pin: Option<String>,
    /// The nearest `.xcode-version`.
    pub xcode_version_file: Option<FoundPin>,
    /// The nearest `.simee/tooling.toml`.
    pub tooling_file: Option<FoundPins>,
    /// The booted devices, as `name (udid)`.
    pub booted: Vec<String>,
    /// The Xcode apps the running simulator service executes from (see [`service_apps`]); `None`
    /// when it couldn't be told.
    pub service_apps: Option<Vec<String>>,
}

/// What kind of reason it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    InUse,
    SimeePin,
    ProjectPin,
    BootedDevice,
}

impl Why {
    pub fn as_str(self) -> &'static str {
        match self {
            Why::InUse => "in_use",
            Why::SimeePin => "simee_pin",
            Why::ProjectPin => "project_pin",
            Why::BootedDevice => "booted_device",
        }
    }
}

/// One reason not to remove.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub why: Why,
    /// A sentence naming the source and the way out.
    pub reason: String,
}

fn app_of(dir: &str) -> &str {
    xcode_app(dir).unwrap_or(dir.trim_end_matches('/'))
}

/// The app `dir` is in, links resolved: `Xcode.app` may be a link to `Xcode-26.6.app`. A path that isn't
/// there stands for itself.
fn real_app(dir: &str) -> String {
    let real = std::fs::canonicalize(dir).ok().and_then(|p| p.into_os_string().into_string().ok());
    app_of(real.as_deref().unwrap_or(dir)).to_owned()
}

/// Whether a project pin names this Xcode: the same release. The installed app doesn't say if it
/// is a beta, so `16.0 Beta 3` and `16.0` name the same app.
fn pin_names(pin: &XcodePin, installed: &Installed) -> bool {
    installed.version.as_ref() == Some(&pin.version)
}

/// Every reason `target` must not be removed; empty means it may go.
pub fn decide(target: &Installed, facts: &Facts) -> Vec<Refusal> {
    let app = app_of(&target.dir);
    let real = real_app(&target.dir);
    let is_target = |dir: &str| app_of(dir) == app || real_app(dir) == real;
    let mut out = Vec::new();
    if let Some((dir, why)) = &facts.in_use
        && is_target(dir)
    {
        let way_out = match &facts.in_use_file {
            // simee's pin comes after the file, so pinning another changes nothing here.
            Some(file) => format!("install the release {} names, or change the file, first", file.display()),
            None => "select another with `simee tooling xcode <path>` first".to_owned(),
        };
        out.push(Refusal { why: Why::InUse, reason: format!("{app} is the Xcode simee uses now ({why}): {way_out}") });
    }
    if let Some((dir, why)) = &facts.in_use_elsewhere
        && is_target(dir)
        && (out.is_empty() || facts.in_use_file.is_some())
    {
        out.push(Refusal {
            why: Why::InUse,
            reason: format!("{app} is the Xcode simee uses outside this project ({why}): select another there first"),
        });
    }
    if let Some(dir) = &facts.simee_pin
        && is_target(dir)
    {
        out.push(Refusal {
            why: Why::SimeePin,
            reason: format!("{app} is simee's own pin: release it with `simee tooling xcode --unpin` or pin another Xcode first"),
        });
    }
    if let Some(found) = &facts.xcode_version_file
        && let Ok(pin) = &found.pin
        && pin_names(pin, target)
    {
        out.push(Refusal {
            why: Why::ProjectPin,
            reason: format!("{} is pinned as {:?} by {}: change the file first", app, pin.raw, found.file.display()),
        });
    }
    if let Some(found) = &facts.tooling_file
        && let Some(pin) = found.pins.as_ref().ok().and_then(|p| p.xcode.as_ref())
        && pin_names(pin, target)
    {
        out.push(Refusal {
            why: Why::ProjectPin,
            reason: format!("{} is pinned as {:?} by {}: change the file first", app, pin.raw, found.file.display()),
        });
    }
    for file in unreadable_pins(facts) {
        out.push(Refusal { why: Why::ProjectPin, reason: format!("{file} may pin {app}: fix or remove the file first") });
    }
    if !facts.booted.is_empty() {
        let uses = match &facts.service_apps {
            Some(apps) => apps.iter().any(|a| is_target(a)),
            // The service's Xcode is unknown, so any Xcode might be the one the devices run on.
            None => true,
        };
        if uses {
            let known = if facts.service_apps.is_some() { "run from" } else { "may run from" };
            out.push(Refusal {
                why: Why::BootedDevice,
                reason: format!(
                    "{} booted device{} {known} {app}: {}; shut {} down first (`simee shutdown`)",
                    facts.booted.len(),
                    if facts.booted.len() == 1 { "" } else { "s" },
                    facts.booted.join(", "),
                    if facts.booted.len() == 1 { "it" } else { "them" },
                ),
            });
        }
    }
    out
}

/// A pin or a pending warning that matters for an Xcode that can't be told from its version: an
/// unreadable project pin file is reported, never ignored, because it may name this Xcode
/// ([`decide`] refuses every Xcode over it).
pub fn unreadable_pins(facts: &Facts) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(f) = &facts.xcode_version_file
        && f.pin.is_err()
    {
        out.push(f.explain());
    }
    if let Some(f) = &facts.tooling_file
        && f.pins.is_err()
    {
        out.push(f.explain());
    }
    out
}

/// The Xcode apps the simulator service runs from, out of `ps -axo command=`. `None` when the
/// service runs but not from inside an Xcode app (the system's
/// `/Library/Developer/PrivateFrameworks/CoreSimulator.framework`, which is where it runs on a
/// real Mac), or when no service line is found: which Xcode the booted devices belong to is then
/// unknown, and [`decide`] refuses every Xcode while a device is booted.
pub fn service_apps(ps_output: &str) -> Option<Vec<String>> {
    let mut apps = Vec::new();
    let mut seen = false;
    for line in ps_output.lines().filter(|l| l.contains("CoreSimulatorService")) {
        let Some(path) = line.find('/').map(|i| &line[i..]) else { continue };
        let Some(end) = path.find(".app/") else { continue };
        // Only a path inside an Xcode app counts; a helper's own `.app` elsewhere does not.
        if path[..end].rsplit('/').next().is_some_and(|n| n.starts_with("Xcode")) {
            seen = true;
            apps.push(path[..end + ".app".len()].to_owned());
        }
    }
    if !seen {
        return None;
    }
    apps.sort();
    apps.dedup();
    Some(apps)
}

/// Where a trashed `app` goes: `<trash>/<name>.app`, or `<name> <stamp>.app` when that is taken
/// (what the Finder does), `stamp` being the seconds since the epoch.
pub fn trash_destination(trash: &Path, app: &Path, stamp: u64, taken: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let name = app.file_name()?.to_str()?;
    let first = trash.join(name);
    if !taken(&first) {
        return Some(first);
    }
    let stem = name.strip_suffix(".app")?;
    Some(trash.join(format!("{stem} {stamp}.app")))
}

/// Moves the Xcode app to `~/.Trash`, returning where it went. It is a rename, so it needs the
/// Trash on the app's volume (true for `/Applications` and `~/Applications`); otherwise the error
/// says to drag it there in the Finder. macOS only.
#[cfg(target_os = "macos")]
pub fn trash(app: &Path) -> Result<PathBuf, String> {
    let home = std::env::var_os("HOME").ok_or("HOME isn't set")?;
    let trash = Path::new(&home).join(".Trash");
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let dest =
        trash_destination(&trash, app, stamp, |p| p.symlink_metadata().is_ok()).ok_or_else(|| format!("{} isn't an app", app.display()))?;
    std::fs::rename(app, &dest)
        .map_err(|e| format!("cannot move {} to {}: {e}; move it to the Trash in the Finder", app.display(), dest.display()))?;
    Ok(dest)
}

/// Not macOS: there are no Xcodes to remove.
#[cfg(not(target_os = "macos"))]
pub fn trash(_app: &Path) -> Result<PathBuf, String> {
    Err("Xcode is macOS only".to_owned())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::project_pins;
    use crate::xcode_version;

    const APP: &str = "/Applications/Xcode-16.2.app";

    fn target() -> Installed {
        Installed { dir: format!("{APP}/Contents/Developer"), version: Some(Version::new(16, 2, 0)) }
    }

    fn other() -> String {
        "/Applications/Xcode-27.2.app/Contents/Developer".to_owned()
    }

    fn absent() -> std::io::Error {
        std::io::ErrorKind::NotFound.into()
    }

    fn whys(facts: &Facts) -> Vec<Why> {
        decide(&target(), facts).iter().map(|r| r.why).collect()
    }

    #[test]
    fn nothing_in_the_way_means_it_may_go() {
        let facts = Facts { in_use: Some((other(), "pin".into())), simee_pin: Some(other()), ..Facts::default() };
        assert!(decide(&target(), &facts).is_empty());
    }

    #[test]
    fn the_xcode_in_use_is_refused_and_says_why() {
        let facts = Facts { in_use: Some((target().dir, "DEVELOPER_DIR is set".into())), ..Facts::default() };
        let r = decide(&target(), &facts);
        assert_eq!(r.len(), 1);
        assert!(r[0].reason.contains("DEVELOPER_DIR is set") && r[0].reason.contains(APP), "{}", r[0].reason);
    }

    #[test]
    fn the_xcode_used_outside_the_project_is_refused_too() {
        let elsewhere = Some((target().dir, "xcode-select names it".into()));
        let facts = Facts { in_use: Some((other(), "/p/.xcode-version".into())), in_use_elsewhere: elsewhere.clone(), ..Facts::default() };
        let r = decide(&target(), &facts);
        assert_eq!(r.len(), 1);
        assert!(r[0].why == Why::InUse && r[0].reason.contains("outside this project"), "{}", r[0].reason);
        let same = Facts { in_use: elsewhere.clone(), in_use_elsewhere: elsewhere, ..Facts::default() };
        assert_eq!(whys(&same), [Why::InUse], "said once");
    }

    #[test]
    fn simees_own_pin_is_refused() {
        let facts = Facts { simee_pin: Some(format!("{APP}/Contents/Developer/")), ..Facts::default() };
        assert_eq!(whys(&facts), [Why::SimeePin]);
    }

    #[test]
    fn an_xcode_version_file_names_where_the_pin_came_from() {
        let file = xcode_version::find(Path::new("/work/app"), |p| {
            (p == Path::new("/work/.xcode-version")).then(|| "16.2\n".to_owned()).ok_or_else(absent)
        });
        let facts = Facts { xcode_version_file: file, ..Facts::default() };
        let r = decide(&target(), &facts);
        assert_eq!(r.iter().map(|r| r.why).collect::<Vec<_>>(), [Why::ProjectPin]);
        assert!(
            r[0].reason.contains(&Path::new("/work").join(".xcode-version").display().to_string()) && r[0].reason.contains("\"16.2\""),
            "{}",
            r[0].reason
        );
        // Another release doesn't name this Xcode; a file that doesn't parse, or can't be read, might.
        let facts = Facts { xcode_version_file: xcode_version::find(Path::new("/w"), |_| Ok("27.2".to_owned())), ..Facts::default() };
        assert!(decide(&target(), &facts).is_empty());
        for read in [|| Ok("soon".to_owned()), || Err(std::io::ErrorKind::PermissionDenied.into())] {
            let facts = Facts { xcode_version_file: xcode_version::find(Path::new("/w"), |_| read()), ..Facts::default() };
            let r = decide(&target(), &facts);
            assert_eq!((r.len(), r[0].why), (1, Why::ProjectPin));
            assert!(r[0].reason.contains(&Path::new("/w").join(".xcode-version").display().to_string()), "{}", r[0].reason);
            assert_eq!(unreadable_pins(&facts).len(), 1);
        }
    }

    #[test]
    fn a_stand_in_the_projects_file_chose_names_the_file_not_simees_pin() {
        let in_use = Some((target().dir, "/p/.xcode-version pins Xcode 16.1".to_owned()));
        let facts = Facts { in_use: in_use.clone(), in_use_file: Some("/p/.xcode-version".into()), ..Facts::default() };
        let r = decide(&target(), &facts);
        assert_eq!(r.len(), 1);
        assert!(r[0].reason.contains("the release /p/.xcode-version names") && !r[0].reason.contains("simee tooling xcode"));
        // Used outside the project as well: changing the file alone wouldn't do, so both are said.
        let both = Facts { in_use_elsewhere: in_use, ..facts };
        assert_eq!(whys(&both), [Why::InUse, Why::InUse]);
    }

    #[cfg(unix)]
    #[test]
    fn an_xcode_named_through_a_link_is_the_same_xcode() {
        let d = sim_core::scratch::Scratch::new("simee-remove-link");
        let dir = |app: &str| d.join(app).join("Contents/Developer").to_str().unwrap().to_owned();
        for app in ["Xcode-26.6.app", "Xcode-27.2.app"] {
            std::fs::create_dir_all(dir(app)).unwrap();
        }
        std::os::unix::fs::symlink("Xcode-26.6.app", d.join("Xcode.app")).unwrap();
        let at = |app: &str| Installed { dir: dir(app), version: None };
        let linked = || Some((dir("Xcode.app"), "xcode-select".to_owned()));
        for facts in [
            Facts { in_use: linked(), ..Facts::default() },
            Facts { in_use_elsewhere: linked(), ..Facts::default() },
            Facts { simee_pin: Some(dir("Xcode.app")), ..Facts::default() },
            Facts {
                booted: vec!["iPhone 17 (A1)".into()],
                service_apps: Some(vec![d.join("Xcode.app").to_str().unwrap().to_owned()]),
                ..Facts::default()
            },
        ] {
            assert_eq!(decide(&at("Xcode-26.6.app"), &facts).len(), 1, "{facts:?}");
            assert!(decide(&at("Xcode-27.2.app"), &facts).is_empty(), "{facts:?}");
        }
        // And the link, when the app itself is in use.
        let direct = Facts { in_use: Some((dir("Xcode-26.6.app"), "xcode-select".into())), ..Facts::default() };
        assert_eq!(decide(&at("Xcode.app"), &direct).len(), 1);
    }

    #[test]
    fn a_tooling_toml_pin_is_refused_too() {
        let file = project_pins::find(Path::new("/p/src"), |f| {
            if f == Path::new("/p/.simee/tooling.toml") {
                Ok("xcode = \"16.2\"\n".to_owned())
            } else {
                Err(std::io::ErrorKind::NotFound.into())
            }
        });
        let r = decide(&target(), &Facts { tooling_file: file, ..Facts::default() });
        assert_eq!(r.len(), 1);
        assert!(r[0].reason.contains(&Path::new("/p").join(".simee").join("tooling.toml").display().to_string()), "{}", r[0].reason);
    }

    #[test]
    fn every_reason_is_reported_at_once() {
        let facts = Facts {
            in_use: Some((target().dir, "xcode-select".into())),
            simee_pin: Some(target().dir),
            booted: vec!["iPhone 17 (A1)".into()],
            service_apps: Some(vec![APP.to_owned()]),
            ..Facts::default()
        };
        assert_eq!(whys(&facts), [Why::InUse, Why::SimeePin, Why::BootedDevice]);
    }

    #[test]
    fn a_booted_device_blocks_the_xcode_its_service_runs_from() {
        let booted = vec!["iPhone 17 (A1)".to_owned(), "iPad (B2)".to_owned()];
        let on_other =
            Facts { booted: booted.clone(), service_apps: Some(vec!["/Applications/Xcode-27.2.app".into()]), ..Facts::default() };
        assert!(decide(&target(), &on_other).is_empty());
        let on_it = Facts { booted: booted.clone(), service_apps: Some(vec![APP.into()]), ..Facts::default() };
        let r = decide(&target(), &on_it);
        assert!(r[0].reason.starts_with("2 booted devices run from") && r[0].reason.contains("iPad (B2)"), "{}", r[0].reason);
        // Unknown service: any Xcode may be the one, so none is removed under a booted device.
        let unknown = Facts { booted, service_apps: None, ..Facts::default() };
        assert!(decide(&target(), &unknown)[0].reason.contains("may run from"));
        // No booted device: the service alone is no reason.
        let idle = Facts { service_apps: Some(vec![APP.into()]), ..Facts::default() };
        assert!(decide(&target(), &idle).is_empty());
    }

    #[test]
    fn the_service_apps_come_from_the_process_list() {
        let ps = "/sbin/launchd\n\
            /Applications/Xcode-16.2.app/Contents/Developer/Library/PrivateFrameworks/CoreSimulator.framework/Versions/A/XPCServices/com.apple.CoreSimulator.CoreSimulatorService.xpc/Contents/MacOS/com.apple.CoreSimulator.CoreSimulatorService\n\
            /Applications/Xcode-16.2.app/Contents/Developer/Library/PrivateFrameworks/CoreSimulator.framework/Versions/A/XPCServices/com.apple.CoreSimulator.CoreSimulatorService.xpc/Contents/MacOS/com.apple.CoreSimulator.CoreSimulatorService\n\
            /usr/bin/vim CoreSimulatorService.txt\n";
        assert_eq!(service_apps(ps).unwrap(), ["/Applications/Xcode-16.2.app"]);
        assert_eq!(service_apps("/sbin/launchd\n"), None);
    }

    #[test]
    fn a_service_from_the_system_framework_is_unknown_not_empty() {
        let ps = "/Library/Developer/PrivateFrameworks/CoreSimulator.framework/Versions/A/XPCServices/com.apple.CoreSimulator.CoreSimulatorService.xpc/Contents/MacOS/com.apple.CoreSimulator.CoreSimulatorService\n";
        assert_eq!(service_apps(ps), None);
        // So a booted device blocks every Xcode, and none when nothing is booted.
        let facts = Facts { booted: vec!["iPhone (A1)".into()], service_apps: service_apps(ps), ..Facts::default() };
        assert_eq!(whys(&facts), [Why::BootedDevice]);
        assert!(decide(&target(), &Facts { service_apps: service_apps(ps), ..Facts::default() }).is_empty());
    }

    #[test]
    fn a_trashed_app_keeps_its_name_unless_it_is_taken() {
        let trash = Path::new("/home/u/.Trash");
        let app = Path::new(APP);
        assert_eq!(trash_destination(trash, app, 7, |_| false).unwrap(), trash.join("Xcode-16.2.app"));
        assert_eq!(trash_destination(trash, app, 7, |_| true).unwrap(), trash.join("Xcode-16.2 7.app"));
        assert!(trash_destination(trash, Path::new("/"), 7, |_| false).is_none());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn trash_is_macos_only() {
        assert!(trash(Path::new(APP)).unwrap_err().contains("macOS"));
    }
}
