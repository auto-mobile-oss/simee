//! Device, runtime and device-type models, labeled with the platform that runs them.

use serde::{Deserialize, Serialize};

use crate::form_factor::{FormFactor, Kind};
use crate::platform::{Platform, SubPlatform};

/// Lifecycle state of a simulated device. Values match the service's raw state numbers.
/// Serialized with the same names `simctl list -j` uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum DeviceState {
    Creating,
    Shutdown,
    Booting,
    Booted,
    #[serde(rename = "Shutting Down")]
    ShuttingDown,
    Unknown,
}

impl DeviceState {
    /// Maps the service's raw state number.
    pub fn from_raw(raw: u64) -> Self {
        match raw {
            0 => Self::Creating,
            1 => Self::Shutdown,
            2 => Self::Booting,
            3 => Self::Booted,
            4 => Self::ShuttingDown,
            _ => Self::Unknown,
        }
    }

    /// Human-readable name, matching the service's own wording.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "Creating",
            Self::Shutdown => "Shutdown",
            Self::Booting => "Booting",
            Self::Booted => "Booted",
            Self::ShuttingDown => "Shutting Down",
            Self::Unknown => "Unknown",
        }
    }
}

/// Which emulator runs a booted Android device.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Runner {
    /// The SDK's own emulator.
    Stock,
    /// simee's `emu`.
    Simee,
}

impl Runner {
    /// `stock` or `simee`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Stock => "stock",
            Self::Simee => "simee",
        }
    }
}

/// One device: an Apple simulator device or an Android virtual device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub udid: String,
    pub name: String,
    pub state: DeviceState,
    pub runtime_id: String,
    pub device_type_id: String,
    pub available: bool,
    /// Which backend runs the device.
    pub platform: Platform,
    /// Phone, tablet, watch, ...; `None` when the device type isn't recognized.
    pub form_factor: Option<FormFactor>,
    /// iPadOS, watchOS, Wear OS, ...; `None` when the device type isn't recognized.
    pub sub_platform: Option<SubPlatform>,
    /// The emulator running an Android device (stock or simee's); `None` for a device that isn't
    /// running and for iOS.
    #[serde(default)]
    pub runner: Option<Runner>,
    /// A real phone or tablet, not an emulator or simulator. No backend sets it yet (the physical
    /// device kind is #2502's); `physical` in sim-api's table is what a call on one is checked
    /// against.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub physical: bool,
}

impl DeviceInfo {
    /// The validated platform and form factor, when known.
    pub fn kind(&self) -> Option<Kind> {
        Some(Kind {
            platform: self.platform,
            form_factor: self.form_factor?,
            sub_platform: self.sub_platform?,
            hardware: Default::default(),
        })
    }

    /// Sets the form factor and sub-platform from `kind` (the platform stays).
    pub fn with_kind(mut self, kind: Option<Kind>) -> Self {
        self.form_factor = kind.map(|k| k.form_factor);
        self.sub_platform = kind.map(|k| k.sub_platform);
        self
    }

    /// `iPadOS · Tablet`, or just the platform when the form factor is unknown.
    pub fn label(&self) -> String {
        self.kind().map_or_else(|| self.platform.label().to_owned(), |k| k.label())
    }
}

/// An installed OS runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeInfo {
    pub identifier: String,
    pub name: String,
    pub version: String,
    pub build: String,
    pub available: bool,
    pub platform: Platform,
    /// Why CoreSimulator can't use it (Apple's reason, `-[SimRuntime isAvailableWithError:]`);
    /// only on an unavailable runtime, and only when CoreSimulator gave one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_error: Option<String>,
    /// The next step for an unavailable runtime ([`crate::runtime_why::fix`]): an installed Xcode
    /// that runs it, a service restart for an image that isn't mounted, or a download.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub availability_fix: Option<String>,
    /// The identifiers of the device types the runtime runs, when it lists them
    /// (`supportedDeviceTypes`); empty when it doesn't (then it runs every type of its OS). A
    /// device-specific runtime (`iOS-27-2-iPhone19-4`) lists one. For picking a runtime
    /// ([`resolve_runtime`], [`default_runtime`], [`runtime_runs`]); in `runtimes`' output when
    /// listed, so a front end's picker (the desktop's New Device sheet) offers a device type only
    /// the runtimes that run it (#2893).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported_device_types: Vec<String>,
}

/// Whether `runtime` names one of the usable `runtimes`, by identifier or name (ignoring case):
/// the match `create` makes. A runtime the host lists as unavailable doesn't count.
pub fn runtime_installed(runtimes: &[RuntimeInfo], runtime: &str) -> bool {
    runtimes.iter().any(|r| r.available && runtime_is(r, runtime))
}

fn runtime_is(r: &RuntimeInfo, runtime: &str) -> bool {
    r.identifier.eq_ignore_ascii_case(runtime) || r.name.eq_ignore_ascii_case(runtime)
}

/// The OS a runtime reference names, lowercased: the leading word of `watchOS 26.0`, or the word
/// before the version in an identifier (`com.apple.CoreSimulator.SimRuntime.watchOS-26-0`).
fn runtime_family(runtime: &str) -> String {
    let tail = runtime.rsplit('.').next().unwrap_or(runtime);
    // An identifier's tail is `watchOS-26-0`; a name with a version (`watchOS 26.0`) has dots too,
    // so only a reference with no space is cut at its last dot.
    let word = if runtime.contains(char::is_whitespace) { runtime } else { tail };
    crate::form_factor::apple_os_alias(word.split(|c: char| c.is_whitespace() || c == '-').next().unwrap_or(""))
}

/// The numbers of a version: `26.5` and `iOS 26.5` are `[26, 5]`; `iOS-26-5` too.
fn version_numbers(s: &str) -> Vec<u64> {
    s.split(|c: char| !c.is_ascii_digit()).filter(|p| !p.is_empty()).filter_map(|p| p.parse().ok()).collect()
}

/// A runtime reference with no OS name: only digits and dots (`26.5`, `26`).
fn bare_version(q: &str) -> Option<Vec<u64>> {
    let q = q.trim();
    (!q.is_empty() && q.chars().all(|c| c.is_ascii_digit() || c == '.') && !q.starts_with('.') && !q.ends_with('.'))
        .then(|| version_numbers(q))
}

/// The usable runtime `query` names: an identifier or name (ignoring case), else a version prefix
/// of one OS: `iOS 26` is the newest `iOS 26.x`, and a bare `26.5` or `26` is the newest iOS runtime
/// of that version (`default_os` says which OS a bare number means). `None` when nothing matches.
///
/// When `device_type` (an identifier) is given, a runtime that runs it wins over one that doesn't,
/// and of two runtimes of one version the one that runs more device types wins: `27.2` is
/// `iOS-27-2`, not the device-specific `iOS-27-2-iPhone19-4` that shares its name and version
/// (#2854). When no match runs it, the pick is as without a device type, so `create` names the
/// types the runtime does run.
pub fn resolve_runtime<'a>(
    runtimes: &'a [RuntimeInfo],
    query: &str,
    default_os: &str,
    device_type: Option<&str>,
) -> Option<&'a RuntimeInfo> {
    device_type.and_then(|t| resolve_for(runtimes, query, default_os, Some(t))).or_else(|| resolve_for(runtimes, query, default_os, None))
}

/// The runtime a device-making call (`create`, `golden_ensure`) uses for `query`: `latest` (any
/// case) is [`default_runtime`] for the form factor and device type; anything else is
/// [`resolve_runtime`] (an identifier, a name, or a version, with the OS from `default_os`). The
/// one resolver both calls share, so they pick the same runtime (#4200). `Err` when nothing usable
/// matches ([`runtime_not_installed`]) or the match doesn't run `device_type`, which names the
/// device types the runtime does run.
pub fn pick_runtime<'a>(
    runtimes: &'a [RuntimeInfo],
    query: &str,
    default_os: &str,
    form_factor: Option<crate::form_factor::FormFactor>,
    device_type: Option<&str>,
) -> Result<&'a RuntimeInfo, String> {
    let found = if query.trim().eq_ignore_ascii_case("latest") {
        default_runtime(runtimes, form_factor, device_type)
    } else {
        resolve_runtime(runtimes, query, default_os, device_type)
    };
    let found = found.ok_or_else(|| runtime_not_installed(runtimes, query))?;
    if !runtime_runs(found, device_type) {
        return Err(format!(
            "no installed runtime named `{query}` runs the device type `{}`; {} ({}) runs only: {}",
            device_type.unwrap_or_default(),
            found.name,
            found.identifier,
            found.supported_device_types.join(", ")
        ));
    }
    Ok(found)
}

fn resolve_for<'a>(runtimes: &'a [RuntimeInfo], query: &str, default_os: &str, device_type: Option<&str>) -> Option<&'a RuntimeInfo> {
    let usable = || runtimes.iter().filter(|r| r.available);
    if let Some(r) = usable().find(|r| r.identifier.eq_ignore_ascii_case(query)) {
        return Some(r);
    }
    // A name can be shared (`iOS 27.2`), so a name match is ranked like a version match.
    if let Some(r) = usable().filter(|r| r.name.eq_ignore_ascii_case(query) && runtime_runs(r, device_type)).max_by_key(|r| rank(r)) {
        return Some(r);
    }
    let (os, want) = match bare_version(query) {
        Some(v) => (crate::form_factor::apple_os_alias(default_os), v),
        None => {
            let family = runtime_family(query);
            let digits = version_numbers(query);
            if family.is_empty() || digits.is_empty() {
                return None;
            }
            (family, digits)
        }
    };
    usable()
        .filter(|r| runtime_family(&r.name) == os || runtime_family(&r.identifier) == os)
        .filter(|r| {
            let have = runtime_version(r);
            have.len() >= want.len() && have[..want.len()] == want[..]
        })
        .filter(|r| runtime_runs(r, device_type))
        .max_by_key(|r| rank(r))
}

/// Whether runtime `r` runs device type `device_type` (an identifier): always when either is
/// unknown, as a runtime that lists no types runs every type of its OS.
pub fn runtime_runs(r: &RuntimeInfo, device_type: Option<&str>) -> bool {
    match device_type {
        Some(t) if !r.supported_device_types.is_empty() => r.supported_device_types.iter().any(|s| s.eq_ignore_ascii_case(t)),
        _ => true,
    }
}

/// A runtime's version, from its name (`iOS 27.2`): both iOS 27.2 runtimes, the general one and
/// the device-specific one, carry the same name and version string.
fn runtime_version(r: &RuntimeInfo) -> Vec<u64> {
    version_numbers(&r.name)
}

/// How runtimes of one OS rank: the newest version, then the one that runs the most device types
/// (one that lists none runs them all), so a device-specific runtime only wins when it is all
/// there is for a device type.
fn rank(r: &RuntimeInfo) -> (Vec<u64>, usize) {
    let breadth = if r.supported_device_types.is_empty() { usize::MAX } else { r.supported_device_types.len() };
    (runtime_version(r), breadth)
}

/// The newest usable runtime that runs `form_factor` devices: what `create` uses when the call
/// names none. With `device_type` (an identifier), the newest that runs it, when one does; of one
/// version, the runtime that runs the most device types ([`resolve_runtime`]).
pub fn default_runtime<'a>(
    runtimes: &'a [RuntimeInfo],
    form_factor: Option<crate::form_factor::FormFactor>,
    device_type: Option<&str>,
) -> Option<&'a RuntimeInfo> {
    let form_factor = form_factor.unwrap_or(crate::form_factor::FormFactor::Phone);
    let fitting =
        || runtimes.iter().filter(move |r| r.available && crate::form_factor::runtime_fits(Platform::Ios, form_factor, &r.identifier));
    device_type
        .and_then(|t| fitting().filter(|r| runtime_runs(r, Some(t))).max_by_key(|r| rank(r)))
        .or_else(|| fitting().max_by_key(|r| rank(r)))
}

/// The installed Android image `create` uses when the call names none: the newest one that fits
/// `form_factor` (a phone when unset), preferring the host's ABI.
pub fn default_system_image<'a>(
    images: &'a [RuntimeInfo],
    form_factor: Option<crate::form_factor::FormFactor>,
    host_abi: &str,
) -> Option<&'a RuntimeInfo> {
    let form_factor = form_factor.unwrap_or(crate::form_factor::FormFactor::Phone);
    images
        .iter()
        .filter(|r| r.available && crate::form_factor::runtime_fits(Platform::Android, form_factor, &r.identifier))
        .max_by(|a, b| crate::form_factor::runtime_order(Platform::Android, &a.identifier, &b.identifier, host_abi))
}

/// The error for a `create` that named no system image when none fits: lists the installed ones
/// and gives the `emu -provision` command for one (the tag the form factor needs, the host's ABI).
pub fn no_default_system_image(images: &[RuntimeInfo], form_factor: Option<crate::form_factor::FormFactor>) -> String {
    use crate::form_factor::FormFactor;
    let list =
        if images.is_empty() { "none".to_owned() } else { images.iter().map(|r| r.identifier.as_str()).collect::<Vec<_>>().join(", ") };
    let tag = match form_factor.unwrap_or(FormFactor::Phone) {
        FormFactor::Watch => " -tag android-wear",
        FormFactor::Tv => " -tag android-tv",
        FormFactor::Auto => " -tag android-automotive",
        _ => "",
    };
    format!(
        "`create` on Android needs a `system_image` and none installed fits; installed: {list}. \
         `emu -provision 36{tag} -abi {}` installs one (`emu -list-images` lists what can be installed)",
        crate::form_factor::host_abi()
    )
}

/// The device types of `types` that `runtime` (an identifier) can run: those whose form factor
/// fits its OS (an iOS runtime runs iPhone, iPad and the Duo; not Apple TV, Watch or Vision Pro).
/// A type of an unknown family fits no runtime.
pub fn device_types_for_runtime<'a>(types: &'a [DeviceTypeInfo], runtime: &str) -> Vec<&'a DeviceTypeInfo> {
    types.iter().filter(|t| t.form_factor.is_some_and(|f| crate::form_factor::runtime_fits(Platform::Ios, f, runtime))).collect()
}

/// The error for a runtime that isn't usable (`create` with `watchOS 26.0`): it names the
/// runtime, lists the usable ones of the same OS (`watchOS`, from a name or an identifier) or all
/// of them when none shares it, marks the unavailable ones of that OS and says where runtimes
/// come from.
pub fn runtime_not_installed(runtimes: &[RuntimeInfo], runtime: &str) -> String {
    let family = runtime_family(runtime);
    let of_family = |r: &&RuntimeInfo| !family.is_empty() && r.name.to_ascii_lowercase().starts_with(&family);
    let usable: Vec<&RuntimeInfo> = runtimes.iter().filter(|r| r.available).collect();
    let same: Vec<&RuntimeInfo> = usable.iter().copied().filter(of_family).collect();
    let (shown, scope) = if same.is_empty() { (usable, "installed runtimes") } else { (same, "installed runtimes for that platform") };
    let mut items: Vec<String> = shown.iter().map(|r| format!("{} ({})", r.name, r.identifier)).collect();
    items.extend(runtimes.iter().filter(|r| !r.available).filter(of_family).map(crate::runtime_why::describe));
    let list = if items.is_empty() { "none".to_owned() } else { items.join(", ") };
    let why =
        if runtimes.iter().any(|r| !r.available && runtime_is(r, runtime)) { "is installed but unavailable" } else { "isn't installed" };
    format!(
        "the runtime `{runtime}` {why}; {scope}: {list}. `simee runtimes` lists them; `simee tooling setup` or Xcode's Settings > Components downloads one"
    )
}

/// The error for a device type `create` can't use on a runtime: names it and lists the types
/// that are available (`offered`, the runtime's own list, or every known type).
pub fn device_type_unavailable(offered: &[DeviceTypeInfo], device_type: &str, runtime: &str) -> String {
    let mut names: Vec<&str> = offered.iter().map(|t| t.name.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    let list = if names.is_empty() { "none".to_owned() } else { names.join(", ") };
    format!(
        "the device type `{device_type}` isn't available for {runtime}; available device types: {list}. `simee device-types` lists them"
    )
}

/// A device model (hardware profile).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceTypeInfo {
    pub identifier: String,
    pub name: String,
    pub model: String,
    pub product_family: String,
    /// Main screen size in pixels.
    pub screen_width: f64,
    pub screen_height: f64,
    pub screen_scale: f64,
    pub platform: Platform,
    /// From the product family; `None` for families this crate doesn't know.
    pub form_factor: Option<FormFactor>,
}

/// iOS privacy services by simee's short names, each with the service identifier handed to the
/// device's privacy call (`setPrivacyAccessForService:`). Most are TCC services
/// (`kTCCService…`); location isn't one on iOS: like `xcrun simctl privacy`, it goes through
/// locationd under CoreLocation's names `__CoreLocationWhenInUse` and `__CoreLocationAlways`.
/// Nor are notifications ([`NOTIFICATIONS_SERVICE`]), which that call doesn't take.
pub const PRIVACY_SERVICES: &[(&str, &str)] = &[
    ("all", "kTCCServiceAll"),
    ("calendar", "kTCCServiceCalendar"),
    ("contacts", "kTCCServiceAddressBook"),
    ("contacts-limited", "kTCCServiceContactsLimited"),
    ("location", "__CoreLocationWhenInUse"),
    ("location-always", "__CoreLocationAlways"),
    ("photos", "kTCCServicePhotos"),
    ("photos-add", "kTCCServicePhotosAdd"),
    ("media-library", "kTCCServiceMediaLibrary"),
    ("microphone", "kTCCServiceMicrophone"),
    ("camera", "kTCCServiceCamera"),
    ("motion", "kTCCServiceMotion"),
    ("reminders", "kTCCServiceReminders"),
    ("siri", "kTCCServiceSiri"),
    ("speech", "kTCCServiceSpeechRecognition"),
    ("bluetooth", "kTCCServiceBluetoothAlways"),
    ("focus", "kTCCServiceFocusStatus"),
    ("notifications", NOTIFICATIONS_SERVICE),
];

/// The notification permission's identifier: neither TCC nor locationd has it, SpringBoard's
/// BulletinBoard server does (`sim_ios_guest::ios_notification_settings`).
pub const NOTIFICATIONS_SERVICE: &str = "BulletinBoard";

/// Maps a short privacy service name (`photos`, `camera`, `location`, ...) to the service
/// identifier the device's privacy call takes. Identifiers that already start with
/// `kTCCService` or `__CoreLocation` pass through unchanged.
pub fn privacy_service(name: &str) -> Option<String> {
    if name.starts_with("kTCCService") || name.starts_with("__CoreLocation") {
        return Some(name.to_owned());
    }
    PRIVACY_SERVICES.iter().find(|(short, _)| *short == name).map(|(_, id)| (*id).to_owned())
}

/// The error for a privacy service name [`privacy_service`] doesn't know: names it and lists
/// the short names it takes.
pub fn unknown_privacy_service(name: &str) -> String {
    let names: Vec<&str> = PRIVACY_SERVICES.iter().map(|(short, _)| *short).collect();
    format!("unknown privacy service `{name}` ({} or a kTCCService identifier)", names.join(", "))
}

/// A `privacy` call's action, on both platforms (#2470): `grant` and `revoke` as they always
/// were; `deny` leaves the permission denied with no prompt (Android's `user-fixed` flag, iOS's
/// TCC `denied`); `reset` returns it to not determined, so the app's next request prompts; `read`
/// changes nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivacyAction {
    Grant,
    Revoke,
    Deny,
    Reset,
    Read,
}

impl PrivacyAction {
    pub fn parse(word: &str) -> Result<PrivacyAction, String> {
        Ok(match word {
            "grant" => PrivacyAction::Grant,
            "revoke" => PrivacyAction::Revoke,
            "deny" => PrivacyAction::Deny,
            "reset" => PrivacyAction::Reset,
            "read" => PrivacyAction::Read,
            other => return Err(format!("unknown action `{other}` (grant, revoke, deny, reset or read)")),
        })
    }

    pub fn as_str(self) -> &'static str {
        match self {
            PrivacyAction::Grant => "grant",
            PrivacyAction::Revoke => "revoke",
            PrivacyAction::Deny => "deny",
            PrivacyAction::Reset => "reset",
            PrivacyAction::Read => "read",
        }
    }

    /// The state a permission this action changed reads as afterwards; `None` for a read, and for
    /// `revoke`, which reads denied on iOS and not determined on Android (a bare `pm revoke`).
    pub fn expected(self) -> Option<PrivacyState> {
        match self {
            PrivacyAction::Grant => Some(PrivacyState::Granted),
            PrivacyAction::Deny => Some(PrivacyState::Denied),
            PrivacyAction::Reset => Some(PrivacyState::NotDetermined),
            PrivacyAction::Revoke | PrivacyAction::Read => None,
        }
    }
}

/// One permission's state as `privacy` reads it back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivacyState {
    Granted,
    Denied,
    /// iOS's limited access (photos, contacts).
    Limited,
    /// iOS's notifications without a prompt: delivered to Notification Center only, in silence.
    Provisional,
    /// An App Clip's notifications, for some hours.
    Ephemeral,
    /// Never decided, or reset: the app's next request prompts.
    NotDetermined,
}

impl PrivacyState {
    pub fn as_str(self) -> &'static str {
        match self {
            PrivacyState::Granted => "granted",
            PrivacyState::Denied => "denied",
            PrivacyState::Limited => "limited",
            PrivacyState::Provisional => "provisional",
            PrivacyState::Ephemeral => "ephemeral",
            PrivacyState::NotDetermined => "not_determined",
        }
    }
}

/// `privacy`'s top-level `granted`: a grant that read back as it should is, and a read is when every
/// state it answers with is granted. The other actions leave nothing granted.
pub fn privacy_granted<'a>(action: PrivacyAction, states: impl IntoIterator<Item = &'a str>) -> bool {
    let mut states = states.into_iter().peekable();
    match action {
        PrivacyAction::Grant => true,
        PrivacyAction::Read => states.peek().is_some() && states.all(|s| s == PrivacyState::Granted.as_str()),
        _ => false,
    }
}

/// A TCC `access` row's `auth_value` as a state (0 denied, 1 unknown, 2 allowed, 3 limited); no
/// row is not determined.
pub fn tcc_state(auth_value: Option<i64>) -> PrivacyState {
    match auth_value {
        Some(0) => PrivacyState::Denied,
        Some(2) => PrivacyState::Granted,
        Some(3) => PrivacyState::Limited,
        _ => PrivacyState::NotDetermined,
    }
}

/// Location's state from locationd's `clients.plist` entry for the app (`Authorization`: 1
/// denied, 2 when in use, 4 always; no key, or 0, not determined). `always` asks after
/// `location-always`, which when-in-use access holds only in part ([`PrivacyState::Limited`]).
pub fn location_state(always: bool, authorization: Option<i64>) -> PrivacyState {
    match authorization {
        Some(1) => PrivacyState::Denied,
        Some(4) => PrivacyState::Granted,
        Some(2) if always => PrivacyState::Limited,
        Some(2) => PrivacyState::Granted,
        _ => PrivacyState::NotDetermined,
    }
}

/// The key locationd's `clients.plist` files an app under.
pub fn location_client_key(bundle_id: &str) -> String {
    format!("i{bundle_id}:")
}

/// simee's short name for a privacy service identifier, the reverse of [`privacy_service`];
/// `None` for an identifier it has no name for, and for `kTCCServiceAll`.
pub fn privacy_service_name(id: &str) -> Option<&'static str> {
    PRIVACY_SERVICES.iter().find(|(short, full)| *full == id && *short != "all").map(|(short, _)| *short)
}

/// The named services that are TCC rows (short name, `kTCCService…`): every one but `all`, the two
/// CoreLocation names, which locationd keeps, and notifications.
pub fn tcc_services() -> Vec<(&'static str, &'static str)> {
    PRIVACY_SERVICES.iter().filter(|(short, id)| *short != "all" && id.starts_with("kTCCService")).copied().collect()
}

/// How a user-supplied device reference matched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Selection {
    One(usize),
    None,
    Ambiguous,
}

/// Resolves `query` against devices: exact UDID (case-insensitive) first, then `booted` (the only
/// booted device), then exact name. A name shared by several devices prefers the single booted one.
pub fn select(devices: &[DeviceInfo], query: &str) -> Selection {
    if let Some(i) = devices.iter().position(|d| d.udid.eq_ignore_ascii_case(query)) {
        return Selection::One(i);
    }
    let pick = |mut it: Box<dyn Iterator<Item = usize> + '_>| match (it.next(), it.next()) {
        (Some(i), None) => Selection::One(i),
        (None, _) => Selection::None,
        _ => Selection::Ambiguous,
    };
    let booted = |d: &DeviceInfo| d.state == DeviceState::Booted;
    if query.eq_ignore_ascii_case("booted") {
        return pick(Box::new(devices.iter().enumerate().filter(|(_, d)| booted(d)).map(|(i, _)| i)));
    }
    let named = |d: &DeviceInfo| d.name == query;
    match pick(Box::new(devices.iter().enumerate().filter(|(_, d)| named(d)).map(|(i, _)| i))) {
        Selection::Ambiguous => {
            pick(Box::new(devices.iter().enumerate().filter(|(_, d)| named(d) && booted(d)).map(|(i, _)| i))).or_ambiguous()
        }
        other => other,
    }
}

/// The error for a `query` [`select`] found ambiguous among `devices`: what to give instead (`fix`)
/// and the devices to choose between, by id, name, platform and state (#4785). Those are the ones
/// `select` weighed: the booted devices for `booted`, else the devices of that name, narrowed to
/// the booted ones when several are.
pub fn ambiguous(devices: &[DeviceInfo], query: &str, fix: &str) -> String {
    let any = query.eq_ignore_ascii_case("booted");
    let named: Vec<&DeviceInfo> = devices.iter().filter(|d| any || d.name == query).collect();
    let booted: Vec<&DeviceInfo> = named.iter().copied().filter(|d| d.state == DeviceState::Booted).collect();
    let mut rows: Vec<String> = if any || booted.len() > 1 { booted } else { named }
        .iter()
        .map(|d| format!("{} ({}, {}, {})", d.udid, d.name, d.platform.label(), d.state.as_str()))
        .collect();
    rows.sort();
    format!("`{query}` matches several devices; use {fix}: {}", rows.join("; "))
}

/// Whether `query` is an adb emulator serial, `emulator-<console port>` (case-insensitive, port
/// digits only).
pub fn is_emulator_serial(query: &str) -> bool {
    query
        .get(..9)
        .zip(query.get(9..))
        .is_some_and(|(head, port)| head.eq_ignore_ascii_case("emulator-") && !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

/// Resolves an adb serial against the running emulators, given as `(AVD name, serial)` pairs.
/// `None` when `query` isn't a serial; `Some(Ok(avd))` when a running instance has that console
/// port; `Some(Err)` for a serial no instance has, listing the running ones.
pub fn resolve_serial(running: &[(String, String)], query: &str) -> Option<Result<String, String>> {
    if !is_emulator_serial(query) {
        return None;
    }
    if let Some((avd, _)) = running.iter().find(|(_, serial)| serial.eq_ignore_ascii_case(query)) {
        return Some(Ok(avd.clone()));
    }
    let list = if running.is_empty() {
        "no emulator is running".to_owned()
    } else {
        let all: Vec<String> = running.iter().map(|(avd, serial)| format!("{serial} ({avd})")).collect();
        format!("running: {}", all.join(", "))
    };
    Some(Err(format!("no running emulator has the adb serial `{query}`; {list}")))
}

/// Resolves `query` against devices by every identifier a device has, for a front end that names
/// one device (the desktop's `SIMEE_DEVICE`): its UDID (an Android device's is its AVD name), then
/// `booted` (the first booted device, since one is shown), then its display name, then the adb
/// serial of a running emulator in `running` (AVD name, serial). A name wins over a serial, as in
/// [`select`]: an AVD named `emulator-5554` is that AVD. `Err` says why nothing was picked: no
/// match (naming what was tried), several devices with that name, or a serial no emulator has.
pub fn select_any(devices: &[DeviceInfo], running: &[(String, String)], query: &str) -> Result<usize, String> {
    if query.eq_ignore_ascii_case("booted") {
        return devices.iter().position(|d| d.state == DeviceState::Booted).ok_or_else(|| "no device is booted".to_owned());
    }
    match select(devices, query) {
        Selection::One(i) => return Ok(i),
        Selection::Ambiguous => {
            let udids: Vec<&str> = devices.iter().filter(|d| d.name == query).map(|d| d.udid.as_str()).collect();
            return Err(format!("{} devices are named `{query}`; name one by its UDID: {}", udids.len(), udids.join(", ")));
        }
        Selection::None => {}
    }
    match resolve_serial(running, query) {
        Some(Ok(avd)) => devices
            .iter()
            .position(|d| d.platform == Platform::Android && d.udid == avd)
            .ok_or_else(|| format!("`{query}` is the emulator running the AVD `{avd}`, which isn't listed")),
        Some(Err(e)) => Err(e),
        None => Err(format!(
            "nothing listed has the UDID, AVD name or name `{query}` (of adb serials only a running emulator's `emulator-<port>` is matched)"
        )),
    }
}

/// Whether `query` has a simulator UDID's shape (8-4-4-4-12 hex digits): it selects that device
/// before any name (see [`select`]), so callers can key per-device state by it without a lookup.
pub fn is_udid(query: &str) -> bool {
    let groups: Vec<&str> = query.split('-').collect();
    groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, len)| g.len() == len && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// The longest device name `rename` accepts, in characters.
pub const NAME_MAX: usize = 100;

/// Words a device reference means by themselves, never a device's name: `booted` is the running
/// device ([`select`], `methods::resolve`).
pub const RESERVED_NAMES: &[&str] = &["booted"];

/// Whether `c` is a control character (Unicode Cc) or draws as nothing or reorders text: a format
/// character (Cf: a zero-width space, a bidi override), a line or paragraph separator (Zl, Zp) or
/// a variation selector. A name with one looks like another that doesn't.
pub fn invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{ad}'
                | '\u{600}'..='\u{605}'
                | '\u{61c}'
                | '\u{6dd}'
                | '\u{70f}'
                | '\u{890}'..='\u{891}'
                | '\u{8e2}'
                | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}'
                | '\u{2028}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}'
                | '\u{fe00}'..='\u{fe0f}'
                | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}'
                | '\u{110bd}'
                | '\u{110cd}'
                | '\u{13430}'..='\u{1343f}'
                | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}'
                | '\u{e0001}'
                | '\u{e0020}'..='\u{e007f}'
                | '\u{e0100}'..='\u{e01ef}'
        )
}

/// The name `rename` gives a device: `name` trimmed, once it is checked. Refused when it is empty,
/// longer than [`NAME_MAX`], holds a control, format or separator character ([`invisible`]), is a
/// [`RESERVED_NAMES`] word, has a simulator UDID's shape ([`is_udid`]), is the id of any device in
/// `ids` other than `this` (ignoring case: lookup tries ids before names, so such a name would
/// steer later calls to the wrong device; pass the ids of both platforms), or another of `peers`
/// (the devices of the same platform and set, as `(udid, name)`; the renamed device's own entry,
/// `this`, never conflicts) already has it, ignoring case: the error names that device.
pub fn checked_name<'a>(
    name: &str,
    this: &str,
    peers: impl IntoIterator<Item = (&'a str, &'a str)>,
    ids: impl IntoIterator<Item = &'a str>,
) -> Result<String, String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("the name is empty".into());
    }
    if name.chars().count() > NAME_MAX {
        return Err(format!("the name is longer than {NAME_MAX} characters"));
    }
    if name.chars().any(invisible) {
        return Err(
            "the name has a control, format or invisible character (a newline, tab, escape, zero-width space or bidi override)".into()
        );
    }
    if let Some(word) = RESERVED_NAMES.iter().find(|w| w.eq_ignore_ascii_case(name)) {
        return Err(format!("`{word}` is reserved: it names the running device in a device reference"));
    }
    if is_udid(name) {
        return Err("the name has a simulator UDID's shape, which a device reference reads as that UDID".into());
    }
    let id_clash = |id: &str| format!("`{id}` is a device's id, and a device reference tries ids before names");
    if let Some(id) = ids.into_iter().find(|id| !id.eq_ignore_ascii_case(this) && id.eq_ignore_ascii_case(name)) {
        return Err(id_clash(id));
    }
    let lower = name.to_lowercase();
    for (udid, other) in peers {
        if udid.eq_ignore_ascii_case(this) {
            continue;
        }
        if udid.eq_ignore_ascii_case(name) {
            return Err(id_clash(udid));
        }
        if other.to_lowercase() == lower {
            return Err(format!("a device is already named `{other}` ({udid}); names are unique per platform, ignoring case"));
        }
    }
    Ok(name.to_owned())
}

/// The environment variable that names the iOS device set a call uses when it names none (#409).
pub const DEVICE_SET_ENV: &str = "SIMEE_IOS_DEVICE_SET";

/// The CoreSimulator device set a call uses (#409): the directory `param` (a call's `set`) names,
/// else the one `env` ([`DEVICE_SET_ENV`]) names, else `None`, the default set
/// (`~/Library/Developer/CoreSimulator/Devices`, the one Simulator.app shows). An empty `param`
/// is the default set even when `env` names another; an empty `env` names none. A set is an
/// absolute path (the service resolves it, not the caller's working directory), written plainly
/// (no trailing, doubled or `.` slashes, `..` applied) so that one set has one name.
pub fn device_set(param: Option<&str>, env: Option<&str>) -> Result<Option<String>, String> {
    let (path, from) = match (param, env) {
        (Some(""), _) | (None, None | Some("")) => return Ok(None),
        (Some(path), _) => (path, "set"),
        (None, Some(path)) => (path, DEVICE_SET_ENV),
    };
    if !path.starts_with('/') {
        return Err(format!("{from} must be an absolute path to a device set's directory, not `{path}`"));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    match parts.is_empty() {
        true => Err(format!("{from} must be a device set's own directory, not `{path}`")),
        false => Ok(Some(format!("/{}", parts.join("/")))),
    }
}

/// Why a call that needs a device, or somewhere to keep one, refuses the set `path` that isn't there.
pub fn missing_device_set(path: &str) -> String {
    format!("the device set {path} doesn't exist: `create` a device in it to make it")
}

/// Whether `set` is the host's default device set, `<home>/Library/Developer/CoreSimulator/Devices`
/// (#4172): the one a call names by leaving `set` out, so it is never a custom set to record or to
/// ask `links` about separately.
pub fn is_default_device_set(set: &std::path::Path, home: Option<&std::path::Path>) -> bool {
    home.is_some_and(|h| set == h.join("Library/Developer/CoreSimulator/Devices"))
}

/// Where a device lookup looked: what `explain_no_match` says when it found nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Searched<'a> {
    /// The call's `platform`, if it named one; both platforms otherwise.
    pub platform: Option<Platform>,
    /// The iOS device set the call used (a directory), `None` for the default set.
    pub ios_set: Option<&'a str>,
    /// The set the server itself runs in (its `--set` or `$SIMEE_IOS_DEVICE_SET`), `None` for none.
    pub server_set: Option<&'a str>,
    /// The AVD home the Android lookup searched (`ANDROID_AVD_HOME`, else `~/.android/avd`).
    pub avd_home: Option<&'a str>,
}

/// `error` (a `` no device matches `<query>` `` answer) with where the lookup looked: the platforms
/// and, for iOS, the device set (the default one, or its directory); and, when the server runs in
/// another set than the call used, the `--set` that would search it (#1791). Any other message
/// (or one already saying) is returned unchanged.
pub fn explain_no_match(error: &str, searched: &Searched) -> String {
    if !error.starts_with("no device matches `") || !error.ends_with('`') {
        return error.to_owned();
    }
    let ios = match searched.ios_set {
        Some(dir) => format!("the iOS device set `{dir}`"),
        None => "the iOS default device set".to_owned(),
    };
    let avds = match searched.avd_home {
        Some(home) => format!("the Android AVDs in `{home}`"),
        None => "the Android AVDs".to_owned(),
    };
    let places = match searched.platform {
        Some(Platform::Ios) => ios,
        Some(Platform::Android) => avds.clone(),
        None => format!("{ios} and {avds}"),
    };
    let mut out = format!("{error} (searched {places})");
    if searched.platform != Some(Platform::Android)
        && let Some(server) = searched.server_set
        && searched.ios_set != Some(server)
    {
        out.push_str(&format!("; this server runs in the device set `{server}`: pass `--set {server}` (`set` in the API) to search it"));
    }
    out
}

impl Selection {
    fn or_ambiguous(self) -> Self {
        if self == Self::None { Self::Ambiguous } else { self }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_default_device_set_is_under_home_and_nothing_else_is() {
        use std::path::Path;
        let home = Path::new("/Users/me");
        let default = Path::new("/Users/me/Library/Developer/CoreSimulator/Devices");
        assert!(is_default_device_set(default, Some(home)));
        assert!(!is_default_device_set(default, None));
        assert!(!is_default_device_set(Path::new("/farm/sims"), Some(home)));
        assert!(!is_default_device_set(Path::new("/Users/me/Library/Developer/CoreSimulator/Devices/UDID"), Some(home)));
    }

    fn rt(name: &str, id: &str, available: bool) -> RuntimeInfo {
        RuntimeInfo {
            identifier: id.into(),
            name: name.into(),
            version: "1".into(),
            build: "b".into(),
            available,
            platform: Platform::Ios,
            availability_error: None,
            availability_fix: None,
            supported_device_types: Vec::new(),
        }
    }

    #[test]
    fn a_missing_runtime_is_named_and_the_same_os_is_listed() {
        let all = [
            rt("iOS 26.0", "com.apple.CoreSimulator.SimRuntime.iOS-26-0", true),
            rt("watchOS 11.0", "com.apple.CoreSimulator.SimRuntime.watchOS-11-0", true),
            rt("watchOS 10.0", "com.apple.CoreSimulator.SimRuntime.watchOS-10-0", false),
        ];
        assert!(runtime_installed(&all, "WATCHOS 11.0") && runtime_installed(&all, "com.apple.CoreSimulator.SimRuntime.iOS-26-0"));
        assert!(!runtime_installed(&all, "watchOS 26.0") && !runtime_installed(&all, "watchOS 10.0"));
        let e = runtime_not_installed(&all, "watchOS 26.0");
        assert!(e.starts_with("the runtime `watchOS 26.0` isn't installed; installed runtimes for that platform: watchOS 11.0"), "{e}");
        assert!(!e.contains("iOS 26.0"), "{e}");
        assert!(e.contains("watchOS 10.0 (com.apple.CoreSimulator.SimRuntime.watchOS-10-0) [unavailable:"), "{e}");
        assert!(e.contains("simee tooling setup"), "{e}");
    }

    #[test]
    fn an_identifier_keeps_the_platform_filter() {
        let all = [
            rt("iOS 26.0", "com.apple.CoreSimulator.SimRuntime.iOS-26-0", true),
            rt("watchOS 11.0", "com.apple.CoreSimulator.SimRuntime.watchOS-11-0", true),
        ];
        let e = runtime_not_installed(&all, "com.apple.CoreSimulator.SimRuntime.watchOS-26-0");
        assert!(e.contains("for that platform: watchOS 11.0") && !e.contains("iOS 26.0"), "{e}");
        assert_eq!(runtime_family("watchOS 26.0"), "watchos");
        assert_eq!(runtime_family("tvOS-26"), "tvos");
        let vision = [rt("visionOS 26.0", "com.apple.CoreSimulator.SimRuntime.xrOS-26-0", true), rt("iOS 26.0", "id.ios", true)];
        let e = runtime_not_installed(&vision, "com.apple.CoreSimulator.SimRuntime.xrOS-26-5");
        assert!(e.contains("for that platform: visionOS 26.0") && !e.contains("iOS 26.0 (id.ios)"), "{e}");
    }

    #[test]
    fn an_unavailable_runtime_is_said_to_be_unavailable() {
        let all = [rt("watchOS 10.0", "id.watch10", false), rt("iOS 26.0", "id.ios", true)];
        assert!(!runtime_installed(&all, "watchOS 10.0"));
        let e = runtime_not_installed(&all, "watchOS 10.0");
        assert!(e.contains("is installed but unavailable") && e.contains("watchOS 10.0 (id.watch10) [unavailable:"), "{e}");
        assert!(e.contains("installed runtimes: iOS 26.0 (id.ios), watchOS 10.0"), "{e}");
    }

    #[test]
    fn a_runtime_runs_only_its_own_families_device_types() {
        let t = |n: &str, f: Option<FormFactor>| DeviceTypeInfo {
            identifier: format!("id.{n}"),
            name: n.into(),
            model: String::new(),
            product_family: String::new(),
            screen_width: 0.0,
            screen_height: 0.0,
            screen_scale: 0.0,
            platform: Platform::Ios,
            form_factor: f,
        };
        let all = [
            t("iPhone 17", Some(FormFactor::Phone)),
            t("iPad Pro", Some(FormFactor::Tablet)),
            t("Apple TV", Some(FormFactor::Tv)),
            t("Apple Watch", Some(FormFactor::Watch)),
            t("Apple Vision Pro", Some(FormFactor::Vision)),
            t("Mystery", None),
        ];
        let names = |rt: &str| device_types_for_runtime(&all, rt).iter().map(|t| t.name.clone()).collect::<Vec<_>>();
        assert_eq!(names("com.apple.CoreSimulator.SimRuntime.iOS-26-5"), ["iPhone 17", "iPad Pro"]);
        assert_eq!(names("com.apple.CoreSimulator.SimRuntime.tvOS-26-0"), ["Apple TV"]);
        assert_eq!(names("com.apple.CoreSimulator.SimRuntime.xrOS-26-0"), ["Apple Vision Pro"]);
    }

    #[test]
    fn an_unknown_device_type_lists_the_available_ones() {
        let t = |n: &str| DeviceTypeInfo {
            identifier: format!("id.{n}"),
            name: n.into(),
            model: String::new(),
            product_family: String::new(),
            screen_width: 0.0,
            screen_height: 0.0,
            screen_scale: 0.0,
            platform: Platform::Ios,
            form_factor: None,
        };
        let e = device_type_unavailable(&[t("iPhone 17"), t("iPad Pro"), t("iPhone 17")], "iPhone 99", "iOS 26.0");
        assert_eq!(
            e,
            "the device type `iPhone 99` isn't available for iOS 26.0; available device types: iPad Pro, iPhone 17. `simee device-types` lists them"
        );
        assert!(device_type_unavailable(&[], "x", "iOS 1").contains("types: none."));
    }

    #[test]
    fn a_missing_runtime_with_no_same_os_lists_all_or_none() {
        let all = [rt("iOS 26.0", "id.ios", true)];
        let e = runtime_not_installed(&all, "tvOS 26.0");
        assert!(e.contains("installed runtimes: iOS 26.0 (id.ios)"), "{e}");
        assert!(runtime_not_installed(&[], "tvOS 26.0").contains("installed runtimes: none"));
    }

    #[test]
    fn an_adb_serial_resolves_to_its_running_avd() {
        let running = vec![("lane-1".to_owned(), "emulator-5730".to_owned()), ("Pixel_9".to_owned(), "emulator-5554".to_owned())];
        assert_eq!(resolve_serial(&running, "emulator-5730"), Some(Ok("lane-1".into())));
        assert_eq!(resolve_serial(&running, "Emulator-5554"), Some(Ok("Pixel_9".into())));
        let e = resolve_serial(&running, "emulator-5556").expect("a serial").expect_err("unknown");
        assert!(e.contains("emulator-5730 (lane-1)") && e.contains("emulator-5554 (Pixel_9)"), "{e}");
        let none = resolve_serial(&[], "emulator-5556").expect("a serial").expect_err("none running");
        assert!(none.contains("no emulator is running"), "{none}");
    }

    #[test]
    fn only_emulator_dash_digits_is_a_serial() {
        assert!(is_emulator_serial("emulator-5554"));
        for no in ["emulator-", "emulator-55a4", "emulator5554", "booted", "lane-smoke-1", "emulator-5554 ", "ünicode-5554", ""] {
            assert!(!is_emulator_serial(no), "{no:?}");
            assert_eq!(resolve_serial(&[], no), None, "{no:?}");
        }
    }

    #[test]
    fn a_new_name_is_trimmed_and_checked() {
        let peers = [("A", "Pixel 9"), ("B", "iPhone")];
        assert_eq!(checked_name("  Work  ", "A", peers, []), Ok("Work".into()));
        assert_eq!(checked_name("pixel 9", "A", peers, []), Ok("pixel 9".into()), "its own name, in another case");
        let dup = checked_name("PIXEL 9", "B", peers, []).expect_err("duplicate");
        assert!(dup.contains("Pixel 9") && dup.contains('A'), "{dup}");
        for bad in ["", "   ", "a\nb", "a\tb", "\u{1b}[0m"] {
            assert!(checked_name(bad, "A", peers, []).is_err(), "{bad:?}");
        }
        assert!(checked_name(&"x".repeat(NAME_MAX), "A", peers, []).is_ok());
        assert!(checked_name(&"x".repeat(NAME_MAX + 1), "A", peers, []).is_err());
    }

    #[test]
    fn invisible_and_bidi_characters_are_refused() {
        let peers = [("A", "Pixel 9")];
        for bad in
            ["Pixel\u{200b} 9", "a\u{202e}b", "a\u{2028}b", "a\u{2029}b", "a\u{feff}", "a\u{ad}b", "a\u{200d}b", "a\u{fe0f}", "a\u{e0041}"]
        {
            let e = checked_name(bad, "B", peers, []).expect_err(bad);
            assert!(e.contains("invisible"), "{bad:?}: {e}");
        }
        assert_eq!(checked_name("Pixel 9 \u{e9}", "B", peers, []), Ok("Pixel 9 \u{e9}".into()), "letters and accents are names");
    }

    #[test]
    fn a_name_is_never_another_devices_id_or_a_reserved_word() {
        let peers = [("phone", "Work Phone"), ("tablet", "Tablet"), ("8B529975-BB5F-4ED5-8309-0FF04764BAE6", "iPhone")];
        let e = checked_name("PHONE", "tablet", peers, []).expect_err("a peer's id");
        assert!(e.contains("device's id"), "{e}");
        let e = checked_name("8b529975-bb5f-4ed5-8309-0ff04764bae6", "tablet", peers, []).expect_err("a peer's udid");
        assert!(e.contains("UDID") || e.contains("device's id"), "{e}");
        let e = checked_name("pixel_9", "tablet", peers, ["pixel_9"]).expect_err("an id elsewhere");
        assert!(e.contains("`pixel_9` is a device's id"), "{e}");
        let e = checked_name("00000000-0000-0000-0000-000000000000", "tablet", peers, []).expect_err("udid shape");
        assert!(e.contains("UDID"), "{e}");
        for word in ["booted", "Booted", " BOOTED "] {
            let e = checked_name(word, "tablet", peers, []).expect_err(word);
            assert!(e.contains("reserved"), "{e}");
        }
        assert_eq!(checked_name("tablet", "tablet", peers, ["tablet"]), Ok("tablet".into()), "its own id is its default name");
        assert_eq!(checked_name("Work Phone 2", "tablet", peers, ["pixel_9"]), Ok("Work Phone 2".into()));
    }

    use super::*;

    #[test]
    fn device_set_prefers_the_param_then_the_environment_then_the_default() {
        // The default: no param and no environment (or an empty one) is the default set.
        assert_eq!(device_set(None, None), Ok(None));
        assert_eq!(device_set(None, Some("")), Ok(None));
        // The environment names the set when the call doesn't.
        assert_eq!(device_set(None, Some("/farm/set")), Ok(Some("/farm/set".into())));
        // The param names the set, over the environment.
        assert_eq!(device_set(Some("/call/set"), None), Ok(Some("/call/set".into())));
        assert_eq!(device_set(Some("/call/set"), Some("/farm/set")), Ok(Some("/call/set".into())));
        // An empty param asks for the default set even when the environment names another.
        assert_eq!(device_set(Some(""), Some("/farm/set")), Ok(None));
        // One set, one name: trailing slashes are dropped.
        assert_eq!(device_set(Some("/call/set/"), None), Ok(Some("/call/set".into())));
        assert_eq!(device_set(None, Some("/farm/set//")), Ok(Some("/farm/set".into())));
        // ... and so are `.`, doubled slashes and `..` (#409): each spelling is one connection.
        for spelling in ["/farm/./set", "/farm//set", "/farm/x/../set", "/farm/set/.", "/../farm/set"] {
            assert_eq!(device_set(Some(spelling), None), Ok(Some("/farm/set".into())), "{spelling}");
        }
        assert_eq!(device_set(Some("/farm/.."), None), Err("set must be a device set's own directory, not `/farm/..`".into()));
    }

    #[test]
    fn device_set_refuses_a_relative_path() {
        let err = device_set(Some("sets/a"), None).expect_err("relative param");
        assert!(err.contains("absolute") && err.contains("sets/a"), "{err}");
        let err = device_set(None, Some("sets/b")).expect_err("relative environment");
        assert!(err.contains(DEVICE_SET_ENV) && err.contains("sets/b"), "{err}");
        // A relative environment value doesn't matter when the call names a set.
        assert_eq!(device_set(Some("/call/set"), Some("sets/b")), Ok(Some("/call/set".into())));
        assert_eq!(device_set(Some("/"), None), Err("set must be a device set's own directory, not `/`".into()));
    }

    #[test]
    fn udid_shapes() {
        assert!(is_udid("6F1C3B2A-0D4E-4F5A-9B8C-7D6E5F4A3B2C"));
        assert!(is_udid("6f1c3b2a-0d4e-4f5a-9b8c-7d6e5f4a3b2c"));
        for not in [
            "booted",
            "iPhone 17 Pro",
            "",
            "6F1C3B2A-0D4E-4F5A-9B8C",
            "6F1C3B2A-0D4E-4F5A-9B8C-7D6E5F4A3B2G",
            "6F1C3B2A0D4E4F5A9B8C7D6E5F4A3B2C",
        ] {
            assert!(!is_udid(not), "{not}");
        }
    }

    fn dev(udid: &str, name: &str, state: DeviceState) -> DeviceInfo {
        DeviceInfo {
            udid: udid.into(),
            name: name.into(),
            state,
            runtime_id: "r".into(),
            device_type_id: "t".into(),
            available: true,
            platform: Platform::Ios,
            form_factor: None,
            sub_platform: None,
            runner: None,
            physical: false,
        }
    }

    #[test]
    fn runner_serializes_by_name() {
        assert_eq!((Runner::Stock.as_str(), Runner::Simee.as_str()), ("stock", "simee"));
        let mut d = dev("A", "Pixel", DeviceState::Booted);
        d.runner = Some(Runner::Simee);
        let json = serde_json::to_value(&d).expect("json");
        assert_eq!(json["runner"].as_str(), Some("simee"));
        assert_eq!(serde_json::from_value::<DeviceInfo>(json).expect("parse"), d);
        let mut old = serde_json::to_value(dev("B", "x", DeviceState::Shutdown)).expect("json");
        old.as_object_mut().expect("object").remove("runner");
        assert_eq!(serde_json::from_value::<DeviceInfo>(old).expect("parse").runner, None);
    }

    #[test]
    fn devices_carry_platform_labels() {
        let d = dev("A", "iPad", DeviceState::Booted);
        assert_eq!((d.kind(), d.label()), (None, "iOS".to_owned()));
        let d = d.with_kind(Kind::new(Platform::Ios, FormFactor::Tablet).ok());
        assert_eq!(d.label(), "iPadOS · Tablet");
        let json = serde_json::to_value(&d).expect("json");
        assert_eq!(
            (json["platform"].as_str(), json["form_factor"].as_str(), json["sub_platform"].as_str()),
            (Some("ios"), Some("tablet"), Some("ipados"))
        );
        assert_eq!(serde_json::from_value::<DeviceInfo>(json).expect("parse"), d);
    }

    #[test]
    fn privacy_names_map() {
        assert_eq!(privacy_service("photos").as_deref(), Some("kTCCServicePhotos"));
        assert_eq!(privacy_service("contacts").as_deref(), Some("kTCCServiceAddressBook"));
        assert_eq!(privacy_service("kTCCServiceCamera").as_deref(), Some("kTCCServiceCamera"));
        assert_eq!(privacy_service("nope"), None);
    }

    #[test]
    fn privacy_actions_and_tcc_states() {
        for (word, action) in [
            ("grant", PrivacyAction::Grant),
            ("revoke", PrivacyAction::Revoke),
            ("deny", PrivacyAction::Deny),
            ("reset", PrivacyAction::Reset),
            ("read", PrivacyAction::Read),
        ] {
            assert_eq!(PrivacyAction::parse(word), Ok(action));
            assert_eq!(action.as_str(), word);
        }
        assert_eq!(PrivacyAction::parse("allow"), Err("unknown action `allow` (grant, revoke, deny, reset or read)".into()));
        // TCC's auth_value: 0 denied, 1 unknown, 2 allowed, 3 limited; no row is not determined.
        assert_eq!(tcc_state(Some(0)), PrivacyState::Denied);
        assert_eq!(tcc_state(Some(1)), PrivacyState::NotDetermined);
        assert_eq!(tcc_state(Some(2)), PrivacyState::Granted);
        assert_eq!(tcc_state(Some(3)), PrivacyState::Limited);
        assert_eq!(tcc_state(None), PrivacyState::NotDetermined);
        assert_eq!(PrivacyState::NotDetermined.as_str(), "not_determined");
        // What each change should read back as.
        assert_eq!(PrivacyAction::Grant.expected(), Some(PrivacyState::Granted));
        assert_eq!(PrivacyAction::Deny.expected(), Some(PrivacyState::Denied));
        assert_eq!(PrivacyAction::Reset.expected(), Some(PrivacyState::NotDetermined));
        assert_eq!(PrivacyAction::Read.expected(), None);
        // Identifiers back to simee's names; `all` is no single service.
        assert_eq!(privacy_service_name("kTCCServiceAddressBook"), Some("contacts"));
        assert_eq!(privacy_service_name("kTCCServiceCamera"), Some("camera"));
        assert_eq!(privacy_service_name("kTCCServiceUbiquity"), None);
        assert_eq!(privacy_service_name("kTCCServiceAll"), None);
        assert_eq!(tcc_services().len(), PRIVACY_SERVICES.len() - 4, "all, the two CoreLocation names and notifications aren't TCC rows");
        // locationd's clients.plist `Authorization`: 1 denied, 2 when in use, 4 always; none is
        // not determined (reset removes the key).
        assert_eq!(location_state(false, Some(2)), PrivacyState::Granted);
        assert_eq!(location_state(false, Some(4)), PrivacyState::Granted);
        assert_eq!(location_state(true, Some(4)), PrivacyState::Granted);
        assert_eq!(location_state(true, Some(2)), PrivacyState::Limited, "always asked, when in use held");
        assert_eq!(location_state(false, Some(1)), PrivacyState::Denied);
        assert_eq!(location_state(true, Some(1)), PrivacyState::Denied);
        assert_eq!(location_state(false, None), PrivacyState::NotDetermined);
        assert_eq!(location_state(true, Some(0)), PrivacyState::NotDetermined);
        assert_eq!(location_client_key("com.example.app"), "icom.example.app:");
    }

    #[test]
    fn privacy_location_names_map() {
        // Location isn't a TCC service on iOS: simctl hands CoreLocation's names to the device.
        assert_eq!(privacy_service("location").as_deref(), Some("__CoreLocationWhenInUse"));
        assert_eq!(privacy_service("location-always").as_deref(), Some("__CoreLocationAlways"));
        assert_eq!(privacy_service("__CoreLocationAlways").as_deref(), Some("__CoreLocationAlways"));
        assert!(
            PRIVACY_SERVICES
                .iter()
                .filter(|(short, _)| !short.starts_with("location") && *short != "notifications")
                .all(|(_, id)| id.starts_with("kTCCService")),
            "every other service but notifications is a TCC service"
        );
        let err = unknown_privacy_service("nope");
        assert!(err.starts_with("unknown privacy service `nope`"), "{err}");
        assert!(err.contains("location, location-always"), "{err}");
        assert!(PRIVACY_SERVICES.iter().all(|(short, _)| err.contains(short)), "{err}");
    }

    #[test]
    fn raw_states_map() {
        assert_eq!(DeviceState::from_raw(3), DeviceState::Booted);
        assert_eq!(DeviceState::from_raw(1), DeviceState::Shutdown);
        assert_eq!(DeviceState::from_raw(99), DeviceState::Unknown);
    }

    #[test]
    fn selects_by_udid_name_and_booted() {
        let ds = [
            dev("AAAA", "iPhone", DeviceState::Shutdown),
            dev("BBBB", "iPhone", DeviceState::Booted),
            dev("CCCC", "iPad", DeviceState::Shutdown),
        ];
        assert_eq!(select(&ds, "aaaa"), Selection::One(0));
        assert_eq!(select(&ds, "booted"), Selection::One(1));
        assert_eq!(select(&ds, "iPad"), Selection::One(2));
        assert_eq!(select(&ds, "iPhone"), Selection::One(1));
        assert_eq!(select(&ds, "nope"), Selection::None);
    }

    #[test]
    fn ambiguous_when_nothing_disambiguates() {
        let ds = [dev("A", "x", DeviceState::Shutdown), dev("B", "x", DeviceState::Shutdown)];
        assert_eq!(select(&ds, "x"), Selection::Ambiguous);
        assert_eq!(select(&ds, "booted"), Selection::None);
        let both = [dev("A", "x", DeviceState::Booted), dev("B", "y", DeviceState::Booted)];
        assert_eq!(select(&both, "booted"), Selection::Ambiguous);
        assert_eq!(
            ambiguous(&both, "booted", "a UDID"),
            format!(
                "`booted` matches several devices; use a UDID: {}",
                both.iter().map(|d| format!("{} ({}, iOS, Booted)", d.udid, d.name)).collect::<Vec<_>>().join("; ")
            )
        );
    }

    /// #1465: a device is found by any identifier it has: UDID, AVD name, display name, or the adb
    /// serial of the emulator running it.
    #[test]
    fn select_any_finds_a_device_by_every_identifier() {
        let avd = |name: &str, state| DeviceInfo { platform: Platform::Android, ..dev(name, name, state) };
        let ds = [
            dev("8A1F0C2D-0000-4A1B-8C3D-5E6F7A8B9C0D", "iPhone 17", DeviceState::Shutdown),
            avd("Pixel_9", DeviceState::Booted),
            avd("lane", DeviceState::Booted),
        ];
        let run = [("Pixel_9".to_owned(), "emulator-5554".to_owned()), ("lane".to_owned(), "emulator-5780".to_owned())];
        assert_eq!(select_any(&ds, &run, "8a1f0c2d-0000-4a1b-8c3d-5e6f7a8b9c0d"), Ok(0), "a UDID, any case");
        assert_eq!(select_any(&ds, &run, "iPhone 17"), Ok(0), "a display name");
        assert_eq!(select_any(&ds, &run, "Pixel_9"), Ok(1), "an AVD name");
        assert_eq!(select_any(&ds, &run, "emulator-5780"), Ok(2), "a running emulator's serial");
        assert_eq!(select_any(&ds, &run, "EMULATOR-5554"), Ok(1));
        assert_eq!(select_any(&ds, &run, "booted"), Ok(1), "the first booted device");
    }

    #[test]
    fn select_any_says_why_nothing_was_picked() {
        let avd = |name: &str| DeviceInfo { platform: Platform::Android, ..dev(name, name, DeviceState::Shutdown) };
        let run = [("gone".to_owned(), "emulator-5600".to_owned())];
        let ds = [dev("A", "x", DeviceState::Shutdown), dev("B", "x", DeviceState::Shutdown), avd("emulator-5554")];
        let e = select_any(&ds, &run, "nope").expect_err("no match");
        assert!(e.contains("`nope`") && e.contains("AVD name") && e.contains("emulator-<port>"), "{e}");
        let e = select_any(&ds, &run, "x").expect_err("a shared name");
        assert!(e.contains("2 devices are named `x`") && e.contains("A, B"), "{e}");
        let e = select_any(&ds, &run, "emulator-5780").expect_err("no such serial");
        assert!(e.contains("no running emulator has the adb serial `emulator-5780`; running: emulator-5600 (gone)"), "{e}");
        let e = select_any(&ds, &run, "emulator-5600").expect_err("an unlisted AVD");
        assert!(e.contains("the AVD `gone`, which isn't listed"), "{e}");
        assert_eq!(select_any(&ds, &run, "emulator-5554"), Ok(2), "an AVD named like a serial is that AVD");
        assert_eq!(select_any(&ds, &run, "booted"), Err("no device is booted".to_owned()));
        assert_eq!(select_any(&[], &[], "booted"), Err("no device is booted".to_owned()));
    }
    #[test]
    fn a_missing_device_says_where_it_looked() {
        let e = "no device matches `ABC`";
        let at = |platform, ios_set, server_set| explain_no_match(e, &Searched { platform, ios_set, server_set, avd_home: None });
        assert_eq!(at(None, None, None), "no device matches `ABC` (searched the iOS default device set and the Android AVDs)");
        assert_eq!(at(Some(Platform::Ios), Some("/s/a"), Some("/s/a")), "no device matches `ABC` (searched the iOS device set `/s/a`)");
        assert_eq!(at(Some(Platform::Android), None, Some("/s/a")), "no device matches `ABC` (searched the Android AVDs)");
        let hint = at(Some(Platform::Ios), None, Some("/s/a"));
        assert!(
            hint.starts_with("no device matches `ABC` (searched the iOS default device set); ") && hint.contains("`--set /s/a`"),
            "{hint}"
        );
        assert!(at(None, Some("/s/b"), Some("/s/a")).contains("`--set /s/a`"));
        assert!(!at(None, None, None).contains("--set"));
    }

    #[test]
    fn only_a_plain_no_match_error_is_explained() {
        let s = Searched { platform: None, ios_set: None, server_set: None, avd_home: None };
        for other in ["boom", "no device matches `x` (the simulator service is unavailable)", "`x` matches several devices"] {
            assert_eq!(explain_no_match(other, &s), other);
        }
        let once = explain_no_match("no device matches `x`", &s);
        assert_eq!(explain_no_match(&once, &s), once);
    }

    fn ios_rt(v: &str) -> RuntimeInfo {
        rt(&format!("iOS {v}"), &format!("com.apple.CoreSimulator.SimRuntime.iOS-{}", v.replace('.', "-")), true)
    }

    #[test]
    fn bare_versions_and_os_prefixes_pick_the_newest_match() {
        let all =
            [ios_rt("18.6"), ios_rt("26.0"), ios_rt("26.5"), rt("watchOS 26.5", "com.apple.CoreSimulator.SimRuntime.watchOS-26-5", true)];
        let pick = |q: &str, os: &str| resolve_runtime(&all, q, os, None).map(|r| r.name.clone());
        assert_eq!(pick("26.5", "iOS").as_deref(), Some("iOS 26.5"));
        assert_eq!(pick("iOS 26", "iOS").as_deref(), Some("iOS 26.5"));
        assert_eq!(pick("26", "watchOS").as_deref(), Some("watchOS 26.5"));
        assert_eq!(pick("ios 18", "iOS").as_deref(), Some("iOS 18.6"));
        assert_eq!(pick("iOS 26.0", "iOS").as_deref(), Some("iOS 26.0"));
        assert_eq!(pick("com.apple.CoreSimulator.SimRuntime.iOS-18-6", "iOS").as_deref(), Some("iOS 18.6"));
        assert_eq!(pick("27", "iOS"), None);
        assert_eq!(pick("iOS 2", "iOS"), None, "2 is not 26");
    }

    /// Xcode 27.2's two iOS 27.2 runtimes, as CoreSimulator lists them (2026-12-09): the general
    /// one and a device-specific one with the same name and version that runs one device type.
    fn ios_27_2_pair() -> [RuntimeInfo; 3] {
        const ID: &str = "com.apple.CoreSimulator.SimDeviceType.";
        let mut general = ios_rt("27.2");
        general.build = "24B8117".into();
        general.supported_device_types =
            ["iPhone-17", "iPhone-17-Pro", "iPhone-Air", "iPad-Pro-11-inch-M5-12GB"].map(|t| format!("{ID}{t}")).into();
        let mut specific = rt("iOS 27.2", "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4", true);
        specific.build = "24B91016s".into();
        specific.supported_device_types = vec![format!("{ID}iPhone-Duo")];
        let mut older = ios_rt("26.5");
        older.supported_device_types = general.supported_device_types.clone();
        // Listed after the general one, as the service lists them: the old pick took the last of
        // the tie.
        [older, general, specific]
    }

    #[test]
    fn a_bare_version_is_the_general_runtime_not_a_device_specific_one_of_the_same_name() {
        let all = ios_27_2_pair();
        let general = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
        let specific = "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4";
        let pick = |q: &str, t: Option<&str>| resolve_runtime(&all, q, "iOS", t).map(|r| r.identifier.as_str());
        let phone = Some("com.apple.CoreSimulator.SimDeviceType.iPhone-17");
        for q in ["27.2", "27", "iOS 27.2", "ios 27"] {
            assert_eq!(pick(q, phone), Some(general), "{q}");
            assert_eq!(pick(q, None), Some(general), "{q}, no device type: the one that runs more");
        }
        // The device it was made for gets it, and naming it by identifier always does.
        assert_eq!(pick("27.2", Some("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo")), Some(specific));
        assert_eq!(pick(specific, phone), Some(specific));
        // A type no match runs picks as without one, so `create` says what the runtime runs.
        assert_eq!(pick("27.2", Some("com.apple.CoreSimulator.SimDeviceType.iPhone-6")), Some(general));
        assert_eq!(pick("26", phone).map(|id| id.ends_with("iOS-26-5")), Some(true));
    }

    #[test]
    fn pick_runtime_is_one_resolver_for_every_spelling() {
        let all = ios_27_2_pair();
        let general = "com.apple.CoreSimulator.SimRuntime.iOS-27-2";
        let specific = "com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4";
        let phone = "com.apple.CoreSimulator.SimDeviceType.iPhone-17";
        let duo = "com.apple.CoreSimulator.SimDeviceType.iPhone-Duo";
        let pick = |q: &str, t: &str| pick_runtime(&all, q, "iOS", None, Some(t)).map(|r| r.identifier.as_str());
        for q in ["27.2", "iOS 27.2", general, "latest", "LATEST", "27", "ios 27"] {
            assert_eq!(pick(q, phone), Ok(general), "{q}");
        }
        assert_eq!(pick("27.2", duo), Ok(specific));
        assert_eq!(pick("latest", duo), Ok(specific));
        assert_eq!(pick(specific, duo), Ok(specific));
        // Naming the device-specific runtime for a type it doesn't run is refused, with what it runs.
        let e = pick(specific, phone).expect_err("the Duo's runtime doesn't run an iPhone 17");
        assert!(e.contains("runs only") && e.contains("iPhone-Duo"), "{e}");
        let e = pick("99.9", phone).expect_err("not installed");
        assert!(e.contains("isn't installed"), "{e}");
        assert_eq!(pick_runtime(&all, "27.2", "iOS", None, None).map(|r| r.identifier.as_str()), Ok(general), "no device type");
    }

    #[test]
    fn the_default_runtime_skips_a_device_specific_one_unless_the_type_needs_it() {
        let all = ios_27_2_pair();
        let pick = |t: Option<&str>| default_runtime(&all, None, t).map(|r| r.identifier.as_str());
        let general = Some("com.apple.CoreSimulator.SimRuntime.iOS-27-2");
        assert_eq!(pick(None), general);
        assert_eq!(pick(Some("com.apple.CoreSimulator.SimDeviceType.iPhone-17")), general);
        assert_eq!(
            pick(Some("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo")),
            Some("com.apple.CoreSimulator.SimRuntime.iOS-27-2-iPhone19-4")
        );
        assert_eq!(pick(Some("com.apple.CoreSimulator.SimDeviceType.iPhone-6")), general, "none runs it: the newest");
    }

    /// `runtimes` carries the device types a runtime lists, so the desktop's picker can match a
    /// type to the runtimes that run it (#2893); a runtime that lists none leaves the key out.
    #[test]
    fn the_listed_device_types_round_trip_through_the_runtimes_output() {
        let [older, general, specific] = ios_27_2_pair();
        let v = serde_json::to_value(&specific).expect("json");
        assert_eq!(v["supported_device_types"], serde_json::json!(["com.apple.CoreSimulator.SimDeviceType.iPhone-Duo"]));
        let back: RuntimeInfo = serde_json::from_value(v).expect("back");
        assert_eq!(back.supported_device_types, specific.supported_device_types);
        assert!(runtime_runs(&back, Some("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo")));
        assert!(!runtime_runs(&back, Some("com.apple.CoreSimulator.SimDeviceType.iPhone-17")));
        assert!(runtime_runs(&general, Some("com.apple.CoreSimulator.SimDeviceType.iPhone-17")));
        assert!(runtime_runs(&older, None), "no type: any runtime");
        let bare = ios_rt("26.5");
        let v = serde_json::to_value(&bare).expect("json");
        assert!(v.get("supported_device_types").is_none(), "{v}");
        assert!(
            runtime_runs(&serde_json::from_value(v).expect("back"), Some("com.apple.CoreSimulator.SimDeviceType.iPhone-Duo")),
            "lists none: runs all"
        );
    }

    #[test]
    fn the_default_runtime_is_the_newest_that_runs_the_form_factor() {
        use crate::form_factor::FormFactor;
        let all = [ios_rt("18.6"), ios_rt("26.5"), rt("watchOS 11.0", "com.apple.CoreSimulator.SimRuntime.watchOS-11-0", true), {
            let mut r = ios_rt("27.0");
            r.available = false;
            r
        }];
        assert_eq!(default_runtime(&all, None, None).map(|r| r.name.as_str()), Some("iOS 26.5"));
        assert_eq!(default_runtime(&all, Some(FormFactor::Watch), None).map(|r| r.name.as_str()), Some("watchOS 11.0"));
        assert_eq!(default_runtime(&all, Some(FormFactor::Tv), None), None);
    }

    #[test]
    fn the_default_system_image_prefers_the_host_abi_then_the_newest() {
        let img = |id: &str| RuntimeInfo {
            identifier: id.into(),
            name: id.into(),
            version: "1".into(),
            build: "1".into(),
            available: true,
            platform: Platform::Android,
            availability_error: None,
            availability_fix: None,
            supported_device_types: Vec::new(),
        };
        let all = [
            img("system-images;android-36;google_apis;arm64-v8a"),
            img("system-images;android-34;google_apis;arm64-v8a"),
            img("system-images;android-37;google_apis;x86_64"),
        ];
        let best = default_system_image(&all, None, "arm64-v8a").expect("one");
        assert_eq!(best.identifier, "system-images;android-36;google_apis;arm64-v8a");
        assert!(default_system_image(&[], None, "arm64-v8a").is_none());
        let none = no_default_system_image(&all[..0], None);
        assert!(none.contains("installed: none") && none.contains("emu -provision 36 -abi") && !none.contains("sdkmanager"), "{none}");
    }

    #[test]
    fn a_missing_device_names_the_avd_home() {
        let s = Searched { platform: Some(Platform::Android), ios_set: None, server_set: None, avd_home: Some("/h/avd") };
        assert_eq!(explain_no_match("no device matches `x`", &s), "no device matches `x` (searched the Android AVDs in `/h/avd`)");
    }
}
