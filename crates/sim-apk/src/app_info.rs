//! `app_info` (#2443): one installed app's version, SDK levels, debuggability, signing, entry
//! points and deep links, from what each platform keeps. Android: `dumpsys package <package>`
//! ([`parse_dumpsys_package`]) and the base APK's signing block (`apk_sign`). iOS: the bundle's
//! `Info.plist` and its executable's signature and entitlements (`codesign`). The answers of both
//! platforms share their keys where the meaning is the same (`bundle_id`, `version`, `build`,
//! `debuggable`, `signing`, `deep_links`).

use serde_json::{Value, json};

/// One intent filter of an activity, from the Activity Resolver Table.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct IntentFilter {
    /// The component, as `dumpsys` prints it (`com.example.app/.MainActivity`).
    pub activity: String,
    pub actions: Vec<String>,
    pub categories: Vec<String>,
    pub schemes: Vec<String>,
    /// `host` or `host:port`.
    pub authorities: Vec<String>,
    /// Path patterns: a prefix ends in `*`, a suffix starts with one, a glob is as written.
    pub paths: Vec<String>,
    pub mime_types: Vec<String>,
    /// `android:autoVerify`: an App Links filter.
    pub auto_verify: bool,
}

impl IntentFilter {
    fn is_launcher(&self) -> bool {
        self.actions.iter().any(|a| a == "android.intent.action.MAIN")
            && self.categories.iter().any(|c| c == "android.intent.category.LAUNCHER")
    }

    fn is_deep_link(&self) -> bool {
        self.actions.iter().any(|a| a == "android.intent.action.VIEW")
            && self.categories.iter().any(|c| c == "android.intent.category.BROWSABLE")
            && !self.schemes.is_empty()
    }

    fn to_json(&self) -> Value {
        json!({"activity": self.activity, "actions": self.actions, "categories": self.categories, "schemes": self.schemes,
            "authorities": self.authorities, "paths": self.paths, "mime_types": self.mime_types, "auto_verify": self.auto_verify})
    }
}

/// What `dumpsys package <package>` says of the package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AndroidPackage {
    pub package: String,
    pub version_name: Option<String>,
    pub version_code: Option<u64>,
    pub min_sdk: Option<u32>,
    pub target_sdk: Option<u32>,
    /// `flags` has `DEBUGGABLE` (`android:debuggable`).
    pub debuggable: bool,
    /// As the device prints it: local time, `YYYY-MM-DD HH:MM:SS`.
    pub first_install_time: Option<String>,
    pub last_update_time: Option<String>,
    /// The APK signature scheme the package manager verified (`apkSigningVersion`).
    pub apk_signing_version: Option<u32>,
    /// The package's activities' intent filters, each once.
    pub filters: Vec<IntentFilter>,
    /// Its state for each user the device has, in the order printed.
    pub users: Vec<UserState>,
}

/// A package's `User <id>:` line (#5586): `None` where the release doesn't print the word.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UserState {
    pub user: u32,
    pub hidden: Option<bool>,
    pub suspended: Option<bool>,
}

impl AndroidPackage {
    /// The package's state for `user`, or for the only user there is.
    pub fn state_for(&self, user: Option<u32>) -> UserState {
        match (user, self.users.as_slice()) {
            (_, [only]) => *only,
            (Some(user), all) => all.iter().find(|u| u.user == user).copied().unwrap_or_default(),
            (None, _) => UserState::default(),
        }
    }
}

/// A `User 0: ceDataInode=1 installed=true hidden=false suspended=false ...` line.
fn user_state(line: &str) -> Option<UserState> {
    let (user, rest) = line.strip_prefix("User ")?.split_once(':')?;
    let flag = |name| field(rest, name).and_then(|v| v.parse().ok());
    Some(UserState { user: user.parse().ok()?, hidden: flag("hidden"), suspended: flag("suspended") })
}

fn indent(line: &str) -> usize {
    line.len() - line.trim_start().len()
}

/// The quoted value at the start of `text` (`"x"` → `x`).
fn quoted(text: &str) -> Option<&str> {
    text.trim().strip_prefix('"')?.split_once('"').map(|(v, _)| v)
}

/// `PatternMatcher{PREFIX: /items}` as a pattern.
fn path_pattern(text: &str) -> Option<String> {
    let inner = quoted(text)?;
    let Some(body) = inner.strip_prefix("PatternMatcher{").and_then(|b| b.strip_suffix('}')) else { return Some(inner.to_owned()) };
    let (kind, value) = body.split_once(": ")?;
    Some(match kind {
        "PREFIX" => format!("{value}*"),
        "SUFFIX" => format!("*{value}"),
        _ => value.to_owned(),
    })
}

/// The `<id> <component> filter <id>` line of a resolver table: (component, filter id).
fn filter_head(line: &str) -> Option<(&str, &str)> {
    let mut words = line.split_whitespace();
    let (_, component, kw, id) = (words.next()?, words.next()?, words.next()?, words.next().unwrap_or_default());
    (kw == "filter" && component.contains('/') && words.next().is_none()).then_some((component, id))
}

fn push_once(list: &mut Vec<String>, value: &str) {
    if !list.iter().any(|v| v == value) {
        list.push(value.to_owned());
    }
}

/// The receivers of `package` that take `action`, by its `dumpsys package`.
pub fn receivers_of(text: &str, package: &str, action: &str) -> Vec<String> {
    let mut found = Vec::new();
    for f in resolver_filters(text, "Receiver Resolver Table:", package) {
        if f.actions.iter().any(|a| a == action) {
            push_once(&mut found, &f.activity);
        }
    }
    found
}

/// The filters of `package`'s components in one resolver table (`Activity Resolver Table:`), each
/// once (a filter is listed under every action, scheme and type it has).
fn resolver_filters(text: &str, table: &str, package: &str) -> Vec<IntentFilter> {
    let mut lines = text.lines().skip_while(|l| l.trim_end() != table).skip(1);
    let mut seen: Vec<(String, String)> = Vec::new();
    let mut out: Vec<IntentFilter> = Vec::new();
    let mut current: Option<(usize, IntentFilter)> = None;
    let finish = |current: &mut Option<(usize, IntentFilter)>, out: &mut Vec<IntentFilter>| {
        if let Some((_, f)) = current.take() {
            out.push(f);
        }
    };
    for line in lines.by_ref() {
        if !line.trim().is_empty() && indent(line) == 0 {
            break;
        }
        let body = line.trim();
        if let Some((at, filter)) = current.as_mut()
            && indent(line) > *at
            && !body.is_empty()
        {
            if let Some(v) = body.strip_prefix("Action:").and_then(quoted) {
                push_once(&mut filter.actions, v);
            } else if let Some(v) = body.strip_prefix("Category:").and_then(quoted) {
                push_once(&mut filter.categories, v);
            } else if let Some(v) = body.strip_prefix("Scheme:").and_then(quoted) {
                push_once(&mut filter.schemes, v);
            } else if let Some(rest) = body.strip_prefix("Authority:") {
                if let Some(host) = quoted(rest) {
                    let port = rest.rsplit_once(':').map(|(_, p)| p.trim()).filter(|p| *p != "-1" && p.parse::<u16>().is_ok());
                    push_once(&mut filter.authorities, &port.map_or_else(|| host.to_owned(), |p| format!("{host}:{p}")));
                }
            } else if let Some(v) = body.strip_prefix("Path:").and_then(path_pattern) {
                push_once(&mut filter.paths, &v);
            } else if let Some(v) = body.strip_prefix("Type:").or_else(|| body.strip_prefix("StaticType:")).and_then(quoted) {
                push_once(&mut filter.mime_types, v);
            } else if body == "AutoVerify=true" {
                filter.auto_verify = true;
            }
            continue;
        }
        if current.is_some() {
            finish(&mut current, &mut out);
        }
        let Some((component, id)) = filter_head(body) else { continue };
        let ours = component.split_once('/').is_some_and(|(p, _)| p == package);
        let key = (component.to_owned(), id.to_owned());
        if ours && !seen.contains(&key) {
            seen.push(key);
            current = Some((indent(line), IntentFilter { activity: component.to_owned(), ..IntentFilter::default() }));
        }
    }
    finish(&mut current, &mut out);
    out
}

/// `field=` in `line` (up to the next space).
fn field<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    line.split_whitespace().find_map(|w| w.strip_prefix(name)?.strip_prefix('='))
}

/// `dumpsys package <package>`'s view of `package`: `None` when the output has no
/// `Package [<package>]` section (not installed).
pub fn parse_dumpsys_package(text: &str, package: &str) -> Option<AndroidPackage> {
    let head = format!("Package [{package}]");
    let mut lines = text.lines().skip_while(|l| !l.trim_start().starts_with(&head));
    let at = indent(lines.next()?);
    let mut pkg = AndroidPackage {
        package: package.to_owned(),
        filters: resolver_filters(text, "Activity Resolver Table:", package),
        ..AndroidPackage::default()
    };
    for line in lines {
        if !line.trim().is_empty() && indent(line) <= at {
            break;
        }
        let body = line.trim();
        if let Some(state) = user_state(body) {
            pkg.users.push(state);
        }
        if let Some(v) = body.strip_prefix("versionName=") {
            pkg.version_name.get_or_insert_with(|| v.to_owned());
        }
        if let Some(v) = field(body, "versionCode") {
            pkg.version_code = pkg.version_code.or_else(|| v.parse().ok());
        }
        if let Some(v) = field(body, "minSdk") {
            pkg.min_sdk = pkg.min_sdk.or_else(|| v.parse().ok());
        }
        if let Some(v) = field(body, "targetSdk") {
            pkg.target_sdk = pkg.target_sdk.or_else(|| v.parse().ok());
        }
        if let Some(v) = body.strip_prefix("apkSigningVersion=") {
            pkg.apk_signing_version = pkg.apk_signing_version.or_else(|| v.trim().parse().ok());
        }
        if let Some(flags) = body.strip_prefix("flags=[") {
            pkg.debuggable |= flags.split_whitespace().any(|f| f == "DEBUGGABLE");
        }
        if let Some(v) = body.strip_prefix("firstInstallTime=") {
            pkg.first_install_time.get_or_insert_with(|| v.trim().to_owned());
        }
        if let Some(v) = body.strip_prefix("lastUpdateTime=") {
            pkg.last_update_time.get_or_insert_with(|| v.trim().to_owned());
        }
    }
    Some(pkg)
}

/// The URLs the filters open from a browser or `open_url`: each `VIEW` + `BROWSABLE` filter's
/// schemes with its authorities and paths (`scheme://host/path*`; `scheme:` alone with no host).
pub fn android_deep_links(filters: &[IntentFilter]) -> Vec<String> {
    let mut out = Vec::new();
    for f in filters.iter().filter(|f| f.is_deep_link()) {
        for scheme in &f.schemes {
            if f.authorities.is_empty() {
                push_once(&mut out, &format!("{scheme}:"));
                continue;
            }
            for host in &f.authorities {
                if f.paths.is_empty() {
                    push_once(&mut out, &format!("{scheme}://{host}"));
                }
                for path in &f.paths {
                    push_once(&mut out, &format!("{scheme}://{host}{path}"));
                }
            }
        }
    }
    out
}

/// `app_info`'s Android answer: the package, its base APK's signing (`None`: not read), and its state for
/// `user`, the current one (`None`: not known, which matters only on a device with several).
pub fn android_json(pkg: &AndroidPackage, signing: Option<&crate::apk_sign::Signing>, user: Option<u32>) -> Value {
    let state = pkg.state_for(user);
    let launchers: Vec<&str> = pkg.filters.iter().filter(|f| f.is_launcher()).map(|f| f.activity.as_str()).collect();
    let mut launcher_activities: Vec<String> = Vec::new();
    for a in launchers {
        push_once(&mut launcher_activities, a);
    }
    let signing = signing
        .map(|s| json!({"scheme": s.scheme, "certificates": s.certificates.iter().map(|c| json!({"sha256": c})).collect::<Vec<_>>()}));
    json!({
        "platform": "android",
        "bundle_id": pkg.package,
        "version": pkg.version_name,
        "build": pkg.version_code.map(|c| c.to_string()),
        "min_sdk": pkg.min_sdk,
        "target_sdk": pkg.target_sdk,
        "debuggable": pkg.debuggable,
        "hidden": state.hidden,
        "suspended": state.suspended,
        "install_time": pkg.first_install_time,
        "update_time": pkg.last_update_time,
        "signing": signing.unwrap_or_else(|| json!({"scheme": null, "certificates": []})),
        "launcher_activities": launcher_activities,
        "intent_filters": pkg.filters.iter().map(IntentFilter::to_json).collect::<Vec<_>>(),
        "deep_links": android_deep_links(&pkg.filters),
    })
}

/// The URL schemes an `Info.plist` registers (`CFBundleURLTypes`' `CFBundleURLSchemes`), each once.
pub fn url_schemes(info: &Value) -> Vec<String> {
    let mut out = Vec::new();
    for t in info["CFBundleURLTypes"].as_array().into_iter().flatten() {
        for s in t["CFBundleURLSchemes"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            push_once(&mut out, s);
        }
    }
    out
}

/// The entitlements' associated domains (`com.apple.developer.associated-domains`), as written
/// (`applinks:example.com`, `webcredentials:…`).
pub fn associated_domains(entitlements: &Value) -> Vec<String> {
    entitlements["com.apple.developer.associated-domains"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

/// The URLs an iOS app opens: `scheme://` for each URL scheme and `https://<domain>` for each
/// `applinks:` domain (its `?mode=` dropped; a `*.` wildcard kept).
pub fn ios_deep_links(schemes: &[String], domains: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for s in schemes {
        push_once(&mut out, &format!("{s}://"));
    }
    for d in domains {
        if let Some(host) = d.strip_prefix("applinks:") {
            let host = host.split_once('?').map_or(host, |(h, _)| h);
            push_once(&mut out, &format!("https://{host}"));
        }
    }
    out
}

/// `app_info`'s iOS answer: the bundle's `Info.plist` (as JSON), its executable's signature
/// (`None`: none could be read), and when it was installed (ms since the Unix epoch).
pub fn ios_json(info: &Value, sig: Option<&crate::codesign::Signature>, installed_ms: Option<u64>) -> Value {
    let text = |key: &str| info[key].as_str().map(str::to_owned);
    let entitlements = sig.and_then(|s| s.entitlements_xml.as_deref()).and_then(sim_core::plist::xml_to_json).unwrap_or_else(|| json!({}));
    let schemes = url_schemes(info);
    let domains = associated_domains(&entitlements);
    let signing = sig.map_or_else(
        || json!({"kind": "unsigned", "identifier": null, "team_id": null, "cdhash": null}),
        |s| {
            let kind = if s.cdhash.is_none() && s.identifier.is_none() {
                "unsigned"
            } else if s.has_certificate && !s.adhoc {
                "certificate"
            } else {
                "adhoc"
            };
            let team = s.team_id.clone().or_else(|| entitlements["com.apple.developer.team-identifier"].as_str().map(str::to_owned));
            json!({"kind": kind, "identifier": s.identifier, "team_id": team, "cdhash": s.cdhash})
        },
    );
    json!({
        "platform": "ios",
        "bundle_id": text("CFBundleIdentifier"),
        "name": text("CFBundleDisplayName").or_else(|| text("CFBundleName")),
        "version": text("CFBundleShortVersionString"),
        "build": text("CFBundleVersion"),
        "executable": text("CFBundleExecutable"),
        "minimum_os": text("MinimumOSVersion"),
        "sdk": text("DTSDKName"),
        "debuggable": entitlements["get-task-allow"].as_bool().unwrap_or(false),
        "install_time": installed_ms.map(sim_core::clock::iso8601),
        "signing": signing,
        "entitlements": entitlements,
        "url_schemes": schemes,
        "associated_domains": domains,
        "deep_links": ios_deep_links(&schemes, &domains),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `dumpsys package com.example.app` on an API 34 image, cut to what is read (the other
    /// tables and the permission sections left out), with a second package's filter and a filter
    /// listed under two sections.
    const DUMPSYS: &str = r#"Activity Resolver Table:
  Schemes:
      https:
        3c0e9a1 com.example.app/.LinkActivity filter 7d2a3f0
          Action: "android.intent.action.VIEW"
          Category: "android.intent.category.DEFAULT"
          Category: "android.intent.category.BROWSABLE"
          Scheme: "https"
          Authority: "example.com": -1
          Path: "PatternMatcher{PREFIX: /items}"
          Path: "PatternMatcher{LITERAL: /about}"
          AutoVerify=true
      myapp:
        3c0e9a1 com.example.app/.LinkActivity filter 1b2c3d4
          Action: "android.intent.action.VIEW"
          Category: "android.intent.category.DEFAULT"
          Category: "android.intent.category.BROWSABLE"
          Scheme: "myapp"
          Authority: "open": 8080
        9a9a9a9 com.other.app/.Link filter 2b2b2b2
          Action: "android.intent.action.VIEW"
          Category: "android.intent.category.BROWSABLE"
          Scheme: "other"

  Full MIME Types:
      image/png:
        4f4f4f4 com.example.app/.ShareActivity filter 5e5e5e5
          Action: "android.intent.action.SEND"
          Category: "android.intent.category.DEFAULT"
          Type: "image/png"

  Non-Data Actions:
      android.intent.action.MAIN:
        8e1f2a3 com.example.app/.MainActivity filter 5a6b7c8
          Action: "android.intent.action.MAIN"
          Category: "android.intent.category.LAUNCHER"
      android.intent.action.SEND:
        4f4f4f4 com.example.app/.ShareActivity filter 5e5e5e5
          Action: "android.intent.action.SEND"
          Category: "android.intent.category.DEFAULT"
          Type: "image/png"

Receiver Resolver Table:
  Non-Data Actions:
      android.intent.action.BOOT_COMPLETED:
        1111111 com.example.app/.BootReceiver filter 2222222
          Action: "android.intent.action.BOOT_COMPLETED"

Key Set Manager:
  [com.example.app]
      Signing KeySets: 52

Packages:
  Package [com.example.app] (a1b2c3d):
    userId=10190
    pkg=Package{9f8e7d6 com.example.app}
    codePath=/data/app/~~Ab==/com.example.app-Cd==
    primaryCpuAbi=arm64-v8a
    versionCode=42 minSdk=24 targetSdk=34
    minExtensionVersions=[]
    versionName=1.4.2
    usesNonSdkApi=false
    splits=[base]
    apkSigningVersion=3
    flags=[ DEBUGGABLE HAS_CODE ALLOW_CLEAR_USER_DATA ALLOW_BACKUP ]
    privateFlags=[ PRIVATE_FLAG_ACTIVITIES_RESIZE_MODE_RESIZEABLE ]
    timeStamp=2026-12-01 10:00:00
    lastUpdateTime=2026-12-02 11:30:00
    installerPackageName=null
    signatures=PackageSignatures{6e5d4c3 version:3, signatures:[a1b2c3d4], past signatures:[]}
    User 0: ceDataInode=1234 installed=true hidden=false suspended=false distractionFlags=0 stopped=false notLaunched=false enabled=0 instant=false virtual=false
      firstInstallTime=2026-12-01 10:00:00
      gids=[3003]

Queries:
  system apps queryable: false
"#;

    #[test]
    fn dumpsys_package_gives_versions_sdks_flags_and_times() {
        let p = parse_dumpsys_package(DUMPSYS, "com.example.app").expect("installed");
        assert_eq!(p.version_name.as_deref(), Some("1.4.2"));
        assert_eq!((p.version_code, p.min_sdk, p.target_sdk), (Some(42), Some(24), Some(34)));
        assert!(p.debuggable);
        assert_eq!(p.apk_signing_version, Some(3));
        assert_eq!(p.first_install_time.as_deref(), Some("2026-12-01 10:00:00"), "under User 0 on newer images");
        assert_eq!(p.last_update_time.as_deref(), Some("2026-12-02 11:30:00"));
        assert_eq!(parse_dumpsys_package(DUMPSYS, "com.missing"), None);
        let release = DUMPSYS.replace("DEBUGGABLE ", "");
        assert!(!parse_dumpsys_package(&release, "com.example.app").expect("installed").debuggable);
    }

    #[test]
    fn a_hidden_or_suspended_package_says_so_for_the_current_user() {
        let state = |text: &str, user| {
            let v = android_json(&parse_dumpsys_package(text, "com.example.app").expect("installed"), None, user);
            (v["hidden"].clone(), v["suspended"].clone())
        };
        assert_eq!(state(DUMPSYS, None), (json!(false), json!(false)));
        assert_eq!(state(&DUMPSYS.replace("hidden=false", "hidden=true"), None), (json!(true), json!(false)));
        assert_eq!(state(&DUMPSYS.replace("suspended=false", "suspended=true"), Some(0)), (json!(false), json!(true)));
        // A release that doesn't print the word, and a package with no such line.
        assert_eq!(state(&DUMPSYS.replace(" suspended=false", ""), None), (json!(false), Value::Null));
        assert_eq!(state(&DUMPSYS.replace("    User 0:", "    Users:"), None), (Value::Null, Value::Null));
        // A car's user 10 is the current one; which one is current isn't guessed.
        let two = DUMPSYS
            .replace("      gids=[3003]", "      gids=[3003]\n    User 10: ceDataInode=7 installed=true hidden=true suspended=false");
        assert_eq!(state(&two, Some(10)), (json!(true), json!(false)));
        assert_eq!(state(&two, Some(0)), (json!(false), json!(false)));
        assert_eq!(state(&two, None), (Value::Null, Value::Null));
    }

    #[test]
    fn only_the_packages_activity_filters_each_once() {
        let p = parse_dumpsys_package(DUMPSYS, "com.example.app").expect("installed");
        let names: Vec<(&str, usize)> = p.filters.iter().map(|f| (f.activity.as_str(), f.actions.len())).collect();
        assert_eq!(
            names,
            [
                ("com.example.app/.LinkActivity", 1),
                ("com.example.app/.LinkActivity", 1),
                ("com.example.app/.ShareActivity", 1),
                ("com.example.app/.MainActivity", 1)
            ],
            "the other app's filter, the receiver and the repeated share filter are left out"
        );
        let https = &p.filters[0];
        assert_eq!(https.authorities, ["example.com"]);
        assert_eq!(https.paths, ["/items*", "/about"]);
        assert!(https.auto_verify);
        assert_eq!(p.filters[1].authorities, ["open:8080"]);
        assert_eq!(p.filters[2].mime_types, ["image/png"]);
    }

    #[test]
    fn the_android_answer_names_launchers_and_deep_links() {
        let p = parse_dumpsys_package(DUMPSYS, "com.example.app").expect("installed");
        let signing = crate::apk_sign::Signing { scheme: Some("v3"), certificates: vec!["ab".into()] };
        let v = android_json(&p, Some(&signing), None);
        assert_eq!(v["launcher_activities"], json!(["com.example.app/.MainActivity"]));
        assert_eq!(v["deep_links"], json!(["https://example.com/items*", "https://example.com/about", "myapp://open:8080"]));
        assert_eq!(v["signing"], json!({"scheme": "v3", "certificates": [{"sha256": "ab"}]}));
        assert_eq!((v["version"].as_str(), v["build"].as_str()), (Some("1.4.2"), Some("42")));
        assert_eq!(android_json(&p, None, None)["signing"], json!({"scheme": null, "certificates": []}));
        let bare = IntentFilter {
            actions: vec!["android.intent.action.VIEW".into()],
            categories: vec!["android.intent.category.BROWSABLE".into()],
            schemes: vec!["tel".into()],
            ..IntentFilter::default()
        };
        assert_eq!(android_deep_links(&[bare]), ["tel:"]);
    }

    #[test]
    fn the_ios_answer_from_info_plist_and_signature() {
        let info = json!({"CFBundleIdentifier": "com.example.demo", "CFBundleName": "Demo", "CFBundleShortVersionString": "1.2",
            "CFBundleVersion": "45", "CFBundleExecutable": "Demo", "MinimumOSVersion": "17.0", "DTSDKName": "iphonesimulator26.5",
            "CFBundleURLTypes": [{"CFBundleURLName": "demo", "CFBundleURLSchemes": ["demo", "demo-alt"]}, {"CFBundleURLSchemes": ["demo"]}]});
        let ent = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>get-task-allow</key><true/>
            <key>com.apple.developer.associated-domains</key><array><string>applinks:example.com?mode=developer</string>
            <string>webcredentials:example.com</string></array></dict></plist>"#;
        let sig = crate::codesign::Signature {
            identifier: Some("com.example.demo".into()),
            team_id: None,
            cdhash: Some("ab".repeat(20)),
            adhoc: true,
            has_certificate: false,
            entitlements_xml: Some(ent.into()),
        };
        let v = ios_json(&info, Some(&sig), Some(0));
        assert_eq!(v["url_schemes"], json!(["demo", "demo-alt"]));
        assert_eq!(v["associated_domains"], json!(["applinks:example.com?mode=developer", "webcredentials:example.com"]));
        assert_eq!(v["deep_links"], json!(["demo://", "demo-alt://", "https://example.com"]));
        assert_eq!(v["debuggable"], true);
        assert_eq!(v["signing"]["kind"], "adhoc");
        assert_eq!(v["install_time"], "1970-01-01T00:00:00.000Z");
        assert_eq!((v["name"].as_str(), v["build"].as_str(), v["sdk"].as_str()), (Some("Demo"), Some("45"), Some("iphonesimulator26.5")));
        let unsigned = ios_json(&info, None, None);
        assert_eq!((unsigned["signing"]["kind"].as_str(), unsigned["debuggable"].as_bool()), (Some("unsigned"), Some(false)));
        assert_eq!(unsigned["entitlements"], json!({}));
    }
}
