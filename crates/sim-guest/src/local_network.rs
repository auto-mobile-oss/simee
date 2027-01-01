//! Local network findings (#2590): which of an app's flows go to the local network, and what that
//! means on iOS (the bundle's `Info.plist`) and Android 17 (`ACCESS_LOCAL_NETWORK`). Pure logic:
//! the callers supply flow endpoints and the plist as JSON.

pub mod egress;

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use serde_json::Value;

/// Why an endpoint counts as local network.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// RFC 1918 IPv4, or IPv6 unique-local `fc00::/7`.
    Private,
    /// `169.254.0.0/16` or `fe80::/10`.
    LinkLocal,
    /// `224.0.0.0/4` or `ff00::/8`.
    Multicast,
    /// A `.local` (mDNS) name.
    MdnsName,
}

impl Class {
    pub fn label(self) -> &'static str {
        match self {
            Class::Private => "private",
            Class::LinkLocal => "link-local",
            Class::Multicast => "multicast",
            Class::MdnsName => "mdns-name",
        }
    }
}

/// The class of `host` (an address or a name, brackets allowed), or `None` when it isn't local.
/// Loopback is not local network.
pub fn classify(host: &str) -> Option<Class> {
    let host = host.trim().trim_start_matches('[').trim_end_matches(']');
    // A scope id (`fe80::1%en0`) isn't part of the address.
    let bare = host.split_once('%').map_or(host, |(a, _)| a);
    if let Ok(ip) = bare.parse::<IpAddr>() {
        return match ip {
            IpAddr::V4(a) => classify_v4(a),
            IpAddr::V6(a) => classify_v6(a),
        };
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    (name.len() > ".local".len() && name.ends_with(".local")).then_some(Class::MdnsName)
}

fn classify_v4(a: Ipv4Addr) -> Option<Class> {
    if a.is_private() {
        Some(Class::Private)
    } else if a.is_link_local() {
        Some(Class::LinkLocal)
    } else if a.is_multicast() {
        Some(Class::Multicast)
    } else {
        None
    }
}

fn classify_v6(a: Ipv6Addr) -> Option<Class> {
    if let Some(v4) = a.to_ipv4_mapped() {
        return classify_v4(v4);
    }
    let first = a.segments()[0];
    if first & 0xfe00 == 0xfc00 {
        Some(Class::Private)
    } else if first & 0xffc0 == 0xfe80 {
        Some(Class::LinkLocal)
    } else if a.is_multicast() {
        Some(Class::Multicast)
    } else {
        None
    }
}

/// One flow to the local network, once per distinct endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub host: String,
    pub class: Class,
}

/// The distinct local endpoints among `hosts`, in first-seen order.
pub fn hits<'a>(hosts: impl IntoIterator<Item = &'a str>) -> Vec<Hit> {
    let mut out: Vec<Hit> = Vec::new();
    for h in hosts {
        if let Some(class) = classify(h)
            && !out.iter().any(|x| x.host == h)
        {
            out.push(Hit { host: h.to_owned(), class });
        }
    }
    out
}

/// What the iOS bundle declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IosDeclared {
    /// `NSLocalNetworkUsageDescription` is a non-empty string.
    pub usage_string: bool,
    /// `NSBonjourServices` entries (for example `_http._tcp`).
    pub bonjour: Vec<String>,
}

/// Reads the two keys from an `Info.plist` converted to JSON.
pub fn ios_declared(info: &Value) -> IosDeclared {
    let usage_string = info.get("NSLocalNetworkUsageDescription").and_then(Value::as_str).is_some_and(|s| !s.trim().is_empty());
    let bonjour = info
        .get("NSBonjourServices")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    IosDeclared { usage_string, bonjour }
}

/// One finding for the report; `label` is always `local_network`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    pub label: &'static str,
    pub severity: &'static str,
    pub summary: String,
}

fn finding(severity: &'static str, summary: String) -> Finding {
    Finding { label: "local_network", severity, summary }
}

/// iOS: the Simulator doesn't enforce local network privacy, so each finding says what a device
/// would do. `browsed` are Bonjour service types the app was seen browsing.
pub fn ios_findings(hits: &[Hit], browsed: &[&str], declared: &IosDeclared) -> Vec<Finding> {
    let mut out = Vec::new();
    if !hits.is_empty() && !declared.usage_string {
        let hosts: Vec<&str> = hits.iter().map(|h| h.host.as_str()).collect();
        out.push(finding(
            "break",
            format!("would fail on a device: connects to {} but Info.plist has no NSLocalNetworkUsageDescription", hosts.join(", ")),
        ));
    } else if !hits.is_empty() {
        out.push(finding("change", "would prompt on a device: connects to the local network".into()));
    }
    for ty in browsed {
        let ty = ty.trim_end_matches('.');
        if !declared.bonjour.iter().any(|d| d.trim_end_matches('.').eq_ignore_ascii_case(ty)) {
            out.push(finding("break", format!("would fail on a device: browses {ty} but NSBonjourServices does not list it")));
        } else if !declared.usage_string {
            out.push(finding(
                "break",
                format!("would fail on a device: browses {ty} but Info.plist has no NSLocalNetworkUsageDescription"),
            ));
        }
    }
    out
}

/// Android: from API 37, an app targeting it needs `ACCESS_LOCAL_NETWORK` (or the nearby devices
/// permission group) for these flows; TCP times out and UDP gets `EPERM`.
pub fn android_findings(hits: &[Hit], target_sdk: u32, permissions: &[&str], granted: bool) -> Vec<Finding> {
    if hits.is_empty() || target_sdk < 37 {
        return Vec::new();
    }
    let declared = permissions.iter().any(|p| p.ends_with("ACCESS_LOCAL_NETWORK"));
    let hosts: Vec<&str> = hits.iter().map(|h| h.host.as_str()).collect();
    if !declared {
        vec![finding(
            "break",
            format!("blocked at target {target_sdk}: connects to {} without ACCESS_LOCAL_NETWORK in the manifest", hosts.join(", ")),
        )]
    } else if !granted {
        vec![finding(
            "break",
            format!("blocked until granted: ACCESS_LOCAL_NETWORK is declared but not granted; flows to {}", hosts.join(", ")),
        )]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_addresses_and_names() {
        let c = classify;
        assert_eq!(c("192.168.1.20"), Some(Class::Private));
        assert_eq!(c("10.0.2.2"), Some(Class::Private));
        assert_eq!(c("172.16.0.1"), Some(Class::Private));
        assert_eq!(c("172.32.0.1"), None);
        assert_eq!(c("169.254.1.1"), Some(Class::LinkLocal));
        assert_eq!(c("224.0.0.251"), Some(Class::Multicast));
        assert_eq!(c("127.0.0.1"), None);
        assert_eq!(c("8.8.8.8"), None);
        assert_eq!(c("fd12::1"), Some(Class::Private));
        assert_eq!(c("[fe80::1%en0]"), Some(Class::LinkLocal));
        assert_eq!(c("ff02::fb"), Some(Class::Multicast));
        assert_eq!(c("::1"), None);
        assert_eq!(c("::ffff:192.168.0.5"), Some(Class::Private));
        assert_eq!(c("printer.local"), Some(Class::MdnsName));
        assert_eq!(c("Printer.LOCAL."), Some(Class::MdnsName));
        assert_eq!(c(".local"), None);
        assert_eq!(c("example.com"), None);
        assert_eq!(c("notlocal"), None);
    }

    #[test]
    fn hits_are_distinct() {
        let h = hits(["8.8.8.8", "10.0.0.1", "10.0.0.1", "tv.local"]);
        assert_eq!(h.len(), 2);
        assert_eq!(h[1].class, Class::MdnsName);
    }

    #[test]
    fn reads_the_plist_keys() {
        let d = ios_declared(&json!({"NSLocalNetworkUsageDescription": "Find TVs", "NSBonjourServices": ["_http._tcp", 3]}));
        assert!(d.usage_string);
        assert_eq!(d.bonjour, ["_http._tcp"]);
        let d = ios_declared(&json!({"NSLocalNetworkUsageDescription": "  "}));
        assert!(!d.usage_string && d.bonjour.is_empty());
    }

    #[test]
    fn ios_findings_say_what_a_device_would_do() {
        let h = hits(["192.168.1.20"]);
        let none = ios_declared(&json!({}));
        assert!(ios_findings(&h, &[], &none)[0].summary.contains("would fail on a device"));
        let ok = ios_declared(&json!({"NSLocalNetworkUsageDescription": "x", "NSBonjourServices": ["_http._tcp"]}));
        assert!(ios_findings(&h, &[], &ok)[0].summary.contains("would prompt"));
        assert!(ios_findings(&[], &["_http._tcp."], &ok).is_empty());
        let f = ios_findings(&[], &["_airplay._tcp"], &ok);
        assert!(f[0].summary.contains("NSBonjourServices does not list"));
        assert!(ios_findings(&[], &[], &none).is_empty());
    }

    #[test]
    fn android_findings_need_target_37() {
        let h = hits(["10.0.2.2"]);
        assert!(android_findings(&h, 36, &[], false).is_empty());
        assert!(android_findings(&[], 37, &[], false).is_empty());
        assert!(android_findings(&h, 37, &[], false)[0].summary.contains("without ACCESS_LOCAL_NETWORK"));
        let p = ["android.permission.ACCESS_LOCAL_NETWORK"];
        assert!(android_findings(&h, 37, &p, false)[0].summary.contains("not granted"));
        assert!(android_findings(&h, 37, &p, true).is_empty());
    }
}
