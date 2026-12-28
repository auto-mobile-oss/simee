//! The metrics endpoint (#4281): a process-wide [`sim_core::metrics::Registry`] that every API
//! call feeds, and a loopback-only `GET /metrics` listener that serves it with the farm's gauges
//! (`farm_metrics`). Off until [`start`] binds an address. Labels are the method and the error code,
//! never a device or app.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;
use sim_core::error_detail::{Class, classify};
use sim_core::metrics::{BOOT_SECONDS, CALL_SECONDS, CONTENT_TYPE, Registry};

static ON: AtomicBool = AtomicBool::new(false);
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| Mutex::new(Registry::default()));

fn registry() -> std::sync::MutexGuard<'static, Registry> {
    REGISTRY.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether calls are being counted.
pub(crate) fn enabled() -> bool {
    ON.load(Ordering::Relaxed)
}

thread_local! {
    /// Refusals counted on this thread: a call whose nested call was refused doesn't count it again.
    static REFUSED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// What [`record_call`] is given back: this thread's refusals as a call starts.
pub(crate) fn refused() -> u64 {
    REFUSED.get()
}

/// Counts one boot (or unpark) of `kind` that took `seconds`.
pub(crate) fn observe_boot(platform: &str, kind: &str, seconds: f64) {
    if enabled() {
        let help = "Time to boot a device, or to resume a parked one, in seconds.";
        registry().observe("simee_boot_seconds", help, BOOT_SECONDS, &[("platform", platform), ("kind", kind)], seconds);
    }
}

/// Counts one finished call, which started with `before` refusals ([`refused`]). A method name the
/// table doesn't have is `unknown`, so a caller can't grow the label set.
pub(crate) fn record_call(method: &str, took: Duration, result: &Result<Value, String>, before: u64) {
    if !enabled() {
        return;
    }
    if method == "unpark"
        && let Ok(r) = result
    {
        crate::farm_metrics::unpark_done(r, took);
    }
    count_call(&mut registry(), method, took, result, before);
}

/// [`record_call`]'s counting, on `r`.
fn count_call(r: &mut Registry, method: &str, took: Duration, result: &Result<Value, String>, before: u64) {
    let (code, class) = match result {
        Ok(_) => ("ok", None),
        Err(e) => {
            let d = classify(e);
            (d.code, Some(d.class))
        }
    };
    let method = if code == "unknown_method" { "unknown" } else { method };
    r.inc("simee_calls", "API calls by method and result code (ok, or the error code).", &[("method", method), ("code", code)], 1.0);
    r.observe("simee_call_seconds", "API call time in seconds.", CALL_SECONDS, &[("method", method)], took.as_secs_f64());
    if class == Some(Class::Capacity) && refused() == before {
        r.inc("simee_admission_refusals", "Calls refused for capacity, by error code.", &[("code", code)], 1.0);
        REFUSED.set(before + 1);
    }
}

/// The exposition now.
pub fn render() -> String {
    let mut r = registry().clone();
    crate::farm_metrics::gauges(&mut r, &crate::farm_metrics::Sources::host());
    r.set("simee_up", "1 while the process serves.", &[], 1.0);
    r.render()
}

/// Binds `addr` (loopback only) and serves `GET /metrics` on a background thread; turns call
/// counting on. Returns the bound address.
pub fn start(addr: &str) -> Result<SocketAddr, String> {
    if !sim_core::metrics::is_loopback(addr) {
        return Err(format!("`{addr}` is not a loopback HOST:PORT; the metrics endpoint binds 127.0.0.1, ::1 or localhost only"));
    }
    let bind = addr.to_socket_addrs().map_err(|e| format!("{addr}: {e}"))?.next().ok_or_else(|| format!("{addr}: no address"))?;
    let listener = TcpListener::bind(bind).map_err(|e| format!("metrics endpoint on {addr}: {e}"))?;
    let local = listener.local_addr().map_err(|e| e.to_string())?;
    crate::farm_metrics::start_cpu();
    ON.store(true, Ordering::Relaxed);
    std::thread::Builder::new()
        .name("simee-metrics".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                // One scrape at a time, each bounded: a stuck client never holds the endpoint.
                let _ = answer(stream);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(local)
}

fn answer(mut s: TcpStream) -> std::io::Result<()> {
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    // The whole head, so closing never resets a connection with request bytes unread.
    let mut buf = [0u8; 8192];
    let mut n = 0;
    while n < buf.len() && !buf[..n].windows(4).any(|w| w == b"\r\n\r\n") {
        match s.read(&mut buf[n..])? {
            0 => break,
            m => n += m,
        }
    }
    let head = String::from_utf8_lossy(&buf[..n]);
    let mut first = head.lines().next().unwrap_or("").split(' ');
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    let path = path.split('?').next().unwrap_or("");
    let (status, ctype, body) = match (method, path) {
        ("GET", "/metrics") => ("200 OK", CONTENT_TYPE, render()),
        ("GET", _) => ("404 Not Found", "text/plain", "only /metrics\n".to_string()),
        _ => ("405 Method Not Allowed", "text/plain", "GET only\n".to_string()),
    };
    write!(s, "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())?;
    s.flush()?;
    s.shutdown(std::net::Shutdown::Write)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{BTreeMap, HashSet};

    use super::*;

    /// The value of the sample whose name and labels are `series`, as the exposition writes them.
    pub(crate) fn value(text: &str, series: &str) -> Option<f64> {
        text.lines().find_map(|l| l.strip_prefix(series)?.strip_prefix(' ')?.parse().ok())
    }

    fn name_ok(s: &str) -> bool {
        s.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    }

    /// `k="v",...` split into pairs, escapes checked.
    fn labels(mut body: &str) -> Result<Vec<(String, String)>, String> {
        let mut out: Vec<(String, String)> = Vec::new();
        while !body.is_empty() {
            let (k, rest) = body.split_once("=\"").ok_or_else(|| format!("bad label in `{body}`"))?;
            if !name_ok(k) || out.iter().any(|(o, _)| o == k) {
                return Err(format!("bad or repeated label `{k}`"));
            }
            let (mut v, mut chars) = (String::new(), rest.char_indices());
            let end = loop {
                match chars.next().ok_or("unclosed label value")? {
                    (i, '"') => break i,
                    (_, '\\') => match chars.next() {
                        Some((_, c @ ('\\' | '"' | 'n'))) => v.push(if c == 'n' { '\n' } else { c }),
                        other => return Err(format!("bad escape {other:?}")),
                    },
                    (_, c) => v.push(c),
                }
            };
            out.push((k.to_owned(), v));
            body = &rest[end + 1..];
            if !body.is_empty() {
                body = body.strip_prefix(',').filter(|b| !b.is_empty()).ok_or("labels need one comma between them")?;
            }
        }
        Ok(out)
    }

    /// Reads `text` as strictly as OpenMetrics 1.0 is written: each family's TYPE and HELP once and
    /// before its samples, its samples together, the suffixes its type allows, no series twice,
    /// counters at least 0, buckets cumulative and ending at `+Inf` with the count, `# EOF` last.
    pub(crate) fn check(text: &str) -> Result<(), String> {
        let body = text.strip_suffix("# EOF\n").ok_or("must end `# EOF\\n`")?;
        if !body.is_empty() && !body.ends_with('\n') {
            return Err("the last line isn't ended".into());
        }
        let (mut seen, mut series) = (HashSet::new(), HashSet::new());
        let mut family: Option<(String, String)> = None;
        let mut helped = false;
        // Per histogram series: the last bound and count, and whether `+Inf` came.
        let mut buckets: BTreeMap<String, (f64, f64)> = BTreeMap::new();
        for line in body.lines() {
            if let Some(rest) = line.strip_prefix("# TYPE ") {
                let (name, kind) = rest.split_once(' ').ok_or("TYPE without a type")?;
                if !name_ok(name) || !["counter", "gauge", "histogram"].contains(&kind) || !seen.insert(name.to_owned()) {
                    return Err(format!("bad or repeated family: {line}"));
                }
                if kind == "counter" && name.ends_with("_total") {
                    return Err(format!("a counter family's name has no _total: {line}"));
                }
                (family, helped) = (Some((name.to_owned(), kind.to_owned())), false);
                buckets.clear();
                continue;
            }
            let (name, kind) = family.clone().ok_or_else(|| format!("before any TYPE: {line}"))?;
            if let Some(rest) = line.strip_prefix("# HELP ") {
                if helped || !rest.starts_with(&format!("{name} ")) {
                    return Err(format!("misplaced HELP: {line}"));
                }
                helped = true;
                continue;
            }
            let (head, number) = line.rsplit_once(' ').ok_or_else(|| format!("no value: {line}"))?;
            let number: f64 = number.parse().map_err(|_| format!("bad value: {line}"))?;
            let (sample, inner) = match head.split_once('{') {
                Some((s, l)) => (s, l.strip_suffix('}').ok_or_else(|| format!("unclosed labels: {line}"))?),
                None => (head, ""),
            };
            let mut ls = labels(inner).map_err(|e| format!("{e}: {line}"))?;
            ls.sort();
            let suffix = sample.strip_prefix(name.as_str()).ok_or_else(|| format!("outside its family {name}: {line}"))?;
            let allowed: &[&str] = match kind.as_str() {
                "counter" => &["_total"],
                "gauge" => &[""],
                _ => &["_bucket", "_count", "_sum"],
            };
            if !allowed.contains(&suffix) || !series.insert(format!("{sample}{ls:?}")) {
                return Err(format!("a wrong suffix or a series twice: {line}"));
            }
            if kind != "gauge" && !(number >= 0.0 && number.is_finite()) {
                return Err(format!("not a count: {line}"));
            }
            if suffix == "_bucket" {
                let at = ls.iter().position(|(k, _)| k == "le").ok_or_else(|| format!("a bucket without le: {line}"))?;
                let le: f64 = ls.remove(at).1.parse().map_err(|_| format!("bad le: {line}"))?;
                let last = buckets.entry(format!("{ls:?}")).or_insert((f64::NEG_INFINITY, 0.0));
                if le <= last.0 || number < last.1 {
                    return Err(format!("buckets out of order: {line}"));
                }
                *last = (le, number);
            }
            if suffix == "_count" && buckets.get(&format!("{ls:?}")) != Some(&(f64::INFINITY, number)) {
                return Err(format!("the count isn't the +Inf bucket's: {line}"));
            }
        }
        Ok(())
    }

    #[test]
    fn the_checker_refuses_what_a_scraper_would() {
        check("# TYPE a gauge\n# HELP a An a.\na{x=\"1,\\\"}\"} 2\na 1\n# EOF\n").expect("valid");
        for bad in [
            "# TYPE a gauge\na 1\n",
            "a 1\n# EOF\n",
            "# TYPE a gauge\na 1\na 2\n# EOF\n",
            "# TYPE a counter\na 1\n# EOF\n",
            "# TYPE a gauge\na{x=1} 1\n# EOF\n",
            "# TYPE a gauge\na{x=\"1\"y=\"2\"} 1\n# EOF\n",
            "# TYPE a gauge\nb 1\n# EOF\n",
            "# TYPE a gauge\n# TYPE a gauge\n# EOF\n",
            "# TYPE a histogram\na_bucket{le=\"1\"} 2\na_bucket{le=\"+Inf\"} 1\na_count 1\na_sum 1\n# EOF\n",
            "# TYPE a histogram\na_bucket{le=\"1\"} 1\na_count 1\na_sum 1\n# EOF\n",
        ] {
            assert!(check(bad).is_err(), "{bad}");
        }
    }

    fn get(addr: SocketAddr, path: &str) -> String {
        let mut s = TcpStream::connect(addr).expect("connect");
        write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").expect("write");
        let mut out = String::new();
        s.read_to_string(&mut out).expect("read");
        out
    }

    /// On counters of its own: the process's are every test's when they run in one process, as Bazel's do.
    #[test]
    fn calls_are_counted_by_method_and_code() {
        let mut r = Registry::default();
        count_call(&mut r, "tap", Duration::from_millis(40), &Ok(Value::Null), refused());
        count_call(&mut r, "tap", Duration::from_millis(40), &Err("no such device".into()), refused());
        count_call(&mut r, "nonsense", Duration::from_millis(1), &Err("unknown method `nonsense`; call `help`".into()), refused());
        // A refused boot inside a call that fails with it is one refusal.
        let held = Err("admission hold: ceiling: 1 devices run and the farm's ceiling is 1".into());
        let before = refused();
        count_call(&mut r, "boot", Duration::from_millis(1), &held, refused());
        count_call(&mut r, "plan_run", Duration::from_millis(1), &held, before);
        count_call(&mut r, "boot", Duration::from_millis(1), &held, refused());
        let body = r.render();
        check(&body).expect("valid OpenMetrics");
        assert_eq!(value(&body, "simee_admission_refusals_total{code=\"host_hold\"}"), Some(2.0), "{body}");
        assert!(body.contains("simee_calls_total{code=\"ok\",method=\"tap\"} 1\n"), "{body}");
        assert!(body.contains("code=\"unknown_method\",method=\"unknown\"} 1\n"), "{body}");
        assert!(body.contains("simee_call_seconds_count{method=\"tap\"} 2\n"), "{body}");
    }

    #[test]
    fn calls_are_served_on_loopback_only() {
        assert!(start("0.0.0.0:0").is_err());
        let addr = start("127.0.0.1:0").expect("bind");
        record_call("tap", Duration::from_millis(40), &Ok(Value::Null), refused());
        let reply = get(addr, "/metrics");
        assert!(reply.starts_with("HTTP/1.1 200 OK"), "{reply}");
        assert!(reply.contains("application/openmetrics-text"), "{reply}");
        let body = reply.split("\r\n\r\n").nth(1).expect("body");
        check(body).expect("valid OpenMetrics");
        assert!(value(body, "simee_calls_total{code=\"ok\",method=\"tap\"}") >= Some(1.0), "{body}");
        assert!(body.contains("simee_up 1\n"));
        assert!(get(addr, "/other").starts_with("HTTP/1.1 404"));
    }
}
