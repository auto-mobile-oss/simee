//! Which devices the window lists and selects: the whole host by default, or only what an
//! automated run names (#554), so a smoke lane, a farm or a test never lists, auto-selects or
//! boots the owner's devices. `SIMEE_SET` limits iOS to one CoreSimulator device set (as the API's
//! `set` does; `SIMEE_IOS_DEVICE_SET`, which the API honours, is the fallback), and
//! `SIMEE_ANDROID_SERIALS` limits Android to the running emulators with those adb serials. A
//! custom `ANDROID_AVD_HOME` already sets which AVDs exist (`emu_avd::Env::from_env`).

use sim_core::device::{self, DeviceInfo};
use sim_core::platform::Platform;

/// The environment variable naming the iOS device set the window lists.
pub const SET_ENV: &str = "SIMEE_SET";
/// The environment variable naming the adb serials (comma separated) the window lists.
pub const SERIALS_ENV: &str = "SIMEE_ANDROID_SERIALS";

/// What the window may list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// The device set's directory; `None` is the default set.
    pub ios_set: Option<String>,
    /// The serials Android devices are limited to; `None` lists every AVD.
    pub serials: Option<Vec<String>>,
}

impl Scope {
    /// From `SIMEE_SET` (else `SIMEE_IOS_DEVICE_SET`) and `SIMEE_ANDROID_SERIALS`. A set that isn't
    /// an absolute path is an error, never the default set.
    pub fn from_env() -> Result<Scope, String> {
        let var = |k: &str| std::env::var(k).ok();
        Scope::parse(var(SET_ENV).as_deref(), var(device::DEVICE_SET_ENV).as_deref(), var(SERIALS_ENV).as_deref())
    }

    /// [`Scope::from_env`] over the given values.
    pub fn parse(set: Option<&str>, ios_device_set: Option<&str>, serials: Option<&str>) -> Result<Scope, String> {
        let ios_set = match set {
            Some("") => return Err(format!("{SET_ENV} is empty: name a device set's directory, or unset it for the default set")),
            Some(path) => device::device_set(Some(path), None).map_err(|e| e.replace("set must", &format!("{SET_ENV} must")))?,
            None => device::device_set(None, ios_device_set)?,
        };
        let serials = serials.map(|list| list.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect());
        Ok(Scope { ios_set, serials })
    }

    /// Whether the scope limits either platform.
    pub fn is_scoped(&self) -> bool {
        self.ios_set.is_some() || self.serials.is_some()
    }

    /// Makes the desktop's own API calls (and the socket it serves) use this scope's iOS set:
    /// edge touches, the debug pane, CarPlay and scripts all call the API with no `set`, which
    /// reads the process's set. Call once at startup.
    pub fn apply_to_api(&self) {
        if let Some(set) = &self.ios_set {
            sim_api::use_device_set(set);
        }
    }

    /// Whether Android is limited to named serials.
    pub fn limits_android(&self) -> bool {
        self.serials.is_some()
    }

    /// `devices` without the Android ones this scope leaves out: an AVD stays only while it runs
    /// with a listed serial (`running` is each running AVD's name and serial). iOS devices are
    /// limited by the set the service opens, not here.
    pub fn retain_android(&self, devices: &mut Vec<DeviceInfo>, running: &[(String, String)]) {
        let Some(serials) = &self.serials else { return };
        devices.retain(|d| {
            d.platform != Platform::Android || running.iter().any(|(name, serial)| *name == d.udid && serials.contains(serial))
        });
    }
}

/// The device a selection query (`SIMEE_DEVICE`: a UDID or AVD name, or `booted`) means among
/// `devices`, or `None`: a query that matches nothing selects nothing, never a booted device.
pub fn resolve_selection(devices: &[DeviceInfo], query: &str) -> Option<String> {
    use sim_core::device::DeviceState;
    if query == "booted" {
        return devices.iter().find(|d| d.state == DeviceState::Booted).map(|d| d.udid.clone());
    }
    devices.iter().find(|d| d.udid == query).or_else(|| devices.iter().find(|d| d.name == query)).map(|d| d.udid.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::device::DeviceState;

    fn dev(udid: &str, platform: Platform, state: DeviceState) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: format!("{udid} name"),
            state,
            runtime_id: String::new(),
            device_type_id: String::new(),
            available: true,
            platform,
            form_factor: None,
            sub_platform: None,
        }
    }

    fn mixed() -> Vec<DeviceInfo> {
        vec![
            dev("A1", Platform::Ios, DeviceState::Booted),
            dev("mine", Platform::Android, DeviceState::Booted),
            dev("lane", Platform::Android, DeviceState::Booted),
            dev("off", Platform::Android, DeviceState::Shutdown),
        ]
    }

    fn running() -> Vec<(String, String)> {
        vec![("mine".into(), "emulator-5554".into()), ("lane".into(), "emulator-5700".into())]
    }

    fn udids(d: &[DeviceInfo]) -> Vec<&str> {
        d.iter().map(|d| d.udid.as_str()).collect()
    }

    #[test]
    fn no_variables_scope_nothing() {
        let scope = Scope::parse(None, None, None).expect("parses");
        assert_eq!(scope, Scope::default());
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "mine", "lane", "off"]);
    }

    #[test]
    fn serials_keep_only_running_emulators_with_those_serials() {
        let scope = Scope::parse(None, None, Some(" emulator-5700 ,,emulator-5800")).expect("parses");
        assert_eq!(scope.serials.as_deref(), Some(&["emulator-5700".to_owned(), "emulator-5800".to_owned()][..]));
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "lane"], "iOS untouched; the owner's emulator and a shut-down AVD are gone");
    }

    #[test]
    fn an_empty_serial_list_lists_no_android_device() {
        let scope = Scope::parse(None, None, Some("")).expect("parses");
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1"]);
    }

    #[test]
    fn the_set_is_simee_set_then_the_apis_variable_and_must_be_absolute() {
        assert_eq!(Scope::parse(Some("/lane/sims/"), Some("/other"), None).unwrap().ios_set.as_deref(), Some("/lane/sims"));
        assert_eq!(Scope::parse(None, Some("/other"), None).unwrap().ios_set.as_deref(), Some("/other"));
        let empty = Scope::parse(Some(""), Some("/other"), None).unwrap_err();
        assert!(empty.contains("SIMEE_SET is empty"), "an empty SIMEE_SET is refused, not the default set: {empty}");
        let err = Scope::parse(Some("sims"), None, None).unwrap_err();
        assert!(err.contains("SIMEE_SET") && err.contains("absolute"), "{err}");
    }

    /// The API the window calls (and serves) reads the scope's set when a call names none: with
    /// only `SIMEE_SET`, `SIMEE_IOS_DEVICE_SET` isn't set. Only this test sets it, and the process
    /// keeps the first set it is given.
    #[test]
    fn the_scope_reaches_the_apis_default_set() {
        assert_eq!(sim_api::default_device_set(), Ok(None), "nothing scoped yet");
        Scope::parse(None, None, Some("emulator-5700")).unwrap().apply_to_api();
        assert_eq!(sim_api::default_device_set(), Ok(None), "serials alone don't change the iOS set");
        Scope::parse(Some("/lane/sims"), None, None).unwrap().apply_to_api();
        assert_eq!(sim_api::default_device_set(), Ok(Some("/lane/sims".into())));
    }

    #[test]
    fn a_query_matching_nothing_selects_nothing() {
        let all = mixed();
        assert_eq!(resolve_selection(&all, "nope"), None, "no fallback to a booted device");
        assert_eq!(resolve_selection(&[], "booted"), None);
        assert_eq!(resolve_selection(&all, "booted").as_deref(), Some("A1"));
        assert_eq!(resolve_selection(&all, "lane").as_deref(), Some("lane"));
        assert_eq!(resolve_selection(&all, "off name").as_deref(), Some("off"));
    }
}
