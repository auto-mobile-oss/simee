//! iOS associated domains (#3052): `swcd`'s database read and the changes `app_links` makes to
//! it. `swcd` keeps one entry per (service, app, domain) in `swc.db`, a keyed archive in its
//! data container (`Containers/Data/InternalDaemon/<uuid>/com.apple.SharedWebCredentials/`). An
//! entry's `fields` packs `SWCFields`' bits (low bit first): `userApproval` 2, `siteOrFrameworkApproval`
//! 2, `updating` 1, `systemApplication` 1, `enabledConfiguration` 2, `enterpriseManaged` 1,
//! `systemPlaceholder` 1, `provenance` 3, then `relativeOrder` in the third byte. Each approval is
//! unspecified 0, approved 1 or denied 2. A link opens in the app when its site approval is
//! approved and a pattern matches (docs/research/universal-links.md).
//!
//! The archive is read as JSON in the form an XML property list takes (`plutil -convert xml1`,
//! [`sim_core::plist::xml_to_json`]): a reference is `{"CF$UID": n}` and data is base64 text. Writing
//! the binary archive back is `sim_api`'s; this module says what to change. Pure.

use base64::Engine as _;
use serde_json::{Value, json};

use crate::app_links::{Call, Request, Set};

/// The date `swcd` writes for an entry it never checks again (`[NSDate distantFuture]`, seconds
/// since 2001): built-in entries carry it, and so does an override, so `swcd` keeps it.
pub const DISTANT_FUTURE: f64 = 63_113_904_000.0;
/// The date of an entry not yet checked (`[NSDate distantPast]`): a reset asks for a new check.
pub const DISTANT_PAST: f64 = -63_114_076_800.0;
/// One `_SWCPatternList` pattern that matches every path: a flags byte (2: a path pattern), the
/// pattern `*`, and its terminator. `swcd` writes the same for an `apple-app-site-association`
/// whose `paths` are `["*"]`.
pub const PATTERN_ALL: &[u8] = b"\x02*\x00";

/// An approval as `SWCFields` holds it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Approval {
    Unspecified = 0,
    Approved = 1,
    Denied = 2,
}

impl Approval {
    fn from_bits(b: u64) -> Approval {
        match b {
            1 => Approval::Approved,
            2 => Approval::Denied,
            _ => Approval::Unspecified,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Approval::Unspecified => "unspecified",
            Approval::Approved => "approved",
            Approval::Denied => "denied",
        }
    }
}

const USER_SHIFT: u32 = 0;
const SITE_SHIFT: u32 = 2;
const UPDATING_BIT: u64 = 1 << 4;
const SYSTEM_BIT: u64 = 1 << 5;

/// The user's approval in `fields`.
pub fn user_approval(fields: u64) -> Approval {
    Approval::from_bits((fields >> USER_SHIFT) & 3)
}

/// The site's (or the framework's) approval in `fields`.
pub fn site_approval(fields: u64) -> Approval {
    Approval::from_bits((fields >> SITE_SHIFT) & 3)
}

fn with_user(fields: u64, a: Approval) -> u64 {
    (fields & !(3 << USER_SHIFT)) | ((a as u64) << USER_SHIFT)
}

fn with_site(fields: u64, a: Approval) -> u64 {
    (fields & !(3 << SITE_SHIFT)) | ((a as u64) << SITE_SHIFT)
}

/// One `swcd` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    /// Its index in the archive's `$objects`.
    pub object: usize,
    /// `applinks`, `webcredentials`, `activitycontinuation`, ..
    pub service: String,
    /// The application identifier: `<team>.<bundle id>`, or the bundle id alone for some system apps.
    pub app_id: String,
    /// The host as the entitlement names it: `*.` for a wildcard, `:port` for a port.
    pub domain: String,
    /// `?mode=`: none, `developer`, `managed` or `developer+managed`.
    pub mode: Option<&'static str>,
    pub fields: u64,
    /// When it was last checked, seconds since 2001 (`None`: never).
    pub last_checked: Option<f64>,
    /// The last check's error, as `swcd` describes it.
    pub error: Option<String>,
}

impl Entry {
    /// Whether simee's override holds it: approved or denied by `app_links set`, so `swcd` never
    /// checks it again (a system app's built-in entry carries the same date and isn't one).
    pub fn overridden(&self) -> bool {
        self.fields & SYSTEM_BIT == 0 && self.last_checked == Some(DISTANT_FUTURE)
    }
}

use sim_core::plist::archive::{json_deref as deref, json_uid as uid};

/// The archive's `$objects` and its root object.
fn root(archive: &Value) -> Result<(&[Value], &Value), String> {
    if archive["$archiver"] != "NSKeyedArchiver" {
        return Err("swc.db isn't a keyed archive".into());
    }
    let objects = archive["$objects"].as_array().ok_or("swc.db has no objects")?;
    let root = deref(objects, &archive["$top"]["root"]);
    if !root.is_object() {
        return Err("swc.db has no root object".into());
    }
    Ok((objects, root))
}

/// Every entry in `swcd`'s database (`archive`: the keyed archive as JSON), in its order.
pub fn entries(archive: &Value) -> Result<Vec<Entry>, String> {
    // Read whatever `databaseVersion` (9 on iOS 26.5 to 27.2): the entry's keys are what is
    // read, and each is checked.
    let (objects, root) = root(archive)?;
    let set = deref(objects, &root["entries"]);
    let set = set.as_object().ok_or("swc.db's entries aren't a set")?;
    let mut keyed: Vec<(usize, &Value)> = set.iter().filter_map(|(k, v)| Some((k.strip_prefix("NS.object.")?.parse().ok()?, v))).collect();
    keyed.sort_by_key(|(n, _)| *n);
    let mut out = Vec::new();
    for (_, r) in keyed {
        let object = uid(r).ok_or("swc.db: an entry isn't a reference")?;
        let e = deref(objects, r);
        let text = |v: &Value| deref(objects, v).as_str().map(str::to_owned);
        let (Some(service), Some(app_id)) = (text(&e["service"]), text(&deref(objects, &e["appID"])["rawValue"])) else {
            return Err(format!("swc.db: entry {object} has no service or app"));
        };
        let d = deref(objects, &e["domain"]);
        let host = text(&d["host"]).ok_or_else(|| format!("swc.db: entry {object} has no host"))?;
        let mut domain = if d["wildcard"] == true { format!("*.{host}") } else { host };
        if let Some(port) = deref(objects, &d["port"]).as_u64() {
            domain.push_str(&format!(":{port}"));
        }
        let mode = match d["modeOfOperation"].as_u64().unwrap_or(0) {
            0 => None,
            1 => Some("developer"),
            2 => Some("managed"),
            _ => Some("developer+managed"),
        };
        let last_checked = deref(objects, &e["lastCheckedDate"])["NS.time"].as_f64();
        let error = deref(objects, &e["lastErrorJSON"]).as_str().and_then(error_text);
        out.push(Entry {
            object,
            service,
            app_id,
            domain,
            mode,
            fields: e["fields"].as_u64().unwrap_or(0),
            last_checked: last_checked.filter(|t| *t != DISTANT_PAST),
            error,
        });
    }
    Ok(out)
}

/// `lastErrorJSON` (base64 of `{"d": domain, "c": code, "u": user info}`) as one line: its
/// `NSDebugDescription`, else its domain and code.
fn error_text(b64: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    if let Some(d) = v["u"]["NSDebugDescription"].as_str() {
        return Some(d.to_owned());
    }
    Some(format!("{} {}", v["d"].as_str().unwrap_or("error"), v["c"]))
}

/// The index of the class object named `name` (`_SWCPatternList`, `NSDate`) in `$objects`.
pub fn class_object(archive: &Value, name: &str) -> Option<usize> {
    archive["$objects"].as_array()?.iter().position(|o| o["$classname"] == name)
}

/// Whether `app_id` is `bundle`'s: the bundle id itself, or a team id (ten letters and digits)
/// and a dot before it.
pub fn app_matches(app_id: &str, bundle: &str) -> bool {
    app_id == bundle
        || app_id
            .strip_suffix(bundle)
            .and_then(|t| t.strip_suffix('.'))
            .is_some_and(|t| t.len() == 10 && t.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The host an entitlement's `applinks:` entry names (its `?mode=` dropped), or `None` for
/// another service.
fn applinks_host(entitlement: &str) -> Option<&str> {
    let host = entitlement.strip_prefix("applinks:")?;
    Some(host.split_once('?').map_or(host, |(h, _)| h))
}

/// `app_links`' iOS answer, in Android's shape (`crate::app_links::Report::to_json`): the app's
/// `applinks` entries and each one's state. `declared` is the entitlement's associated domains
/// (`app_info::associated_domains`): one `swcd` hasn't registered yet reads `none`,
/// `registered: false`. A domain's state: `verified` (approved), `denied`, or `none`; its
/// approvals, mode, last check (ISO 8601), error and whether simee's override holds it are
/// alongside. The user's approvals are user 0's enabled and disabled domains.
pub fn report(bundle: &str, declared: &[String], entries: &[Entry]) -> Value {
    let mine: Vec<&Entry> = entries.iter().filter(|e| e.service == "applinks" && app_matches(&e.app_id, bundle)).collect();
    let mut domains = Vec::new();
    for e in &mine {
        let state = match site_approval(e.fields) {
            Approval::Approved => "verified",
            Approval::Denied => "denied",
            Approval::Unspecified => "none",
        };
        let checked = e.last_checked.filter(|t| *t != DISTANT_FUTURE).and_then(iso_from_2001);
        domains.push(json!({
            "domain": e.domain,
            "state": state,
            "mode": e.mode,
            "site_approval": site_approval(e.fields).name(),
            "user_approval": user_approval(e.fields).name(),
            "updating": e.fields & UPDATING_BIT != 0,
            "override": e.overridden(),
            "last_checked": checked,
            "error": e.error,
            "registered": true,
        }));
    }
    for host in declared.iter().filter_map(|d| applinks_host(d)) {
        if !mine.iter().any(|e| e.domain == host) {
            domains.push(json!({
                "domain": host, "state": "none", "mode": null, "site_approval": "unspecified",
                "user_approval": "unspecified", "updating": false, "override": false,
                "last_checked": null, "error": null, "registered": false,
            }));
        }
    }
    let with = |a: Approval| mine.iter().filter(|e| user_approval(e.fields) == a).map(|e| e.domain.clone()).collect::<Vec<_>>();
    json!({
        "package": bundle,
        "id": mine.first().map(|e| e.app_id.clone()),
        "signatures": [],
        "domains": domains,
        "users": [{"user": 0, "link_handling_allowed": null, "enabled": with(Approval::Approved), "disabled": with(Approval::Denied)}],
    })
}

/// Seconds since 2001 as ISO 8601; `None` before 1970.
fn iso_from_2001(t: f64) -> Option<String> {
    let ms = (t + 978_307_200.0) * 1000.0;
    (ms.is_finite() && ms >= 0.0).then(|| sim_core::clock::iso8601(ms as u64))
}

/// What one change does to an entry.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub object: usize,
    pub fields: u64,
    /// `Some(true)`: one pattern that matches every path ([`PATTERN_ALL`]); `Some(false)`: none.
    pub patterns: Option<bool>,
    /// The new `lastCheckedDate`, seconds since 2001.
    pub checked: Option<f64>,
    /// Clear the last error and the retry count.
    pub clear_error: bool,
}

/// The changes `call` makes to `bundle`'s entries. `set` to verified or approved approves the
/// site, matches every path and keeps `swcd` from checking again (an override); denied denies it
/// the same way; no_response, `reset` and `verify` drop the approvals (and any override) so
/// `swcd` checks again the next time it is asked; selected and unselected set the user's approval.
/// A domain the app doesn't claim, or one `swcd` hasn't registered yet, is an error.
pub fn plan(call: &Call, declared: &[String], entries: &[Entry]) -> Result<Vec<Change>, String> {
    if call.user.is_some() {
        return Err("`user` is Android's: an iOS device has one user".into());
    }
    let mine: Vec<&Entry> = entries.iter().filter(|e| e.service == "applinks" && app_matches(&e.app_id, &call.package)).collect();
    let pick = |domains: &[String]| -> Result<Vec<&Entry>, String> {
        if domains.iter().any(|d| d == "all") {
            if mine.is_empty() {
                return Err(not_registered(&call.package, declared, None));
            }
            return Ok(mine.clone());
        }
        let mut out = Vec::new();
        for d in domains {
            let hit: Vec<&Entry> = mine.iter().copied().filter(|e| e.domain.eq_ignore_ascii_case(d)).collect();
            if hit.is_empty() {
                return Err(not_registered(&call.package, declared, Some(d)));
            }
            out.extend(hit);
        }
        Ok(out)
    };
    let recheck = |e: &Entry| Change {
        object: e.object,
        fields: with_user(with_site(e.fields, Approval::Unspecified), Approval::Unspecified),
        patterns: Some(false),
        checked: Some(DISTANT_PAST),
        clear_error: true,
    };
    Ok(match &call.request {
        Request::Get => Vec::new(),
        Request::Reset | Request::Verify { .. } => {
            if mine.is_empty() {
                return Err(not_registered(&call.package, declared, None));
            }
            mine.iter().map(|e| recheck(e)).collect()
        }
        Request::Set { what: Set::Selection(on), domains } => pick(domains)?
            .into_iter()
            .map(|e| Change {
                object: e.object,
                fields: with_user(e.fields, if *on { Approval::Approved } else { Approval::Denied }),
                patterns: None,
                checked: None,
                clear_error: false,
            })
            .collect(),
        Request::Set { what: Set::Verification(code), domains } => {
            let picked = pick(domains)?;
            match code {
                0 => picked.into_iter().map(recheck).collect(),
                1 | 2 => picked
                    .into_iter()
                    .map(|e| Change {
                        object: e.object,
                        fields: with_site(e.fields, Approval::Approved) & !UPDATING_BIT,
                        patterns: Some(true),
                        checked: Some(DISTANT_FUTURE),
                        clear_error: true,
                    })
                    .collect(),
                3 => picked
                    .into_iter()
                    .map(|e| Change {
                        object: e.object,
                        fields: with_site(e.fields, Approval::Denied) & !UPDATING_BIT,
                        patterns: None,
                        checked: Some(DISTANT_FUTURE),
                        clear_error: true,
                    })
                    .collect(),
                other => return Err(format!("state {other} has no iOS meaning (no_response, verified, approved or denied)")),
            }
        }
    })
}

/// `open_url {route: "app"}`'s domain: the entry of `bundle`'s that `url`'s host falls under (its
/// own, or a `*.` wildcard's), `None` when it is approved already (nothing to change), or why the
/// link can't be routed to the app.
pub fn route_domain(url: &str, bundle: &str, declared: &[String], entries: &[Entry]) -> Result<Option<String>, String> {
    let rest = url
        .get(..8)
        .filter(|s| s.eq_ignore_ascii_case("https://"))
        .map(|_| &url[8..])
        .ok_or("`route: app` takes an https:// URL (a universal link)")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h).to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("`{url}` has no host"));
    }
    let falls_under = |domain: &str| {
        let domain = domain.to_ascii_lowercase();
        match domain.strip_prefix("*.") {
            Some(parent) => host.strip_suffix(parent).is_some_and(|sub| sub.ends_with('.')) || host == parent,
            None => domain == host,
        }
    };
    let mine = entries.iter().filter(|e| e.service == "applinks" && app_matches(&e.app_id, bundle));
    // An exact entry wins over a wildcard.
    let mut hits: Vec<&Entry> = mine.filter(|e| falls_under(&e.domain)).collect();
    hits.sort_by_key(|e| e.domain.starts_with("*."));
    match hits.first() {
        Some(e) if site_approval(e.fields) == Approval::Approved => Ok(None),
        Some(e) => Ok(Some(e.domain.clone())),
        None => Err(not_registered(bundle, declared, Some(&host))),
    }
}

/// Why `package` has no entry for `domain` (any domain, for `None`).
fn not_registered(package: &str, declared: &[String], domain: Option<&str>) -> String {
    let claimed: Vec<&str> = declared.iter().filter_map(|d| applinks_host(d)).collect();
    match domain {
        Some(d) if !claimed.iter().any(|c| c.eq_ignore_ascii_case(d)) => {
            format!("{package} doesn't claim {d} (its applinks: {})", if claimed.is_empty() { "none".into() } else { claimed.join(", ") })
        }
        _ if claimed.is_empty() => format!("{package} claims no applinks: domain (com.apple.developer.associated-domains)"),
        _ => format!(
            "swcd hasn't registered {package}'s applinks domains yet (it does within seconds of an install, while the device is booted): try again"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A trimmed `swc.db` from an iOS 27.2 simulator (`plutil -convert xml1`): Reminders'
    /// built-in `*.icloud.com`, FinanceStub's built-in entry with a failed check, the sample app's
    /// `example.test` under simee's override, and a developer-mode domain whose check failed (no DNS).
    const OVERRIDDEN: &str = include_str!("../testdata/swc/swc-overridden-ios27.2.xml");
    /// The sample app's `example.test` as `swcd` left it after its check failed (the CDN refuses a
    /// reserved name).
    const UNVERIFIED: &str = include_str!("../testdata/swc/swc-unverified-ios27.2.xml");

    fn archive(xml: &str) -> Value {
        sim_core::plist::xml_to_json(xml).expect("an XML plist")
    }

    fn call(p: Value) -> Call {
        Call::parse(&p).expect("call")
    }

    #[test]
    fn the_runtimes_entries_are_read_with_their_states() {
        let e = entries(&archive(OVERRIDDEN)).expect("entries");
        let names: Vec<(&str, &str, Option<&str>)> = e.iter().map(|e| (e.app_id.as_str(), e.domain.as_str(), e.mode)).collect();
        assert_eq!(
            names,
            [
                ("com.apple.reminders", "*.icloud.com", None),
                ("com.apple.FinanceStub", "a.41abbee5.test", None),
                ("SIMEE00000.dev.simee.research.links", "example.test", None),
                ("SIMEE00000.dev.simee.research.links3", "dev.example.test", Some("developer")),
            ]
        );
        assert_eq!(e[0].fields, 1124);
        assert_eq!((site_approval(e[0].fields), user_approval(e[0].fields)), (Approval::Approved, Approval::Unspecified));
        assert!(!e[0].overridden(), "a system app's built-in entry isn't an override");
        assert!(e[2].overridden() && site_approval(e[2].fields) == Approval::Approved);
        assert_eq!(site_approval(e[3].fields), Approval::Unspecified);
        assert!(e[1].error.as_deref().is_some_and(|m| m.contains("SWCERR00202")), "{:?}", e[1].error);
        assert!(e[3].error.as_deref().is_some_and(|m| m.contains("NSURLErrorDomain")), "{:?}", e[3].error);
    }

    #[test]
    fn an_apps_report_has_androids_shape_and_lists_unregistered_domains() {
        let e = entries(&archive(UNVERIFIED)).expect("entries");
        let declared = vec![
            "applinks:example.test".to_owned(),
            "applinks:later.example.test?mode=developer".to_owned(),
            "webcredentials:x.test".to_owned(),
        ];
        let r = report("dev.simee.research.links", &declared, &e);
        assert_eq!(r["package"], "dev.simee.research.links");
        assert_eq!(r["id"], "SIMEE00000.dev.simee.research.links");
        assert_eq!(r["signatures"], json!([]));
        let d = r["domains"].as_array().expect("domains");
        assert_eq!(d.len(), 2, "{r}");
        assert_eq!((d[0]["domain"].as_str(), d[0]["state"].as_str()), (Some("example.test"), Some("none")));
        assert!(d[0]["error"].as_str().is_some_and(|m| m.contains("private/reserved")), "{r}");
        assert!(d[0]["last_checked"].as_str().is_some_and(|t| t.starts_with("2026-12-10")), "{r}");
        assert_eq!(d[0]["override"], false);
        assert_eq!((d[1]["domain"].as_str(), d[1]["registered"].as_bool()), (Some("later.example.test"), Some(false)));
        assert_eq!(r["users"], json!([{"user": 0, "link_handling_allowed": null, "enabled": [], "disabled": []}]));
        // Another app's entries aren't listed; the team id must be one.
        let other = report("research.links", &[], &e);
        assert_eq!(other["domains"], json!([]));
        let over = report("dev.simee.research.links", &declared[..1], &entries(&archive(OVERRIDDEN)).expect("entries"));
        assert_eq!((over["domains"][0]["state"].as_str(), over["domains"][0]["override"].as_bool()), (Some("verified"), Some(true)));
        assert_eq!(over["domains"][0]["last_checked"], Value::Null, "the override's date isn't a check");
    }

    #[test]
    fn set_verified_approves_matches_every_path_and_stops_rechecks() {
        let e = entries(&archive(UNVERIFIED)).expect("entries");
        let declared = vec!["applinks:example.test".to_owned()];
        let c = call(json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": "example.test", "state": "verified"}));
        let plan = plan(&c, &declared, &e).expect("plan");
        assert_eq!(
            plan,
            [Change { object: e[0].object, fields: 4, patterns: Some(true), checked: Some(DISTANT_FUTURE), clear_error: true }]
        );
        let all = call(json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": ["all"], "state": "denied"}));
        assert_eq!(super::plan(&all, &declared, &e).expect("plan")[0].fields, 8);
        let user =
            call(json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": "example.test", "state": "unselected"}));
        let p = super::plan(&user, &declared, &e).expect("plan");
        assert_eq!((p[0].fields, p[0].patterns, p[0].checked), (2, None, None));
    }

    #[test]
    fn reset_and_verify_drop_the_override_for_a_new_check() {
        let e = entries(&archive(OVERRIDDEN)).expect("entries");
        for action in ["reset", "verify"] {
            let c = call(json!({"bundle_id": "dev.simee.research.links", "action": action}));
            let p = plan(&c, &[], &e).expect("plan");
            assert_eq!(
                p,
                [Change { object: e[2].object, fields: 0, patterns: Some(false), checked: Some(DISTANT_PAST), clear_error: true }]
            );
        }
    }

    #[test]
    fn a_domain_the_app_doesnt_claim_or_swcd_hasnt_registered_is_an_error() {
        let e = entries(&archive(UNVERIFIED)).expect("entries");
        let declared = vec!["applinks:example.test".to_owned(), "applinks:new.example.test".to_owned()];
        let set = |d: &str| call(json!({"bundle_id": "dev.simee.research.links", "action": "set", "domains": d, "state": "verified"}));
        let err = plan(&set("other.test"), &declared, &e).expect_err("unclaimed");
        assert!(err.contains("doesn't claim other.test") && err.contains("example.test, new.example.test"), "{err}");
        let err = plan(&set("new.example.test"), &declared, &e).expect_err("unregistered");
        assert!(err.contains("hasn't registered"), "{err}");
        let err =
            plan(&call(json!({"bundle_id": "dev.simee.research.links", "action": "get", "user": 0})), &declared, &e).expect_err("user");
        assert!(err.contains("Android's"), "{err}");
        // The get pins: no change.
        assert_eq!(plan(&call(json!({"bundle_id": "dev.simee.research.links", "action": "get"})), &declared, &e), Ok(vec![]));
    }

    #[test]
    fn route_app_names_the_domain_to_approve_or_nothing_when_approved() {
        let declared = vec!["applinks:example.test".to_owned()];
        let unverified = entries(&archive(UNVERIFIED)).expect("entries");
        let r = |url: &str, e: &[Entry]| route_domain(url, "dev.simee.research.links", &declared, e);
        assert_eq!(r("https://example.test/path?a=1", &unverified), Ok(Some("example.test".into())));
        assert_eq!(r("HTTPS://Example.TEST", &unverified), Ok(Some("example.test".into())));
        assert_eq!(r("https://example.test/x", &entries(&archive(OVERRIDDEN)).expect("entries")), Ok(None), "approved already");
        assert!(r("http://example.test/", &unverified).expect_err("http").contains("https://"));
        assert!(r("https://other.test/", &unverified).expect_err("unclaimed").contains("doesn't claim other.test"));
        // A wildcard covers subdomains and its parent; an exact entry wins.
        let system = entries(&archive(OVERRIDDEN)).expect("entries");
        assert_eq!(route_domain("https://www.icloud.com/x", "com.apple.reminders", &[], &system), Ok(None));
        assert!(route_domain("https://wwwicloud.com/x", "com.apple.reminders", &[], &system).is_err());
    }

    #[test]
    fn app_ids_match_a_bundle_with_or_without_a_team() {
        assert!(app_matches("com.apple.reminders", "com.apple.reminders"));
        assert!(app_matches("ZL6BUSYGB3.com.apple.news", "com.apple.news"));
        assert!(!app_matches("X.com.apple.news", "com.apple.news"), "a team id has ten characters");
        assert!(!app_matches("ZL6BUSYGB3.com.apple.newsy", "com.apple.news"));
    }

    #[test]
    fn the_shared_decoder_reads_the_fixtures_the_entries_come_from() {
        use sim_core::plist::archive::{Obj, decode_json};
        for xml in [OVERRIDDEN, UNVERIFIED] {
            let root = decode_json(&archive(xml)).expect("decoded");
            assert!(matches!(&root, Obj::Object { .. }), "{root:?}");
            let entries = root.get("entries").expect("entries");
            assert!(matches!(entries, Obj::Array(a) if !a.is_empty()), "{entries:?}");
        }
    }

    #[test]
    fn a_damaged_archive_is_an_error() {
        assert!(entries(&json!({})).is_err());
        assert!(entries(&json!({"$archiver": "NSKeyedArchiver", "$objects": ["$null"], "$top": {"root": {"CF$UID": 0}}})).is_err());
        assert!(class_object(&archive(OVERRIDDEN), "_SWCPatternList").is_some());
        assert!(class_object(&archive(OVERRIDDEN), "NSDate").is_some());
    }
}
