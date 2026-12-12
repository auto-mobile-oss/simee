//! `xcrun devicectl ... --json-output` documents, parsed (#3349): the device list, `device info
//! lockState`, `device info displays`, `device info files` and the failure envelope.
//!
//! Pure: text in, values out. No crate runs devicectl yet (#2505). Every document shares one
//! envelope, `{info: {commandType, outcome, ...}, result: {...}}` on success and
//! `{info: {outcome: "failed"}, error: {domain, code, userInfo}}` on failure. Unknown keys are
//! ignored. A success without `result` is an error that names the command.
//!
//! The fixtures in `testdata/devicectl/` are simulator captures. The physical fields follow
//! devicectl's schema (`properties.connection`, `deviceProperties`), not a physical capture.
//! TODO(#2505): add a physical capture and pin these fields on it.

use std::fmt;

use serde_json::Value;

/// `devicectl list devices`.
pub const LIST_DEVICES: &str = "devicectl.list.devices";
/// `devicectl device info lockState`.
pub const INFO_LOCK_STATE: &str = "devicectl.device.info.lockState";
/// `devicectl device info displays`.
pub const INFO_DISPLAYS: &str = "devicectl.device.info.displays";
/// `devicectl device info files`.
pub const INFO_FILES: &str = "devicectl.device.info.files";

/// What a failure means to simee, by CoreDevice's error code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// CoreDevice 1000: no such device. Maps to `NotFound`.
    NotFound,
    /// CoreDevice 1001: the device doesn't support the capability. Maps to `Unavailable`.
    Unavailable,
    /// Any other code or domain.
    Other,
}

/// A failure envelope: the domain, code and `NSLocalizedDescription`.
#[derive(Debug, Clone, PartialEq)]
pub struct Failure {
    pub command: Option<String>,
    pub domain: Option<String>,
    pub code: i64,
    pub description: Option<String>,
    /// `userInfo.CapabilityFeatureIdentifier`, when the failure names a capability.
    pub capability: Option<String>,
}

impl Failure {
    /// CoreDevice's codes 1000 and 1001 are told apart; everything else, and every other domain,
    /// is `Other`.
    pub fn class(&self) -> FailureClass {
        let core_device = self.domain.as_deref().is_some_and(|d| d.to_ascii_lowercase().contains("coredevice"));
        match (core_device, self.code) {
            (true, 1000) => FailureClass::NotFound,
            (true, 1001) => FailureClass::Unavailable,
            _ => FailureClass::Other,
        }
    }
}

/// Why a document didn't parse.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// Not JSON.
    Json(String),
    /// devicectl said the command failed.
    Failed(Failure),
    /// A success with no `result`.
    MissingResult { command: String },
    /// A document of another command, or one that lacks a field the command needs.
    Shape { command: String, what: String },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Json(e) => write!(f, "devicectl output is not JSON: {e}"),
            Error::Failed(x) => {
                let cmd = x.command.as_deref().unwrap_or("devicectl");
                match &x.description {
                    Some(d) => write!(f, "{cmd} failed: {d}")?,
                    None => write!(f, "{cmd} failed")?,
                }
                write!(f, " ({} error {})", x.domain.as_deref().unwrap_or("unknown domain"), x.code)
            }
            Error::MissingResult { command } => {
                write!(f, "{command} reported success but its output has no `result`")
            }
            Error::Shape { command, what } => write!(f, "{command}: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl Error {
    /// The failure's class; `Other` for anything that isn't a CoreDevice failure.
    pub fn class(&self) -> FailureClass {
        match self {
            Error::Failed(f) => f.class(),
            _ => FailureClass::Other,
        }
    }
}

fn string(v: Option<&Value>) -> Option<String> {
    v.and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn localized(v: &Value) -> Option<String> {
    // userInfo values are wrapped: `{"string": "..."}`.
    string(v.get("string")).or_else(|| string(Some(v)))
}

/// The failure in a parsed document, or `None` when it didn't fail.
fn failure_of(root: &Value) -> Option<Failure> {
    let info = root.get("info");
    let outcome = info.and_then(|i| i.get("outcome")).and_then(Value::as_str);
    let error = root.get("error")?;
    if outcome.is_some_and(|o| o.eq_ignore_ascii_case("success")) {
        return None;
    }
    let user_info = error.get("userInfo");
    Some(Failure {
        command: string(info.and_then(|i| i.get("commandType"))),
        domain: string(error.get("domain")),
        code: error.get("code").and_then(Value::as_i64)?,
        description: user_info.and_then(|u| u.get("NSLocalizedDescription")).and_then(localized),
        capability: user_info.and_then(|u| u.get("CapabilityFeatureIdentifier")).and_then(localized),
    })
}

/// Parse a failure envelope. `None` when the document is not one (a success, or no error code).
pub fn parse_failure(text: &str) -> Option<Failure> {
    failure_of(&serde_json::from_str(text).ok()?)
}

/// The envelope's `result` for `command`; a failure, a document of another command or a missing
/// `result` is an error.
fn result_of(text: &str, command: &str) -> Result<Value, Error> {
    let mut root: Value = serde_json::from_str(text).map_err(|e| Error::Json(e.to_string()))?;
    if let Some(f) = failure_of(&root) {
        return Err(Error::Failed(f));
    }
    let info = root.get("info");
    if let Some(found) = string(info.and_then(|i| i.get("commandType")))
        && found != command
    {
        return Err(Error::Shape { command: command.into(), what: format!("the document is for `{found}`") });
    }
    if let Some(outcome) = string(info.and_then(|i| i.get("outcome")))
        && !outcome.eq_ignore_ascii_case("success")
    {
        return Err(Error::Failed(Failure {
            command: Some(command.into()),
            domain: None,
            code: 0,
            description: Some(format!("outcome `{outcome}`")),
            capability: None,
        }));
    }
    match root.get_mut("result").map(Value::take) {
        Some(Value::Null) | None => Err(Error::MissingResult { command: command.into() }),
        Some(r) => Ok(r),
    }
}

fn shape(command: &str, what: impl Into<String>) -> Error {
    Error::Shape { command: command.into(), what: what.into() }
}

/// How the device is reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transport {
    /// `wired`: USB.
    Wired,
    /// `localNetwork`: Wi-Fi.
    Network,
    /// `sameMachine`: a simulator.
    SameMachine,
    /// A value this parser doesn't know.
    Other(String),
}

impl Transport {
    fn parse(s: &str) -> Transport {
        match s {
            "wired" => Transport::Wired,
            "localNetwork" => Transport::Network,
            "sameMachine" => Transport::SameMachine,
            other => Transport::Other(other.into()),
        }
    }
}

/// One entry of `devicectl list devices`.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    /// CoreDevice's identifier (a simulator's is its UDID).
    pub identifier: String,
    /// The hardware UDID, when listed.
    pub udid: Option<String>,
    pub name: Option<String>,
    /// The marketing name (`iPhone 17`), else the product type.
    pub model: Option<String>,
    pub product_type: Option<String>,
    /// `iOS`, `watchOS`, ...
    pub platform: Option<String>,
    pub os_version: Option<String>,
    pub transport: Option<Transport>,
    pub pairing_state: Option<String>,
    /// `enabled` or `disabled`, for physical devices.
    pub developer_mode_status: Option<String>,
    pub ddi_services_available: Option<bool>,
    /// `booted` or `shutdown`, for simulators.
    pub boot_state: Option<String>,
    /// `connected`, `disconnected`, `unavailable`.
    pub tunnel_state: Option<String>,
    /// False for a simulator (`reality: simulated` or `visibilityClass: simulators`).
    pub physical: bool,
}

/// First of the modern (`properties.<group>.<key>`) and legacy (`<legacy>.<key>`) readings.
fn field<'a>(rec: &'a Value, group: &str, legacy: &str, key: &str) -> Option<&'a Value> {
    rec.get("properties").and_then(|p| p.get(group)).and_then(|g| g.get(key)).or_else(|| rec.get(legacy).and_then(|g| g.get(key)))
}

fn parse_device(rec: &Value) -> Option<Device> {
    let identifier = string(rec.get("identifier"))?;
    let hw = |k| field(rec, "hardware", "hardwareProperties", k);
    let st = |k| field(rec, "state", "deviceProperties", k);
    let cn = |k| field(rec, "connection", "connectionProperties", k);
    let reality = string(hw("reality"));
    let visibility = string(rec.get("visibilityClass")).or_else(|| string(st("visibilityClass")));
    let physical = match reality.as_deref() {
        Some(r) => !r.eq_ignore_ascii_case("simulated"),
        None => visibility.as_deref() != Some("simulators"),
    };
    let version = rec
        .get("properties")
        .and_then(|p| p.get("software"))
        .and_then(|s| s.get("osVersionNumber"))
        .and_then(|v| string(v.get("stringValue")).or_else(|| string(Some(v))))
        .or_else(|| string(st("osVersionNumber")));
    let product_type = string(hw("productType"));
    Some(Device {
        identifier,
        udid: string(hw("udid")),
        name: string(st("name")),
        model: string(hw("marketingName")).or_else(|| product_type.clone()),
        product_type,
        platform: string(hw("platform")),
        os_version: version,
        transport: string(cn("transportType")).as_deref().map(Transport::parse),
        pairing_state: string(cn("pairingState")),
        developer_mode_status: string(st("developerModeStatus")),
        ddi_services_available: st("ddiServicesAvailable").and_then(Value::as_bool),
        boot_state: string(st("bootState")).map(|s| s.to_ascii_lowercase()),
        tunnel_state: string(cn("state")).or_else(|| string(cn("tunnelState"))),
        physical,
    })
}

/// `devicectl list devices --json-output`'s devices, in listed order. An entry with no
/// `identifier` is an error: a list that can't name its devices isn't a list.
pub fn parse_devices(text: &str) -> Result<Vec<Device>, Error> {
    let result = result_of(text, LIST_DEVICES)?;
    let entries = result.get("devices").and_then(Value::as_array).ok_or_else(|| shape(LIST_DEVICES, "`result.devices` is not an array"))?;
    entries
        .iter()
        .enumerate()
        .map(|(i, e)| parse_device(e).ok_or_else(|| shape(LIST_DEVICES, format!("device {i} has no identifier"))))
        .collect()
}

/// `devicectl device info lockState`'s result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockState {
    /// The device is locked behind its passcode now.
    pub passcode_required: bool,
    /// The user has unlocked it since it booted (false: first unlock pending).
    pub unlocked_since_boot: Option<bool>,
}

/// Parse `device info lockState`. A device without the capability (a simulator, or a shut-down
/// one) answers a failure envelope, so that's `Error::Failed` with class `Unavailable`.
pub fn parse_lock_state(text: &str) -> Result<LockState, Error> {
    let result = result_of(text, INFO_LOCK_STATE)?;
    let passcode_required = result
        .get("passcodeRequired")
        .and_then(Value::as_bool)
        .ok_or_else(|| shape(INFO_LOCK_STATE, "`result.passcodeRequired` is not a boolean"))?;
    Ok(LockState { passcode_required, unlocked_since_boot: result.get("unlockedSinceBoot").and_then(Value::as_bool) })
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Size {
    pub width: f64,
    pub height: f64,
}

/// One display of `device info displays`.
#[derive(Debug, Clone, PartialEq)]
pub struct Display {
    pub unique_id: String,
    pub display_id: i64,
    pub name: Option<String>,
    pub primary: Option<bool>,
    /// Set by foldables: the panel in use. A single-panel device omits it.
    pub active: Option<bool>,
    /// The single key of `type` (`integrated`).
    pub type_kind: Option<String>,
    pub origin: Option<(f64, f64)>,
    pub bounds: Option<Size>,
    pub native_size: Option<Size>,
    /// The unit isn't established by the captures.
    pub physical_size: Option<Size>,
    pub point_scale: Option<f64>,
    pub current_orientation: Option<String>,
    pub native_orientation: Option<String>,
    pub backlight_state: Option<String>,
    pub chrome_identifier: Option<String>,
}

/// `device info displays`'s result.
#[derive(Debug, Clone, PartialEq)]
pub struct Displays {
    pub displays: Vec<Display>,
    pub backlight_state: Option<String>,
    pub device_orientation: Option<String>,
}

impl Displays {
    /// The panel in use: the one marked `active`; a lone display when none is marked; `None` when
    /// several are listed and none or more than one is marked.
    pub fn active(&self) -> Option<&Display> {
        let mut marked = self.displays.iter().filter(|d| d.active == Some(true));
        match (marked.next(), marked.next()) {
            (Some(d), None) => Some(d),
            (None, _) if self.displays.len() == 1 => self.displays.first(),
            _ => None,
        }
    }
}

fn pair(v: Option<&Value>) -> Option<(f64, f64)> {
    let a = v?.as_array()?;
    match a.as_slice() {
        [x, y] => Some((x.as_f64()?, y.as_f64()?)),
        _ => None,
    }
}

fn size(v: Option<&Value>) -> Option<Size> {
    pair(v).map(|(width, height)| Size { width, height })
}

fn parse_display(v: &Value) -> Option<Display> {
    let bounds = v.get("bounds").and_then(Value::as_array).filter(|a| a.len() == 2);
    let type_kind = v.get("type").and_then(Value::as_object).and_then(|o| {
        let mut keys = o.keys();
        match (keys.next(), keys.next()) {
            (Some(k), None) => Some(k.clone()),
            _ => None,
        }
    });
    Some(Display {
        unique_id: string(v.get("uniqueId"))?,
        display_id: v.get("displayId")?.as_i64()?,
        name: string(v.get("name")),
        primary: v.get("primary").and_then(Value::as_bool),
        active: v.get("active").and_then(Value::as_bool),
        type_kind,
        origin: bounds.and_then(|b| pair(b.first())),
        bounds: bounds.and_then(|b| size(b.get(1))),
        native_size: size(v.get("nativeSize")),
        physical_size: size(v.get("physicalSize")),
        point_scale: v.get("pointScale").and_then(Value::as_f64),
        current_orientation: string(v.get("currentOrientation")),
        native_orientation: string(v.get("nativeOrientation")),
        backlight_state: string(v.get("backlightState")),
        chrome_identifier: string(v.get("chromeIdentifier")),
    })
}

/// Parse `device info displays`. An empty `displays` array is an empty listing.
pub fn parse_displays(text: &str) -> Result<Displays, Error> {
    let result = result_of(text, INFO_DISPLAYS)?;
    let list = result.get("displays").and_then(Value::as_array).ok_or_else(|| shape(INFO_DISPLAYS, "`result.displays` is not an array"))?;
    let displays = list
        .iter()
        .enumerate()
        .map(|(i, d)| parse_display(d).ok_or_else(|| shape(INFO_DISPLAYS, format!("display {i} needs a uniqueId and a numeric displayId"))))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Displays {
        displays,
        backlight_state: string(result.get("backlightState")),
        device_orientation: string(result.get("orientation").and_then(|o| o.get("currentDeviceOrientation"))),
    })
}

/// One entry of `device info files`.
///
/// TODO(#2505): the captured fixture is a failure (a simulator lacks the capability), so the
/// success fields follow devicectl's `files` output, not a capture.
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    pub path: String,
    pub size: Option<u64>,
    pub is_directory: Option<bool>,
}

/// Parse `device info files`: `result.files[]`, each with a `relativePath` (or `path`, `name`).
pub fn parse_files(text: &str) -> Result<Vec<FileEntry>, Error> {
    let result = result_of(text, INFO_FILES)?;
    let list = result.get("files").and_then(Value::as_array).ok_or_else(|| shape(INFO_FILES, "`result.files` is not an array"))?;
    list.iter()
        .enumerate()
        .map(|(i, f)| {
            let path = ["relativePath", "path", "name"]
                .iter()
                .find_map(|k| string(f.get(k)))
                .ok_or_else(|| shape(INFO_FILES, format!("file {i} has no path")))?;
            Ok(FileEntry { path, size: f.get("size").and_then(Value::as_u64), is_directory: f.get("isDirectory").and_then(Value::as_bool) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const LIST: &str = include_str!("../testdata/devicectl/list-devices-simulators-only.json");
    const LIST_OMIT: &str = include_str!("../testdata/devicectl/list-devices-simulators-only-omit-deprecated.json");
    const LOCK_BOOTED: &str = include_str!("../testdata/devicectl/info-lockstate-booted-simulator-1001.json");
    const LOCK_SHUTDOWN: &str = include_str!("../testdata/devicectl/info-lockstate-shutdown-simulator-1001.json");
    const FILES: &str = include_str!("../testdata/devicectl/info-files-appdatacontainer-booted-simulator-1001.json");
    const HINGE: &str = include_str!("../testdata/devicectl/motion-hinge-angle-booted-nonduo-simulator-1001.json");
    const DISPLAYS_PHONE: &str = include_str!("../testdata/devicectl/info-displays-booted-simulator.json");
    const DUO_INNER: &str = include_str!("../testdata/devicectl/info-displays-duo-inner-active.json");
    const DUO_COVER: &str = include_str!("../testdata/devicectl/info-displays-duo-cover-active.json");
    const DUO_INNER_B: &str = include_str!("../testdata/devicectl/info-displays-duo-inner-active-17087b.json");
    const DUO_COVER_B: &str = include_str!("../testdata/devicectl/info-displays-duo-cover-active-17087b.json");

    #[test]
    fn every_fixture_parses_or_fails_as_captured() {
        assert_eq!(parse_devices(LIST).unwrap().len(), 8);
        assert_eq!(parse_devices(LIST_OMIT).unwrap().len(), 8);
        assert_eq!(parse_displays(DISPLAYS_PHONE).unwrap().displays.len(), 1);
        for t in [DUO_INNER, DUO_COVER, DUO_INNER_B, DUO_COVER_B] {
            assert_eq!(parse_displays(t).unwrap().displays.len(), 2);
        }
        // Simulators lack these capabilities: the captures are failure envelopes.
        for e in [parse_lock_state(LOCK_BOOTED).unwrap_err(), parse_lock_state(LOCK_SHUTDOWN).unwrap_err(), parse_files(FILES).unwrap_err()]
        {
            assert_eq!(e.class(), FailureClass::Unavailable, "{e}");
        }
        assert!(parse_failure(HINGE).is_some());
    }

    /// Every `*.json` capture in the fixture directory, found by listing it, so a new fixture
    /// can't be missed. `manifest.json` describes the captures and isn't one.
    #[test]
    fn every_fixture_in_the_directory_parses() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/devicectl");
        let mut seen = 0;
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if !name.ends_with(".json") || name == "manifest.json" {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let doc: Value = serde_json::from_str(&text).unwrap();
            let command = doc["info"]["commandType"].as_str().unwrap_or_else(|| panic!("{name}"));
            let failed = doc["info"]["outcome"] != "success";
            let ok = match command {
                LIST_DEVICES => parse_devices(&text).map(drop),
                INFO_DISPLAYS => parse_displays(&text).map(drop),
                INFO_LOCK_STATE => parse_lock_state(&text).map(drop),
                INFO_FILES => parse_files(&text).map(drop),
                // No parser for the command: the failure envelope is all there is to read.
                _ => match parse_failure(&text) {
                    Some(f) => Err(Error::Failed(f)),
                    None => Ok(()),
                },
            };
            match (failed, ok) {
                (false, Ok(())) => {}
                (true, Err(e @ Error::Failed(_))) => assert_ne!(e.class(), FailureClass::Other, "{name}"),
                (_, other) => panic!("{name}: {other:?}"),
            }
            seen += 1;
        }
        assert!(seen >= 12, "found only {seen} fixtures in {}", dir.display());
    }

    #[test]
    fn hinge_angle_failures_are_unavailable() {
        for name in ["booted-nonduo", "shutdown"] {
            let text = std::fs::read_to_string(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join(format!("testdata/devicectl/motion-hinge-angle-{name}-simulator-1001.json")),
            )
            .unwrap();
            let f = parse_failure(&text).unwrap();
            assert_eq!(f.command.as_deref(), Some("devicectl.device.motion.hinge-angle"));
            assert_eq!(f.class(), FailureClass::Unavailable, "{name}");
            assert_eq!(f.capability.as_deref(), Some("com.apple.coredevice.feature.monitormotion"));
        }
    }

    #[test]
    fn simulator_only_list_has_no_physical_device() {
        for text in [LIST, LIST_OMIT] {
            let devices = parse_devices(text).unwrap();
            assert!(devices.iter().all(|d| !d.physical));
            assert!(devices.iter().all(|d| d.transport == Some(Transport::SameMachine)));
            assert!(devices.iter().all(|d| d.pairing_state.as_deref() == Some("paired")));
        }
    }

    #[test]
    fn list_fields_are_read() {
        let d = &parse_devices(LIST).unwrap()[0];
        assert_eq!(d.identifier, "4E8A6FF9-36EC-4529-BB2A-5C480EE3C06F");
        assert_eq!(d.udid.as_deref(), Some(d.identifier.as_str()));
        assert_eq!(d.name.as_deref(), Some("Acceptance iPhone 17"));
        assert_eq!(d.model.as_deref(), Some("iPhone 17"));
        assert_eq!(d.product_type.as_deref(), Some("iPhone18,3"));
        assert_eq!(d.platform.as_deref(), Some("iOS"));
        assert_eq!(d.os_version.as_deref(), Some("26.5"));
        assert_eq!(d.ddi_services_available, Some(true));
        assert_eq!(d.tunnel_state.as_deref(), Some("connected"));
    }

    #[test]
    fn booted_and_shutdown_devices_are_told_apart() {
        let devices = parse_devices(LIST).unwrap();
        let booted: Vec<_> = devices.iter().filter(|d| d.boot_state.as_deref() == Some("booted")).collect();
        let shutdown = devices.iter().filter(|d| d.boot_state.as_deref() == Some("shutdown"));
        assert_eq!(booted.len(), 2);
        assert_eq!(shutdown.count(), 6);
        assert_eq!(booted[1].name.as_deref(), Some("MT iPhone Duo 27.1"));
    }

    #[test]
    fn physical_fields_follow_the_schema() {
        let text = r#"{"info":{"outcome":"success"},"result":{"devices":[
          {"identifier":"AAAA-1","visibilityClass":"default",
           "connectionProperties":{"pairingState":"paired","transportType":"wired","tunnelState":"connected"},
           "deviceProperties":{"name":"Pat's iPhone","osVersionNumber":"18.2","developerModeStatus":"enabled","ddiServicesAvailable":false},
           "hardwareProperties":{"marketingName":"iPhone 15","platform":"iOS","reality":"physical","udid":"00008120-001"}},
          {"identifier":"AAAA-2","properties":{"connection":{"transportType":"localNetwork","state":"unavailable"}}}]}}"#;
        let d = parse_devices(text).unwrap();
        assert!(d[0].physical);
        assert_eq!(d[0].transport, Some(Transport::Wired));
        assert_eq!(d[0].developer_mode_status.as_deref(), Some("enabled"));
        assert_eq!(d[0].ddi_services_available, Some(false));
        assert_eq!(d[0].os_version.as_deref(), Some("18.2"));
        assert_eq!(d[0].udid.as_deref(), Some("00008120-001"));
        assert!(d[1].physical);
        assert_eq!(d[1].transport, Some(Transport::Network));
        assert_eq!(d[1].tunnel_state.as_deref(), Some("unavailable"));
    }

    #[test]
    fn duo_displays_give_two_with_the_right_active_one() {
        for (text, active_id, active_name) in
            [(DUO_INNER, 3, "LCD-1"), (DUO_COVER, 1, "LCD"), (DUO_INNER_B, 3, "LCD-1"), (DUO_COVER_B, 1, "LCD")]
        {
            let d = parse_displays(text).unwrap();
            assert_eq!(d.displays.len(), 2);
            let a = d.active().expect("one active display");
            assert_eq!((a.display_id, a.name.as_deref()), (active_id, Some(active_name)));
        }
        let d = parse_displays(DUO_INNER).unwrap();
        assert_eq!(d.displays[1].bounds, Some(Size { width: 2007.0, height: 2853.0 }));
        assert_eq!(d.displays[1].origin, Some((0.0, 0.0)));
        assert_eq!(d.displays[1].point_scale, Some(3.0));
        assert_eq!(d.displays[1].type_kind.as_deref(), Some("integrated"));
        assert_eq!(d.displays[0].primary, Some(true));
        assert_eq!(d.device_orientation.as_deref(), Some("landscapeRight"));
    }

    #[test]
    fn a_lone_display_is_active_without_a_mark() {
        let d = parse_displays(DISPLAYS_PHONE).unwrap();
        assert_eq!(d.displays[0].active, None);
        assert_eq!(d.active().map(|a| a.display_id), Some(1));
        assert_eq!(d.backlight_state.as_deref(), Some("activeOn"));
    }

    #[test]
    fn two_displays_with_no_mark_have_no_active_one() {
        let mut d = parse_displays(DUO_INNER).unwrap();
        for x in &mut d.displays {
            x.active = None;
        }
        assert!(d.active().is_none());
    }

    #[test]
    fn lock_state_success_is_read_and_failure_is_not_a_state() {
        let ok = r#"{"info":{"commandType":"devicectl.device.info.lockState","outcome":"success"},
            "result":{"passcodeRequired":true,"unlockedSinceBoot":false}}"#;
        assert_eq!(parse_lock_state(ok).unwrap(), LockState { passcode_required: true, unlocked_since_boot: Some(false) });
        let open = ok.replace("true", "false").replace("\"unlockedSinceBoot\":false", "\"unlockedSinceBoot\":true");
        assert!(!parse_lock_state(&open).unwrap().passcode_required);
        let f = match parse_lock_state(LOCK_BOOTED).unwrap_err() {
            Error::Failed(f) => f,
            e => panic!("{e}"),
        };
        assert_eq!(f.code, 1001);
        assert_eq!(f.capability.as_deref(), Some("com.apple.coredevice.feature.getlockstate"));
    }

    #[test]
    fn failure_envelope_maps_by_code() {
        let f = parse_failure(LOCK_SHUTDOWN).unwrap();
        assert_eq!(f.domain.as_deref(), Some("com.apple.dt.CoreDeviceError"));
        assert_eq!(f.command.as_deref(), Some(INFO_LOCK_STATE));
        assert_eq!(f.description.as_deref(), Some("The capability “Get Lock State” is not supported by this device."));
        assert_eq!(f.class(), FailureClass::Unavailable);
        let gone = LOCK_SHUTDOWN.replace("1001", "1000");
        assert_eq!(parse_failure(&gone).unwrap().class(), FailureClass::NotFound);
        let other = LOCK_SHUTDOWN.replace("1001", "1234");
        assert_eq!(parse_failure(&other).unwrap().class(), FailureClass::Other);
        let foreign = LOCK_SHUTDOWN.replace("com.apple.dt.CoreDeviceError", "NSPOSIXErrorDomain");
        assert_eq!(parse_failure(&foreign).unwrap().class(), FailureClass::Other);
        assert!(parse_failure(LIST).is_none());
        assert!(parse_failure("not json").is_none());
    }

    #[test]
    fn a_missing_result_names_the_command() {
        let text = r#"{"info":{"commandType":"devicectl.list.devices","outcome":"success"}}"#;
        let e = parse_devices(text).unwrap_err();
        assert_eq!(e, Error::MissingResult { command: LIST_DEVICES.into() });
        assert!(e.to_string().contains("devicectl.list.devices"));
    }

    #[test]
    fn wrong_command_and_bad_shapes_are_errors() {
        assert!(matches!(parse_displays(LIST), Err(Error::Shape { .. })));
        assert!(matches!(parse_devices("["), Err(Error::Json(_))));
        let no_id = r#"{"info":{"outcome":"success"},"result":{"devices":[{}]}}"#;
        assert!(parse_devices(no_id).unwrap_err().to_string().contains("device 0"));
        let bad = r#"{"info":{"outcome":"success"},"result":{"displays":[{"displayId":1}]}}"#;
        assert!(parse_displays(bad).unwrap_err().to_string().contains("display 0"));
        let empty = r#"{"info":{"outcome":"success"},"result":{"displays":[]}}"#;
        assert!(parse_displays(empty).unwrap().displays.is_empty());
    }

    #[test]
    fn files_are_read() {
        let ok = r#"{"info":{"commandType":"devicectl.device.info.files","outcome":"success"},
            "result":{"files":[{"relativePath":"Documents/a.txt","size":12},{"name":"Library","isDirectory":true}]}}"#;
        let f = parse_files(ok).unwrap();
        assert_eq!(f[0], FileEntry { path: "Documents/a.txt".into(), size: Some(12), is_directory: None });
        assert_eq!(f[1].is_directory, Some(true));
    }

    #[test]
    fn display_of_a_failure_names_command_domain_and_code() {
        let s = parse_lock_state(LOCK_BOOTED).unwrap_err().to_string();
        assert!(s.contains("devicectl.device.info.lockState failed"), "{s}");
        assert!(s.contains("com.apple.dt.CoreDeviceError error 1001"), "{s}");
    }
}
