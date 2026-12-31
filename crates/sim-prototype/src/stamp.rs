//! What a prototype's own Android app is (#4050), or its iOS simulator app (#4052), decided from its spec: a package and a link scheme of
//! its own, the permissions its modules need and no others, the colors of its icon and splash screen, and
//! whether the template app can show it at all. `sim_core::apk_stamp` writes the app.
//!
//! The package and scheme are the ones AutoMobile gave a disposable app whose slug is the spec's id
//! (`disposableAppId.ts`), and the permission table is the contract both renderers use.

use std::collections::BTreeSet;

use serde_json::Value;

use crate::asset::media_cap;
use crate::bundle::{asset_references, sha256_hex};
use crate::capability::{Renderer, required_capabilities, uses_oauth};

/// What every prototype app's package starts with.
pub const PACKAGE_PREFIX: &str = "dev.jasonpearson.automobile.app.";
/// The longest part of a package or scheme taken from an id.
const MAX_SLUG: usize = 48;
/// The longest label, in UTF-16 units as the platform counts.
const MAX_LABEL: usize = 120;
/// Contract permission names, and the manifest permissions each is on Android.
const PERMISSIONS: &str = include_str!("../contract/prototype-platform-permissions.json");

/// What each renderer can do.
const CAPABILITIES: &str = include_str!("../contract/prototype-capabilities.json");

/// The app of one prototype.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub package: String,
    pub link_scheme: String,
    pub label: String,
    /// Manifest permissions, sorted.
    pub permissions: Vec<String>,
    /// `0xAARRGGBB`; `None` where neither the caller nor the theme names one.
    pub icon_background: Option<u32>,
    pub splash: Option<u32>,
}

/// What the caller says beside the spec.
#[derive(Clone, Copy, Debug, Default)]
pub struct Options<'a> {
    /// The name under the icon; the spec's id in words when `None`.
    pub label: Option<&'a str>,
    /// `#RRGGBB` or `#AARRGGBB`, behind the icon and the splash screen.
    pub icon_background: Option<&'a str>,
}

/// The capabilities `spec` needs on Android, sorted: what the template app is chosen by.
pub fn needs(spec: &Value) -> Vec<String> {
    needed(spec, Renderer::Android).into_iter().collect()
}

/// The capabilities `spec` needs in an app of its own. The gate table asks for the realtime module for a value taken
/// from an event, `upsertData` and `maxItems` too, because one runtime version brought them together. Every template's
/// renderer has those itself; only a spec that names the module, as one with channels must, needs a transport.
fn needed(spec: &Value, renderer: Renderer) -> BTreeSet<String> {
    let mut all: BTreeSet<String> = required_capabilities(spec, Some(renderer)).into_iter().map(|r| r.capability).collect();
    let names = |list: &str, name: &str| strings(&spec["requires"][list]).iter().any(|n| n == name);
    if !names("platform", "realtime") && !names("capabilities", REALTIME) {
        all.remove(REALTIME);
    }
    // An app that signs in for real has one transport, for the spec's `tokenAudience` origins.
    if uses_oauth(spec) {
        all.remove("prototype_network_v1");
        all.remove("prototype_network_device_v1");
    }
    all
}

/// `spec`'s app, or why it can't have one. `spec` is valid already; `capabilities` are the template's.
pub fn plan(spec: &Value, capabilities: &[String], options: Options<'_>) -> Result<App, String> {
    let id = spec["id"].as_str().filter(|id| !id.trim().is_empty()).ok_or("the spec has no `id`, which names the app")?;
    let missing: Vec<String> = needs(spec).into_iter().filter(|c| !capabilities.contains(c)).collect();
    if !missing.is_empty() {
        return Err(format!("the template app can't show this spec: it lacks {}. Nothing was written", missing.join(", ")));
    }
    let (package, link_scheme) = identity(id);
    let chosen = chosen(options)?;
    Ok(App {
        package,
        link_scheme,
        label: options.label.map_or_else(|| Ok(words(id)), label)?,
        permissions: permissions(spec)?,
        icon_background: icon_background(spec, chosen),
        splash: chosen.or_else(|| theme_color(spec, &["background", "surface"])),
    })
}

/// The iOS simulator app of one prototype (#4052).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IosApp {
    pub bundle_id: String,
    pub link_scheme: String,
    pub label: String,
    /// `Info.plist` usage descriptions by key: the spec's own purposes.
    pub usage: Vec<(String, String)>,
    /// Whether it goes on playing in a picture-in-picture window, which iOS wants the `audio` background mode for.
    pub plays_in_background: bool,
    pub icon_background: Option<u32>,
}

/// Channels to a server.
const REALTIME: &str = "prototype_platform_realtime_v1";

/// A stamped app has it when its spec needs it: iOS wants a background mode for it.
const PICTURE_IN_PICTURE: &str = "prototype_platform_media_pip_v1";

/// The platform modules the viewer registers itself (`makeSystemRegistry` and its notifications) and links, which the
/// table doesn't say: its `ios` is what the renderer does in any app. A stamped app advertises these; the viewer
/// itself has no player, so not the `media` ones.
pub const VIEWER_CAPABILITIES: [&str; 20] = [
    "prototype_links_v1",
    "prototype_platform_audio_v1",
    "prototype_platform_battery_v1",
    "prototype_platform_biometric_v1",
    "prototype_platform_cast_v1",
    "prototype_platform_connectivity_v1",
    "prototype_platform_links_v1",
    "prototype_platform_location_v1",
    "prototype_platform_media_fullscreen_v1",
    PICTURE_IN_PICTURE,
    "prototype_platform_media_v1",
    "prototype_platform_notifications_scheduled_v1",
    "prototype_platform_notifications_v1",
    "prototype_platform_permissions_v1",
    "prototype_platform_power_v1",
    "prototype_platform_push_v1",
    "prototype_platform_secureStorage_v1",
    "prototype_platform_sensors_v1",
    "prototype_platform_settings_v1",
    "prototype_platform_share_v1",
];

/// `spec`'s iOS app, or why it can't have one. `spec` is valid already.
pub fn plan_ios(spec: &Value, options: Options<'_>) -> Result<IosApp, String> {
    let id = spec["id"].as_str().filter(|id| !id.trim().is_empty()).ok_or("the spec has no `id`, which names the app")?;
    let table: Value = serde_json::from_str(CAPABILITIES).map_err(|e| format!("the capability table: {e}"))?;
    let on_ios = |name: &str| {
        VIEWER_CAPABILITIES.contains(&name)
            || table["capabilities"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["name"] == name && strings(&c["on"]).iter().any(|on| on == "ios"))
    };
    let needed = needed(spec, Renderer::Ios);
    let plays_in_background = needed.contains(PICTURE_IN_PICTURE);
    let missing: BTreeSet<String> = needed.into_iter().filter(|c| !on_ios(c)).collect();
    if !missing.is_empty() {
        let missing: Vec<String> = missing.into_iter().collect();
        return Err(format!("the iOS viewer can't show this spec: it lacks {}. Nothing was written", missing.join(", ")));
    }
    let requires = &spec["requires"];
    let background: Vec<String> = strings(&requires["background"]).into_iter().filter(|b| b != "remoteNotification").collect();
    if !background.is_empty() {
        return Err(format!(
            "the spec asks to run in the background ({}), and the iOS viewer does nothing there. Nothing was written",
            background.join(", ")
        ));
    }
    let permissions: Value = serde_json::from_str(PERMISSIONS).map_err(|e| format!("the permission table: {e}"))?;
    let mut usage = Vec::new();
    for p in requires["permissions"].as_array().into_iter().flatten() {
        let name = p["name"].as_str().unwrap_or_default();
        let row = permissions.get(name).ok_or_else(|| format!("the spec asks for `{name}`, a permission iOS has no name for here"))?;
        if let (Some(key), Some(purpose)) = (row["ios"]["usageKey"].as_str(), p["purpose"].as_str()) {
            usage.push((key.to_owned(), purpose.to_owned()));
        }
    }
    if strings(&requires["platform"]).iter().any(|m| m == "biometric") {
        usage.push(("NSFaceIDUsageDescription".into(), "Confirm your identity when this prototype asks you to authenticate.".into()));
    }
    let (package, link_scheme) = identity(id);
    Ok(IosApp {
        // A bundle id has no underscores.
        bundle_id: package.replace('_', "-"),
        link_scheme,
        label: options.label.map_or_else(|| Ok(words(id)), label)?,
        usage,
        plays_in_background,
        icon_background: icon_background(spec, chosen(options)?),
    })
}

/// The color the caller names behind the icon.
fn chosen(options: Options<'_>) -> Result<Option<u32>, String> {
    options.icon_background.map(|c| color(c).ok_or_else(|| format!("`icon_background` is #RRGGBB or #AARRGGBB, not `{c}`"))).transpose()
}

fn icon_background(spec: &Value, chosen: Option<u32>) -> Option<u32> {
    chosen.or_else(|| theme_color(spec, &["primary"]).or_else(|| color(spec["theme"]["colors"]["seed"].as_str()?)))
}

fn strings(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The package and link scheme of the prototype `id`. The package always carries 8 hex digits of the id's
/// SHA-256. The scheme does too where the id's own letters don't fit in one, or end like such a digest, so
/// two ids share either only if those digits match too.
pub fn identity(id: &str) -> (String, String) {
    let mut slug = String::new();
    for c in id.chars().map(|c| c.to_ascii_lowercase()) {
        if c.is_ascii_alphanumeric() {
            slug.push(c);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    // A package's part starts with a letter.
    if !slug.starts_with(|c: char| c.is_ascii_alphabetic()) {
        slug.insert_str(0, "p-");
    }
    slug.truncate(MAX_SLUG);
    let slug = slug.trim_end_matches('-');
    let digest = &sha256_hex(id.as_bytes())[..8];
    let ends_like_one = slug.rsplit_once('-').is_some_and(|(_, end)| end.len() == 8 && end.bytes().all(|b| b.is_ascii_hexdigit()));
    let scheme = if slug == id && !ends_like_one { format!("amp-{slug}") } else { format!("amp-{slug}-{digest}") };
    (format!("{PACKAGE_PREFIX}{}_{digest}", slug.replace('-', "_")), scheme)
}

/// `news-reader` as `News Reader`.
fn words(id: &str) -> String {
    let word = |w: &str| {
        let mut c = w.chars();
        c.next().map_or_else(String::new, |first| first.to_uppercase().chain(c).collect())
    };
    let all: Vec<String> = id.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(word).collect();
    if all.is_empty() { "Prototype".into() } else { all.join(" ").chars().take(MAX_LABEL / 2).collect() }
}

/// `text` as an app's name: one line, with nothing that hides or reorders what it says.
fn label(text: &str) -> Result<String, String> {
    let text = text.trim();
    let hidden = |c: char| {
        c.is_control() || matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{2028}' | '\u{2029}')
    };
    if text.is_empty() || text.encode_utf16().count() > MAX_LABEL || text.contains(hidden) {
        return Err(format!("`label` is one line of 1 to {MAX_LABEL} characters, with no control or direction characters"));
    }
    Ok(text.to_owned())
}

/// `#RRGGBB` (opaque) or `#AARRGGBB`.
pub fn color(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#').filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let n = u32::from_str_radix(hex, 16).ok()?;
    match hex.len() {
        6 => Some(0xff00_0000 | n),
        8 => Some(n),
        _ => None,
    }
}

/// The first of `roles` the spec's theme names, for the mode it opens in: the mode's own colors win, as
/// they do in the renderer. A theme that follows the device is stamped in its light colors.
fn theme_color(spec: &Value, roles: &[&str]) -> Option<u32> {
    let theme = &spec["theme"];
    let colors = &theme["colors"];
    let mode = if theme["mode"] == "dark" { "dark" } else { "light" };
    let named = |role: &&str| [&colors[mode][*role], &colors[*role]].into_iter().find_map(|c| color(c.as_str()?));
    roles.iter().find_map(named)
}

/// The manifest permissions `spec` needs: what its `requires.permissions` are on Android, the one the
/// biometric module's prompt needs, the one for a notification's `progress.promote`, and `INTERNET`, which every AutoMobile prototype app declares. The
/// validator already holds each call to a permission the spec declares.
fn permissions(spec: &Value) -> Result<Vec<String>, String> {
    let table: Value = serde_json::from_str(PERMISSIONS).map_err(|e| format!("the permission table: {e}"))?;
    let requires = &spec["requires"];
    let mut out = BTreeSet::from(["android.permission.INTERNET".to_owned()]);
    for name in requires["permissions"].as_array().into_iter().flatten().filter_map(|p| p["name"].as_str()) {
        let row = table.get(name).ok_or_else(|| format!("the spec asks for `{name}`, a permission Android has no name for here"))?;
        out.extend(strings(&row["android"]["manifest"]));
    }
    if strings(&requires["platform"]).iter().any(|m| m == "biometric") {
        out.insert("android.permission.USE_BIOMETRIC".into());
    }
    if promotes(spec) {
        out.insert("android.permission.POST_PROMOTED_NOTIFICATIONS".into());
    }
    // A push needs no service of the app's own; every other kind of background work does.
    let services: Vec<String> = strings(&requires["background"]).into_iter().filter(|b| b != "remoteNotification").collect();
    if !services.is_empty() {
        return Err(format!(
            "the spec asks to run in the background ({}), and the template app has no foreground service to do it in. Nothing was written",
            services.join(", ")
        ));
    }
    Ok(out.into_iter().collect())
}

/// Whether the spec asks for a live update anywhere: in a call, or in the state or data a call's progress is
/// bound to.
fn promotes(spec: &Value) -> bool {
    match spec {
        Value::Object(fields) => fields.iter().any(|(k, v)| (k == "promote" && *v == Value::Bool(true)) || promotes(v)),
        Value::Array(items) => items.iter().any(promotes),
        _ => false,
    }
}

/// Checks the files given for a spec, by id and type, and returns the ids of the files it names that
/// weren't given: the app draws a placeholder or the default font for those, and a player stops with an error.
pub fn check_assets(spec: &Value, given: &[(&str, &str)]) -> Result<Vec<String>, String> {
    for (id, mime) in given {
        // The id is a file name in the app.
        let part = |p: &str| !p.is_empty() && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
        if !id.split('.').all(part) {
            return Err(format!("asset `{id}`: in an app an id is letters, digits, `_`, `-` and single dots between them"));
        }
        if !["image/", "font/"].iter().any(|k| mime.starts_with(k)) && media_cap(mime).is_none() {
            return Err(format!("asset `{id}` is {mime}: the template app opens images, fonts, video, audio and captions only"));
        }
    }
    Ok(asset_references(spec).into_iter().filter(|id| !given.iter().any(|(g, _)| g == id)).collect())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use serde_json::json;

    fn spec(id: &str, more: Value) -> Value {
        let mut spec = json!({"id": id, "window": {"placement": {"type": "fullscreen"}}, "root": {"type": "text", "text": "Hello"}});
        spec.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        spec
    }

    /// Every capability a gate names but the network's, which the template has no transport for.
    fn template() -> Vec<String> {
        crate::capability::table().iter().map(|g| g.capability.clone()).filter(|c| !c.contains("_network_")).collect()
    }

    fn app(spec: &Value) -> App {
        crate::validate_value(spec, &crate::ValidationOptions::default()).unwrap();
        plan(spec, &template(), Options::default()).unwrap()
    }

    /// A real sign-in is an app's alone (#4094): the shell lists it, and its transport is what a `request` needs.
    #[test]
    fn a_real_sign_in_is_an_app_of_its_own() {
        let all: Value = serde_json::from_str(include_str!("../contract/prototype-capabilities.json")).unwrap();
        let on_shell = |c: &&Value| c["on"].as_array().unwrap().contains(&json!("app_shell"));
        let shell: Vec<String> =
            all["capabilities"].as_array().unwrap().iter().filter(on_shell).map(|c| c["name"].as_str().unwrap().to_owned()).collect();
        let server = "https://api.example.test";
        let auth = json!({"provider": "oauth", "clientId": "app", "authorizationEndpoint": format!("{server}/authorize"),
            "tokenEndpoint": format!("{server}/token"), "tokenAudience": [server]});
        let button = json!({"type": "button", "label": "Me",
            "onTap": [{"type": "request", "url": format!("{server}/me"), "via": "device", "into": "/data/me"}]});
        let signs_in = spec("news", json!({"requires": {"platform": ["auth"]}, "auth": auth, "data": {}, "root": button}));
        crate::validate_value(&signs_in, &crate::ValidationOptions::default()).unwrap();
        assert!(plan(&signs_in, &shell, Options::default()).is_ok());
        let without = spec("news", json!({"data": {}, "root": signs_in["root"].clone()}));
        assert!(plan(&without, &shell, Options::default()).unwrap_err().contains("prototype_network"));
        let older: Vec<String> = shell.iter().filter(|c| *c != "prototype_platform_auth_oauth_v1").cloned().collect();
        assert!(plan(&signs_in, &older, Options::default()).unwrap_err().contains("prototype_platform_auth_oauth_v1"));
        assert!(plan_ios(&signs_in, Options::default()).unwrap_err().contains("prototype_platform_auth_oauth_v1"));
    }

    /// The capabilities the app shell lists: a voice note is an app that asks for the microphone, and a
    /// spec that doesn't record is one that can't (#5704).
    #[test]
    fn only_an_app_that_records_declares_the_microphone() {
        let all: Value = serde_json::from_str(include_str!("../contract/prototype-capabilities.json")).unwrap();
        let on_shell = |c: &&Value| c["on"].as_array().unwrap().contains(&json!("app_shell"));
        let shell: Vec<String> =
            all["capabilities"].as_array().unwrap().iter().filter(on_shell).map(|c| c["name"].as_str().unwrap().to_owned()).collect();
        let button =
            json!({"type": "button", "label": "Record", "onTap": [{"type": "platform", "call": "audioRecorder.start", "args": {}}]});
        let requires = json!({"platform": ["audioRecorder"], "permissions": [{"name": "microphone", "purpose": "To record a note."}]});
        let valid = |spec: &Value| crate::validate_value(spec, &crate::ValidationOptions::default());
        let recording = spec("a", json!({"requires": requires, "root": button}));
        valid(&recording).unwrap();
        let permissions = |spec: &Value| plan(spec, &shell, Options::default()).unwrap().permissions;
        assert_eq!(permissions(&recording), ["android.permission.INTERNET", "android.permission.RECORD_AUDIO"]);
        assert_eq!(permissions(&spec("a", json!({}))), ["android.permission.INTERNET"]);
        // A call without the permission is no valid spec, so none gets as far as an app that can't ask.
        let undeclared = spec("a", json!({"requires": {"platform": ["audioRecorder"]}, "root": button}));
        let e = valid(&undeclared).unwrap_err();
        assert!(format!("{e:?}").contains("requires permission microphone in requires.permissions"), "{e:?}");
    }

    /// The text of a reply is a value from an event: no channel, so no transport (#4052).
    #[test]
    fn a_value_from_an_event_needs_no_channel_and_a_channel_does() {
        let shell: Vec<String> = template().into_iter().filter(|c| c != REALTIME).collect();
        let reply = json!({"notifications.reply": [
            {"type": "setState", "key": "said", "value": {"event": "/reply"}},
            {"type": "appendData", "path": "/data/all", "value": {"event": "/reply"}, "maxItems": 20}]});
        let mut requires = json!({"platform": ["notifications"], "permissions": [{"name": "notifications", "purpose": "Messages"}]});
        let answered = |requires: &Value, more: Value| {
            let mut spec =
                spec("chat", json!({"state": {"said": ""}, "data": {"all": []}, "requires": requires, "platform": {"on": reply}}));
            spec.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            crate::validate_value(&spec, &crate::ValidationOptions::default()).unwrap();
            spec
        };
        let plain = answered(&requires, json!({}));
        plan(&plain, &shell, Options::default()).unwrap();
        plan_ios(&plain, Options::default()).unwrap();
        requires["platform"] = json!(["notifications", "realtime"]);
        let channel = json!({"channels": {"feed": {"kind": "sse", "url": "https://example.com/feed", "via": "device"}}});
        let live = answered(&requires, channel);
        for refused in [plan(&live, &shell, Options::default()).unwrap_err(), plan_ios(&live, Options::default()).unwrap_err()] {
            assert!(refused.contains(REALTIME), "{refused}");
        }
    }

    #[test]
    fn two_specs_are_two_apps() {
        let (a, b) = (app(&spec("news-reader", json!({}))), app(&spec("todo", json!({}))));
        // `disposableAppId("android", "news-reader")` in AutoMobile: the digest is `printf news-reader | shasum -a 256`.
        assert_eq!(a.package, "dev.jasonpearson.automobile.app.news_reader_9486cbbc");
        assert_eq!((a.link_scheme.as_str(), a.label.as_str()), ("amp-news-reader", "News Reader"));
        assert_ne!((&a.package, &a.link_scheme), (&b.package, &b.link_scheme));
    }

    #[test]
    fn any_id_gives_a_package_and_scheme_android_takes_and_no_two_share_one() {
        let long = "very-".repeat(40);
        let ids = [
            "home",
            "Home",
            "HOME",
            "home ",
            "home!",
            "ho-me",
            "ho_me",
            "ho.me",
            "2048",
            "新闻",
            "日本",
            "-",
            "a--b",
            "a-b",
            "class",
            &long,
            &long[1..],
        ];
        let (mut packages, mut schemes) = (BTreeSet::new(), BTreeSet::new());
        for id in ids {
            let (package, scheme) = identity(id);
            let last = package.strip_prefix(PACKAGE_PREFIX).unwrap();
            assert!(last.starts_with(|c: char| c.is_ascii_lowercase()), "{id}: {package}");
            assert!(last.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'), "{id}: {package}");
            assert!(scheme.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'), "{id}: {scheme}");
            assert!(package.len() <= 100 && packages.insert(package) && schemes.insert(scheme), "{id}");
        }
        // An id spelled like another's scheme doesn't take it.
        let taken = identity("My App").1;
        assert_ne!(identity(taken.strip_prefix("amp-").unwrap()).1, taken);
    }

    #[test]
    fn an_app_asks_for_what_its_modules_need_and_nothing_else() {
        let needs = |permissions: &[&str], platform: &[&str]| {
            let mut requires = json!({});
            if !permissions.is_empty() {
                requires["permissions"] = permissions.iter().map(|p| json!({"name": p, "purpose": "To show it."})).collect();
            }
            if !platform.is_empty() {
                requires["platform"] = json!(platform);
            }
            let spec = spec("a", if requires == json!({}) { json!({}) } else { json!({"requires": requires}) });
            let all = app(&spec).permissions;
            assert!(all.is_sorted());
            all.iter().map(|p| p.strip_prefix("android.permission.").unwrap().to_owned()).collect::<Vec<_>>().join(" ")
        };
        assert_eq!(needs(&[], &[]), "INTERNET");
        assert_eq!(needs(&["location"], &["location"]), "ACCESS_COARSE_LOCATION ACCESS_FINE_LOCATION INTERNET");
        assert_eq!(needs(&["notifications"], &["notifications"]), "INTERNET POST_NOTIFICATIONS");
        assert_eq!(needs(&[], &["biometric"]), "INTERNET USE_BIOMETRIC");
        assert_eq!(needs(&["photosAdd"], &[]), "INTERNET");
        assert_eq!(needs(&["microphone", "speech"], &[]), "INTERNET RECORD_AUDIO");
        let live = |promote: bool| {
            let progress = json!({"value": 0.5, "promote": promote});
            app(&spec("a", json!({"data": {"upload": progress}}))).permissions.iter().any(|p| p.ends_with(".POST_PROMOTED_NOTIFICATIONS"))
        };
        assert!(live(true) && !live(false));
    }

    #[test]
    fn an_ios_app_has_its_own_id_and_says_why_it_asks() {
        let requires = json!({"platform": ["notifications", "biometric"], "permissions": [
            {"name": "notifications", "purpose": "To remind you."}, {"name": "location", "purpose": "To show shops near you."}]});
        let news = spec("news-reader", json!({"requires": requires, "theme": {"colors": {"seed": "#102030"}}}));
        crate::validate_value(&news, &crate::ValidationOptions::default()).unwrap();
        let app = plan_ios(&news, Options::default()).unwrap();
        assert_eq!(app.bundle_id, "dev.jasonpearson.automobile.app.news-reader-9486cbbc");
        assert_eq!(
            (app.link_scheme.as_str(), app.label.as_str(), app.icon_background),
            ("amp-news-reader", "News Reader", Some(0xff10_2030))
        );
        let keys: Vec<&str> = app.usage.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["NSLocationWhenInUseUsageDescription", "NSFaceIDUsageDescription"]);
        assert_eq!(app.usage[0].1, "To show shops near you.");
        let refused = |more: Value| plan_ios(&spec("a", more), Options::default()).unwrap_err();
        assert!(refused(json!({"requires": {"background": ["audio"]}})).contains("audio"));
        assert!(refused(json!({"requires": {"capabilities": ["prototype_unknown_v9"]}})).contains("prototype_unknown_v9"));
        plan_ios(&spec("a", json!({"requires": {"background": ["remoteNotification"]}})), Options::default()).unwrap();
    }

    #[test]
    fn a_map_is_what_the_map_template_is_chosen_by() {
        let map = spec("a", json!({"requires": {"platform": ["map"]}, "root": {"type": "map", "camera": {"lat": 1, "lng": 2, "zoom": 3}}}));
        assert!(needs(&map).iter().any(|c| c == "prototype_platform_map_v1"), "{:?}", needs(&map));
        assert!(!needs(&spec("a", json!({}))).iter().any(|c| c.contains("map")));
    }

    #[test]
    fn what_the_template_cannot_do_is_refused_by_name() {
        let refused = |more: Value| plan(&spec("a", more), &template(), Options::default()).unwrap_err();
        let e = refused(json!({"requires": {"capabilities": ["prototype_network_v1"]}}));
        assert!(e.contains("prototype_network_v1") && e.contains("Nothing was written"), "{e}");
        let e = refused(json!({"requires": {"background": ["location"]}}));
        assert!(e.contains("location") && e.contains("foreground service"), "{e}");
        assert!(plan(&spec(" ", json!({})), &template(), Options::default()).unwrap_err().contains("no `id`"));
        let with = |options| plan(&spec("a", json!({})), &template(), options).unwrap_err();
        assert!(with(Options { icon_background: Some("red"), ..Options::default() }).contains("not `red`"));
        for bad in ["", "two\nlines", "a\u{202e}b", &"x".repeat(121)] {
            assert!(with(Options { label: Some(bad), ..Options::default() }).contains("one line"), "{bad:?}");
        }
    }

    #[test]
    fn the_colors_are_the_callers_then_the_themes() {
        let colors = |theme: Value| {
            let a = app(&spec("a", if theme.is_null() { json!({}) } else { json!({"theme": theme}) }));
            (a.icon_background, a.splash)
        };
        assert_eq!(colors(Value::Null), (None, None));
        assert_eq!(colors(json!({"colors": {"seed": "#102030"}})), (Some(0xff10_2030), None));
        let both = json!({"primary": "#010101", "surface": "#020202", "light": {"background": "#030303"}, "dark": {"background": "#80040404", "primary": "#050505"}});
        assert_eq!(colors(json!({"colors": both})), (Some(0xff01_0101), Some(0xff03_0303)));
        assert_eq!(colors(json!({"mode": "dark", "colors": both})), (Some(0xff05_0505), Some(0x8004_0404)));
        let options = Options { icon_background: Some("#abcdef"), label: Some(" Mine ") };
        let a = plan(&spec("a", json!({"theme": {"colors": both}})), &template(), options).unwrap();
        assert_eq!((a.icon_background, a.splash, a.label.as_str()), (Some(0xffab_cdef), Some(0xffab_cdef), "Mine"));
    }

    #[test]
    fn assets_are_files_the_app_can_open() {
        let spec = spec(
            "a",
            json!({"root": {"type": "column", "children": [{"type": "image", "asset": "logo"}, {"type": "image", "asset": "hero.png"}]}}),
        );
        assert_eq!(check_assets(&spec, &[("logo", "image/png"), ("extra", "font/ttf")]).unwrap(), ["hero.png"]);
        for (id, mime, why) in
            [("../logo", "image/png", "letters"), ("a..b", "image/png", "letters"), ("logo", "text/x-shader", "captions only")]
        {
            assert!(check_assets(&spec, &[(id, mime)]).unwrap_err().contains(why), "{id}");
        }
    }

    #[test]
    fn a_players_files_are_named_and_taken() {
        let player = json!({"kind": "video", "source": {"asset": "clip"}});
        let node = json!({"type": "videoPlayer", "player": "main", "captions": [{"source": {"asset": "words"}}]});
        let spec = spec("a", json!({"media": {"players": {"main": player}}, "root": node}));
        assert_eq!(check_assets(&spec, &[("words", "text/vtt")]).unwrap(), ["clip"]);
        assert!(check_assets(&spec, &[("words", "text/vtt"), ("clip", "video/mp4")]).unwrap().is_empty());
    }
}
