//! `network_stats` (#4782): the flow log summed by host and endpoint, with each one's failures and
//! its median and 95th percentile times. Pure. The rules are AutoMobile's `getNetworkGraph`: an
//! endpoint is a method and a path without its query, whose segments that are ids (digits, a UUID, 8
//! or more hex digits) read `{id}`.

use std::collections::BTreeMap;

use serde::Serialize;

use crate::flowpage::{failed, request_ms};
use crate::proxy::Flow;

/// Counts and times of a set of flows. The times are of requests whose status was read
/// ([`request_ms`]); null when there is none.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Totals {
    pub requests: usize,
    pub errors: usize,
    /// 0 to 1.
    pub error_rate: f64,
    pub avg_ms: Option<u64>,
    pub p50_ms: Option<u64>,
    pub p95_ms: Option<u64>,
    pub bytes_up: u64,
    pub bytes_down: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Endpoint {
    pub method: String,
    /// `None` for a tunnel, whose requests weren't read.
    pub path: Option<String>,
    #[serde(flatten)]
    pub totals: Totals,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Host {
    /// `None` when the connection didn't say (a tunnel).
    pub scheme: Option<String>,
    pub host: String,
    pub port: u16,
    #[serde(flatten)]
    pub totals: Totals,
    /// Busiest first.
    pub endpoints: Vec<Endpoint>,
}

/// The whole summary, hosts busiest first.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Stats {
    #[serde(flatten)]
    pub totals: Totals,
    pub hosts: Vec<Host>,
}

/// The value at `p` (0 to 1) of `sorted`, between the two nearest ranks.
fn percentile(sorted: &[u64], p: f64) -> Option<u64> {
    let last = sorted.len().checked_sub(1)?;
    let at = p * last as f64;
    let (low, high) = (sorted[at.floor() as usize] as f64, sorted[at.ceil() as usize] as f64);
    Some((low + (high - low) * at.fract()).round() as u64)
}

impl Totals {
    fn of(flows: &[&Flow]) -> Totals {
        let mut times: Vec<u64> = flows.iter().filter_map(|f| request_ms(f)).collect();
        times.sort_unstable();
        let errors = flows.iter().filter(|f| failed(f)).count();
        let sum = |of: fn(&Flow) -> u64| flows.iter().fold(0u64, |n, f| n.saturating_add(of(f)));
        Totals {
            requests: flows.len(),
            errors,
            error_rate: if flows.is_empty() { 0.0 } else { errors as f64 / flows.len() as f64 },
            avg_ms: (!times.is_empty()).then(|| (times.iter().map(|t| *t as f64).sum::<f64>() / times.len() as f64).round() as u64),
            p50_ms: percentile(&times, 0.5),
            p95_ms: percentile(&times, 0.95),
            bytes_up: sum(|f| f.bytes_up),
            bytes_down: sum(|f| f.bytes_down),
        }
    }
}

/// Whether a path segment is an id rather than a name.
fn is_id(segment: &str) -> bool {
    let hex = |s: &str| s.bytes().all(|b| b.is_ascii_hexdigit());
    let uuid = || {
        let parts: Vec<&str> = segment.split('-').collect();
        parts.iter().map(|p| p.len()).eq([8, 4, 4, 4, 12]) && parts.iter().all(|p| hex(p))
    };
    !segment.is_empty() && (segment.bytes().all(|b| b.is_ascii_digit()) || segment.len() >= 8 && hex(segment) || uuid())
}

/// A request's path as its endpoint: no query, ids as `{id}`.
pub fn endpoint(path: &str) -> String {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let named: Vec<&str> = path.split('/').map(|s| if is_id(s) { "{id}" } else { s }).collect();
    if path.is_empty() { "/".into() } else { named.join("/") }
}

/// Sums `flows`; endpoints with fewer than `min_requests` are left out, and a host with none left.
/// The totals count every flow.
pub fn stats<'a>(flows: impl IntoIterator<Item = &'a Flow>, min_requests: usize) -> Stats {
    type Key = (Option<String>, String, u16);
    let mut all = Vec::new();
    let mut by_host: BTreeMap<Key, Vec<&Flow>> = BTreeMap::new();
    for f in flows {
        all.push(f);
        by_host.entry((f.scheme.clone(), f.host.to_ascii_lowercase(), f.port)).or_default().push(f);
    }
    let mut hosts: Vec<Host> = by_host
        .into_iter()
        .filter_map(|((scheme, host, port), flows)| {
            let mut by_path: BTreeMap<(String, Option<String>), Vec<&Flow>> = BTreeMap::new();
            for f in &flows {
                by_path.entry((f.method.clone(), f.path.as_deref().map(endpoint))).or_default().push(f);
            }
            let mut endpoints: Vec<Endpoint> = by_path
                .into_iter()
                .filter(|(_, flows)| flows.len() >= min_requests)
                .map(|((method, path), flows)| Endpoint { method, path, totals: Totals::of(&flows) })
                .collect();
            endpoints.sort_by_key(|e| std::cmp::Reverse(e.totals.requests));
            (!endpoints.is_empty()).then(|| Host { scheme, host, port, totals: Totals::of(&flows), endpoints })
        })
        .collect();
    hosts.sort_by_key(|h| std::cmp::Reverse(h.totals.requests));
    Stats { totals: Totals::of(&all), hosts }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(host: &str, path: &str, status: u16, millis: u64) -> Flow {
        Flow {
            method: "GET".into(),
            scheme: Some("https".into()),
            host: host.into(),
            port: 443,
            path: Some(path.into()),
            status: Some(status),
            outcome: "ok".into(),
            millis,
            bytes_down: 10,
            ..Flow::default()
        }
    }

    #[test]
    fn ids_and_queries_fold_into_one_endpoint() {
        for (path, want) in [
            ("/users/42/posts?page=2", "/users/{id}/posts"),
            ("/o/123e4567-e89b-12d3-a456-426614174000", "/o/{id}"),
            ("/blob/deadbeef01", "/blob/{id}"),
            ("/v1/feed", "/v1/feed"),
            ("/face/", "/face/"),
            ("/", "/"),
            ("", "/"),
        ] {
            assert_eq!(endpoint(path), want, "{path}");
        }
    }

    #[test]
    fn requests_sum_by_host_and_endpoint_with_failures_and_times() {
        let mut flows: Vec<Flow> = (1..=4).map(|n| get("api.test", &format!("/users/{n}"), 200, n * 100)).collect();
        flows.push(get("API.test", "/users/5", 500, 500));
        flows.push(get("cdn.test", "/a.png", 200, 7));
        flows.push(Flow {
            host: "down.test".into(),
            method: "CONNECT".into(),
            outcome: "failed: refused".into(),
            millis: 9000,
            ..Flow::default()
        });
        let s = stats(&flows, 1);
        assert_eq!((s.totals.requests, s.totals.errors, s.totals.p50_ms, s.totals.bytes_down), (7, 2, Some(250), 60));
        assert!((s.totals.error_rate - 2.0 / 7.0).abs() < 1e-9);
        let api = &s.hosts[0];
        assert_eq!((api.host.as_str(), api.totals.requests, api.endpoints.len()), ("api.test", 5, 1));
        let users = &api.endpoints[0];
        assert_eq!((users.path.as_deref(), users.totals.errors), (Some("/users/{id}"), 1));
        assert_eq!((users.totals.avg_ms, users.totals.p50_ms, users.totals.p95_ms), (Some(300), Some(300), Some(480)));
        // A tunnel that failed counts, and has no request time.
        let down = s.hosts.iter().find(|h| h.host == "down.test").expect("listed");
        assert_eq!((down.totals.errors, down.totals.p50_ms, down.endpoints[0].path.as_deref()), (1, None, None));
        // The totals still count what the limit leaves out.
        let busy = stats(&flows, 2);
        assert_eq!((busy.hosts.len(), busy.totals.requests), (1, 7));
        assert_eq!(stats(&[], 1).totals, Totals::default());
    }
}
