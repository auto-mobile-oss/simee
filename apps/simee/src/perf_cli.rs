//! `simee perf ...`: the performance store's methods (`perf_*`, docs/api.md), printed as lines
//! (or as JSON). Times are Unix ms, as the API takes them; `--last` is seconds back from now.

use std::io::Write;

use anyhow::Result;
use clap::Subcommand;
use serde_json::{Value, json};

#[derive(Subcommand)]
pub enum PerfCmd {
    /// A device's recorded metrics over a window, and the records that overlap it. Raw samples
    /// print as `metric time value`; rollups as `metric time mean min max p95 count`.
    Series {
        /// The device's id in the store (a UDID or an AVD name).
        device: String,
        /// Metric names (`frames.fps`, `cpu.pct`, `mem.footprint`...).
        #[arg(required = true)]
        metrics: Vec<String>,
        /// From, Unix ms.
        #[arg(long)]
        from: Option<i64>,
        /// To, Unix ms (default now).
        #[arg(long)]
        to: Option<i64>,
        /// The last N seconds (default 900), when --from isn't given.
        #[arg(long, value_name = "SECONDS")]
        last: Option<i64>,
        /// Seconds per point (default: about 600 points over the window).
        #[arg(long, value_name = "SECONDS")]
        step: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// What each device has recorded, and the span of each tier.
    Metrics {
        device: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Performance records (traces, heap dumps, hangs, audits): one line each.
    Records {
        device: Option<String>,
        #[arg(long)]
        kind: Option<String>,
        #[arg(long)]
        app: Option<String>,
        #[arg(long)]
        from: Option<i64>,
        #[arg(long)]
        to: Option<i64>,
        #[arg(long)]
        json: bool,
    },
    /// One record's manifest, as JSON.
    Record { id: String },
    /// Open a record's artifact in its tool (Perfetto UI, Instruments, Xcode) on this host.
    Open { id: String },
    /// Delete a record and its artifact.
    Delete { id: String },
    /// Show how long performance data is kept, or set it (setting prunes what is now too old).
    Retention {
        /// Hours of raw (1 s) samples.
        #[arg(long)]
        raw_h: Option<u32>,
        /// Days of 10 s rollups.
        #[arg(long)]
        mid_d: Option<u32>,
        /// Days of 1 min rollups (and of records).
        #[arg(long)]
        long_d: Option<u32>,
        /// GB of records at most (the oldest go first).
        #[arg(long)]
        records_gb: Option<f64>,
        #[arg(long)]
        json: bool,
    },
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

pub fn run(command: PerfCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let print_json = |out: &mut dyn Write, v: &Value| -> Result<()> { Ok(writeln!(out, "{}", serde_json::to_string_pretty(v)?)?) };
    let empty = Vec::new();
    match command {
        PerfCmd::Series { device, metrics, from, to, last, step, json } => {
            let r =
                call("perf_series", json!({"device": device, "metrics": metrics, "from": from, "to": to, "last_s": last, "step_s": step}))?;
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
        PerfCmd::Metrics { device, json } => {
            let r = call("perf_metrics", json!({"device": device}))?;
            if json {
                return print_json(out, &r);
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
        PerfCmd::Records { device, kind, app, from, to, json } => {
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
        PerfCmd::Delete { id } => {
            let r = call("perf_record_delete", json!({"id": id}))?;
            writeln!(out, "deleted {} ({} bytes)", text(&r["deleted"]), r["bytes"])?;
        }
        PerfCmd::Retention { raw_h, mid_d, long_d, records_gb, json } => {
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
        let cmd = PerfCmd::Series {
            device: "pixel".into(),
            metrics: vec!["cpu.pct".into(), "frames.fps".into()],
            from: None,
            to: None,
            last: Some(60),
            step: None,
            json: false,
        };
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "cpu.pct 1000 12.5\ncpu.pct 2000 13.0\nframes.fps 0 59.5 58.0 60.0 60.0 10\nrecord trace-1-a  trace pixel com.x  1..2  5 bytes  /p/t\n"
        );
        assert_eq!(calls[0].0, "perf_series");
        assert_eq!(calls[0].1["last_s"], 60);
        assert_eq!(calls[0].1["metrics"], json!(["cpu.pct", "frames.fps"]));
    }

    #[test]
    fn retention_prints_what_is_kept_and_pruned() {
        let reply = json!({"root": "/h/.simee/perf", "retention": {"raw_h": 12, "mid_d": 7, "long_d": 90, "records_gb": 5.0},
            "pruned": {"segments": 3, "segment_bytes": 100, "records": 0, "record_bytes": 0}});
        let cmd = PerfCmd::Retention { raw_h: Some(12), mid_d: None, long_d: None, records_gb: None, json: false };
        let (out, calls) = printed(cmd, reply);
        assert_eq!(
            out,
            "raw 12 h, 10 s 7 d, 1 min 90 d, records 5.0 GB (/h/.simee/perf)\npruned 3 segments (100 bytes), 0 records (0 bytes)\n"
        );
        assert_eq!(calls[0].1["raw_h"], 12);
        assert!(calls[0].1["mid_d"].is_null());
    }
}
