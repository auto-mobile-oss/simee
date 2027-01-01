//! `locale` (#164): a device's language, region format (locale), one app's language, the time zone
//! and right-to-left layout, each set, read back and reset, on both platforms. The checks of what a
//! call asks for, the commands each platform runs and the reading of what the device prints back.
//! No I/O: `sim-api` runs the commands (`android_locale.rs` over adb, `ios.rs` through the device's
//! own `defaults` and `launchctl`).
//!
//! - **Android** (over adb's shell): the device's locales are `settings put system system_locales`
//!   (what the framework reads its configuration from at start, and `persist.sys.locale` too when the
//!   shell can be root), put in force by restarting the framework with `am restart` (`setprop
//!   ctl.restart zygote` as root when `am restart` is refused): slow, and every app stops, so it runs
//!   only where simee's guest agent can't change the configuration ([`android::locales_request`]) and when the configuration in force (`am get-config`) isn't what was asked for, and the result
//!   says what it cost. One app's language is `cmd locale set-app-locales` (API 33+), applied at
//!   once. The time zone is `cmd alarm set-timezone` (API 29+), read back from
//!   `persist.sys.timezone`; reset puts back the zone the emulator gave the guest at boot (the host's,
//!   `qemu.timezone`, or `vendor.qemu.timezone` on API 34+). Right-to-left is the developer
//!   option's `debug.force_rtl`, as a global setting and the system property the framework reads when
//!   its configuration gets locales: simee's guest agent hands it its own again
//!   ([`android::direction_request`]), or the framework is restarted where there is no agent. The 12 or 24-hour clock is the `time_12_24` system setting.
//! - **iOS** (the device's own `defaults` and `launchctl`): `AppleLanguages` and `AppleLocale` in
//!   the device's global domain, or `AppleLanguages` in one app's domain; apps read them at launch.
//!   A reset of a global key writes back what the device had before simee's first set (kept by the
//!   caller as a [`Saved`]). The time zone is `TZ` in the device launchd's environment (CFTimeZone
//!   reads `TZ` before the system zone), which every process the device starts from then on
//!   inherits, until the device shuts down. Right-to-left is `AppleTextDirection` and
//!   `NSForceRightToLeftWritingDirection`, in one app's domain or the global one. The 12 or 24-hour
//!   clock is [`HOUR_KEYS`], one on and the other gone.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use sim_core::platform::Platform;

/// One shell command, as its words.
pub type Argv = Vec<String>;

fn argv(words: &[&str]) -> Argv {
    words.iter().map(|w| (*w).to_owned()).collect()
}

/// What `locale` reads or changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Setting {
    /// The device's preferred languages, in order.
    Language,
    /// The device's region format (iOS's `AppleLocale`; on Android, the system locale again).
    Locale,
    /// One app's own languages.
    AppLanguage,
    /// The device's time zone, an IANA name.
    TimeZone,
    /// Right-to-left layout forced on.
    Rtl,
    /// The clock's 12 or 24 hours, over the region format's own.
    HourCycle,
}

impl Setting {
    pub const ALL: [Setting; 6] =
        [Setting::Language, Setting::Locale, Setting::AppLanguage, Setting::TimeZone, Setting::Rtl, Setting::HourCycle];

    pub fn name(self) -> &'static str {
        match self {
            Setting::Language => "language",
            Setting::Locale => "locale",
            Setting::AppLanguage => "app_language",
            Setting::TimeZone => "time_zone",
            Setting::Rtl => "rtl",
            Setting::HourCycle => "hour_cycle",
        }
    }

    pub fn parse(name: &str) -> Result<Setting, String> {
        Setting::ALL.into_iter().find(|s| s.name() == name).ok_or_else(|| {
            let names: Vec<&str> = Setting::ALL.iter().map(|s| s.name()).collect();
            format!("unknown setting `{name}` ({})", names.join(", "))
        })
    }
}

/// A setting's value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    /// Language tags, most preferred first (`locale` takes one).
    Tags(Vec<String>),
    /// An IANA time zone name.
    Zone(String),
    /// Right-to-left on or off.
    Rtl(bool),
    /// `12` or `24`.
    Hours(&'static str),
}

/// What one call does: read only, set a value, or put the device's own back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Read,
    Set(Wanted),
    Reset,
}

/// One `locale` call, its parameters checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Request {
    pub setting: Setting,
    pub change: Change,
    /// The app, for `app_language` (both platforms) and an app's own `rtl` (iOS).
    pub bundle_id: Option<String>,
}

impl Request {
    /// Checks a call on `platform`: `value` and `reset` are exclusive (neither reads), the value
    /// suits the setting, and `bundle_id` is given where the setting is an app's and refused where
    /// it is the device's.
    pub fn new(platform: Platform, setting: &str, value: Option<&Value>, reset: bool, bundle_id: Option<&str>) -> Result<Request, String> {
        let setting = Setting::parse(setting)?;
        let value = value.filter(|v| !v.is_null());
        if reset && value.is_some() {
            return Err(format!("`locale` reset takes no `value`: it puts the {} back", what(setting)));
        }
        match (setting, bundle_id) {
            (Setting::AppLanguage, None) => return Err("`app_language` needs `bundle_id`: the app whose language it sets".into()),
            (Setting::Language | Setting::Locale | Setting::TimeZone | Setting::HourCycle, Some(_)) => {
                return Err(format!("the {} is the device's: `bundle_id` is only for app_language and rtl", what(setting)));
            }
            (Setting::Rtl, Some(_)) if platform == Platform::Android => {
                return Err("Android forces right-to-left for the whole device (debug.force_rtl): leave out `bundle_id`".into());
            }
            _ => {}
        }
        if let Some(b) = bundle_id {
            bundle(b)?;
        }
        let change = match value {
            None if reset => Change::Reset,
            None => Change::Read,
            Some(v) => Change::Set(match setting {
                Setting::Language | Setting::AppLanguage => Wanted::Tags(language_list(text(v, setting)?)?),
                Setting::Locale => Wanted::Tags(vec![language_tag(text(v, setting)?)?]),
                Setting::TimeZone => Wanted::Zone(time_zone(text(v, setting)?)?),
                Setting::Rtl => Wanted::Rtl(v.as_bool().ok_or_else(|| format!("rtl's `value` is true or false, not {v}"))?),
                Setting::HourCycle => Wanted::Hours(hours(v)?),
            }),
        };
        Ok(Request { setting, change, bundle_id: bundle_id.map(str::to_owned) })
    }
}

/// The setting in a sentence.
fn what(setting: Setting) -> &'static str {
    match setting {
        Setting::Language => "device's language",
        Setting::Locale => "device's locale",
        Setting::AppLanguage => "app's language",
        Setting::TimeZone => "time zone",
        Setting::Rtl => "layout direction",
        Setting::HourCycle => "12 or 24-hour clock",
    }
}

fn text(v: &Value, setting: Setting) -> Result<&str, String> {
    v.as_str().ok_or_else(|| format!("{}'s `value` is a string, not {v}", setting.name()))
}

/// `12` or `24`, as a string or a number.
fn hours(v: &Value) -> Result<&'static str, String> {
    match (v.as_str(), v.as_u64()) {
        (Some("12"), _) | (_, Some(12)) => Ok("12"),
        (Some("24"), _) | (_, Some(24)) => Ok("24"),
        _ => Err(format!("hour_cycle's `value` is 12 or 24, not {v}")),
    }
}

/// An app's id as `defaults` and adb take it: letters, digits, `.`, `-` and `_`, not starting with
/// `-` (so it can't read as an option).
pub fn bundle(id: &str) -> Result<&str, String> {
    let ok = !id.is_empty()
        && id.len() <= 255
        && !id.starts_with(['-', '.'])
        && id.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    if ok { Ok(id) } else { Err(format!("`{id}` isn't a bundle id or package name (like com.example.app)")) }
}

// ---------------------------------------------------------------------------------------------
// Language tags and time zones

fn is_alpha(s: &str) -> bool {
    s.chars().all(|c| c.is_ascii_alphabetic())
}

/// A BCP 47 language tag of the shape both platforms take (language, then an optional script,
/// region and variants; `_` is read as `-`), each subtag in its usual case: `fr-ca` is `fr-CA`,
/// `zh_hant_tw` is `zh-Hant-TW`. Extensions (`-u-…`) aren't taken.
pub fn language_tag(tag: &str) -> Result<String, String> {
    let bad = || format!("`{tag}` isn't a language tag (like en, fr-CA or zh-Hant-TW)");
    let parts: Vec<&str> = tag.trim().split(['-', '_']).collect();
    let (lang, rest) = parts.split_first().ok_or_else(bad)?;
    if !((2..=3).contains(&lang.len()) && is_alpha(lang)) {
        return Err(bad());
    }
    let mut out = lang.to_ascii_lowercase();
    let mut rest = rest.iter().peekable();
    if let Some(script) = rest.next_if(|s| s.len() == 4 && is_alpha(s)) {
        out.push('-');
        out.push_str(&script[..1].to_ascii_uppercase());
        out.push_str(&script[1..].to_ascii_lowercase());
    }
    if let Some(region) = rest.next_if(|s| (s.len() == 2 && is_alpha(s)) || (s.len() == 3 && s.chars().all(|c| c.is_ascii_digit()))) {
        out.push('-');
        out.push_str(&region.to_ascii_uppercase());
    }
    for variant in rest {
        let alnum = variant.chars().all(|c| c.is_ascii_alphanumeric());
        let ok = alnum && ((5..=8).contains(&variant.len()) || (variant.len() == 4 && variant.starts_with(|c: char| c.is_ascii_digit())));
        if !ok {
            return Err(bad());
        }
        out.push('-');
        out.push_str(&variant.to_ascii_lowercase());
    }
    Ok(out)
}

/// Language tags, most preferred first, separated by commas: each a [`language_tag`], none twice.
pub fn language_list(list: &str) -> Result<Vec<String>, String> {
    let mut out: Vec<String> = Vec::new();
    for tag in list.split(',').map(str::trim) {
        let tag = language_tag(tag)?;
        if !out.iter().any(|t| t.eq_ignore_ascii_case(&tag)) {
            out.push(tag);
        }
    }
    Ok(out)
}

/// A language tag as an Apple locale id: the region joined by `_` (`fr-CA` is `fr_CA`,
/// `zh-Hant-TW` is `zh-Hant_TW`), variants after it by `_` too.
pub fn apple_locale(tag: &str) -> String {
    let mut parts = tag.split('-');
    let mut out = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        out.push(if part.len() == 4 && is_alpha(part) { '-' } else { '_' });
        out.push_str(part);
    }
    out
}

/// An Apple locale id (`fr_CA`, `zh-Hant_TW`, `en_US@rg=gbzzzz`) as a language tag, its keywords
/// dropped; `None` when it isn't one.
pub fn tag_of_apple_locale(id: &str) -> Option<String> {
    language_tag(id.split('@').next().unwrap_or_default()).ok()
}

/// The longest time zone name taken (the longest IANA name is 30 characters).
pub const ZONE_MAX: usize = 64;

/// An IANA time zone name (`America/New_York`, `UTC`, `Etc/GMT+5`): `/`-separated parts of
/// letters, digits, `_`, `+` and `-`, the first starting with a capital letter. Whether the zone
/// exists is the device's to say (Android refuses an unknown one; iOS's caller checks the host's
/// zoneinfo, since an unknown `TZ` silently reads as UTC).
pub fn time_zone(name: &str) -> Result<String, String> {
    let name = name.trim();
    let part = |p: &str| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-'));
    let ok = name.len() <= ZONE_MAX && name.starts_with(|c: char| c.is_ascii_uppercase()) && name.split('/').all(part);
    if ok { Ok(name.to_owned()) } else { Err(format!("`{name}` isn't a time zone name (an IANA name like America/New_York or UTC)")) }
}

/// The modern language code for one Android still prints by its legacy code
/// (`java.util.Locale.getLanguage`: iw, in and ji for he, id and yi), else the code as it is.
fn modern_language(lang: &str) -> &str {
    match lang.to_ascii_lowercase().as_str() {
        "iw" => "he",
        "in" => "id",
        "ji" => "yi",
        _ => lang,
    }
}

/// Two tags are the same with case ignored and a legacy language code read as its modern one.
fn same_tag(x: &str, y: &str) -> bool {
    let split = |t: &str| {
        let (lang, rest) = t.split_once(['-', '_']).unwrap_or((t, ""));
        (modern_language(lang).to_owned(), rest.replace('_', "-"))
    };
    let ((xl, xr), (yl, yr)) = (split(x), split(y));
    xl.eq_ignore_ascii_case(&yl) && xr.eq_ignore_ascii_case(&yr)
}

fn same_tags(a: &[String], b: &[String]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(x, y)| same_tag(x, y))
}

/// Tags separated by commas, as Android stores and prints them; none for an empty or `null` text.
pub fn split_tags(text: &str) -> Vec<String> {
    match text.trim() {
        "" | "null" => Vec::new(),
        t => t.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect(),
    }
}

// ---------------------------------------------------------------------------------------------
// Android

/// The API level `cmd locale set-app-locales` arrived in (Android 13).
pub const APP_LOCALES_API: u32 = 33;
/// The API level `cmd alarm set-timezone` arrived in (Android 10).
pub const SET_TIMEZONE_API: u32 = 29;

/// Refuses a setting the device's API level has no command for, naming the level it needs.
pub fn android_gate(setting: Setting, api: u32) -> Result<(), String> {
    let (need, what) = match setting {
        Setting::AppLanguage => (APP_LOCALES_API, "an app's own language (`cmd locale set-app-locales`) needs API 33 (Android 13)"),
        Setting::TimeZone => (SET_TIMEZONE_API, "setting the time zone over adb (`cmd alarm set-timezone`) needs API 29 (Android 10)"),
        _ => return Ok(()),
    };
    if api < need { Err(format!("{what}; this device is API {api}")) } else { Ok(()) }
}

/// The Android commands `locale` runs, as words; `sim-api` adds `su 0` where they need root.
pub mod android {
    use std::time::Duration;

    use super::{Argv, argv};

    /// Reads a system property.
    pub fn getprop(name: &str) -> Argv {
        argv(&["getprop", name])
    }

    /// Sets a system property (`debug.*` as the shell; `persist.sys.locale` and `ctl.*` as root).
    pub fn setprop(name: &str, value: &str) -> Argv {
        argv(&["setprop", name, value])
    }

    /// Whether the shell is root: `id -u` prints 0.
    pub fn id() -> Argv {
        argv(&["id", "-u"])
    }

    /// The configuration in force, whose resource qualifiers carry the locales and layout direction.
    pub fn get_config() -> Argv {
        argv(&["am", "get-config"])
    }

    /// Restarts the framework (system_server and every app), so it reads its configuration again.
    pub fn restart() -> Argv {
        argv(&["am", "restart"])
    }

    /// The first user's state: `RUNNING_UNLOCKED` once its apps can run.
    pub fn user_state() -> Argv {
        argv(&["am", "get-started-user-state", "0"])
    }

    /// The activity Home opens, as `package/activity` on the last line.
    pub fn resolve_home() -> Argv {
        argv(&["cmd", "package", "resolve-activity", "--brief", "-a", "android.intent.action.MAIN", "-c", "android.intent.category.HOME"])
    }

    /// Whether [`resolve_home`]'s answer names a launcher, not Settings' `FallbackHome`, which stands
    /// in while the user is still locked after a start.
    pub fn has_launcher(out: &str) -> bool {
        out.lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .is_some_and(|l| l.contains('/') && !l.contains(' ') && !l.contains("FallbackHome"))
    }

    /// The same as root, when `am restart` is refused.
    pub fn restart_as_root() -> Argv {
        setprop("ctl.restart", "zygote")
    }

    /// The stored system locales, which the framework reads its configuration from at start.
    pub fn system_locales_get() -> Argv {
        argv(&["settings", "get", "system", "system_locales"])
    }

    pub fn system_locales_put(tags: &[String]) -> Argv {
        argv(&["settings", "put", "system", "system_locales", &tags.join(",")])
    }

    pub fn system_locales_delete() -> Argv {
        argv(&["settings", "delete", "system", "system_locales"])
    }

    /// Sets an app's languages; none puts it back on the system's.
    pub fn app_locales_set(package: &str, tags: &[String]) -> Argv {
        let mut cmd = argv(&["cmd", "locale", "set-app-locales", package]);
        if !tags.is_empty() {
            cmd.extend(["--locales".to_owned(), tags.join(",")]);
        }
        cmd
    }

    pub fn app_locales_get(package: &str) -> Argv {
        argv(&["cmd", "locale", "get-app-locales", package])
    }

    pub fn set_timezone(zone: &str) -> Argv {
        argv(&["cmd", "alarm", "set-timezone", zone])
    }

    /// Where the device keeps its time zone.
    pub const TIMEZONE_PROP: &str = "persist.sys.timezone";
    /// Where the emulator puts the host's zone at boot: the boot property first, then the
    /// `qemu-props` one older images get, then the `vendor.` one API 34+ images move it to.
    pub const BOOT_ZONE_PROPS: [&str; 3] = ["ro.boot.qemu.timezone", "qemu.timezone", "vendor.qemu.timezone"];
    /// The locale an image starts in when nothing is set.
    pub const PRODUCT_LOCALE_PROP: &str = "ro.product.locale";
    pub const LOCALE_PROP: &str = "persist.sys.locale";

    /// What asks simee's guest agent to put [`FORCE_RTL`] in force: the configuration takes its own
    /// locales again, and the layout direction with them.
    pub fn direction_request() -> serde_json::Value {
        serde_json::json!({"op": "direction"})
    }

    /// What asks simee's guest agent to put `tags` in force as the device's locales, as Settings'
    /// language list does; `store` has the framework keep them as the user's choice.
    pub fn locales_request(tags: &[String], store: bool) -> serde_json::Value {
        serde_json::json!({"op": "direction", "locales": tags.join(","), "store": store})
    }

    /// The developer option's name, both as a global setting and as the property the framework reads.
    pub const FORCE_RTL: &str = "debug.force_rtl";

    pub fn rtl_put(on: bool) -> Argv {
        argv(&["settings", "put", "global", FORCE_RTL, if on { "1" } else { "0" }])
    }

    pub fn rtl_delete() -> Argv {
        argv(&["settings", "delete", "global", FORCE_RTL])
    }

    pub fn rtl_get() -> Argv {
        argv(&["settings", "get", "global", FORCE_RTL])
    }

    /// The setting `DateFormat.is24HourFormat` reads: `12`, `24`, or none for the locale's own.
    pub const TIME_12_24: &str = "time_12_24";

    pub fn hours_put(hours: &str) -> Argv {
        argv(&["settings", "put", "system", TIME_12_24, hours])
    }

    pub fn hours_delete() -> Argv {
        argv(&["settings", "delete", "system", TIME_12_24])
    }

    pub fn hours_get() -> Argv {
        argv(&["settings", "get", "system", TIME_12_24])
    }

    /// The file the settings provider keeps user 0's `system` settings in (`system_locales`).
    pub const SETTINGS_SYSTEM_FILE: &str = "/data/system/users/0/settings_system.xml";

    /// When [`SETTINGS_SYSTEM_FILE`] was last written (as root: its directory is system's). The
    /// provider holds a change in memory and writes the file a moment later, so a framework
    /// restart before that write loses the change (#4183); the time moving says it was written.
    pub fn settings_stamp() -> Argv {
        argv(&["stat", "-c", "%y", SETTINGS_SYSTEM_FILE])
    }

    /// The longest the settings provider holds a change before it writes the file: AOSP's
    /// `SettingsState.MAX_WRITE_SETTINGS_DELAY_MILLIS` (2 s), with a margin for the write itself.
    pub const SETTINGS_WRITE_MAX: Duration = Duration::from_millis(2500);
}

/// The modification time [`android::settings_stamp`] printed: `None` when it printed something
/// else (no root, no such file), so the caller waits out [`android::SETTINGS_WRITE_MAX`] instead.
pub fn parse_stamp(out: &str) -> Option<String> {
    let line = out.lines().next()?.trim();
    line.starts_with(|c: char| c.is_ascii_digit()).then(|| line.to_owned())
}

/// Whether a language tag is written right to left: by its script when it names one, else by its
/// language's usual one.
pub fn is_rtl(tag: &str) -> bool {
    let mut parts = tag.split(['-', '_']);
    let language = parts.next().unwrap_or_default().to_ascii_lowercase();
    if let Some(script) = parts.next().filter(|p| p.len() == 4 && p.chars().all(|c| c.is_ascii_alphabetic())) {
        return ["arab", "hebr", "thaa", "syrc", "nkoo", "adlm"].contains(&script.to_ascii_lowercase().as_str());
    }
    ["ar", "azb", "ckb", "dv", "fa", "he", "iw", "ji", "ks", "nqo", "pnb", "ps", "sd", "syr", "ug", "ur", "yi"].contains(&language.as_str())
}

/// The configuration in force, as `am get-config` prints it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Config {
    /// Its locales, most preferred first, as language tags.
    pub locales: Vec<String>,
    /// Whether it lays out right-to-left (`ldrtl`).
    pub rtl: bool,
}

/// One locale as a resource qualifier writes it (`en-rUS`, `fr`, `b+sr+Latn+RS`) as a tag.
fn qualifier_tag(q: &str) -> Option<String> {
    if let Some(b) = q.strip_prefix("b+") {
        return language_tag(&b.replace('+', "-")).ok();
    }
    let (lang, region) = match q.split_once("-r") {
        Some((l, r)) => (l, Some(r)),
        None => (q, None),
    };
    language_tag(&match region {
        Some(r) => format!("{lang}-{r}"),
        None => lang.to_owned(),
    })
    .ok()
}

/// `am get-config`'s answer (`config: mcc310-mnc260-en-rUS,fr-rFR-ldltr-sw411dp-…`): the locales
/// between the network codes and the layout direction, and that direction. `None` when there is no
/// `config:` line (the framework is down, restarting).
pub fn parse_config(out: &str) -> Option<Config> {
    let line = out.lines().find_map(|l| l.trim().strip_prefix("config:"))?.trim();
    let (head, rtl) = match (line.find("-ldrtl"), line.find("-ldltr")) {
        (Some(i), _) => (&line[..i], true),
        (None, Some(i)) => (&line[..i], false),
        (None, None) => (line, false),
    };
    // The network codes come first, when the device has them.
    let mut head = head;
    for prefix in ["mcc", "mnc"] {
        if head.starts_with(prefix) {
            head = head.split_once('-').map_or("", |(_, rest)| rest);
        }
    }
    let locales = head.split(',').filter_map(qualifier_tag).collect();
    Some(Config { locales, rtl })
}

/// `cmd locale get-app-locales`' answer ("Locales for com.example.app for user 0 are [fr-FR,en]").
pub fn parse_app_locales(out: &str) -> Result<Vec<String>, String> {
    let line = out.lines().find(|l| l.contains("Locales for")).ok_or_else(|| format!("`get-app-locales` answered {:?}", out.trim()))?;
    let inside = line.rsplit_once('[').and_then(|(_, r)| r.split_once(']')).map(|(i, _)| i);
    inside.map(split_tags).ok_or_else(|| format!("`get-app-locales` answered {:?}", line.trim()))
}

/// `settings get global debug.force_rtl`'s answer: on, off, or `None` when it isn't set.
pub fn parse_rtl(out: &str) -> Option<bool> {
    match out.trim() {
        "" | "null" => None,
        "0" => Some(false),
        _ => Some(true),
    }
}

/// `settings get system time_12_24`'s answer: `12`, `24`, or `None` when the locale decides.
pub fn parse_hours(out: &str) -> Option<&'static str> {
    match out.trim() {
        "12" => Some("12"),
        "24" => Some("24"),
        _ => None,
    }
}

/// A property's value: `None` when empty.
pub fn parse_prop(out: &str) -> Option<String> {
    Some(out.trim()).filter(|v| !v.is_empty()).map(str::to_owned)
}

/// The locales the device starts in with nothing stored: `persist.sys.locale`, else the image's
/// `ro.product.locale`.
pub fn default_locales(persist: Option<&str>, product: Option<&str>) -> Vec<String> {
    persist.or(product).map(split_tags).unwrap_or_default()
}

/// Whether the configuration in force has `wanted`'s locales, in order.
pub fn config_has(config: Option<&Config>, wanted: &[String]) -> bool {
    config.is_some_and(|c| same_tags(&c.locales, wanted))
}

/// What a framework restart cost, in words for the result.
pub fn restart_note(ms: u128) -> String {
    format!("the framework restarted to apply it ({:.1} s): every app was stopped, as on a reboot", ms as f64 / 1000.0)
}

// ---------------------------------------------------------------------------------------------
// iOS

/// The device's global defaults domain, as the device's `defaults` names it.
pub const GLOBAL: &str = "NSGlobalDomain";
pub const APPLE_LANGUAGES: &str = "AppleLanguages";
pub const APPLE_LOCALE: &str = "AppleLocale";
/// The two keys that force right-to-left: the text direction, and the writing direction UIKit reads.
pub const RTL_KEYS: [&str; 2] = ["AppleTextDirection", "NSForceRightToLeftWritingDirection"];
/// The keys Settings' 24-Hour Time switch writes, with the clock each forces.
pub const HOUR_KEYS: [(&str, &str); 2] = [("24", "AppleICUForce24HourTime"), ("12", "AppleICUForce12HourTime")];
/// The variable CFTimeZone reads before the system zone.
pub const TZ: &str = "TZ";

/// What the device's global domain held before simee's first set of each key: `None` for a key
/// that wasn't there. A reset writes it back and forgets it. The caller keeps it in the device's
/// data directory.
pub type Saved = BTreeMap<String, Option<Vec<String>>>;

/// `path`'s in-process lock, one per file: the half of [`update_saved`] that serializes threads.
fn saved_lock(path: &std::path::Path) -> &'static std::sync::Mutex<()> {
    use std::sync::{Mutex, OnceLock, PoisonError};
    static LOCKS: OnceLock<Mutex<BTreeMap<std::path::PathBuf, &'static Mutex<()>>>> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(Default::default).lock().unwrap_or_else(PoisonError::into_inner);
    // One small allocation per file this process ever keeps.
    locks.entry(path.to_owned()).or_insert_with(|| Box::leak(Box::default()))
}

/// Reads the [`Saved`] kept at `path` (none when it is missing or unreadable), lets `f` change it,
/// and writes it back (removes the file once it is empty), holding the file's lock across the whole
/// read-modify-write: a per-file mutex for this process's threads and an `flock` on `<path>.lock`
/// for other simee processes, so two `locale` calls on one device can't lose a saved original.
/// `f`'s answer, and whether keeping the result worked (it is kept even when `f` failed, after a
/// set recorded what the device held).
pub fn update_saved<R>(path: &std::path::Path, f: impl FnOnce(&mut Saved) -> R) -> (R, std::io::Result<()>) {
    let _threads = saved_lock(path).lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let file = (|| {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let file = std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(path.with_extension("lock"))?;
        file.lock()?;
        Ok::<_, std::io::Error>(file)
    })();
    let mut saved: Saved = std::fs::read(path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    let out = f(&mut saved);
    let kept = file.and_then(|_file| {
        if saved.is_empty() {
            std::fs::remove_file(path).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
        } else {
            std::fs::write(path, serde_json::to_vec(&saved).unwrap_or_default())
        }
    });
    (out, kept)
}

/// Runs one of the device's programs (`defaults`, `launchctl`) with its arguments: stdout, stderr.
pub type Run<'a> = dyn FnMut(&str, &[String]) -> Result<(String, String), String> + 'a;

/// `defaults read`'s old-style plist output as strings: an array's elements, or the one value.
pub fn parse_defaults(out: &str) -> Vec<String> {
    let t = out.trim();
    let Some(inner) = t.strip_prefix('(').and_then(|r| r.strip_suffix(')')) else {
        return if t.is_empty() { Vec::new() } else { vec![unquote(t)] };
    };
    inner.split(',').map(str::trim).filter(|s| !s.is_empty()).map(unquote).collect()
}

fn unquote(s: &str) -> String {
    s.strip_prefix('"').and_then(|r| r.strip_suffix('"')).unwrap_or(s).replace("\\\"", "\"")
}

/// Whether `defaults`' stderr says the key (or its whole domain) isn't there, in each runtime's
/// words: macOS's and iOS 26's "The domain/default pair of (d, k) does not exist" and "Domain (d)
/// not found", iOS 27's "Could not find key 'k' in domain 'd'" and "Domain 'd' not found" (#1782).
/// `keyboard_layout` reads through it too.
pub fn key_absent(stderr: &str) -> bool {
    stderr.contains("does not exist")
        || stderr.contains("Could not find key '")
        || stderr.lines().any(|l| {
            let l = l.trim();
            let l = l.strip_prefix("Error: ").unwrap_or(l);
            (l.starts_with("Domain (") || l.starts_with("Domain '")) && l.contains("not found")
        })
}

fn defaults(run: &mut Run<'_>, args: Argv, ran: &mut Vec<String>) -> Result<(), String> {
    let line = format!("defaults {}", args.join(" "));
    let (_, err) = run("defaults", &args)?;
    ran.push(line.clone());
    if err.trim().is_empty() || (args[0] == "delete" && key_absent(&err)) {
        Ok(())
    } else {
        Err(format!("`{line}` failed: {}", err.trim()))
    }
}

/// Reads a key: its strings, or `None` when it isn't set.
fn defaults_read(run: &mut Run<'_>, domain: &str, key: &str) -> Result<Option<Vec<String>>, String> {
    let (out, err) = run("defaults", &argv(&["read", domain, key]))?;
    if out.trim().is_empty() {
        return if key_absent(&err) || err.trim().is_empty() {
            Ok(None)
        } else {
            Err(format!("`defaults read {domain} {key}` failed: {}", err.trim()))
        };
    }
    Ok(Some(parse_defaults(&out)))
}

fn write_tags(domain: &str, key: &str, tags: &[String]) -> Argv {
    let mut cmd = argv(&["write", domain, key, "-array"]);
    cmd.extend(tags.iter().cloned());
    cmd
}

fn write_string(domain: &str, key: &str, value: &str) -> Argv {
    argv(&["write", domain, key, "-string", value])
}

fn write_key(key: &str, value: &[String]) -> Argv {
    match (key, value) {
        (APPLE_LOCALE, [one]) => write_string(GLOBAL, key, one),
        _ => write_tags(GLOBAL, key, value),
    }
}

/// The `locale` call that puts `setting` back to `value`, as a read of it answered: a list of
/// languages as the one string a set takes, and nothing (`null`, no languages) as a reset.
pub fn restore_params(setting: &str, value: &Value) -> Value {
    match value {
        Value::Array(tags) if !tags.is_empty() => {
            json!({"setting": setting, "value": tags.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(",")})
        }
        Value::Null | Value::Array(_) => json!({"setting": setting, "reset": true}),
        value => json!({"setting": setting, "value": value}),
    }
}

/// Carries out `req` on an iOS device through `run`, reading back what it set; `saved` is what
/// the global domain held before simee changed it. The answer: {setting, value, bundle_id?,
/// commands, restarted: false, note}.
pub fn ios_apply(run: &mut Run<'_>, req: &Request, saved: &mut Saved) -> Result<Value, String> {
    let mut ran = Vec::new();
    let app = req.bundle_id.as_deref();
    let value = match req.setting {
        Setting::Language | Setting::Locale => {
            let key = if req.setting == Setting::Language { APPLE_LANGUAGES } else { APPLE_LOCALE };
            let before = defaults_read(run, GLOBAL, key)?;
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Tags(tags)) => {
                    saved.entry(key.to_owned()).or_insert(before);
                    let value: Vec<String> =
                        if key == APPLE_LOCALE { tags.iter().map(|t| apple_locale(t)).collect() } else { tags.clone() };
                    defaults(run, write_key(key, &value), &mut ran)?;
                    Some(Some(value))
                }
                Change::Reset => match saved.remove(key) {
                    // Nothing simee set: the device's own is in place.
                    None => None,
                    Some(Some(was)) => {
                        defaults(run, write_key(key, &was), &mut ran)?;
                        Some(Some(was))
                    }
                    Some(None) => {
                        defaults(run, argv(&["delete", GLOBAL, key]), &mut ran)?;
                        Some(None)
                    }
                },
                Change::Set(other) => return Err(format!("{key} isn't {other:?}")),
            };
            let now = defaults_read(run, GLOBAL, key)?;
            check(key, &now, wanted.as_ref())?;
            match key {
                APPLE_LOCALE => now.and_then(|v| v.into_iter().next()).map(Value::String).unwrap_or(Value::Null),
                _ => json!(now),
            }
        }
        Setting::AppLanguage => {
            let domain = app.ok_or("`app_language` needs `bundle_id`")?;
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Tags(tags)) => {
                    defaults(run, write_tags(domain, APPLE_LANGUAGES, tags), &mut ran)?;
                    Some(Some(tags.clone()))
                }
                Change::Reset => {
                    defaults(run, argv(&["delete", domain, APPLE_LANGUAGES]), &mut ran)?;
                    Some(None)
                }
                Change::Set(other) => return Err(format!("{APPLE_LANGUAGES} isn't {other:?}")),
            };
            let now = defaults_read(run, domain, APPLE_LANGUAGES)?;
            check(APPLE_LANGUAGES, &now, wanted.as_ref())?;
            json!(now)
        }
        Setting::TimeZone => {
            let launchctl = |run: &mut Run<'_>, args: Argv, ran: &mut Vec<String>| -> Result<String, String> {
                let line = format!("launchctl {}", args.join(" "));
                let (out, err) = run("launchctl", &args)?;
                if !args[0].starts_with("get") {
                    ran.push(line.clone());
                }
                if err.trim().is_empty() { Ok(out) } else { Err(format!("`{line}` failed: {}", err.trim())) }
            };
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Zone(zone)) => {
                    launchctl(run, argv(&["setenv", TZ, zone]), &mut ran)?;
                    Some(Some(zone.clone()))
                }
                Change::Reset => {
                    launchctl(run, argv(&["unsetenv", TZ]), &mut ran)?;
                    Some(None)
                }
                Change::Set(other) => return Err(format!("{TZ} isn't {other:?}")),
            };
            let now = parse_prop(&launchctl(run, argv(&["getenv", TZ]), &mut ran)?);
            if let Some(want) = wanted
                && now != want
            {
                return Err(format!(
                    "TZ reads {} after setting {}",
                    now.as_deref().unwrap_or("nothing"),
                    want.as_deref().unwrap_or("nothing")
                ));
            }
            json!(now)
        }
        Setting::Rtl => {
            let domain = app.unwrap_or(GLOBAL);
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Rtl(on)) => {
                    for key in RTL_KEYS {
                        defaults(run, argv(&["write", domain, key, "-bool", if *on { "YES" } else { "NO" }]), &mut ran)?;
                    }
                    Some(Some(*on))
                }
                Change::Reset => {
                    for key in RTL_KEYS {
                        defaults(run, argv(&["delete", domain, key]), &mut ran)?;
                    }
                    Some(None)
                }
                Change::Set(other) => return Err(format!("rtl isn't {other:?}")),
            };
            let now = defaults_read(run, domain, RTL_KEYS[1])?.and_then(|v| v.first().map(|b| matches!(b.as_str(), "1" | "YES" | "true")));
            if let Some(want) = wanted
                && now != want
            {
                let show = |v: Option<bool>| v.map_or("nothing", |on| if on { "YES" } else { "NO" });
                return Err(format!("{} reads {} after setting {}", RTL_KEYS[1], show(now), show(want)));
            }
            json!(now)
        }
        Setting::HourCycle => {
            let wanted = match &req.change {
                Change::Read => None,
                Change::Set(Wanted::Hours(hours)) => Some(Some(*hours)),
                Change::Reset => Some(None),
                Change::Set(other) => return Err(format!("the clock isn't {other:?}")),
            };
            if let Some(want) = wanted {
                for (hours, key) in HOUR_KEYS {
                    let args =
                        if want == Some(hours) { argv(&["write", GLOBAL, key, "-bool", "YES"]) } else { argv(&["delete", GLOBAL, key]) };
                    defaults(run, args, &mut ran)?;
                }
            }
            let mut now = None;
            for (hours, key) in HOUR_KEYS {
                let on =
                    defaults_read(run, GLOBAL, key)?.is_some_and(|v| matches!(v.first().map(String::as_str), Some("1" | "YES" | "true")));
                now = now.or(on.then_some(hours));
            }
            if let Some(want) = wanted
                && now != want
            {
                return Err(format!("the clock reads {} after setting {}", now.unwrap_or("nothing"), want.unwrap_or("nothing")));
            }
            json!(now)
        }
    };
    let mut out = json!({"setting": req.setting.name(), "value": value, "commands": ran, "restarted": false, "note": ios_note(req)});
    if let Some(b) = app {
        out["bundle_id"] = json!(b);
    }
    Ok(out)
}

/// Compares a key's reading with what was written (`None`: nothing was).
fn check(key: &str, now: &Option<Vec<String>>, wanted: Option<&Option<Vec<String>>>) -> Result<(), String> {
    let Some(want) = wanted else { return Ok(()) };
    let same = match (now, want) {
        (Some(a), Some(b)) => same_tags(a, b),
        (None, None) => true,
        _ => false,
    };
    let show = |v: &Option<Vec<String>>| v.as_ref().map_or_else(|| "nothing".to_owned(), |v| v.join(","));
    if same { Ok(()) } else { Err(format!("{key} reads {} after setting {}", show(now), show(want))) }
}

/// When an iOS change is seen.
pub fn ios_note(req: &Request) -> &'static str {
    match req.setting {
        Setting::Language | Setting::Locale => {
            "apps read it at launch: relaunch an app (terminate, then launch) to see it; SpringBoard keeps the old one until the device reboots"
        }
        Setting::AppLanguage => "the app reads it at launch: relaunch it (terminate, then launch) to see it",
        Setting::TimeZone => {
            "processes the device starts from now on run in it: relaunch an app to see it; it lasts until the device shuts down"
        }
        Setting::Rtl if req.bundle_id.is_some() => "the app reads it at launch: relaunch it (terminate, then launch) to see it",
        Setting::Rtl | Setting::HourCycle => "apps read it at launch: relaunch an app (terminate, then launch) to see it",
    }
}

/// When an Android change is seen (a framework restart's cost is added by the caller).
pub fn android_note(setting: Setting) -> &'static str {
    match setting {
        Setting::Language | Setting::Locale => "Android has one list of system locales: language and locale both set it",
        Setting::AppLanguage => "applied to the app now (its activities are recreated)",
        Setting::TimeZone => "in force now: apps are told the time zone changed",
        Setting::Rtl => "in force now: an open app lays its screen out again",
        Setting::HourCycle => "in force now: an app shows it the next time it formats a time",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_value_goes_back_as_the_call_that_sets_it() {
        assert_eq!(restore_params("language", &json!(["fr-FR", "en"])), json!({"setting": "language", "value": "fr-FR,en"}));
        assert_eq!(restore_params("rtl", &json!(false)), json!({"setting": "rtl", "value": false}));
        for nothing in [Value::Null, json!([])] {
            assert_eq!(restore_params("app_language", &nothing), json!({"setting": "app_language", "reset": true}));
        }
    }

    #[test]
    fn language_tags_are_checked_and_put_in_their_usual_case() {
        assert_eq!(language_tag("fr-ca"), Ok("fr-CA".into()));
        assert_eq!(language_tag("zh_hant_tw"), Ok("zh-Hant-TW".into()));
        assert_eq!(language_tag("EN"), Ok("en".into()));
        assert_eq!(language_tag("es-419"), Ok("es-419".into()));
        assert_eq!(language_tag("ca-ES-valencia"), Ok("ca-ES-valencia".into()));
        assert_eq!(language_tag("de-DE-1996"), Ok("de-DE-1996".into()));
        for bad in ["", "e", "english", "fr-", "fr-C", "en-US-u-nu-arab", "fr;rm -rf", "-fr", "fr FR"] {
            assert!(language_tag(bad).expect_err(bad).contains("isn't a language tag"), "{bad}");
        }
        assert_eq!(language_list("fr-FR, en ,fr-fr"), Ok(vec!["fr-FR".into(), "en".into()]));
        assert!(language_list("fr,,en").is_err());
    }

    #[test]
    fn apple_locale_ids_join_the_region_with_an_underscore() {
        assert_eq!(apple_locale("fr-CA"), "fr_CA");
        assert_eq!(apple_locale("zh-Hant-TW"), "zh-Hant_TW");
        assert_eq!(apple_locale("en"), "en");
        assert_eq!(tag_of_apple_locale("en_US@rg=gbzzzz"), Some("en-US".into()));
        assert_eq!(tag_of_apple_locale("zh-Hant_TW"), Some("zh-Hant-TW".into()));
    }

    #[test]
    fn time_zone_names_are_checked() {
        for ok in ["America/New_York", "UTC", "Etc/GMT+5", "America/Argentina/Buenos_Aires", "America/Port-au-Prince", "EST5EDT"] {
            assert_eq!(time_zone(ok), Ok(ok.to_owned()));
        }
        for bad in ["", "america/new_york", "America//New_York", "../etc/passwd", "America/New York", "Europe/Paris;id", "/UTC"] {
            assert!(time_zone(bad).expect_err(bad).contains("isn't a time zone name"), "{bad}");
        }
        assert!(time_zone(&format!("A{}", "b".repeat(ZONE_MAX))).is_err());
    }

    #[test]
    fn a_request_checks_its_value_reset_and_app() {
        let ios = |s: &str, v: Option<Value>, reset: bool, b: Option<&str>| Request::new(Platform::Ios, s, v.as_ref(), reset, b);
        let android = |s: &str, v: Option<Value>, reset: bool, b: Option<&str>| Request::new(Platform::Android, s, v.as_ref(), reset, b);
        let r = ios("language", Some(json!("fr-fr,en")), false, None).expect("set");
        assert_eq!(r.change, Change::Set(Wanted::Tags(vec!["fr-FR".into(), "en".into()])));
        assert_eq!(ios("locale", None, false, None).expect("read").change, Change::Read);
        assert_eq!(ios("locale", Some(Value::Null), true, None).expect("reset").change, Change::Reset);
        assert!(ios("locale", Some(json!("fr,en")), false, None).expect_err("one").contains("isn't a language tag"));
        assert!(ios("time_zone", Some(json!("UTC")), true, None).expect_err("both").contains("takes no `value`"));
        assert!(ios("app_language", Some(json!("fr")), false, None).expect_err("app").contains("needs `bundle_id`"));
        assert!(ios("language", Some(json!("fr")), false, Some("com.a")).expect_err("device").contains("is the device's"));
        assert!(ios("app_language", Some(json!("fr")), false, Some("-x")).expect_err("bundle").contains("isn't a bundle id"));
        assert_eq!(ios("rtl", Some(json!(true)), false, Some("com.example.app")).expect("app rtl").change, Change::Set(Wanted::Rtl(true)));
        assert!(android("rtl", Some(json!(true)), false, Some("com.example.app")).expect_err("android").contains("whole device"));
        assert!(ios("rtl", Some(json!("yes")), false, None).expect_err("bool").contains("true or false"));
        assert!(ios("time_zone", Some(json!(5)), false, None).expect_err("string").contains("is a string"));
        assert!(ios("timezone", None, false, None).expect_err("name").starts_with("unknown setting `timezone` (language, locale"));
        assert_eq!(
            android("time_zone", Some(json!("Europe/Paris")), false, None).expect("zone").change,
            Change::Set(Wanted::Zone("Europe/Paris".into()))
        );
    }

    #[test]
    fn android_gates_name_the_level_needed() {
        assert!(android_gate(Setting::AppLanguage, 32).expect_err("32").contains("needs API 33 (Android 13); this device is API 32"));
        assert_eq!(android_gate(Setting::AppLanguage, 33), Ok(()));
        assert!(android_gate(Setting::TimeZone, 28).expect_err("28").contains("needs API 29"));
        assert_eq!(android_gate(Setting::TimeZone, 29), Ok(()));
        assert_eq!(android_gate(Setting::Language, 21), Ok(()));
        assert_eq!(android_gate(Setting::Rtl, 21), Ok(()));
    }

    #[test]
    fn android_commands() {
        let tags = vec!["fr-FR".to_owned(), "en".to_owned()];
        assert_eq!(android::system_locales_put(&tags), ["settings", "put", "system", "system_locales", "fr-FR,en"]);
        assert_eq!(android::app_locales_set("com.a.b", &tags), ["cmd", "locale", "set-app-locales", "com.a.b", "--locales", "fr-FR,en"]);
        assert_eq!(android::app_locales_set("com.a.b", &[]), ["cmd", "locale", "set-app-locales", "com.a.b"]);
        assert_eq!(android::set_timezone("UTC"), ["cmd", "alarm", "set-timezone", "UTC"]);
        assert_eq!(android::hours_put("24"), ["settings", "put", "system", "time_12_24", "24"]);
        assert_eq!((parse_hours("24\n"), parse_hours("12"), parse_hours("null\n")), (Some("24"), Some("12"), None));
        assert_eq!(android::rtl_put(true), ["settings", "put", "global", "debug.force_rtl", "1"]);
        assert_eq!(android::restart_as_root(), ["setprop", "ctl.restart", "zygote"]);
    }

    #[test]
    fn a_tag_is_right_to_left_by_its_script_or_its_language() {
        for tag in ["ar-EG", "he-IL", "iw", "fa", "ur-PK", "az-Arab-IR", "ckb"] {
            assert!(is_rtl(tag), "{tag}");
        }
        for tag in ["en-US", "de", "ar-Latn", "sr-Latn-RS", "ku", ""] {
            assert!(!is_rtl(tag), "{tag}");
        }
    }

    #[test]
    fn am_get_config_gives_the_locales_and_direction_in_force() {
        let c = parse_config("config: mcc310-mnc260-en-rUS,fr-rFR-ldltr-sw411dp-w411dp-h842dp-normal-long-notround-port-finger-v34\n")
            .expect("config");
        assert_eq!(c, Config { locales: vec!["en-US".into(), "fr-FR".into()], rtl: false });
        let c = parse_config("abi: arm64-v8a\nconfig: ar-rEG-ldrtl-sw411dp-port-v34\n").expect("rtl");
        assert_eq!(c, Config { locales: vec!["ar-EG".into()], rtl: true });
        let c = parse_config("config: b+sr+Latn+RS,fr-ldltr-sw411dp").expect("bcp");
        assert_eq!(c.locales, ["sr-Latn-RS", "fr"]);
        assert_eq!(parse_config("cmd: Failure calling service activity: Broken pipe (32)\n"), None);
        assert!(config_has(Some(&c), &["sr-latn-rs".into(), "FR".into()]));
        assert!(!config_has(Some(&c), &["fr".into()]));
        assert!(!config_has(None, &[]));
    }

    /// Two calls keeping originals in one file at once both keep theirs: the read-modify-write is
    /// held under the file's lock, so neither writes back a map without the other's key.
    #[test]
    fn concurrent_updates_of_the_saved_originals_keep_both() {
        let dir = std::env::temp_dir().join(format!("simee-locale-saved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("simee").join("locale-saved.json");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|s| {
            for key in [APPLE_LANGUAGES, APPLE_LOCALE] {
                let (path, barrier) = (&path, &barrier);
                s.spawn(move || {
                    barrier.wait();
                    let ((), kept) = update_saved(path, |saved| {
                        // Widens the window between the read and the write.
                        std::thread::sleep(std::time::Duration::from_millis(100));
                        saved.entry(key.to_owned()).or_insert(None);
                    });
                    kept.expect("kept");
                });
            }
        });
        let saved: Saved = serde_json::from_slice(&std::fs::read(&path).expect("saved")).expect("json");
        assert_eq!(saved.keys().map(String::as_str).collect::<Vec<_>>(), [APPLE_LANGUAGES, APPLE_LOCALE]);
        let ((), kept) = update_saved(&path, Saved::clear);
        kept.expect("removed");
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// Android's configuration prints Hebrew, Indonesian and Yiddish by their legacy codes
    /// (`Locale.getLanguage`: iw, in, ji); a tag asked for in either form is in force.
    #[test]
    fn legacy_language_codes_match_their_modern_tags() {
        let c = parse_config("config: mcc310-mnc260-iw-rIL,in-rID,ji-ldltr-sw411dp-v34\n").expect("config");
        assert!(config_has(Some(&c), &["he-IL".into(), "id-ID".into(), "yi".into()]));
        assert!(config_has(Some(&c), &["iw-IL".into(), "in-ID".into(), "ji".into()]));
        let c = parse_config("config: he-rIL,id-rID,yi-ldrtl-sw411dp-v34\n").expect("modern");
        assert!(config_has(Some(&c), &["iw-IL".into(), "in-ID".into(), "ji".into()]));
        assert!(config_has(Some(&c), &["he-IL".into(), "id-ID".into(), "yi".into()]));
        // Only the language changes: the region still has to match, and other codes stay apart.
        assert!(!config_has(Some(&c), &["he".into(), "id-ID".into(), "yi".into()]));
        assert!(!config_has(Some(&c), &["in".into()]));
        let c = parse_config("config: in-rIN-ldltr").expect("in");
        assert!(!config_has(Some(&c), &["hi-IN".into()]));
    }

    #[test]
    fn android_readings() {
        assert_eq!(parse_app_locales("Locales for com.a.b for user 0 are [fr-FR,en]\n"), Ok(vec!["fr-FR".into(), "en".into()]));
        assert_eq!(parse_app_locales("Locales for com.a.b for user 0 are []\n"), Ok(vec![]));
        assert!(parse_app_locales("Unknown package name\n").is_err());
        assert_eq!((parse_rtl("1\n"), parse_rtl("0"), parse_rtl("null\n")), (Some(true), Some(false), None));
        assert_eq!((parse_prop(" UTC\n"), parse_prop("\n")), (Some("UTC".into()), None));
        assert_eq!(split_tags("null"), Vec::<String>::new());
        assert_eq!(default_locales(None, Some("en-US")), ["en-US"]);
        assert_eq!(default_locales(Some("de-DE"), Some("en-US")), ["de-DE"]);
        assert_eq!(restart_note(12_340), "the framework restarted to apply it (12.3 s): every app was stopped, as on a reboot");
    }

    #[test]
    fn defaults_output_is_read_as_strings() {
        assert_eq!(parse_defaults("(\n    \"fr-FR\",\n    en\n)\n"), ["fr-FR", "en"]);
        assert_eq!(parse_defaults("fr_FR\n"), ["fr_FR"]);
        assert_eq!(parse_defaults("(\n)\n"), Vec::<String>::new());
        assert_eq!(parse_defaults(""), Vec::<String>::new());
    }

    /// A device's defaults and launchd environment in memory, answering as the device's tools do.
    #[derive(Default)]
    struct Device {
        defaults: BTreeMap<(String, String), Vec<String>>,
        env: BTreeMap<String, String>,
        log: Vec<String>,
        /// A write that changes nothing (a domain the device ignores).
        inert: bool,
        /// A missing key answers as iOS 27's `defaults` does (#1782), not as macOS's.
        ios27: bool,
    }

    impl Device {
        fn run(&mut self, program: &str, args: &[String]) -> Result<(String, String), String> {
            self.log.push(format!("{program} {}", args.join(" ")));
            let a: Vec<&str> = args.iter().map(String::as_str).collect();
            let key = |d: &str, k: &str| (d.to_owned(), k.to_owned());
            Ok(match (program, a.as_slice()) {
                ("defaults", ["read", d, k]) => match self.defaults.get(&key(d, k)) {
                    Some(v) if v.len() == 1 && *k == APPLE_LOCALE => (format!("{}\n", v[0]), String::new()),
                    Some(v) if *k == RTL_KEYS[0] || *k == RTL_KEYS[1] => (format!("{}\n", v[0]), String::new()),
                    Some(v) => {
                        let items: Vec<String> = v.iter().map(|t| format!("    \"{t}\"")).collect();
                        (format!("(\n{}\n)\n", items.join(",\n")), String::new())
                    }
                    None if self.ios27 => (String::new(), format!("Error: Could not find key '{k}' in domain '{d}'.\n")),
                    None => (String::new(), format!("\nThe domain/default pair of ({d}, {k}) does not exist\n")),
                },
                ("defaults", ["write", d, k, ty, rest @ ..]) => {
                    if !self.inert {
                        let v: Vec<String> = match *ty {
                            "-bool" => vec![if rest == ["YES"] { "1".into() } else { "0".into() }],
                            _ => rest.iter().map(|s| (*s).to_owned()).collect(),
                        };
                        self.defaults.insert(key(d, k), v);
                    }
                    (String::new(), String::new())
                }
                ("defaults", ["delete", d, k]) => match self.defaults.remove(&key(d, k)) {
                    Some(_) => (String::new(), String::new()),
                    None if self.ios27 => {
                        (String::new(), format!("Error: Could not find key '{k}' in domain '{d}'.\nDefaults have not been changed.\n"))
                    }
                    None => (String::new(), format!("Domain ({d}) not found.\nDefaults have not been changed.\n... does not exist")),
                },
                ("launchctl", ["setenv", k, v]) => {
                    self.env.insert((*k).to_owned(), (*v).to_owned());
                    (String::new(), String::new())
                }
                ("launchctl", ["unsetenv", k]) => {
                    self.env.remove(*k);
                    (String::new(), String::new())
                }
                ("launchctl", ["getenv", k]) => (self.env.get(*k).map(|v| format!("{v}\n")).unwrap_or_default(), String::new()),
                _ => (String::new(), format!("fake device: {program} {}", args.join(" "))),
            })
        }
    }

    fn go(
        dev: &mut Device,
        saved: &mut Saved,
        setting: &str,
        value: Option<Value>,
        reset: bool,
        app: Option<&str>,
    ) -> Result<Value, String> {
        let req = Request::new(Platform::Ios, setting, value.as_ref(), reset, app)?;
        ios_apply(&mut |p: &str, a: &[String]| dev.run(p, a), &req, saved)
    }

    #[test]
    fn ios_language_and_locale_set_read_back_and_reset_to_what_the_device_had() {
        let mut dev = Device::default();
        dev.defaults.insert((GLOBAL.into(), APPLE_LANGUAGES.into()), vec!["en-US".into()]);
        let mut saved = Saved::new();
        let r = go(&mut dev, &mut saved, "language", Some(json!("fr-FR,en")), false, None).expect("set");
        assert_eq!(r["value"], json!(["fr-FR", "en"]));
        assert_eq!(r["commands"], json!(["defaults write NSGlobalDomain AppleLanguages -array fr-FR en"]));
        assert_eq!(r["restarted"], false);
        assert!(r["note"].as_str().expect("note").contains("relaunch"));
        // A second set keeps the first original.
        go(&mut dev, &mut saved, "language", Some(json!("de")), false, None).expect("again");
        assert_eq!(saved.get(APPLE_LANGUAGES), Some(&Some(vec!["en-US".to_owned()])));
        assert_eq!(go(&mut dev, &mut saved, "language", None, false, None).expect("read")["value"], json!(["de"]));
        let r = go(&mut dev, &mut saved, "language", None, true, None).expect("reset");
        assert_eq!(r["value"], json!(["en-US"]));
        assert!(saved.is_empty(), "a reset forgets what it put back");
        // A reset with nothing simee set changes nothing.
        let r = go(&mut dev, &mut saved, "language", None, true, None).expect("reset again");
        assert_eq!((r["value"].clone(), r["commands"].clone()), (json!(["en-US"]), json!([])));

        // AppleLocale wasn't there: reset deletes it again.
        let r = go(&mut dev, &mut saved, "locale", Some(json!("zh-hant-tw")), false, None).expect("locale");
        assert_eq!(r["value"], "zh-Hant_TW");
        assert_eq!(r["commands"], json!(["defaults write NSGlobalDomain AppleLocale -string zh-Hant_TW"]));
        let r = go(&mut dev, &mut saved, "locale", None, true, None).expect("reset locale");
        assert_eq!((r["value"].clone(), r["commands"].clone()), (Value::Null, json!(["defaults delete NSGlobalDomain AppleLocale"])));
    }

    #[test]
    fn ios_27_reads_and_resets_keys_that_are_not_set() {
        // iOS 27's `defaults` says "Could not find key" for a key that isn't set (#1782).
        let (mut dev, mut saved) = (Device { ios27: true, ..Device::default() }, Saved::new());
        let app = Some("com.apple.Preferences");
        assert_eq!(go(&mut dev, &mut saved, "rtl", None, false, app).expect("plain read")["value"], Value::Null);
        assert_eq!(go(&mut dev, &mut saved, "rtl", Some(json!(true)), false, app).expect("set")["value"], true);
        let r = go(&mut dev, &mut saved, "rtl", None, true, app).expect("reset reads back absent keys");
        assert_eq!(r["value"], Value::Null);
        // A reset with the keys already gone deletes nothing that's there, and still succeeds.
        assert_eq!(go(&mut dev, &mut saved, "rtl", None, true, app).expect("reset again")["value"], Value::Null);
        assert_eq!(go(&mut dev, &mut saved, "locale", None, false, None).expect("locale read")["value"], Value::Null);
        assert_eq!(go(&mut dev, &mut saved, "language", None, false, None).expect("language read")["value"], Value::Null);
    }

    #[test]
    fn a_missing_key_reads_absent_in_every_runtime_s_words() {
        // macOS and iOS 26 and earlier.
        assert!(key_absent("\nThe domain/default pair of (com.apple.Preferences, AppleLocale) does not exist\n"));
        assert!(key_absent("Domain (com.apple.finder) not found.\nDefaults have not been changed.\n"));
        // iOS 27.
        assert!(key_absent("Error: Could not find key 'AppleKeyboards' in domain 'kCFPreferencesAnyApplication'.\n"));
        assert!(key_absent("Error: Domain 'com.example.none' not found.\n"));
        // Anything else is a failure.
        assert!(!key_absent(""));
        assert!(!key_absent("Could not write domain com.apple.Preferences; exiting"));
        assert!(!key_absent("Rep argument is not a dictionary\nDefaults have not been changed."));
        // "Domain" and "not found" on different lines aren't a missing domain.
        assert!(!key_absent("Domain (com.apple.Preferences) is locked\nfile not found"));
        assert!(!key_absent("Error: writing the Domain failed\nnot found"));
    }

    #[test]
    fn ios_app_language_rtl_and_time_zone() {
        let (mut dev, mut saved) = (Device::default(), Saved::new());
        let app = Some("com.example.app");
        let r = go(&mut dev, &mut saved, "app_language", Some(json!("ar")), false, app).expect("app");
        assert_eq!((r["value"].clone(), r["bundle_id"].clone()), (json!(["ar"]), json!("com.example.app")));
        let r = go(&mut dev, &mut saved, "app_language", None, true, app).expect("app reset");
        assert_eq!((r["value"].clone(), r["commands"].clone()), (Value::Null, json!(["defaults delete com.example.app AppleLanguages"])));

        let r = go(&mut dev, &mut saved, "rtl", Some(json!(true)), false, app).expect("rtl");
        assert_eq!(r["value"], true);
        assert_eq!(
            r["commands"],
            json!([
                "defaults write com.example.app AppleTextDirection -bool YES",
                "defaults write com.example.app NSForceRightToLeftWritingDirection -bool YES"
            ])
        );
        let r = go(&mut dev, &mut saved, "rtl", None, true, None).expect("global reset, nothing set");
        assert_eq!(r["value"], Value::Null);
        assert_eq!(go(&mut dev, &mut saved, "rtl", Some(json!(false)), false, None).expect("off")["value"], false);

        assert_eq!(go(&mut dev, &mut saved, "hour_cycle", None, false, None).expect("the locale's own")["value"], Value::Null);
        for (value, reads) in [(json!(24), "24"), (json!("12"), "12")] {
            assert_eq!(go(&mut dev, &mut saved, "hour_cycle", Some(value), false, None).expect("hours")["value"], reads);
        }
        assert_eq!(go(&mut dev, &mut saved, "hour_cycle", None, true, None).expect("reset")["value"], Value::Null);
        assert!(go(&mut dev, &mut saved, "hour_cycle", Some(json!("13")), false, None).expect_err("hours").contains("12 or 24"));

        let r = go(&mut dev, &mut saved, "time_zone", Some(json!("Asia/Tokyo")), false, None).expect("tz");
        assert_eq!((r["value"].clone(), r["commands"].clone()), (json!("Asia/Tokyo"), json!(["launchctl setenv TZ Asia/Tokyo"])));
        assert_eq!(go(&mut dev, &mut saved, "time_zone", None, false, None).expect("read")["value"], "Asia/Tokyo");
        assert_eq!(go(&mut dev, &mut saved, "time_zone", None, true, None).expect("reset")["value"], Value::Null);
        assert!(saved.is_empty(), "only the global language keys are kept");
    }

    #[test]
    fn an_ios_write_that_does_not_read_back_is_an_error() {
        let (mut dev, mut saved) = (Device { inert: true, ..Device::default() }, Saved::new());
        let e = go(&mut dev, &mut saved, "language", Some(json!("fr")), false, None).expect_err("inert");
        assert_eq!(e, "AppleLanguages reads nothing after setting fr");
        let e = go(&mut dev, &mut saved, "rtl", Some(json!(true)), false, Some("com.a")).expect_err("inert rtl");
        assert_eq!(e, "NSForceRightToLeftWritingDirection reads nothing after setting YES");
    }

    /// The settings file's write time reads as a time; anything else (a refused `su`, no file) is
    /// no stamp (#4183).
    #[test]
    fn a_settings_stamp_is_the_write_time_or_nothing() {
        assert_eq!(parse_stamp("2026-12-15 01:18:09.024000102 -0600\n").as_deref(), Some("2026-12-15 01:18:09.024000102 -0600"));
        assert_eq!(parse_stamp("stat: '/data/system/users/0/settings_system.xml': Permission denied\n"), None);
        assert_eq!(parse_stamp("su: not found\n"), None);
        assert_eq!(parse_stamp(""), None);
        assert_eq!(android::settings_stamp(), ["stat", "-c", "%y", "/data/system/users/0/settings_system.xml"]);
    }
}
