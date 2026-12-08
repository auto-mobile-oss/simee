//! Android app links (#2440): `app_links {bundle_id, action: get|set|verify|reset, domains?, state?}`
//! as `pm get-app-links`, `set-app-links`, `set-app-links-user-selection`, `verify-app-links` and
//! `reset-app-links` (API 31+) commands, and the reading of `get-app-links`'s report. Pure:
//! running them is `sim_api`'s, over adb.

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
        if let Some(name) = line.strip_suffix(':').filter(|_| !raw.starts_with(' ') && !raw.starts_with('\t')) {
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
}
