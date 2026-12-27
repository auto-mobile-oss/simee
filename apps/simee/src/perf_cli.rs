//! `simee perf ...`: the performance store's methods (`perf_*`, docs/api.md), printed as lines
//! (or as JSON). `--from`/`--to` take Unix ms, as the API does; `--last` is a duration back from now.
//! Times print as UTC clock times and the API's errors are mapped to CLI flags and commands
//! ([`cli_terms`]); `--json` keeps the API's raw numbers.
//!
//! `simee perf check` is the CI gate (#670): it prints a line a rule and exits 1 when the check
//! fails, 3 when no rule could be evaluated ([`CheckExit`]).

use std::io::Write;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

/// Each command with flags takes them as its own `Args` type, so clap builds each in a function of
/// its own: built inline, every command's flags share one stack frame, past what a debug test
/// thread's 2 MiB holds alongside the rest of `simee`'s commands.
#[derive(Subcommand)]
pub enum PerfCmd {
    /// A device's recorded metrics over a window, and the records that overlap it. Raw samples
    /// print as `metric time value`; rollups as `metric time mean min max p95 count`.
    Series(SeriesArgs),
    /// Follow a device's samples as they are recorded, sampling it once a second, until interrupted.
    /// Each prints as `metric time value`.
    Watch(WatchArgs),
    /// What each device has recorded, and the span of each tier.
    Metrics(MetricsArgs),
    /// Performance records (traces, heap dumps, hangs, audits): one line each.
    Records(RecordsArgs),
    /// One record's manifest, as JSON.
    Record { id: String },
    /// Open a record's artifact in its tool (Perfetto UI, Instruments, Xcode) on this host.
    Open { id: String },
    /// Delete a record and its artifact.
    Delete { id: String },
    /// Ask a stored trace a question without recording again (`perf_record_query`), as JSON.
    Query(QueryArgs),
    /// Compare two stored traces: the functions whose share of time moved most, as JSON.
    Compare(CompareArgs),
    /// Show how long performance data is kept, or set it (setting prunes what is now too old).
    Retention(RetentionArgs),
    /// Hold a window of a device's metrics to a budget and/or a saved baseline. Prints each rule's
    /// verdict; exits 1 when the check fails and 3 when no rule could be evaluated (CI gates).
    Check(CheckArgs),
    /// Save a window's statistics as a named baseline (replacing one, or folding in with --weight).
    Baseline(BaselineArgs),
    /// Saved baselines (one device's), or one baseline's statistics with --name, as JSON.
    Baselines(BaselinesArgs),
}

/// `simee perf query`'s arguments.
#[derive(clap::Args)]
pub struct QueryArgs {
    /// The record's id (`simee perf records`).
    pub id: String,
    /// What to ask: top (the default), tree, hangs, window or frames (Android).
    #[arg(long, value_name = "QUERY")]
    pub query: Option<String>,
    /// Window start, milliseconds from the trace's start.
    #[arg(long, value_name = "MS")]
    pub from_ms: Option<f64>,
    /// Window end, milliseconds from the trace's start.
    #[arg(long, value_name = "MS")]
    pub to_ms: Option<f64>,
    /// Most rows to list (20; at most 100).
    #[arg(long)]
    pub limit: Option<u32>,
    /// Call tree depth (6; at most 24).
    #[arg(long)]
    pub depth: Option<u32>,
    /// A main-thread slice this long is a hang (100).
    #[arg(long, value_name = "MS")]
    pub hang_ms: Option<u32>,
    /// The display's refresh rate for the frame budget (60).
    #[arg(long, value_name = "HZ")]
    pub refresh_hz: Option<f64>,
}

/// `simee perf compare`'s arguments.
#[derive(clap::Args)]
pub struct CompareArgs {
    /// The baseline record's id.
    pub id: String,
    /// The record compared against it.
    pub other: String,
    /// Window start, milliseconds from each trace's start.
    #[arg(long, value_name = "MS")]
    pub from_ms: Option<f64>,
    /// Window end, milliseconds from each trace's start.
    #[arg(long, value_name = "MS")]
    pub to_ms: Option<f64>,
    /// Most functions to list (20; at most 100).
    #[arg(long)]
    pub limit: Option<u32>,
}

/// `simee perf series`'s arguments.
#[derive(clap::Args)]
pub struct SeriesArgs {
    /// The device's id in the store (a UDID or an AVD name).
    pub device: String,
    /// Metric names (`frames.fps`, `cpu.pct`, `mem.footprint`...).
    #[arg(required = true)]
    pub metrics: Vec<String>,
    /// Read this app's series (a bundle id or package) instead of the device's: `cpu.pct`,
    /// `mem.footprint` and `energy.w` of one app, recorded while `simee serve` samples
    /// (`SIMEE_PERF_SAMPLE`).
    #[arg(long, value_name = "APP")]
    pub app: Option<String>,
    /// From, Unix ms.
    #[arg(long)]
    pub from: Option<i64>,
    /// To, Unix ms (default now).
    #[arg(long)]
    pub to: Option<i64>,
    /// The last N seconds (default 900), when --from isn't given.
    #[arg(long, value_name = "SECONDS")]
    pub last: Option<i64>,
    /// Seconds per point (default: about 600 points over the window).
    #[arg(long, value_name = "SECONDS")]
    pub step: Option<i64>,
    #[arg(long)]
    pub json: bool,
}

/// `simee perf watch`'s arguments.
#[derive(clap::Args)]
pub struct WatchArgs {
    pub device: String,
    /// Metric names (default: frame rate, CPU, memory and the others both platforms share).
    pub metrics: Vec<String>,
    /// Follow this app's `cpu.pct`, `mem.footprint` and `energy.w` instead of the device's.
    #[arg(long, value_name = "APP")]
    pub app: Option<String>,
    /// Print each sample as a line of JSON: `{t, values}`.
    #[arg(long)]
    pub json: bool,
}

/// `simee perf metrics`'s arguments.
#[derive(clap::Args)]
pub struct MetricsArgs {
    /// Only this device's metrics.
    pub device: Option<String>,
    /// Print the listing as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `simee perf records`'s arguments.
#[derive(clap::Args)]
pub struct RecordsArgs {
    pub device: Option<String>,
    #[arg(long)]
    pub kind: Option<String>,
    #[arg(long)]
    pub app: Option<String>,
    #[arg(long)]
    pub from: Option<i64>,
    #[arg(long)]
    pub to: Option<i64>,
    #[arg(long)]
    pub json: bool,
}

/// `simee perf retention`'s arguments.
#[derive(clap::Args)]
pub struct RetentionArgs {
    /// Hours of raw (1 s) samples.
    #[arg(long)]
    pub raw_h: Option<u32>,
    /// Days of 10 s rollups.
    #[arg(long)]
    pub mid_d: Option<u32>,
    /// Days of 1 min rollups (and of records).
    #[arg(long)]
    pub long_d: Option<u32>,
    /// GB of records at most (the oldest go first).
    #[arg(long)]
    pub records_gb: Option<f64>,
    #[arg(long)]
    pub json: bool,
}

/// `simee perf baselines`'s arguments.
#[derive(clap::Args)]
pub struct BaselinesArgs {
    /// Only this device's baselines.
    pub device: Option<String>,
    /// One baseline's statistics, as JSON.
    #[arg(long)]
    pub name: Option<String>,
    /// Print the listing as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `simee perf check`'s arguments.
#[derive(clap::Args)]
pub struct CheckArgs {
    /// The device's id in the store (a UDID or an AVD name).
    pub device: String,
    /// A budget: a TOML or JSON file (read here and sent as text), or a budget's text.
    #[arg(long)]
    pub budget: Option<String>,
    /// A saved baseline to compare with (perf baselines lists them).
    #[arg(long)]
    pub baseline: Option<String>,
    /// The app the budget is for.
    #[arg(long)]
    pub app: Option<String>,
    /// Window start, Unix ms (default: --last back from --to).
    #[arg(long, value_name = "UNIX_MS")]
    pub from: Option<i64>,
    /// Window end, Unix ms (default now).
    #[arg(long, value_name = "UNIX_MS")]
    pub to: Option<i64>,
    /// The last N seconds (`60`, `60s`, `5m`, `1h`; default 900 s), when --from isn't given.
    #[arg(long, value_name = "DURATION", value_parser = seconds)]
    pub last: Option<i64>,
    /// Which breaches fail the check: error (default), warning or never.
    #[arg(long)]
    pub fail_on: Option<String>,
    /// With only a baseline: how far each metric may move (default 0.1, 10%).
    #[arg(long)]
    pub tolerance: Option<f64>,
    /// The device's form factor, for a budget written per form factor.
    #[arg(long)]
    pub form_factor: Option<String>,
    /// ios or android (default: iOS for a simulator UDID, else Android).
    #[arg(long)]
    pub platform: Option<String>,
    /// Fewer samples than this in a rule's window make it not evaluated (default 10).
    #[arg(long)]
    pub min_samples: Option<u64>,
    /// Judge percentiles read from rollups' means (windows older than raw retention).
    #[arg(long)]
    pub allow_inexact: bool,
    /// Runnable tasks a CPU above which the host counts as loaded (default 1.0): a dense farm that sits above it raises it.
    #[arg(long, value_name = "LOAD")]
    pub max_host_load: Option<f64>,
    /// Print the report as JSON.
    #[arg(long)]
    pub json: bool,
}

/// `simee perf baseline`'s arguments.
#[derive(clap::Args)]
pub struct BaselineArgs {
    /// The device's id in the store (a UDID or an AVD name).
    pub device: String,
    /// The baseline's name.
    pub name: String,
    /// Window start, Unix ms (default: --last back from --to).
    #[arg(long, value_name = "UNIX_MS")]
    pub from: Option<i64>,
    /// Window end, Unix ms (default now).
    #[arg(long, value_name = "UNIX_MS")]
    pub to: Option<i64>,
    /// The last N seconds (`60`, `60s`, `5m`, `1h`; default 900 s), when --from isn't given.
    #[arg(long, value_name = "DURATION", value_parser = seconds)]
    pub last: Option<i64>,
    /// The metrics to keep (default: every metric the device recorded).
    #[arg(long, value_delimiter = ',')]
    pub metrics: Vec<String>,
    /// The app the window's metrics belong to.
    #[arg(long)]
    pub app: Option<String>,
    /// Days the baseline is trusted (default 30).
    #[arg(long)]
    pub ttl_days: Option<u32>,
    /// Fold this window into the existing baseline at this weight, in (0, 1].
    #[arg(long)]
    pub weight: Option<f64>,
    /// Start the baseline over, dropping the runs it has folded in.
    #[arg(long)]
    pub replace: bool,
    /// Runnable tasks a CPU above which the host counts as loaded (default 1.0): a dense farm that sits above it raises it.
    #[arg(long, value_name = "LOAD")]
    pub max_host_load: Option<f64>,
    /// Print the baseline as JSON.
    #[arg(long)]
    pub json: bool,
}

/// How `simee perf check` ends when the check doesn't pass: 1 when it failed, 3 when no rule
/// could be evaluated. `main` exits with `code` after printing `message`.
#[derive(Debug)]
pub struct CheckExit {
    pub code: i32,
    pub message: String,
}

impl std::fmt::Display for CheckExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for CheckExit {}

/// A duration in seconds: `90`, `90s`, `5m` or `1h`.
fn seconds(s: &str) -> Result<i64, String> {
    let (n, unit) = s.find(|c: char| !c.is_ascii_digit()).map_or((s, ""), |i| s.split_at(i));
    let n: i64 = n.parse().map_err(|_| format!("`{s}` isn't a duration: seconds, or a number and s, m or h"))?;
    let factor = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        _ => return Err(format!("`{s}` isn't a duration: seconds, or a number and s, m or h")),
    };
    n.checked_mul(factor).filter(|n| *n > 0).ok_or(format!("`{s}` is out of range"))
}

/// The API's wording in the CLI's: its parameters as flags, its methods as commands, and the
/// Unix-ms window of "between A and B" as clock times.
fn cli_terms(msg: &str) -> String {
    let mut s = msg.to_owned();
    for (api, cli) in [
        ("`budget`", "--budget"),
        ("`baseline`", "--baseline"),
        ("`fail_on`", "--fail-on"),
        ("`form_factor`", "--form-factor"),
        ("`last_s`", "--last"),
        ("`step_s`", "--step"),
        ("`ttl_d`", "--ttl-days"),
        ("`weight`", "--weight"),
        ("`tolerance`", "--tolerance"),
        ("`platform`", "--platform"),
        ("`from`", "--from"),
        ("`to`", "--to"),
        ("`app`", "--app"),
        ("`replace: true`", "--replace"),
        ("`replace`", "--replace"),
        ("`min_samples`", "--min-samples"),
        ("`max_host_load`", "--max-host-load"),
        ("`allow_inexact`", "--allow-inexact"),
        ("perf_baselines", "simee perf baselines"),
        ("perf_baseline", "simee perf baseline"),
        ("perf_metrics", "simee perf metrics"),
        ("perf_records", "simee perf records"),
        ("perf_series", "simee perf series"),
        ("perf_watch", "simee perf watch"),
    ] {
        s = s.replace(api, cli);
    }
    if let Some(i) = s.find(" between ") {
        let rest = &s[i + " between ".len()..];
        if let Some((a, tail)) = rest.split_once(" and ") {
            let end = tail.find(|c: char| !c.is_ascii_digit()).unwrap_or(tail.len());
            if let (Ok(a), Ok(b)) = (a.parse::<i64>(), tail[..end].parse::<i64>()) {
                s = format!("{} between {} and {} UTC{}", &s[..i], time(a), time(b), &tail[end..]);
            }
        }
    }
    s
}

/// A Unix-ms time as a UTC clock time.
fn time(ms: i64) -> String {
    sim_core::cert::datetime_ms(ms)
}

/// A Unix-ms time in a JSON reply, as a UTC clock time (the value itself when it isn't a number).
fn when(v: &Value) -> String {
    v.as_i64().map_or_else(|| text(v), time)
}

/// A number as a person reads it: at most 2 decimals, no trailing zeros.
fn num(v: &Value) -> String {
    match v.as_f64() {
        Some(f) => {
            let s = format!("{f:.2}");
            s.trim_end_matches('0').trim_end_matches('.').to_owned()
        }
        None => "-".into(),
    }
}

/// One rule's line: its verdict, the rule, the value with its unit, and its limit, baseline delta
/// or why it wasn't evaluated.
fn outcome_line(o: &Value) -> String {
    let tag = match o["verdict"].as_str() {
        Some("pass") => "PASS",
        Some("warn") => "WARN",
        Some("fail") => "FAIL",
        _ => "N/A ",
    };
    let rule = text(&o["rule"]);
    if o["value"].is_null() {
        return format!("{tag}  {rule}  ({})", cli_terms(&text(&o["reason"])));
    }
    let unit = o["unit"].as_str().map(|u| format!(" {u}")).unwrap_or_default();
    let mut detail = vec![format!("limit {}", num(&o["limit"]))];
    if !o["baseline"].is_null() {
        let pct = o["delta_pct"].as_f64().map(|p| format!(", {p:+.1}%")).unwrap_or_default();
        detail.push(format!("baseline {}{pct}", num(&o["baseline"])));
    }
    if let Some(r) = o["reason"].as_str() {
        detail.push(cli_terms(r));
    }
    format!("{tag}  {rule}  {}{unit} ({})", num(&o["value"]), detail.join("; "))
}

/// `--budget`: a file here is read and sent as its text, so a relative path works whichever
/// process (or host) serves the call.
fn budget_param(budget: Option<String>) -> Result<Option<String>> {
    match budget {
        Some(b) if std::path::Path::new(&b).is_file() => {
            Ok(Some(std::fs::read_to_string(&b).map_err(|e| anyhow::anyhow!("can't read the budget {b}: {e}"))?))
        }
        other => Ok(other),
    }
}

fn text(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

fn record_line(r: &Value) -> String {
    let app = r["app"].as_str().map(|a| format!(" {a}")).unwrap_or_default();
    format!(
        "{}  {} {}{app}  {}..{}  {} bytes  {}",
        text(&r["id"]),
        text(&r["kind"]),
        text(&r["device"]),
        r["t0"],
        r["t1"],
        r["bytes"],
        text(&r["artifact"])
    )
}

pub fn run(command: PerfCmd, api: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let mut call = |method: &str, params: Value| api(method, params).map_err(|e| anyhow::anyhow!(cli_terms(&format!("{e:#}"))));
    let print_json = |out: &mut dyn Write, v: &Value| -> Result<()> { Ok(writeln!(out, "{}", serde_json::to_string_pretty(v)?)?) };
    let empty = Vec::new();
    match command {
        PerfCmd::Series(SeriesArgs { device, metrics, app, from, to, last, step, json }) => {
            let r = call(
                "perf_series",
                json!({"device": device, "metrics": metrics, "app": app, "from": from, "to": to, "last_s": last, "step_s": step}),
            )?;
            if json {
                return print_json(out, &r);
            }
            for s in r["series"].as_array().unwrap_or(&empty) {
                let m = text(&s["metric"]);
                for p in s["points"].as_array().unwrap_or(&empty) {
                    if s["raw"] == true {
                        writeln!(out, "{m} {} {}", p["t"], p["mean"])?;
                    } else {
                        writeln!(out, "{m} {} {} {} {} {} {}", p["t"], p["mean"], p["min"], p["max"], p["p95"], p["count"])?;
                    }
                }
            }
            for rec in r["records"].as_array().unwrap_or(&empty) {
                writeln!(out, "record {}", record_line(rec))?;
            }
        }
        PerfCmd::Watch(WatchArgs { device, metrics, app, json }) => {
            let metrics = (!metrics.is_empty()).then_some(metrics);
            let mut cursor = Value::Null;
            loop {
                let ask = json!({"device": device, "metrics": metrics, "app": app, "cursor": cursor, "wait_ms": 30_000});
                let r = call("perf_watch", ask)?;
                for s in r["samples"].as_array().unwrap_or(&empty) {
                    if json {
                        writeln!(out, "{s}")?;
                        continue;
                    }
                    for (metric, value) in s["values"].as_object().into_iter().flatten() {
                        writeln!(out, "{metric} {} {value}", s["t"])?;
                    }
                }
                out.flush()?;
                cursor = r["cursor"].clone();
            }
        }
        PerfCmd::Metrics(MetricsArgs { device, json }) => {
            let r = call("perf_metrics", json!({"device": device}))?;
            if json {
                return print_json(out, &r);
            }
            if r["devices"].as_array().is_none_or(Vec::is_empty) {
                return Ok(writeln!(out, "no metrics recorded{}", device.as_deref().map(|d| format!(" for {d}")).unwrap_or_default())?);
            }
            for d in r["devices"].as_array().unwrap_or(&empty) {
                writeln!(out, "{} ({} records)", text(&d["device"]), d["records"])?;
                for m in d["metrics"].as_array().unwrap_or(&empty) {
                    let tiers: Vec<String> = m["tiers"]
                        .as_array()
                        .unwrap_or(&empty)
                        .iter()
                        .map(|t| format!("{} {} points {}..{}", text(&t["tier"]), t["points"], t["from"], t["to"]))
                        .collect();
                    writeln!(out, "  {}: {}", text(&m["metric"]), tiers.join("; "))?;
                }
            }
        }
        PerfCmd::Records(RecordsArgs { device, kind, app, from, to, json }) => {
            let r = call("perf_records", json!({"device": device, "kind": kind, "app": app, "from": from, "to": to}))?;
            if json {
                return print_json(out, &r);
            }
            for rec in r["records"].as_array().unwrap_or(&empty) {
                writeln!(out, "{}", record_line(rec))?;
            }
        }
        PerfCmd::Record { id } => print_json(out, &call("perf_record", json!({"id": id}))?)?,
        PerfCmd::Open { id } => {
            let r = call("perf_record_open", json!({"id": id}))?;
            writeln!(out, "opened {}", text(&r["artifact"]))?;
            if let Some(note) = r["note"].as_str() {
                writeln!(out, "{note}")?;
            }
        }
        PerfCmd::Query(a) => {
            let params = json!({"id": a.id, "query": a.query, "from_ms": a.from_ms, "to_ms": a.to_ms, "limit": a.limit, "depth": a.depth,
                "hang_ms": a.hang_ms, "refresh_hz": a.refresh_hz});
            print_json(out, &call("perf_record_query", params)?)?
        }
        PerfCmd::Compare(a) => {
            let params = json!({"id": a.id, "other": a.other, "from_ms": a.from_ms, "to_ms": a.to_ms, "limit": a.limit});
            print_json(out, &call("perf_record_compare", params)?)?
        }
        PerfCmd::Delete { id } => {
            let r = call("perf_record_delete", json!({"id": id}))?;
            writeln!(out, "deleted {} ({} bytes)", text(&r["deleted"]), r["bytes"])?;
        }
        PerfCmd::Retention(RetentionArgs { raw_h, mid_d, long_d, records_gb, json }) => {
            let r = call("perf_retention", json!({"raw_h": raw_h, "mid_d": mid_d, "long_d": long_d, "records_gb": records_gb}))?;
            if json {
                return print_json(out, &r);
            }
            let k = &r["retention"];
            writeln!(
                out,
                "raw {} h, 10 s {} d, 1 min {} d, records {} GB ({})",
                k["raw_h"],
                k["mid_d"],
                k["long_d"],
                k["records_gb"],
                text(&r["root"])
            )?;
            if let Some(p) = r.get("pruned") {
                writeln!(
                    out,
                    "pruned {} segments ({} bytes), {} records ({} bytes)",
                    p["segments"], p["segment_bytes"], p["records"], p["record_bytes"]
                )?;
            }
        }
        PerfCmd::Check(CheckArgs {
            device,
            budget,
            baseline,
            app,
            from,
            to,
            last,
            fail_on,
            tolerance,
            min_samples,
            allow_inexact,
            max_host_load,
            form_factor,
            platform,
            json,
        }) => {
            let r = call(
                "perf_check",
                json!({"device": device, "budget": budget_param(budget)?, "baseline": baseline, "app": app, "from": from, "to": to,
                    "last_s": last, "fail_on": fail_on, "tolerance": tolerance, "min_samples": min_samples, "allow_inexact": allow_inexact.then_some(true),
                    "max_host_load": max_host_load,
                    "form_factor": form_factor, "platform": platform}),
            )?;
            if json {
                print_json(out, &r)?;
            } else {
                for o in r["results"].as_array().unwrap_or(&empty) {
                    writeln!(out, "{}", outcome_line(o))?;
                }
                for n in r["notes"].as_array().unwrap_or(&empty) {
                    writeln!(out, "note: {}", cli_terms(&text(n)))?;
                }
            }
            let c = &r["counts"];
            let tally = format!(
                "{} failed, {} warned, {} passed, {} not evaluated (fail_on {})",
                c["fail"],
                c["warn"],
                c["pass"],
                c["not_evaluated"],
                text(&r["fail_on"])
            );
            let recorded = r["record"]["id"].as_str().map(|id| format!("; recorded as {id}")).unwrap_or_default();
            let note = r["record_error"].as_str().map(|e| format!("; {e}")).unwrap_or_default();
            match r["verdict"].as_str() {
                Some("pass") => {
                    if !json {
                        writeln!(out, "check passed: {tally}")?;
                    }
                }
                Some("not_evaluated") => {
                    return Err(CheckExit { code: 3, message: format!("check not evaluated: no rule had data ({tally})") }.into());
                }
                _ => return Err(CheckExit { code: 1, message: format!("check failed: {tally}{recorded}{note}") }.into()),
            }
        }
        PerfCmd::Baseline(BaselineArgs { device, name, from, to, last, metrics, app, ttl_days, weight, replace, max_host_load, json }) => {
            let metrics = (!metrics.is_empty()).then_some(metrics);
            let r = call(
                "perf_baseline",
                json!({"device": device, "name": name, "from": from, "to": to, "last_s": last, "metrics": metrics, "app": app,
                    "ttl_d": ttl_days, "weight": weight, "replace": replace.then_some(true),
                    "max_host_load": max_host_load}),
            )?;
            if json {
                return print_json(out, &r);
            }
            let how = if r["merged"] == true {
                "merged"
            } else if r["replaced"] == true {
                "replaced"
            } else {
                "saved"
            };
            let names: Vec<&str> = r["metrics"].as_object().map(|m| m.keys().map(String::as_str).collect()).unwrap_or_default();
            writeln!(
                out,
                "{how} baseline {} of {} over {} .. {} UTC: {} ({} runs, expires {} UTC)",
                text(&r["name"]),
                text(&r["device"]),
                when(&r["from"]),
                when(&r["to"]),
                names.join(", "),
                r["runs"],
                when(&r["expires"])
            )?;
        }
        PerfCmd::Baselines(BaselinesArgs { device, name, json }) => {
            let r = call("perf_baselines", json!({"device": device, "name": name}))?;
            if json || name.is_some() {
                return print_json(out, &r);
            }
            if r["baselines"].as_array().is_none_or(Vec::is_empty) {
                let of = device.as_deref().map(|d| format!(" for {d}")).unwrap_or_default();
                return Ok(writeln!(out, "no baselines{of}: `simee perf baseline` saves one")?);
            }
            for b in r["baselines"].as_array().unwrap_or(&empty) {
                let names: Vec<String> = b["metrics"].as_array().unwrap_or(&empty).iter().map(text).collect();
                let expired = if b["expired"] == true { " EXPIRED" } else { "" };
                writeln!(
                    out,
                    "{} {}  {} .. {} UTC  {} runs  expires {} UTC{expired}  {}",
                    text(&b["device"]),
                    text(&b["name"]),
                    when(&b["from"]),
                    when(&b["to"]),
                    b["runs"],
                    when(&b["expires"]),
                    names.join(", ")
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(cmd: PerfCmd, reply: Value) -> (String, Vec<(String, Value)>) {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(reply.clone())
            },
            &mut out,
        )
        .expect("run");
        (String::from_utf8(out).expect("utf8"), calls)
    }

    #[test]
    fn series_print_a_line_a_point_and_records_after() {
        let reply = json!({"series": [
            {"metric": "cpu.pct", "raw": true, "points": [{"t": 1000, "mean": 12.5}, {"t": 2000, "mean": 13.0}]},
            {"metric": "frames.fps", "points": [{"t": 0, "mean": 59.5, "min": 58.0, "max": 60.0, "p95": 60.0, "count": 10}]}
        ], "records": [{"id": "trace-1-a", "kind": "trace", "device": "pixel", "app": "com.x", "t0": 1, "t1": 2, "bytes": 5, "artifact": "/p/t"}]});
        let cmd = PerfCmd::Series(SeriesArgs {
            device: "pixel".into(),
            metrics: vec!["cpu.pct".into(), "frames.fps".into()],
            app: Some("com.x".into()),
            from: None,
            to: None,
            last: Some(60),
            step: None,
            json: false,
        });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "cpu.pct 1000 12.5\ncpu.pct 2000 13.0\nframes.fps 0 59.5 58.0 60.0 60.0 10\nrecord trace-1-a  trace pixel com.x  1..2  5 bytes  /p/t\n"
        );
        assert_eq!(calls[0].0, "perf_series");
        assert_eq!(calls[0].1["last_s"], 60);
        assert_eq!(calls[0].1["app"], "com.x");
        assert_eq!(calls[0].1["metrics"], json!(["cpu.pct", "frames.fps"]));
    }

    #[test]
    fn watch_prints_each_sample_and_goes_on_from_its_cursor() {
        let (mut asked, mut out) = (Vec::new(), Vec::new());
        let cmd = PerfCmd::Watch(WatchArgs { device: "pixel".into(), metrics: Vec::new(), app: None, json: false });
        let mut api = |method: &str, p: Value| {
            assert_eq!(method, "perf_watch");
            asked.push(p["cursor"].clone());
            match asked.len() {
                1 => Ok(json!({"cursor": "c0", "samples": []})),
                2 => Ok(json!({"cursor": "c1", "samples": [{"t": 1000, "values": {"cpu.pct": 12.5, "frames.fps": 60.0}}]})),
                _ => Err(anyhow::anyhow!("the server stopped")),
            }
        };
        assert!(run(cmd, &mut api, &mut out).is_err(), "it ends with the server");
        assert_eq!(String::from_utf8(out).expect("utf8"), "cpu.pct 1000 12.5\nframes.fps 1000 60.0\n");
        assert_eq!(asked, [Value::Null, json!("c0"), json!("c1")]);
    }

    fn check_cmd(budget: Option<String>, json: bool) -> PerfCmd {
        PerfCmd::Check(CheckArgs {
            device: "pixel".into(),
            budget,
            baseline: Some("main".into()),
            app: None,
            from: None,
            to: None,
            last: Some(60),
            fail_on: None,
            tolerance: None,
            min_samples: None,
            allow_inexact: false,
            max_host_load: None,
            form_factor: None,
            platform: None,
            json,
        })
    }

    fn check_reply(verdict: &str) -> Value {
        json!({"verdict": verdict, "fail_on": "error", "counts": {"fail": 1, "warn": 0, "pass": 1, "not_evaluated": 1},
            "record": {"id": "budget_breach-1-abc"}, "results": [
            {"verdict": "fail", "rule": "frames.fps p50 >= 55 error", "value": 43.25, "unit": "frames/s", "limit": 55.0,
             "baseline": 59.5, "delta_pct": -27.31},
            {"verdict": "pass", "rule": "cpu.pct mean <= 80", "value": 20.0, "unit": "% of a core", "limit": 80.0, "baseline": null},
            {"verdict": "not_evaluated", "rule": "startup.cold p50 <= 800 ms", "value": null, "reason": "no `startup.cold` samples"}
        ]})
    }

    fn checked(cmd: PerfCmd, reply: Value) -> (String, Vec<(String, Value)>, Option<CheckExit>) {
        let mut calls = Vec::new();
        let mut out = Vec::new();
        let r = run(
            cmd,
            &mut |m, p| {
                calls.push((m.to_owned(), p));
                Ok(reply.clone())
            },
            &mut out,
        );
        let exit = r.err().map(|e| e.downcast::<CheckExit>().expect("a check's own exit"));
        (String::from_utf8(out).expect("utf8"), calls, exit)
    }

    #[test]
    fn a_failed_check_prints_each_rule_and_exits_1() {
        let (out, calls, exit) = checked(check_cmd(Some("rules = [\"frames.fps >= 55\"]".into()), false), check_reply("fail"));
        assert_eq!(
            out,
            "FAIL  frames.fps p50 >= 55 error  43.25 frames/s (limit 55; baseline 59.5, -27.3%)\n\
             PASS  cpu.pct mean <= 80  20 % of a core (limit 80)\n\
             N/A   startup.cold p50 <= 800 ms  (no `startup.cold` samples)\n"
        );
        let exit = exit.expect("failed");
        assert_eq!(exit.code, 1);
        assert_eq!(
            exit.message,
            "check failed: 1 failed, 0 warned, 1 passed, 1 not evaluated (fail_on error); recorded as budget_breach-1-abc"
        );
        assert_eq!(calls[0].0, "perf_check");
        assert_eq!((calls[0].1["last_s"].as_i64(), calls[0].1["baseline"].as_str()), (Some(60), Some("main")));
        assert_eq!(calls[0].1["budget"], "rules = [\"frames.fps >= 55\"]", "text that isn't a file goes as it is");
    }

    #[test]
    fn a_passing_check_exits_0_and_nothing_evaluated_exits_3() {
        let (out, _, exit) = checked(check_cmd(None, false), check_reply("pass"));
        assert!(exit.is_none());
        assert!(out.ends_with("check passed: 1 failed, 0 warned, 1 passed, 1 not evaluated (fail_on error)\n"), "{out}");
        let (out, _, exit) = checked(check_cmd(None, true), check_reply("not_evaluated"));
        assert_eq!(exit.map(|e| e.code), Some(3));
        assert!(out.starts_with('{'), "--json prints the report: {out}");
    }

    #[test]
    fn a_budget_file_is_read_here_and_sent_as_text() {
        let path = std::env::temp_dir().join(format!("simee-cli-budget-{}.toml", std::process::id()));
        std::fs::write(&path, "rules = [\"cpu.pct mean <= 80\"]\n").expect("write");
        let (_, calls, _) = checked(check_cmd(Some(path.display().to_string()), false), check_reply("pass"));
        let _ = std::fs::remove_file(&path);
        assert_eq!(calls[0].1["budget"], "rules = [\"cpu.pct mean <= 80\"]\n");
    }

    #[test]
    fn durations_read_seconds_minutes_and_hours() {
        assert_eq!(seconds("90"), Ok(90));
        assert_eq!(seconds("60s"), Ok(60));
        assert_eq!(seconds("5m"), Ok(300));
        assert_eq!(seconds("1h"), Ok(3600));
        for bad in ["", "m", "5d", "-5", "0", "1.5m"] {
            assert!(seconds(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn baselines_print_what_was_saved_and_listed() {
        let reply = json!({"name": "main", "device": "pixel", "from": 1, "to": 2, "runs": 2, "expires": 9, "merged": true,
            "metrics": {"cpu.pct": {}, "frames.fps": {}}});
        let cmd = PerfCmd::Baseline(BaselineArgs {
            device: "pixel".into(),
            name: "main".into(),
            from: None,
            to: None,
            last: Some(300),
            metrics: vec!["cpu.pct".into(), "frames.fps".into()],
            app: None,
            ttl_days: Some(7),
            weight: Some(0.25),
            replace: false,
            max_host_load: Some(2.5),
            json: false,
        });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(calls[0].1["max_host_load"].as_f64(), Some(2.5));
        assert_eq!(
            out,
            "merged baseline main of pixel over 1970-01-01 00:00:00 .. 1970-01-01 00:00:00 UTC: cpu.pct, frames.fps (2 runs, expires 1970-01-01 00:00:00 UTC)\n"
        );
        assert_eq!((calls[0].1["ttl_d"].as_u64(), calls[0].1["weight"].as_f64()), (Some(7), Some(0.25)));
        assert_eq!(calls[0].1["metrics"], json!(["cpu.pct", "frames.fps"]));
        let list = json!({"baselines": [{"device": "pixel", "name": "main", "from": 1, "to": 2, "runs": 1, "expires": 9,
            "expired": true, "metrics": ["frames.fps"]}]});
        let (out, _) = printed(PerfCmd::Baselines(BaselinesArgs { device: None, name: None, json: false }), list);
        assert_eq!(
            out,
            "pixel main  1970-01-01 00:00:00 .. 1970-01-01 00:00:00 UTC  1 runs  expires 1970-01-01 00:00:00 UTC EXPIRED  frames.fps\n"
        );
    }

    #[test]
    fn api_names_become_flags_and_commands_and_the_window_clock_times() {
        assert_eq!(cli_terms("missing `budget` or `baseline`: the rules to check"), "missing --budget or --baseline: the rules to check");
        assert_eq!(
            cli_terms("pass `allow_inexact`, `min_samples` or `max_host_load`"),
            "pass --allow-inexact, --min-samples or --max-host-load"
        );
        assert_eq!(
            cli_terms("`pixel` has no baseline `b1` (perf_baselines lists them; perf_baseline records one)"),
            "`pixel` has no baseline `b1` (simee perf baselines lists them; simee perf baseline records one)"
        );
        assert_eq!(
            cli_terms(
                "no samples of any metric on `pixel` between 1795969826475 and 1795970726475: nothing (perf_metrics lists what was recorded)"
            ),
            "no samples of any metric on `pixel` between 2026-11-29 16:30:26 and 2026-11-29 16:45:26 UTC: nothing (simee perf metrics lists what was recorded)"
        );
        assert_eq!(cli_terms("no `frames.fps` samples"), "no `frames.fps` samples", "metric names stay");
    }

    #[test]
    fn errors_from_the_api_reach_the_user_in_cli_terms() {
        let cmd = PerfCmd::Baselines(BaselinesArgs { device: None, name: None, json: false });
        let err = run(cmd, &mut |_, _| Err(anyhow::anyhow!("missing `budget` or `baseline`")), &mut Vec::new()).expect_err("fails");
        assert_eq!(err.to_string(), "missing --budget or --baseline");
    }

    #[test]
    fn a_replace_error_names_the_flag() {
        let msg = "`pixel` already has baseline `main` (2 runs): pass `weight` to fold this window in, or `replace: true` to start over";
        let cmd = PerfCmd::Baselines(BaselinesArgs { device: None, name: None, json: false });
        let err = run(cmd, &mut |_, _| Err(anyhow::anyhow!(msg)), &mut Vec::new()).expect_err("fails");
        assert_eq!(
            err.to_string(),
            "`pixel` already has baseline `main` (2 runs): pass --weight to fold this window in, or --replace to start over"
        );
    }

    #[test]
    fn the_weight_and_replace_error_names_both_flags() {
        let cmd = PerfCmd::Baselines(BaselinesArgs { device: None, name: None, json: false });
        let msg = "`weight` folds a window in and `replace` starts over: pass one";
        let err = run(cmd, &mut |_, _| Err(anyhow::anyhow!(msg)), &mut Vec::new()).expect_err("fails");
        assert_eq!(err.to_string(), "--weight folds a window in and --replace starts over: pass one");
    }

    #[test]
    fn empty_listings_say_so() {
        let (out, _) = printed(PerfCmd::Metrics(MetricsArgs { device: None, json: false }), json!({"devices": []}));
        assert_eq!(out, "no metrics recorded\n");
        let cmd = PerfCmd::Baselines(BaselinesArgs { device: Some("pixel".into()), name: None, json: false });
        let (out, _) = printed(cmd, json!({"baselines": []}));
        assert_eq!(out, "no baselines for pixel: `simee perf baseline` saves one\n");
    }

    #[test]
    fn retention_prints_what_is_kept_and_pruned() {
        let reply = json!({"root": "/h/.simee/perf", "retention": {"raw_h": 12, "mid_d": 7, "long_d": 90, "records_gb": 5.0},
            "pruned": {"segments": 3, "segment_bytes": 100, "records": 0, "record_bytes": 0}});
        let cmd = PerfCmd::Retention(RetentionArgs { raw_h: Some(12), mid_d: None, long_d: None, records_gb: None, json: false });
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "raw 12 h, 10 s 7 d, 1 min 90 d, records 5.0 GB (/h/.simee/perf)\npruned 3 segments (100 bytes), 0 records (0 bytes)\n"
        );
        assert_eq!(calls[0].1["raw_h"], 12);
        assert!(calls[0].1["mid_d"].is_null());
    }
}
