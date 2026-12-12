//! Which devices the window lists and selects: the whole host by default, or only what an
//! automated run names (#554), so a smoke lane, a farm or a test never lists, auto-selects or
//! boots the owner's devices. `SIMEE_SET` limits iOS to one CoreSimulator device set (as the API's
//! `set` does; `SIMEE_IOS_DEVICE_SET`, which the API honors, is the fallback). Android is limited
//! by AVD name (#659): `SIMEE_ANDROID_AVDS` names the AVDs, running or not, and
//! `SIMEE_ANDROID_SERIALS` names adb serials, whose AVDs the window lists from the first scan that
//! sees them running on one and keeps through shutdown, restart (on any port) and boot. A custom
//! `ANDROID_AVD_HOME` already sets which AVDs exist (`emu_avd::Env::from_env`).

use sim_core::device::{self, DeviceInfo};
use sim_core::platform::Platform;

/// The environment variable naming the iOS device set the window lists.
pub const SET_ENV: &str = "SIMEE_SET";
/// The environment variable naming the adb serials (comma separated) the window lists.
pub const SERIALS_ENV: &str = "SIMEE_ANDROID_SERIALS";
/// The environment variable naming the AVDs (comma separated) the window lists, running or not.
pub const AVDS_ENV: &str = "SIMEE_ANDROID_AVDS";

/// What the window may list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// The device set's directory; `None` is the default set.
    pub ios_set: Option<String>,
    /// The serials Android devices are limited to; `None` lists every AVD.
    pub serials: Option<Vec<String>>,
    /// The AVDs Android devices are limited to, by name; `None` names none.
    pub avds: Option<Vec<String>>,
    /// The AVDs seen running on one of `serials`: the window's from then on.
    pub seen: Vec<String>,
}

impl Scope {
    /// From `SIMEE_SET` (else `SIMEE_IOS_DEVICE_SET`), `SIMEE_ANDROID_SERIALS` and
    /// `SIMEE_ANDROID_AVDS`. A set that isn't an absolute path is an error, never the default set.
    pub fn from_env() -> Result<Scope, String> {
        let var = |k: &str| std::env::var(k).ok();
        let scope = Scope::parse(var(SET_ENV).as_deref(), var(device::DEVICE_SET_ENV).as_deref(), var(SERIALS_ENV).as_deref())?;
        Ok(scope.with_avds(var(AVDS_ENV).as_deref()))
    }

    /// [`Scope::from_env`] over the given values.
    pub fn parse(set: Option<&str>, ios_device_set: Option<&str>, serials: Option<&str>) -> Result<Scope, String> {
        let ios_set = match set {
            Some("") => return Err(format!("{SET_ENV} is empty: name a device set's directory, or unset it for the default set")),
            Some(path) => device::device_set(Some(path), None).map_err(|e| e.replace("set must", &format!("{SET_ENV} must")))?,
            None => device::device_set(None, ios_device_set)?,
        };
        Ok(Scope { ios_set, serials: serials.map(list), ..Scope::default() })
    }

    /// This scope with Android limited to the AVDs `avds` names (comma separated) as well.
    pub fn with_avds(self, avds: Option<&str>) -> Scope {
        Scope { avds: avds.map(list), ..self }
    }

    /// Whether the scope limits either platform.
    pub fn is_scoped(&self) -> bool {
        self.ios_set.is_some() || self.limits_android()
    }

    /// Makes the desktop's own API calls (and the socket it serves) use this scope's iOS set:
    /// edge touches, the debug pane, CarPlay and scripts all call the API with no `set`, which
    /// reads the process's set. Call once at startup.
    pub fn apply_to_api(&self) {
        if let Some(set) = &self.ios_set {
            sim_api::use_device_set(set);
        }
    }

    /// Whether Android is limited to named serials or AVDs.
    pub fn limits_android(&self) -> bool {
        self.serials.is_some() || self.avds.is_some()
    }

    /// `devices` without the Android ones this scope leaves out: an AVD stays when it's named, or
    /// once it has run with a listed serial (`running` is each running AVD's name and serial), in
    /// this scan or an earlier one. iOS devices are limited by the set the service opens, not here.
    pub fn retain_android(&mut self, devices: &mut Vec<DeviceInfo>, running: &[(String, String)]) {
        if !self.limits_android() {
            return;
        }
        let serials = self.serials.as_deref().unwrap_or_default();
        for (name, _) in running.iter().filter(|(_, serial)| serials.contains(serial)) {
            if !self.seen.contains(name) {
                self.seen.push(name.clone());
            }
        }
        let named = self.avds.as_deref().unwrap_or_default();
        devices.retain(|d| d.platform != Platform::Android || named.contains(&d.udid) || self.seen.contains(&d.udid));
    }
}

/// A comma-separated list's entries, trimmed, without empty ones.
fn list(csv: &str) -> Vec<String> {
    csv.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()
}

/// The device a selection query (`SIMEE_DEVICE`: a UDID, an AVD name, a display name, the adb
/// serial of a running emulator in `running` (AVD name, serial), or `booted`) means among
/// `devices`, by [`sim_core::device::select_any`]; `Err` says why none: a query that matches
/// nothing selects nothing, never a booted device.
pub fn resolve_selection(devices: &[DeviceInfo], running: &[(String, String)], query: &str) -> Result<String, String> {
    sim_core::device::select_any(devices, running, query).map(|i| devices[i].udid.clone())
}

/// What the status line says when `SIMEE_DEVICE` names `query` and no listed device matches
/// (`why`, from [`resolve_selection`]): the window keeps waiting, and selects it once a scan lists
/// it (a device still booting).
pub fn not_found(query: &str, why: &str) -> String {
    format!("SIMEE_DEVICE: waiting for `{query}`: {why}")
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
            runner: None,
            physical: false,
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
        let mut scope = Scope::parse(None, None, None).expect("parses");
        assert_eq!(scope, Scope::default());
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "mine", "lane", "off"]);
    }

    #[test]
    fn serials_keep_only_running_emulators_with_those_serials() {
        let mut scope = Scope::parse(None, None, Some(" emulator-5700 ,,emulator-5800")).expect("parses");
        assert_eq!(scope.serials.as_deref(), Some(&["emulator-5700".to_owned(), "emulator-5800".to_owned()][..]));
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "lane"], "iOS untouched; the owner's emulator and a shut-down AVD are gone");
    }

    /// #659: `SIMEE_ANDROID_AVDS` keeps the AVDs it names, running or not; with serials too, an
    /// AVD is the window's by either. An empty list names none.
    #[test]
    fn avds_keep_the_named_avds_whether_or_not_they_run() {
        let mut scope = Scope::parse(None, None, None).expect("parses").with_avds(Some(" off ,lane,,"));
        assert_eq!(scope.avds.as_deref(), Some(&["off".to_owned(), "lane".to_owned()][..]));
        assert!(scope.limits_android() && scope.is_scoped());
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "lane", "off"], "the owner's running emulator is gone");
        let mut both = Scope::parse(None, None, Some("emulator-5554")).expect("parses").with_avds(Some("off"));
        let mut all = mixed();
        both.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "mine", "off"]);
        let mut none = Scope::parse(None, None, None).expect("parses").with_avds(Some(""));
        let mut all = mixed();
        none.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1"]);
    }

    /// #659: an AVD seen on a listed serial stays listed once it stops, or runs on another port.
    #[test]
    fn an_avd_seen_on_a_listed_serial_stays_the_windows() {
        let mut scope = Scope::parse(None, None, Some("emulator-5700")).expect("parses");
        let mut all = mixed();
        scope.retain_android(&mut all, &running());
        assert_eq!(udids(&all), ["A1", "lane"]);
        let mut all = mixed();
        scope.retain_android(&mut all, &[]);
        assert_eq!(udids(&all), ["A1", "lane"], "shut down: still listed");
        let mut all = mixed();
        scope.retain_android(&mut all, &[("lane".into(), "emulator-5800".into())]);
        assert_eq!(udids(&all), ["A1", "lane"], "on another port");
        assert_eq!(scope.seen, ["lane"]);
    }

    #[test]
    fn an_empty_serial_list_lists_no_android_device() {
        let mut scope = Scope::parse(None, None, Some("")).expect("parses");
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
        // The set is made absolute: `\\?\<drive>:\lane\sims` on Windows.
        let set = sim_api::default_device_set().unwrap().expect("a set");
        assert!(std::path::Path::new(&set).ends_with("lane/sims"), "{set}");
    }

    #[test]
    fn a_query_matching_nothing_selects_nothing() {
        let all = mixed();
        assert!(resolve_selection(&all, &[], "nope").is_err(), "no fallback to a booted device");
        assert!(resolve_selection(&[], &[], "booted").is_err());
        assert_eq!(resolve_selection(&all, &[], "booted").as_deref(), Ok("A1"));
        assert_eq!(resolve_selection(&all, &[], "lane").as_deref(), Ok("lane"));
        let run = running();
        assert_eq!(resolve_selection(&all, &run, "emulator-5700").as_deref(), Ok("lane"), "a running emulator's serial");
        assert_eq!(resolve_selection(&all, &run, "emulator-5554").as_deref(), Ok("mine"));
        let why = resolve_selection(&all, &run, "emulator-5780").expect_err("no emulator has that serial");
        let line = not_found("emulator-5780", &why);
        assert!(line.contains("running: emulator-5554 (mine)"), "{line}");
        assert!(line.starts_with("SIMEE_DEVICE: waiting for `emulator-5780`"), "a booting device is waited for: {line}");
        let hint = not_found("R58M12345", &resolve_selection(&all, &run, "R58M12345").expect_err("a physical serial"));
        assert!(hint.contains("waiting for `R58M12345`") && hint.contains("emulator-<port>"), "{hint}");
        assert!(!hint.contains("no device"), "{hint}");
        assert_eq!(resolve_selection(&all, &[], "off name").as_deref(), Ok("off"), "a display name");
    }

    /// #1489: a name wins over an adb serial: an AVD named like a serial is selected by its name,
    /// even while another AVD runs on that port, or when it isn't running at all.
    #[test]
    fn a_name_wins_over_a_serial() {
        let mut all = mixed();
        all.push(dev("emulator-5554", Platform::Android, DeviceState::Shutdown));
        let run = running();
        assert_eq!(resolve_selection(&all, &run, "emulator-5554").as_deref(), Ok("emulator-5554"));
        assert_eq!(resolve_selection(&all, &[], "emulator-5554").as_deref(), Ok("emulator-5554"));
        assert_eq!(resolve_selection(&mixed(), &run, "emulator-5554").as_deref(), Ok("mine"), "no such name: the serial");
    }
}
