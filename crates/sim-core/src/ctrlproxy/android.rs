//! CtrlProxy's accessibility service on an Android device (#3324), as pure logic: the package and
//! service it is, the `enabled_accessibility_services` list edited without disturbing the other
//! services, and the readings of `dumpsys package`, `settings get secure` and `dumpsys
//! accessibility` that make up its status. The adb steps are `sim-android`'s `ctrlproxy::setup`.
//!
//! The dump layouts are AOSP's (`PackageManagerService`'s package dump, `AccessibilityManagerService`'s
//! user state) and are read by the lines that matter, so a release that moves other lines about
//! doesn't change the answer.

use std::str::FromStr;

use crate::device_baseline::AUTOMOBILE_DRIVER;

/// The package: the AutoMobile driver's id.
pub const PACKAGE: &str = AUTOMOBILE_DRIVER;

/// The accessibility service's component, as `enabled_accessibility_services` lists it.
pub const SERVICE: &str = "dev.jasonpearson.automobile.ctrlproxy/dev.jasonpearson.automobile.ctrlproxy.CtrlProxy";

/// The settings table and keys that enable an accessibility service.
pub const SERVICES_KEY: &str = "enabled_accessibility_services";
pub const ENABLED_KEY: &str = "accessibility_enabled";

/// What to do on the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Install,
    Enable,
    Status,
    Remove,
}

impl Action {
    /// `action`, `status` when none is given.
    pub fn parse(action: Option<&str>) -> Result<Action, String> {
        match action {
            None | Some("status") => Ok(Action::Status),
            Some("install") => Ok(Action::Install),
            Some("enable") => Ok(Action::Enable),
            Some("remove") => Ok(Action::Remove),
            Some(other) => Err(format!("unknown action `{other}` (install, enable, status or remove on Android)")),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Action::Install => "install",
            Action::Enable => "enable",
            Action::Status => "status",
            Action::Remove => "remove",
        }
    }
}

/// How far CtrlProxy has come, each state implying the ones before it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum State {
    /// The package isn't on the device.
    Missing,
    /// Installed; the service isn't in the enabled list.
    Installed,
    /// In the enabled list; the system hasn't bound it.
    Enabled,
    /// The system has bound the service; its WebSocket port doesn't answer.
    Bound,
    /// The WebSocket port answered `connected`.
    Answering,
    /// Installed, but not the version asked for: whatever else is true of it, it isn't the build to use.
    VersionMismatch,
}

impl State {
    pub fn name(self) -> &'static str {
        match self {
            State::Missing => "missing",
            State::Installed => "installed",
            State::Enabled => "enabled",
            State::Bound => "bound",
            State::Answering => "answering",
            State::VersionMismatch => "version_mismatch",
        }
    }
}

/// What the device says about CtrlProxy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub installed: bool,
    pub version_name: Option<String>,
    pub version_code: Option<u64>,
    pub enabled: bool,
    pub bound: bool,
    pub answering: bool,
}

impl Status {
    /// The state, with `expected` the `versionName` the caller wants (any when `None`).
    pub fn state(&self, expected: Option<&str>) -> State {
        if !self.installed {
            State::Missing
        } else if expected.is_some_and(|v| self.version_name.as_deref() != Some(v)) {
            State::VersionMismatch
        } else if self.answering {
            State::Answering
        } else if self.bound {
            State::Bound
        } else if self.enabled {
            State::Enabled
        } else {
            State::Installed
        }
    }
}

/// The `settings get` command of a secure key.
pub fn settings_get(key: &str) -> Vec<String> {
    ["settings", "get", "secure", key].map(str::to_owned).to_vec()
}

/// The `settings put` command of a secure key.
pub fn settings_put(key: &str, value: &str) -> Vec<String> {
    ["settings", "put", "secure", key, value].map(str::to_owned).to_vec()
}

/// The `settings delete` command of a secure key.
pub fn settings_delete(key: &str) -> Vec<String> {
    ["settings", "delete", "secure", key].map(str::to_owned).to_vec()
}

/// `dumpsys package <PACKAGE>`.
pub fn dump_package() -> Vec<String> {
    ["dumpsys", "package", PACKAGE].map(str::to_owned).to_vec()
}

/// `dumpsys accessibility`.
pub fn dump_accessibility() -> Vec<String> {
    ["dumpsys", "accessibility"].map(str::to_owned).to_vec()
}

/// The entries of `settings get secure enabled_accessibility_services`: none when the setting is
/// unset (`null`) or empty.
pub fn parse_services(raw: &str) -> Vec<String> {
    let raw = raw.trim();
    if raw == "null" {
        return Vec::new();
    }
    crate::device_baseline::split_components(raw).into_iter().map(str::to_owned).collect()
}

/// A list as the setting holds it.
pub fn join_services(list: &[String]) -> String {
    list.join(":")
}

/// Whether `entry` names CtrlProxy's service: the full component, or the short form
/// (`<package>/.CtrlProxy`) the settings also accept.
pub fn is_service(entry: &str) -> bool {
    entry == SERVICE || entry == format!("{PACKAGE}/.CtrlProxy")
}

/// The list with CtrlProxy's service added at the end, the other entries as they were: `None` when
/// it is already there (enabling twice changes nothing).
pub fn with_service(list: &[String]) -> Option<Vec<String>> {
    if list.iter().any(|e| is_service(e)) {
        return None;
    }
    let mut next = list.to_vec();
    next.push(SERVICE.to_owned());
    Some(next)
}

/// The list without CtrlProxy's service, the other entries in their order: what it was before
/// [`with_service`]. `None` when the service isn't there.
pub fn without_service(list: &[String]) -> Option<Vec<String>> {
    if !list.iter().any(|e| is_service(e)) {
        return None;
    }
    Some(list.iter().filter(|e| !is_service(e)).cloned().collect())
}

/// Whether the package dump says the package is installed (for the current user), and its version.
pub fn parse_package(dump: &str) -> (bool, Option<String>, Option<u64>) {
    let header = format!("Package [{PACKAGE}]");
    let mut in_package = false;
    let (mut found, mut hidden_for_user, mut name, mut code) = (false, false, None, None);
    for line in dump.lines() {
        let t = line.trim();
        if t.starts_with(&header) {
            in_package = true;
            found = true;
            continue;
        }
        // The next package's header, or a section's heading, ends this package's block.
        if in_package && (t.starts_with("Package [") || (!line.starts_with(' ') && !t.is_empty())) {
            break;
        }
        if !in_package {
            continue;
        }
        if name.is_none() {
            name = t.strip_prefix("versionName=").map(|v| v.split_whitespace().next().unwrap_or_default().to_owned());
        }
        if code.is_none() {
            code = t.strip_prefix("versionCode=").and_then(|v| u64::from_str(v.split_whitespace().next()?).ok());
        }
        // `pm uninstall -k` leaves the package known and not installed for the user.
        if t.starts_with("User 0:") && t.contains("installed=false") {
            hidden_for_user = true;
        }
    }
    (found && !hidden_for_user, name.filter(|n| !n.is_empty()), code)
}

/// Whether `dumpsys accessibility` lists CtrlProxy's service among the services the system has
/// bound: its `Bound services:` block, by component or (API 36) by label, or on API 27, which
/// prints no such block, its label in the user state's `services:{Service[label=...]}`.
pub fn parse_bound(dump: &str) -> bool {
    let mut in_block = false;
    for line in dump.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("services:{") {
            if rest.contains(LABEL) {
                return true;
            }
            continue;
        }
        if let Some(rest) = t.split_once("Bound services:").map(|(_, r)| r) {
            in_block = true;
            if mentions_service(rest) {
                return true;
            }
            continue;
        }
        if !in_block {
            continue;
        }
        // The next heading of the user's state ends the block.
        if ["Enabled services:", "Binding services:", "Crashed services:", "Installed services:"].iter().any(|h| t.starts_with(h)) {
            in_block = false;
        } else if mentions_service(t) {
            return true;
        }
    }
    false
}

/// CtrlProxy's `accessibility_service_name`, as API 27 and 36 list a bound service (by label, with the
/// comma that ends it, so `AutoMobile CtrlProxy Keyboard` or `Not AutoMobile CtrlProxy` don't match).
const LABEL: &str = "Service[label=AutoMobile CtrlProxy,";

fn mentions_service(text: &str) -> bool {
    text.contains(SERVICE) || text.contains(&format!("{PACKAGE}/.CtrlProxy")) || text.contains(LABEL)
}

#[cfg(test)]
mod tests;
