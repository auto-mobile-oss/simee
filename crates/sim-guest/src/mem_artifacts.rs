//! Memory artifacts (#686): the heap dumps and reports the memory tools keep, as the records of
//! the performance store that are memory kinds. Pure logic over [`Manifest`]s (no file I/O): which
//! records are memory artifacts, a listing's filter and order, the view each is answered as, and
//! which to evict, oldest first, to stay within a byte budget.

use serde_json::{Value, json};

use sim_core::perf::record::Manifest;

/// The record kinds that are memory artifacts: an Android `.hprof`, an iOS `.memgraph`, and a
/// tool's report text.
pub const KINDS: &[&str] = &["hprof", "memgraph", "mem_report"];

/// The most bytes the memory artifacts of all devices keep together when nothing else says.
pub const DEFAULT_BUDGET_BYTES: u64 = 4 << 30;

/// The most a fetch returns inline when `max_bytes` isn't given, and the most it may be asked for.
pub const DEFAULT_FETCH_BYTES: u64 = 1 << 20;
pub const MAX_FETCH_BYTES: u64 = 16 << 20;

/// Whether `m` is a memory artifact.
pub fn is_memory(m: &Manifest) -> bool {
    KINDS.contains(&m.kind.as_str())
}

/// Which artifacts a listing returns.
#[derive(Clone, Debug, Default)]
pub struct Filter<'a> {
    pub device: Option<&'a str>,
    /// The app's bundle id or package.
    pub app: Option<&'a str>,
    /// One of [`KINDS`].
    pub kind: Option<&'a str>,
}

/// The memory artifacts of `all` that `f` keeps, newest first.
pub fn list<'a>(all: &'a [Manifest], f: &Filter<'_>) -> Vec<&'a Manifest> {
    let mut out: Vec<&Manifest> = all
        .iter()
        .filter(|m| {
            is_memory(m)
                && f.device.is_none_or(|d| m.device == d)
                && f.app.is_none_or(|a| m.app.as_deref() == Some(a))
                && f.kind.is_none_or(|k| m.kind == k)
        })
        .collect();
    out.sort_by(|a, b| (b.t0, &b.id).cmp(&(a.t0, &a.id)));
    out
}

/// One artifact as the API answers it: what it is, which device and app it belongs to, when it was
/// taken and how big it is. `path` is the file on this host (the caller resolves it).
pub fn view(m: &Manifest, path: &std::path::Path) -> Value {
    json!({
        "id": m.id,
        "device": m.device,
        "platform": m.platform,
        "app": m.app,
        "kind": m.kind,
        "tool": m.tool,
        "format": m.format,
        "time": m.t0,
        "bytes": m.bytes,
        "file": m.path,
        "path": path.display().to_string(),
        "summary": m.summary,
    })
}

/// The ids to delete so the memory artifacts of `all` fit in `budget` bytes: the oldest first,
/// never `keep` (the artifact just added: it stays even when it alone is over the budget). Other
/// kinds of record aren't counted and are never chosen.
pub fn evict(all: &[Manifest], budget: u64, keep: Option<&str>) -> Vec<String> {
    let mut mem: Vec<&Manifest> = all.iter().filter(|m| is_memory(m)).collect();
    let mut total: u64 = mem.iter().map(|m| m.bytes).sum();
    mem.sort_by(|a, b| (a.t0, &a.id).cmp(&(b.t0, &b.id)));
    let mut gone = Vec::new();
    for m in mem {
        if total <= budget {
            break;
        }
        if keep == Some(m.id.as_str()) {
            continue;
        }
        total = total.saturating_sub(m.bytes);
        gone.push(m.id.clone());
    }
    gone
}

/// The budget `value` (a number of gigabytes, `SIMEE_MEM_ARTIFACTS_GB`'s) sets: [`DEFAULT_BUDGET_BYTES`]
/// when unset, an `Err` saying so for what isn't a non-negative number.
pub fn budget(value: Option<&str>) -> Result<u64, String> {
    let Some(v) = value.map(str::trim).filter(|v| !v.is_empty()) else { return Ok(DEFAULT_BUDGET_BYTES) };
    match v.parse::<f64>() {
        Ok(gb) if gb.is_finite() && gb >= 0.0 => Ok((gb * (1u64 << 30) as f64) as u64),
        _ => Err(format!("SIMEE_MEM_ARTIFACTS_GB={v:?} is not a number of gigabytes")),
    }
}

/// Whether an artifact of `format` is text a fetch can return inline.
pub fn is_text(format: &str) -> bool {
    matches!(format, "text" | "json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use sim_core::platform::Platform;

    fn m(id: &str, kind: &str, device: &str, app: Option<&str>, t0: i64, bytes: u64) -> Manifest {
        Manifest {
            id: id.into(),
            kind: kind.into(),
            device: device.into(),
            platform: Platform::Android,
            app: app.map(Into::into),
            t0,
            t1: t0,
            tool: "t".into(),
            tool_version: None,
            format: "text".into(),
            bytes,
            path: "a.txt".into(),
            open_with: None,
            summary: Value::Null,
        }
    }

    fn sample() -> Vec<Manifest> {
        vec![
            m("a", "hprof", "d1", Some("com.x"), 1, 100),
            m("b", "mem_report", "d1", Some("com.y"), 3, 10),
            m("c", "trace", "d1", Some("com.x"), 2, 1000),
            m("d", "memgraph", "d2", Some("com.x"), 4, 50),
        ]
    }

    #[test]
    fn a_listing_has_memory_kinds_only_newest_first() {
        let all = sample();
        let ids: Vec<&str> = list(&all, &Filter::default()).iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["d", "b", "a"]);
    }

    #[test]
    fn a_listing_filters_by_device_app_and_kind() {
        let all = sample();
        let ids = |f: Filter<'_>| list(&all, &f).iter().map(|m| m.id.clone()).collect::<Vec<_>>();
        assert_eq!(ids(Filter { device: Some("d1"), ..Default::default() }), ["b", "a"]);
        assert_eq!(ids(Filter { app: Some("com.x"), ..Default::default() }), ["d", "a"]);
        assert_eq!(ids(Filter { kind: Some("mem_report"), ..Default::default() }), ["b"]);
        assert!(ids(Filter { kind: Some("trace"), ..Default::default() }).is_empty());
    }

    #[test]
    fn eviction_takes_the_oldest_until_the_rest_fit() {
        let all = sample();
        assert!(evict(&all, 160, None).is_empty());
        assert_eq!(evict(&all, 100, None), ["a"]);
        assert_eq!(evict(&all, 55, None), ["a", "b"]);
        assert_eq!(evict(&all, 20, None), ["a", "b", "d"]);
    }

    #[test]
    fn eviction_never_takes_the_kept_artifact_or_other_kinds() {
        let all = sample();
        assert_eq!(evict(&all, 0, Some("d")), ["a", "b"]);
        assert_eq!(evict(&all, 0, None), ["a", "b", "d"]);
        assert!(!evict(&all, 0, None).contains(&"c".to_owned()));
    }

    #[test]
    fn a_budget_is_gigabytes() {
        assert_eq!(budget(None), Ok(DEFAULT_BUDGET_BYTES));
        assert_eq!(budget(Some(" ")), Ok(DEFAULT_BUDGET_BYTES));
        assert_eq!(budget(Some("0.5")), Ok(1 << 29));
        assert_eq!(budget(Some("0")), Ok(0));
        assert!(budget(Some("-1")).is_err());
        assert!(budget(Some("lots")).is_err());
    }

    #[test]
    fn a_view_names_the_device_app_kind_time_and_size() {
        let v = view(&sample()[0], std::path::Path::new("/x/a.txt"));
        assert_eq!((v["device"].as_str(), v["app"].as_str(), v["kind"].as_str()), (Some("d1"), Some("com.x"), Some("hprof")));
        assert_eq!((v["time"].as_i64(), v["bytes"].as_u64(), v["path"].as_str()), (Some(1), Some(100), Some("/x/a.txt")));
    }

    #[test]
    fn only_text_formats_are_inline() {
        assert!(is_text("text") && is_text("json") && !is_text("hprof") && !is_text("memgraph"));
    }
}
