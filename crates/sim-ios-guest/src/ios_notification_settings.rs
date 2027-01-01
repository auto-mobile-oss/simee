//! An iOS simulator's notification authorization per app (#2470): what SpringBoard's BulletinBoard
//! server keeps in `Library/BulletinBoard/VersionedSectionInfo.plist`, a property list whose
//! `sectionInfo` holds one keyed archive (a `BBSectionInfo`) per app that has asked or was given an
//! answer. SpringBoard writes the file as soon as a setting changes, so a read on the host is current,
//! on a shut-down device too. It holds the settings in memory and never reads the file again while it
//! runs: a change goes through it (`sim-api`'s `native/notifytool.m`), never into the file.

use base64::Engine as _;
use serde_json::{Value, json};

use sim_core::device::PrivacyState;
use sim_core::plist::archive::{self, Obj};
use sim_core::plist::binary::{self, Plist};

/// The store in a device's data directory.
pub const STORE: &str = "Library/BulletinBoard/VersionedSectionInfo.plist";

/// How an app's alert is shown while the device is unlocked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertStyle {
    None,
    /// Goes away by itself.
    Banner,
    /// Stays until it is dismissed.
    Alert,
}

impl AlertStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            AlertStyle::None => "none",
            AlertStyle::Banner => "banner",
            AlertStyle::Alert => "alert",
        }
    }
}

/// What the app may do with a notification, as Settings shows it. `None`: the app never asked for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    pub alert: Option<bool>,
    pub badge: Option<bool>,
    pub sound: Option<bool>,
    pub lock_screen: Option<bool>,
    pub notification_center: Option<bool>,
    pub style: AlertStyle,
}

/// One app's authorization. `settings` is `None` where the device keeps nothing for the app: it
/// never asked. They are kept beside a denial too, where they have no effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Authorization {
    pub state: PrivacyState,
    pub settings: Option<Settings>,
}

impl Authorization {
    /// An app the device keeps nothing for.
    pub const NEVER_ASKED: Authorization = Authorization { state: PrivacyState::NotDetermined, settings: None };

    /// As `privacy` lists it in `states`.
    pub fn to_json(&self) -> Value {
        let settings = self.settings.map(|s| {
            json!({"alert": s.alert, "badge": s.badge, "sound": s.sound, "lock_screen": s.lock_screen,
                "notification_center": s.notification_center, "style": s.style.as_str()})
        });
        json!({"state": self.state.as_str(), "settings": settings})
    }
}

/// `bundle_id`'s authorization in the [`STORE`] `bytes`. A store of another shape is an error, never a guess.
pub fn read(bytes: &[u8], bundle_id: &str) -> Result<Authorization, String> {
    let Some(section) = section(bytes, bundle_id)? else { return Ok(Authorization::NEVER_ASKED) };
    let section = archive::decode_bytes(&section).map_err(|e| format!("`{bundle_id}`: {e}"))?;
    authorization(&section).map_err(|e| format!("`{bundle_id}`: {e}: {UNKNOWN}"))
}

const UNKNOWN: &str = "not a notification settings format simee knows";

/// `bundle_id`'s archive in the store, if it has one. SpringBoard writes the store as XML (iOS 26.5
/// and 27.2); a binary one, which it would read as well, is read too.
fn section(bytes: &[u8], bundle_id: &str) -> Result<Option<Vec<u8>>, String> {
    let no_sections = || format!("no `sectionInfo` dictionary: {UNKNOWN}");
    let not_archive = || format!("`{bundle_id}`'s settings aren't an archive: {UNKNOWN}");
    if bytes.starts_with(b"bplist") {
        let store = binary::read(bytes).map_err(|e| e.to_string())?;
        let Some(Plist::Dict(sections)) = store.get("sectionInfo") else { return Err(no_sections()) };
        return match sections.iter().find(|(id, _)| id == bundle_id) {
            None => Ok(None),
            Some((_, Plist::Data(section))) => Ok(Some(section.clone())),
            Some(_) => Err(not_archive()),
        };
    }
    let store = std::str::from_utf8(bytes).ok().and_then(sim_core::plist::xml_to_json).ok_or("not a property list")?;
    let sections = store["sectionInfo"].as_object().ok_or_else(no_sections)?;
    let Some(section) = sections.get(bundle_id) else { return Ok(None) };
    // `<data>`, as base64 text.
    let section = section.as_str().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
    section.map(Some).ok_or_else(not_archive)
}

fn authorization(section: &Obj) -> Result<Authorization, String> {
    let is = |o: &Obj, name: &str| matches!(o, Obj::Object { class, .. } if class == name);
    let settings = section
        .get("sectionInfoSettings")
        .filter(|s| is(section, "BBSectionInfo") && is(s, "BBSectionInfoSettings"))
        .ok_or("no `BBSectionInfoSettings`")?;
    let int = |key: &str| settings.get(key).and_then(Obj::as_int).ok_or_else(|| format!("no `{key}`"));
    let state = match int("authorizationStatus")? {
        0 => PrivacyState::NotDetermined,
        1 => PrivacyState::Denied,
        2 => PrivacyState::Granted,
        3 => PrivacyState::Provisional,
        4 => PrivacyState::Ephemeral,
        other => return Err(format!("`authorizationStatus` is {other}")),
    };
    // The low three bits are what the app asked for, the next three what is on.
    let push = int("pushSettings")?;
    let kind = |bit: i64| (push & bit != 0).then_some(push & (bit << 3) != 0);
    let place = |key: &str| match int(key)? {
        0 => Ok(None),
        1 => Ok(Some(false)),
        2 => Ok(Some(true)),
        other => Err(format!("`{key}` is {other}")),
    };
    let style = match int("alertType")? {
        0 => AlertStyle::None,
        1 => AlertStyle::Banner,
        2 => AlertStyle::Alert,
        other => return Err(format!("`alertType` is {other}")),
    };
    let settings = Settings {
        badge: kind(1),
        sound: kind(2),
        alert: kind(4),
        lock_screen: place("lockScreenSetting")?,
        notification_center: place("notificationCenterSetting")?,
        style,
    };
    Ok(Authorization { state, settings: Some(settings) })
}

/// What `native/notifytool.m` answered: its last line is `ok`, `unavailable: <why>` or `failed: <why>`.
pub fn tool_answer(stdout: &str, stderr: &str) -> Result<(), String> {
    match stdout.lines().map(str::trim).rfind(|l| !l.is_empty()) {
        Some("ok") => Ok(()),
        Some(line) if line.starts_with("unavailable: ") => Err(line.to_owned()),
        Some(line) => Err(format!("the notification settings tool: {}", line.strip_prefix("failed: ").unwrap_or(line))),
        None => {
            let why = stderr.lines().map(str::trim).rfind(|l| !l.is_empty()).unwrap_or("nothing on stderr either");
            Err(format!("the notification settings tool gave no answer: {why}"))
        }
    }
}

#[cfg(test)]
#[path = "ios_notification_settings_tests.rs"]
mod tests;
