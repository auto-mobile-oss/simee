//! OpenMetrics text (#4281): a small registry of counters, gauges and histograms and the
//! exposition a `GET /metrics` serves. Pure: the caller owns the clock, the sockets and the
//! process-wide instance. Series sort by name and labels, so the same state renders the same text.
//! Labels are the caller's to keep low-cardinality (no device or app ids).

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The `Content-Type` an OpenMetrics exposition is served with.
pub const CONTENT_TYPE: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";

/// Bucket upper bounds, in seconds, for a call's time.
pub const CALL_SECONDS: &[f64] = &[0.005, 0.025, 0.1, 0.5, 1.0, 2.5, 10.0, 30.0, 120.0];

/// Bucket upper bounds, in seconds, for a boot's time: an unpark takes tenths of a second, a warm
/// boot seconds, a first boot in software mode minutes.
pub const BOOT_SECONDS: &[f64] = &[0.1, 0.5, 1.0, 2.5, 5.0, 10.0, 20.0, 40.0, 90.0, 180.0, 600.0];

type Labels = Vec<(String, String)>;

#[derive(Clone, Debug)]
enum Series {
    Counter(f64),
    Gauge(f64),
    Histogram { bounds: Vec<f64>, counts: Vec<u64>, sum: f64, count: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Counter,
    Gauge,
    Histogram,
}

#[derive(Clone, Debug)]
struct Family {
    help: String,
    kind: Kind,
    series: BTreeMap<Labels, Series>,
}

/// A set of metric families.
#[derive(Clone, Debug, Default)]
pub struct Registry {
    families: BTreeMap<String, Family>,
}

fn labels(l: &[(&str, &str)]) -> Labels {
    let mut v: Labels = l.iter().map(|(k, v)| ((*k).to_string(), (*v).to_string())).collect();
    v.sort();
    v
}

impl Registry {
    fn series(&mut self, name: &str, help: &str, kind: Kind, l: &[(&str, &str)], make: impl FnOnce() -> Series) -> &mut Series {
        let f = self.families.entry(name.to_string()).or_insert_with(|| Family { help: help.to_string(), kind, series: BTreeMap::new() });
        debug_assert_eq!(f.kind, kind, "metric `{name}` used as two kinds");
        f.series.entry(labels(l)).or_insert_with(make)
    }

    /// Adds `by` to the counter `name` (exposed as `<name>_total`; give `name` without the suffix).
    pub fn inc(&mut self, name: &str, help: &str, l: &[(&str, &str)], by: f64) {
        if let Series::Counter(v) = self.series(name, help, Kind::Counter, l, || Series::Counter(0.0)) {
            *v += by.max(0.0);
        }
    }

    /// Sets the gauge `name`.
    pub fn set(&mut self, name: &str, help: &str, l: &[(&str, &str)], value: f64) {
        if let Series::Gauge(v) = self.series(name, help, Kind::Gauge, l, || Series::Gauge(0.0)) {
            *v = value;
        }
    }

    /// Drops every series of the gauge `name` (so a state that no longer exists stops being reported).
    pub fn clear(&mut self, name: &str) {
        self.families.remove(name);
    }

    /// Records one observation in the histogram `name`, whose buckets are `bounds` (ascending).
    pub fn observe(&mut self, name: &str, help: &str, bounds: &[f64], l: &[(&str, &str)], value: f64) {
        let make = || Series::Histogram { bounds: bounds.to_vec(), counts: vec![0; bounds.len()], sum: 0.0, count: 0 };
        if let Series::Histogram { bounds, counts, sum, count } = self.series(name, help, Kind::Histogram, l, make) {
            for (i, b) in bounds.iter().enumerate() {
                if value <= *b {
                    counts[i] += 1;
                }
            }
            *sum += value;
            *count += 1;
        }
    }

    /// The exposition: families sorted by name, ending `# EOF`.
    pub fn render(&self) -> String {
        let mut out = String::new();
        for (name, f) in &self.families {
            let kind = match f.kind {
                Kind::Counter => "counter",
                Kind::Gauge => "gauge",
                Kind::Histogram => "histogram",
            };
            let _ = writeln!(out, "# TYPE {name} {kind}");
            let _ = writeln!(out, "# HELP {name} {}", escape(&f.help));
            for (l, s) in &f.series {
                match s {
                    Series::Counter(v) => line(&mut out, &format!("{name}_total"), l, None, *v),
                    Series::Gauge(v) => line(&mut out, name, l, None, *v),
                    Series::Histogram { bounds, counts, sum, count } => {
                        for (b, c) in bounds.iter().zip(counts) {
                            line(&mut out, &format!("{name}_bucket"), l, Some(("le", number(*b))), *c as f64);
                        }
                        line(&mut out, &format!("{name}_bucket"), l, Some(("le", "+Inf".into())), *count as f64);
                        line(&mut out, &format!("{name}_count"), l, None, *count as f64);
                        line(&mut out, &format!("{name}_sum"), l, None, *sum);
                    }
                }
            }
        }
        out.push_str("# EOF\n");
        out
    }
}

fn number(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "+Inf".into() } else { "-Inf".into() }
    } else {
        format!("{v}")
    }
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\n', "\\n").replace('"', "\\\"")
}

fn line(out: &mut String, name: &str, l: &Labels, extra: Option<(&str, String)>, value: f64) {
    out.push_str(name);
    let mut all: Vec<(&str, String)> = l.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    all.extend(extra);
    if !all.is_empty() {
        let body: Vec<String> = all.iter().map(|(k, v)| format!("{k}=\"{}\"", escape(v))).collect();
        let _ = write!(out, "{{{}}}", body.join(","));
    }
    let _ = writeln!(out, " {}", number(value));
}

/// Whether `addr` (`HOST:PORT`) names a loopback address, the only kind the endpoint binds.
pub fn is_loopback(addr: &str) -> bool {
    match addr.rsplit_once(':') {
        Some((host, port)) if port.parse::<u16>().is_ok() => {
            let host = host.trim_start_matches('[').trim_end_matches(']');
            host == "localhost" || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A strict reader of the exposition: what a scraper would reject, this rejects. Returns
    /// `(sample name, labels, value)` for each sample.
    type Sample = (String, Vec<(String, String)>, f64);

    pub(crate) fn parse(text: &str) -> Result<Vec<Sample>, String> {
        let mut lines: Vec<&str> = text.split('\n').collect();
        if lines.pop() != Some("") || lines.pop() != Some("# EOF") {
            return Err("must end with `# EOF\\n`".into());
        }
        let mut types = BTreeMap::new();
        let mut samples = Vec::new();
        for l in lines {
            if let Some(rest) = l.strip_prefix("# TYPE ") {
                let (n, k) = rest.split_once(' ').ok_or("bad TYPE")?;
                if !matches!(k, "counter" | "gauge" | "histogram") || types.insert(n.to_string(), k).is_some() {
                    return Err(format!("bad or repeated TYPE: {l}"));
                }
            } else if l.starts_with("# HELP ") {
            } else if l.starts_with('#') || l.is_empty() {
                return Err(format!("unexpected line: {l:?}"));
            } else {
                let (head, value) = l.rsplit_once(' ').ok_or("no value")?;
                let value: f64 = match value {
                    "+Inf" => f64::INFINITY,
                    "NaN" => f64::NAN,
                    v => v.parse().map_err(|_| format!("bad value in {l}"))?,
                };
                let (name, ls) = match head.split_once('{') {
                    Some((n, rest)) => {
                        let body = rest.strip_suffix('}').ok_or("unclosed labels")?;
                        let mut ls = Vec::new();
                        for pair in body.split(',') {
                            let (k, v) = pair.split_once('=').ok_or("bad label")?;
                            let v = v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).ok_or("unquoted label")?;
                            ls.push((k.to_string(), v.to_string()));
                        }
                        (n, ls)
                    }
                    None => (head, Vec::new()),
                };
                if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == ':') {
                    return Err(format!("bad name {name}"));
                }
                let family = ["_total", "_bucket", "_count", "_sum"].iter().find_map(|s| name.strip_suffix(s)).unwrap_or(name);
                if !types.contains_key(family) && !types.contains_key(name) {
                    return Err(format!("sample {name} before its TYPE"));
                }
                samples.push((name.to_string(), ls, value));
            }
        }
        Ok(samples)
    }

    #[test]
    fn a_counter_is_exposed_with_its_total_suffix_and_labels_in_order() {
        let mut r = Registry::default();
        r.inc("simee_calls", "Calls.", &[("method", "tap"), ("code", "ok")], 1.0);
        r.inc("simee_calls", "Calls.", &[("code", "ok"), ("method", "tap")], 2.0);
        let text = r.render();
        assert!(text.contains("simee_calls_total{code=\"ok\",method=\"tap\"} 3\n"), "{text}");
        assert!(text.starts_with("# TYPE simee_calls counter\n# HELP simee_calls Calls.\n"));
        assert!(text.ends_with("# EOF\n"));
        parse(&text).expect("valid");
    }

    #[test]
    fn a_histogram_has_cumulative_buckets_a_count_and_a_sum() {
        let mut r = Registry::default();
        for v in [0.01, 0.2, 50.0] {
            r.observe("simee_call_seconds", "Call time.", CALL_SECONDS, &[("method", "boot")], v);
        }
        let s = parse(&r.render()).expect("valid");
        let get = |n: &str, le: Option<&str>| {
            s.iter().find(|(name, l, _)| name == n && le.is_none_or(|le| l.iter().any(|(k, v)| k == "le" && v == le))).map(|x| x.2)
        };
        assert_eq!(get("simee_call_seconds_bucket", Some("0.025")), Some(1.0));
        assert_eq!(get("simee_call_seconds_bucket", Some("0.5")), Some(2.0));
        assert_eq!(get("simee_call_seconds_bucket", Some("+Inf")), Some(3.0));
        assert_eq!(get("simee_call_seconds_count", None), Some(3.0));
        assert!((get("simee_call_seconds_sum", None).expect("sum") - 50.21).abs() < 1e-9);
    }

    #[test]
    fn a_gauge_is_replaced_and_label_values_are_escaped() {
        let mut r = Registry::default();
        r.set("simee_devices", "Devices.", &[("state", "a\"b\\c\nd")], 3.0);
        r.set("simee_devices", "Devices.", &[("state", "a\"b\\c\nd")], 2.0);
        let text = r.render();
        assert!(text.contains("simee_devices{state=\"a\\\"b\\\\c\\nd\"} 2\n"), "{text}");
        r.clear("simee_devices");
        assert_eq!(r.render(), "# EOF\n");
        parse("# EOF\n").expect("empty is valid");
    }

    #[test]
    fn the_parser_rejects_text_without_eof() {
        assert!(parse("# TYPE a gauge\na 1\n").is_err());
    }

    #[test]
    fn only_loopback_addresses_are_loopback() {
        for ok in ["127.0.0.1:9100", "localhost:1", "[::1]:9100", "127.0.0.2:5"] {
            assert!(is_loopback(ok), "{ok}");
        }
        for bad in ["0.0.0.0:9100", "192.168.1.5:9100", "[::]:1", "example.com:80", "127.0.0.1", "127.0.0.1:x"] {
            assert!(!is_loopback(bad), "{bad}");
        }
    }
}
