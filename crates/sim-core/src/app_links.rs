//! Android app links (#2440): `app_links {bundle_id, action: get|set|verify|reset, domains?, state?}`
//! as `pm get-app-links`, `set-app-links`, `set-app-links-user-selection`, `verify-app-links` and
//! `reset-app-links` (API 31+) commands, and the reading of `get-app-links`'s report. The native
//! path (#2617) asks simee's guest agent, which calls `DomainVerificationManager`, and reads its
//! reply into the same [`Report`] ([`Report::from_agent`]): get, and set for the one verification
//! state the API lets a caller set (verified). A user's selection (the API needs a permission
//! shell doesn't hold), verify, reset and the other states are `pm`'s alone
//! ([`Call::agent_request`] says so). Pure: running either is `sim_api`'s.

use serde_json::{Value, json};

/// The first API level with `pm get-app-links` (Android 12).
pub const MIN_API: u32 = 31;

/// The verification states `set-app-links` takes, by name: `DomainVerificationState`'s codes
/// (`STATE_NO_RESPONSE` 0, `STATE_SUCCESS` 1, `STATE_APPROVED` 2, `STATE_DENIED` 3). Codes from
/// 1024 are verifier-defined and leave the link unverified, so they are refused.
const STATES: &[(&str, u32)] = &[("no_response", 0), ("verified", 1), ("approved", 2), ("denied", 3)];

/// What a `set` changes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Set {
    /// `set-app-links`: the verification state of the domains, by code.
    Verification(u32),
    /// `set-app-links-user-selection`: whether the user routes the domains' links to the app.
    Selection(bool),
}

/// One call, its parameters checked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    Get,
    Verify { re_verify: bool },
    Reset,
    Set { what: Set, domains: Vec<String> },
}

/// A request and the user it concerns.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    pub package: String,
    pub request: Request,
    pub user: Option<u32>,
}

impl Call {
    pub const ACTIONS: &'static str = "get|set|verify|reset";

    /// The call `p` describes: `bundle_id`, `action`, and for `set` the `domains` and `state`
    /// (`selected`, `unselected`, a verification state name or a verification code).
    pub fn parse(p: &Value) -> Result<Call, String> {
        let text = |k: &str| match p.get(k) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.clone())),
            Some(other) => Err(format!("`{k}` must be a string, not {other}")),
        };
        let action = text("action")?.ok_or("missing parameter `action`")?;
        let package = text("bundle_id")?.ok_or("missing parameter `bundle_id`")?;
        if package.is_empty() || !package.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.') {
            return Err(format!("`{package}` isn't a package name"));
        }
        let user = match p.get("user") {
            None | Some(Value::Null) => None,
            Some(v) => Some(
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
                    .and_then(|n| u32::try_from(n).ok())
                    .ok_or_else(|| format!("`user` must be a user id, not {v}"))?,
            ),
        };
        let domains = match p.get("domains") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a
                .iter()
                .map(|v| v.as_str().map(str::to_owned).ok_or_else(|| format!("`domains` holds strings, not {v}")))
                .collect::<Result<_, _>>()?,
            Some(other) => return Err(format!("`domains` must be a list of host names, not {other}")),
        };
        if let Some(d) = domains.iter().find(|d| !valid_domain(d)) {
            return Err(format!("`{d}` isn't a domain (a host name, or `all`)"));
        }
        let state = match p.get("state") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.clone()),
            Some(Value::Number(n)) => Some(n.to_string()),
            Some(other) => return Err(format!("`state` must be a name or a code, not {other}")),
        };
        let request = match action.as_str() {
            "get" | "verify" | "reset" if !domains.is_empty() || state.is_some() => {
                return Err(format!("`domains` and `state` go with `set`, not `{action}`"));
            }
            "get" => Request::Get,
            "reset" => Request::Reset,
            "verify" => Request::Verify { re_verify: false },
            "set" => {
                let state =
                    state.ok_or("`set` needs a `state` (selected, unselected, verified, approved, denied, no_response, or a code)")?;
                if domains.is_empty() {
                    return Err("`set` needs `domains` (host names, or [\"all\"])".into());
                }
                Request::Set { what: parse_state(&state)?, domains }
            }
            other => return Err(format!("unknown action `{other}` ({})", Call::ACTIONS)),
        };
        Ok(Call { package, request, user })
    }

    /// The commands to run, in order (guest shell lines, the package and domains quoted).
    pub fn commands(&self) -> Vec<String> {
        let user = self.user.map(|u| format!(" --user {u}")).unwrap_or_default();
        // Every word the caller chose is quoted: the guest's shell would glob a `*` domain.
        let pkg = &crate::intent::quote(&self.package);
        let words = |domains: &[String]| domains.iter().map(|d| crate::intent::quote(d)).collect::<Vec<_>>().join(" ");
        match &self.request {
            Request::Get => vec![format!("pm get-app-links{user} {pkg}")],
            Request::Verify { .. } => vec![format!("pm verify-app-links --re-verify {pkg}")],
            Request::Reset => vec![format!("pm reset-app-links {pkg}")],
            Request::Set { what: Set::Verification(code), domains } => {
                vec![format!("pm set-app-links --package {pkg} {code} {}", words(domains))]
            }
            Request::Set { what: Set::Selection(on), domains } => {
                vec![format!("pm set-app-links-user-selection --user {} --package {pkg} {on} {}", self.user.unwrap_or(0), words(domains))]
            }
        }
    }
}

fn valid_domain(d: &str) -> bool {
    !d.is_empty() && d.len() <= 253 && d.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '*' | '_'))
}

fn parse_state(s: &str) -> Result<Set, String> {
    match s {
        "selected" | "enabled" => return Ok(Set::Selection(true)),
        "unselected" | "disabled" => return Ok(Set::Selection(false)),
        _ => {}
    }
    if let Some((_, code)) = STATES.iter().find(|(n, _)| *n == s) {
        return Ok(Set::Verification(*code));
    }
    match s.parse::<u32>() {
        Ok(code) if code <= 3 => Ok(Set::Verification(code)),
        _ => Err(format!("unknown state `{s}` (selected, unselected, no_response, verified, approved, denied, or a code 0 to 3)")),
    }
}

/// One domain's verification state as `get-app-links` prints it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    pub domain: String,
    /// The state's name as printed (`verified`, `legacy_failure`) or its code (`1024`).
    pub state: String,
}

/// One user's link handling for the package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserState {
    pub user: u32,
    pub link_handling_allowed: Option<bool>,
    pub enabled: Vec<String>,
    pub disabled: Vec<String>,
}

/// `get-app-links`' report for one package.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub package: String,
    pub id: Option<String>,
    pub signatures: Vec<String>,
    pub domains: Vec<Domain>,
    pub users: Vec<UserState>,
}

/// Reads `pm get-app-links`' output. A package it doesn't know or an API without the command
/// is an error naming what `pm` said.
pub fn parse_report(out: &str) -> Result<Report, String> {
    let mut r = Report::default();
    #[derive(PartialEq)]
    enum Sec {
        None,
        Domains,
        Enabled,
        Disabled,
    }
    let mut sec = Sec::None;
    for raw in out.lines() {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        // The package's line is the least indented (pm indents it two spaces; sections four or more).
        let indent = raw.len() - raw.trim_start().len();
        if let Some(name) = line.strip_suffix(':').filter(|n| indent <= 2 && !n.contains(' ')) {
            r.package = name.to_owned();
            sec = Sec::None;
        } else if let Some(id) = line.strip_prefix("ID:") {
            r.id = Some(id.trim().to_owned());
        } else if let Some(sigs) = line.strip_prefix("Signatures:") {
            r.signatures =
                sigs.trim().trim_matches(['[', ']']).split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect();
        } else if line.starts_with("Domain verification state") {
            sec = Sec::Domains;
        } else if let Some(u) = line.strip_prefix("User ").and_then(|l| l.strip_suffix(':')).and_then(|n| n.trim().parse().ok()) {
            r.users.push(UserState { user: u, ..UserState::default() });
            sec = Sec::None;
        } else if let Some(v) = line.strip_prefix("Verification link handling allowed:") {
            if let Some(u) = r.users.last_mut() {
                u.link_handling_allowed = Some(v.trim() == "true");
            }
        } else if line == "Enabled:" {
            sec = Sec::Enabled;
        } else if line == "Disabled:" {
            sec = Sec::Disabled;
        } else if line.starts_with("Selection state") {
            sec = Sec::None;
        } else {
            match sec {
                Sec::Domains => {
                    if let Some((d, s)) = line.split_once(':') {
                        r.domains.push(Domain { domain: d.trim().to_owned(), state: s.trim().to_owned() });
                    }
                }
                Sec::Enabled => r.users.last_mut().into_iter().for_each(|u| u.enabled.push(line.to_owned())),
                Sec::Disabled => r.users.last_mut().into_iter().for_each(|u| u.disabled.push(line.to_owned())),
                Sec::None => {}
            }
        }
    }
    if r.package.is_empty() {
        let said = out.trim();
        return Err(if said.is_empty() { "pm get-app-links printed nothing".into() } else { format!("pm get-app-links: {said}") });
    }
    Ok(r)
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "package": self.package,
            "id": self.id,
            "signatures": self.signatures,
            "domains": self.domains.iter().map(|d| json!({"domain": d.domain, "state": d.state})).collect::<Vec<_>>(),
            "users": self.users.iter().map(|u| json!({"user": u.user, "link_handling_allowed": u.link_handling_allowed,
                "enabled": u.enabled, "disabled": u.disabled})).collect::<Vec<_>>(),
        })
    }

    /// The state printed for `domain`.
    pub fn state_of(&self, domain: &str) -> Option<&str> {
        self.domains.iter().find(|d| d.domain == domain).map(|d| d.state.as_str())
    }
}

/// Whether `pm` refused: it prints `Error:`, `Exception` or `Unknown command` and may exit 0.
pub fn pm_error(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| l.starts_with("Error") || l.starts_with("Exception") || l.contains("Exception:") || l.starts_with("Unknown command"))
        .map(str::to_owned)
}

// ---- The native path (#2617) ------------------------------------------------------------------

impl Call {
    /// The agent's request for this call (`{"op": "links", ..}`, without the agent version), or
    /// why it has no native path: `DomainVerificationManager` reads, and sets a verification
    /// state only to verified (`STATE_SUCCESS`); its user-selection call needs
    /// `UPDATE_DOMAIN_VERIFICATION_USER_SELECTION`, which the shell user the agent runs as doesn't
    /// hold (API 36 refuses it), and verifying again, resetting and the other states are the
    /// package manager's internal calls, which only `pm` reaches.
    pub fn agent_request(&self) -> Result<Value, String> {
        let base = |call: &str| json!({"op": "links", "call": call, "package": self.package, "user": self.user});
        Ok(match &self.request {
            Request::Get => base("get"),
            Request::Set { what: Set::Selection(_), .. } => {
                return Err("a user's selection needs android.permission.UPDATE_DOMAIN_VERIFICATION_USER_SELECTION, which shell \
                     lacks: `pm set-app-links-user-selection` only"
                    .into());
            }
            Request::Set { what: Set::Verification(1), domains } => {
                let mut r = base("status");
                r["domains"] = json!(domains);
                r["state"] = json!(1);
                r
            }
            Request::Set { what: Set::Verification(code), .. } => {
                let name = STATES.iter().find(|(_, c)| c == code).map_or("?", |(n, _)| n);
                return Err(format!(
                    "DomainVerificationManager sets a domain's state only to verified; {name} ({code}) is `pm set-app-links`' alone"
                ));
            }
            Request::Verify { .. } => {
                return Err("verifying again is the package manager's internal call: `pm verify-app-links` only".into());
            }
            Request::Reset => return Err("resetting is the package manager's internal call: `pm reset-app-links` only".into()),
        })
    }

    /// What the native path reports as its `commands`: the calls it made, in order.
    pub fn agent_calls(&self) -> Vec<String> {
        let mut calls = Vec::new();
        if let Request::Set { .. } = &self.request {
            calls.push("DomainVerificationManager.setDomainVerificationStatus");
        }
        calls.extend(["DomainVerificationManager.getDomainVerificationInfo", "DomainVerificationManager.getDomainVerificationUserState"]);
        calls.into_iter().map(str::to_owned).collect()
    }
}

/// `DomainVerificationInfo`'s states (the public API's, coarser than `pm`'s).
const INFO_NO_RESPONSE: i64 = 0;
const INFO_SUCCESS: i64 = 1;
const INFO_UNMODIFIABLE: i64 = 2;
const INFO_MODIFIABLE_UNVERIFIED: i64 = 3;
const INFO_MODIFIABLE_VERIFIED: i64 = 4;
/// `DomainVerificationUserState`'s per-host states.
const USER_SELECTED: i64 = 1;
const USER_VERIFIED: i64 = 2;

/// `[[host, state], ..]` from the agent, in its order.
fn host_states(v: &Value) -> Vec<(String, i64)> {
    v.as_array().into_iter().flatten().filter_map(|pair| Some((pair.get(0)?.as_str()?.to_owned(), pair.get(1)?.as_i64()?))).collect()
}

/// A domain's state named as `pm get-app-links` names it, from the public API's coarser state.
/// Exact for none, verified, denied, legacy_failure (the one modifiable state that isn't
/// verified, past none) and verifier codes; `unmodifiable` and verified is approved, or
/// system_configured for a system app (the API doesn't say which); the API merges migrated and
/// restored (`modifiable_verified`), which keep the API's name.
fn domain_state(info: i64, user_verified: bool, system: bool) -> String {
    match info {
        INFO_NO_RESPONSE => "none".into(),
        INFO_SUCCESS => "verified".into(),
        INFO_UNMODIFIABLE if !user_verified => "denied".into(),
        INFO_UNMODIFIABLE if system => "system_configured".into(),
        INFO_UNMODIFIABLE => "approved".into(),
        INFO_MODIFIABLE_UNVERIFIED => "legacy_failure".into(),
        INFO_MODIFIABLE_VERIFIED => "modifiable_verified".into(),
        code => code.to_string(),
    }
}

/// Why a `setDomainVerification*` call refused (`IDomainVerificationManager`'s `ERROR_*`).
fn set_error(code: i64, package: &str) -> Option<String> {
    match code {
        0 => None,
        1 => Some(format!("Error: the domain set id of {package} changed while it was set")),
        2 => Some(format!("Error: {package} doesn't declare one of those domains")),
        3 => Some(format!("Error: another app owns one of those domains: {package} can't be approved for it")),
        other => Some(format!("Error: DomainVerificationManager refused with code {other}")),
    }
}

impl Report {
    /// The agent's reply for `call`, read into the report `pm get-app-links` would have printed:
    /// the users section only when `call` names a user (as `pm` prints it only for `--user`),
    /// and an error when the package has no web domains at all (`pm` prints nothing for it).
    /// A set the API refused is an error naming why.
    pub fn from_agent(call: &Call, reply: &Value) -> Result<Report, String> {
        if let Some(why) = reply.get("set").and_then(Value::as_i64).and_then(|c| set_error(c, &call.package)) {
            return Err(why);
        }
        let info = host_states(&reply["info"]);
        let user = &reply["user"];
        let hosts = host_states(&user["hosts"]);
        if reply["info"].is_null() && hosts.is_empty() {
            return Err(format!("{} declares no web domains: it has no app links", call.package));
        }
        let system = reply["system"].as_bool().unwrap_or(false);
        let verified = |d: &str| hosts.iter().any(|(h, s)| h == d && *s == USER_VERIFIED);
        let mut r = Report {
            package: call.package.clone(),
            id: reply["id"].as_str().map(str::to_owned),
            signatures: reply["signatures"].as_array().into_iter().flatten().filter_map(|s| s.as_str().map(str::to_owned)).collect(),
            domains: info.iter().map(|(d, s)| Domain { domain: d.clone(), state: domain_state(*s, verified(d), system) }).collect(),
            users: Vec::new(),
        };
        if call.user.is_some() && user["asked"].as_bool() == Some(true) {
            let (enabled, disabled) = hosts.iter().partition::<Vec<_>, _>(|(_, s)| *s == USER_SELECTED);
            r.users.push(UserState {
                user: user["user"].as_u64().and_then(|u| u32::try_from(u).ok()).unwrap_or(0),
                link_handling_allowed: user["allowed"].as_bool(),
                enabled: enabled.into_iter().map(|(d, _)| d.clone()).collect(),
                disabled: disabled.into_iter().map(|(d, _)| d.clone()).collect(),
            });
        }
        Ok(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = "\
com.example.app:
    ID: 01234567-89ab-cdef-0123-456789abcdef
    Signatures: [1A:2B:3C, 4D:5E:6F]
    Domain verification state:
      example.com: verified
      sub.example.com: 1024
      other.org: none
    User 0:
      Verification link handling allowed: true
      Selection state:
        Enabled:
          example.com
        Disabled:
          other.org
          x.org
    User 10:
      Verification link handling allowed: false
      Selection state:
";

    /// As a device prints it (API 36): the package's line indented two spaces.
    #[test]
    fn a_devices_indented_report_reads_too() {
        let out = "  com.google.android.apps.messaging:\n    ID: e4bea0b3\n    Signatures: [E8:D0]\n    Domain verification state:\n      messages.google.com: verified\n    User 0:\n      Verification link handling allowed: true\n      Selection state:\n        Disabled:\n          messages.google.com\n";
        let r = parse_report(out).expect("parses");
        assert_eq!((r.package.as_str(), r.id.as_deref()), ("com.google.android.apps.messaging", Some("e4bea0b3")));
        assert_eq!(r.state_of("messages.google.com"), Some("verified"));
        assert_eq!(r.users[0].disabled, ["messages.google.com"]);
    }

    #[test]
    fn the_report_reads_domains_users_and_selections() {
        let r = parse_report(REPORT).expect("parses");
        assert_eq!(r.package, "com.example.app");
        assert_eq!(r.id.as_deref(), Some("01234567-89ab-cdef-0123-456789abcdef"));
        assert_eq!(r.signatures, ["1A:2B:3C", "4D:5E:6F"]);
        assert_eq!(r.state_of("sub.example.com"), Some("1024"));
        assert_eq!(r.state_of("example.com"), Some("verified"));
        assert_eq!(r.domains.len(), 3);
        assert_eq!(r.users.len(), 2);
        assert_eq!((r.users[0].user, r.users[0].link_handling_allowed), (0, Some(true)));
        assert_eq!(
            (r.users[0].enabled.as_slice(), r.users[0].disabled.as_slice()),
            (&["example.com".to_owned()][..], &["other.org".to_owned(), "x.org".to_owned()][..])
        );
        assert_eq!((r.users[1].user, r.users[1].link_handling_allowed, r.users[1].enabled.len()), (10, Some(false), 0));
        assert_eq!(r.to_json()["users"][1]["link_handling_allowed"], json!(false));
    }

    #[test]
    fn a_report_of_nothing_is_an_error_naming_what_pm_said() {
        assert!(parse_report("").expect_err("empty").contains("printed nothing"));
        assert!(parse_report("Error: unknown package: com.nope\n").expect_err("no package").contains("unknown package"));
        assert!(parse_report("Unknown command: get-app-links\n").expect_err("old api").contains("Unknown command"));
    }

    #[test]
    fn pm_errors_are_found_though_pm_exits_zero() {
        assert!(pm_error("Error: java.lang.IllegalArgumentException: x").is_some());
        assert!(pm_error("Unknown command: reset-app-links").is_some());
        assert!(pm_error("java.lang.SecurityException: Exception: nope").is_some());
        assert_eq!(pm_error("com.example:\n  ID: 1\n"), None);
    }

    #[test]
    fn each_action_builds_its_pm_command() {
        let c = |p: Value| Call::parse(&p).expect("parses").commands();
        assert_eq!(c(json!({"bundle_id": "com.a.b", "action": "get"})), ["pm get-app-links 'com.a.b'"]);
        assert_eq!(c(json!({"bundle_id": "com.a.b", "action": "get", "user": 10})), ["pm get-app-links --user 10 'com.a.b'"]);
        assert_eq!(c(json!({"bundle_id": "com.a.b", "action": "verify"})), ["pm verify-app-links --re-verify 'com.a.b'"]);
        assert_eq!(c(json!({"bundle_id": "com.a.b", "action": "reset"})), ["pm reset-app-links 'com.a.b'"]);
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": "approved", "domains": ["a.com", "b.com"]})),
            ["pm set-app-links --package 'com.a.b' 2 'a.com' 'b.com'"]
        );
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": 1, "domains": "all"})),
            ["pm set-app-links --package 'com.a.b' 1 'all'"]
        );
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": "selected", "domains": ["a.com"]})),
            ["pm set-app-links-user-selection --user 0 --package 'com.a.b' true 'a.com'"]
        );
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": "unselected", "domains": ["a.com"], "user": 10})),
            ["pm set-app-links-user-selection --user 10 --package 'com.a.b' false 'a.com'"]
        );
        // A glob domain reaches the device's shell as one quoted word.
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": "verified", "domains": ["*.example.com", "*"]})),
            ["pm set-app-links --package 'com.a.b' 1 '*.example.com' '*'"]
        );
        assert!(
            Call::parse(&json!({"bundle_id": "com.a.b", "action": "set", "state": 1024, "domains": ["a.com"]})).is_err(),
            "verifier codes"
        );
        assert!(Call::parse(&json!({"bundle_id": "com.a.b", "action": "set", "state": 4, "domains": ["a.com"]})).is_err());
        assert_eq!(
            c(json!({"bundle_id": "com.a.b", "action": "set", "state": "denied", "domains": ["a.com"]})),
            ["pm set-app-links --package 'com.a.b' 3 'a.com'"]
        );
    }

    #[test]
    fn bad_calls_say_what_is_wrong() {
        let e = |p: Value| Call::parse(&p).expect_err("refused");
        assert!(e(json!({"action": "get"})).contains("missing parameter `bundle_id`"));
        assert!(e(json!({"bundle_id": "com.a"})).contains("missing parameter `action`"));
        assert!(e(json!({"bundle_id": "com.a", "action": "nope"})).contains("get|set|verify|reset"));
        assert!(e(json!({"bundle_id": "com a", "action": "get"})).contains("package name"));
        assert!(e(json!({"bundle_id": "com.a", "action": "set", "domains": ["a.com"]})).contains("needs a `state`"));
        assert!(e(json!({"bundle_id": "com.a", "action": "set", "state": "selected"})).contains("needs `domains`"));
        assert!(e(json!({"bundle_id": "com.a", "action": "set", "state": "maybe", "domains": ["a.com"]})).contains("unknown state"));
        assert!(
            e(json!({"bundle_id": "com.a", "action": "set", "state": "selected", "domains": ["a.com; reboot"]})).contains("isn't a domain")
        );
        assert!(e(json!({"bundle_id": "com.a", "action": "get", "domains": ["a.com"]})).contains("go with `set`"));
        assert!(e(json!({"bundle_id": "com.a", "action": "get", "user": "me"})).contains("user id"));
    }

    #[test]
    fn the_native_path_takes_get_and_verified_and_says_why_not_the_rest() {
        let call = |p: Value| Call::parse(&p).expect("parses");
        let get = call(json!({"bundle_id": "com.a", "action": "get"})).agent_request().expect("get");
        assert_eq!(get, json!({"op": "links", "call": "get", "package": "com.a", "user": null}));
        let ok = call(json!({"bundle_id": "com.a", "action": "set", "domains": ["a.com", "all"], "state": "verified", "user": 10}));
        let status = ok.agent_request().expect("verified");
        assert_eq!(
            (&status["call"], &status["state"], &status["user"], &status["domains"]),
            (&json!("status"), &json!(1), &json!(10), &json!(["a.com", "all"]))
        );
        assert_eq!(ok.agent_calls()[0], "DomainVerificationManager.setDomainVerificationStatus");
        for (p, why) in [
            (json!({"bundle_id": "com.a", "action": "set", "domains": ["a.com"], "state": "approved"}), "approved (2)"),
            (
                json!({"bundle_id": "com.a", "action": "set", "domains": ["a.com"], "state": "selected"}),
                "UPDATE_DOMAIN_VERIFICATION_USER_SELECTION",
            ),
            (json!({"bundle_id": "com.a", "action": "verify"}), "pm verify-app-links"),
            (json!({"bundle_id": "com.a", "action": "reset"}), "pm reset-app-links"),
        ] {
            let e = call(p).agent_request().expect_err("stock only");
            assert!(e.contains(why), "{e}");
        }
    }

    #[test]
    fn the_agents_reply_reads_as_pms_report() {
        let c = |user: Option<u32>| Call { package: "com.example.app".into(), request: Request::Get, user };
        let reply = json!({
            "id": "0123", "signatures": ["1A:2B"], "system": false,
            "info": [["example.com", 1], ["sub.example.com", 1024], ["other.org", 0], ["ok.org", 2], ["no.org", 2], ["old.org", 4], ["fail.org", 3]],
            "user": {"user": 0, "asked": true, "allowed": true,
                "hosts": [["example.com", 2], ["sub.example.com", 0], ["other.org", 1], ["ok.org", 2], ["no.org", 0], ["old.org", 2], ["x.org", 0]]}
        });
        let r = Report::from_agent(&c(Some(0)), &reply).expect("reads");
        let states: Vec<(&str, &str)> = r.domains.iter().map(|d| (d.domain.as_str(), d.state.as_str())).collect();
        assert_eq!(
            states,
            [
                ("example.com", "verified"),
                ("sub.example.com", "1024"),
                ("other.org", "none"),
                ("ok.org", "approved"),
                ("no.org", "denied"),
                ("old.org", "modifiable_verified"),
                ("fail.org", "legacy_failure")
            ]
        );
        assert_eq!((r.id.as_deref(), r.signatures.as_slice()), (Some("0123"), &["1A:2B".to_owned()][..]));
        assert_eq!(r.users.len(), 1);
        assert_eq!((r.users[0].enabled.as_slice(), r.users[0].link_handling_allowed), (&["other.org".to_owned()][..], Some(true)));
        assert_eq!(
            r.users[0].disabled,
            ["example.com", "sub.example.com", "ok.org", "no.org", "old.org", "x.org"],
            "verified reads disabled, as pm lists it"
        );
        let mut system = reply.clone();
        system["system"] = json!(true);
        assert_eq!(Report::from_agent(&c(None), &system).expect("reads").state_of("ok.org"), Some("system_configured"));
        assert!(Report::from_agent(&c(None), &reply).expect("reads").users.is_empty(), "users only for a named user, as pm prints them");
        let none = json!({"id": "1", "info": null, "user": {"user": 0, "asked": false, "allowed": true, "hosts": []}, "signatures": []});
        assert!(Report::from_agent(&c(None), &none).expect_err("no domains").contains("no app links"));
        let refused = json!({"set": 2, "info": null, "user": {"hosts": [["a.com", 0]]}});
        assert!(Report::from_agent(&c(None), &refused).expect_err("unknown domain").contains("doesn't declare"));
    }
}
