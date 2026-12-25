//! `simee trace ...` (#668): system traces over `trace_start`, `trace_stop`, `trace` and `traces`.
//!
//! A trace belongs to the process that started it, so `start`, `stop` and `list` need a running
//! server; `record` starts and ends one in this process, where a Ctrl-C discards it.

use std::io::Write;

use anyhow::Result;
use serde_json::{Value, json};

use super::{items, number, text};

/// `simee trace`'s commands.
#[derive(clap::Subcommand)]
pub enum TraceCmd {
    /// Record a trace for `--seconds` and keep it in the performance store.
    Record {
        #[command(flatten)]
        what: What,
        /// How long to record, at most 300 (less on iOS).
        #[arg(long = "seconds")]
        duration_s: f64,
        /// Open it when it is saved: Perfetto in the browser, or Instruments.
        #[arg(long)]
        open: bool,
        #[arg(long)]
        json: bool,
    },
    /// Start a trace in the running `simee serve`; `trace stop` or `--max-seconds` ends it.
    Start {
        #[command(flatten)]
        what: What,
        /// When it ends by itself (default 30, at most 300; less on iOS).
        #[arg(long = "max-seconds")]
        max_s: Option<f64>,
        #[arg(long)]
        json: bool,
    },
    /// End a trace, keep it in the performance store and print its summary.
    Stop {
        trace_id: String,
        /// Open it when it is saved: Perfetto in the browser, or Instruments.
        #[arg(long)]
        open: bool,
        #[arg(long)]
        json: bool,
    },
    /// The traces the server is recording (`simee perf` has the saved ones).
    List {
        device: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// What to record.
#[derive(clap::Args)]
pub struct What {
    device: String,
    /// system (the default), app_launch, frames, cpu or allocations.
    #[arg(long)]
    template: Option<String>,
    /// The app: its bundle id or package.
    #[arg(long = "app")]
    bundle_id: Option<String>,
    /// Android, instead of a template: sched, gfx, view, am, wm, binder_driver, memory, app (comma-separated).
    #[arg(long, value_delimiter = ',')]
    categories: Vec<String>,
    /// Android: the trace buffer in MB (at most 256).
    #[arg(long)]
    buffer_mb: Option<u32>,
    /// auto, native or stock.
    #[arg(long)]
    backend: Option<String>,
}

impl What {
    /// The method's parameters: only what was given, so the server's defaults stand.
    fn params(self) -> Value {
        let mut p = json!({"device": self.device});
        for (key, value) in [
            ("template", json!(self.template)),
            ("bundle_id", json!(self.bundle_id)),
            ("buffer_mb", json!(self.buffer_mb)),
            ("backend", json!(self.backend)),
        ] {
            if !value.is_null() {
                p[key] = value;
            }
        }
        if !self.categories.is_empty() {
            p["categories"] = json!(self.categories);
        }
        p
    }
}

pub fn run(command: TraceCmd, call: &mut dyn FnMut(&str, Value) -> Result<Value>, out: &mut dyn Write) -> Result<()> {
    let (record, open, json) = match command {
        TraceCmd::Record { what, duration_s, open, json } => {
            let mut params = what.params();
            params["duration_s"] = json!(duration_s);
            (call("trace", params)?, open, json)
        }
        TraceCmd::Stop { trace_id, open, json } => (call("trace_stop", json!({"trace_id": trace_id}))?, open, json),
        TraceCmd::Start { what, max_s, json } => {
            let mut params = what.params();
            if let Some(max_s) = max_s {
                params["max_s"] = json!(max_s);
            }
            let r = call("trace_start", params)?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else {
                writeln!(out, "{}", row(&r))?;
                writeln!(out, "end it with `simee trace stop {}`", text(&r["trace_id"]))?;
            }
            return Ok(());
        }
        TraceCmd::List { device, json } => {
            let r = call("traces", device.map_or_else(|| json!({}), |d| json!({"device": d})))?;
            if json {
                writeln!(out, "{}", serde_json::to_string_pretty(&r)?)?;
            } else if items(&r["traces"]).is_empty() {
                writeln!(out, "no traces recording")?;
            }
            for t in items(&r["traces"]).iter().filter(|_| !json) {
                writeln!(out, "{}", row(t))?;
            }
            return Ok(());
        }
    };
    if json {
        writeln!(out, "{}", serde_json::to_string_pretty(&record)?)?;
    } else {
        write!(out, "{}", saved(&record))?;
    }
    if open {
        call("perf_record_open", json!({"id": record["id"]}))?;
    }
    Ok(())
}

/// The template or categories a trace records.
fn what(v: &Value) -> String {
    match v["template"].as_str() {
        Some(t) => t.to_owned(),
        None => items(&v["categories"]).iter().map(text).collect::<Vec<_>>().join(","),
    }
}

fn row(t: &Value) -> String {
    let app = t["app"].as_str().map(|a| format!(" of {a}")).unwrap_or_default();
    format!("{} {} {}{app} on {}, at most {} s", text(&t["trace_id"]), text(&t["state"]), what(t), text(&t["device"]), number(&t["max_s"]))
}

fn saved(r: &Value) -> String {
    let s = &r["summary"];
    let mut lines = vec![
        format!("{} {} on {}, {} bytes", text(&r["id"]), what(s), text(&r["device"]), number(&r["bytes"])),
        format!("file: {}", text(&r["artifact"])),
    ];
    if let Some(f) = s.get("frames") {
        lines.push(format!(
            "frames: {}, {} over {:.1} ms, p50 {:.1} ms, p95 {:.1} ms, worst {:.1} ms",
            number(&f["count"]),
            number(&f["over_budget"]),
            number(&f["budget_ms"]),
            number(&f["p50_ms"]),
            number(&f["p95_ms"]),
            number(&f["worst_ms"])
        ));
    }
    lines.extend(items(&s["launch"]).iter().map(|p| format!("launch: {:.1} ms {}", number(&p["duration_ms"]), text(&p["phase"]))));
    lines.extend(items(&s["functions"]).iter().map(|f| format!("{:5.1}% {}", number(&f["pct"]), text(&f["function"]))));
    if let Some(why) = s["no_summary"].as_str() {
        lines.push(format!("no summary: {why}"));
    }
    lines.extend(items(&s["limits"]).iter().map(|l| format!("note: {}", text(l))));
    lines.join("\n") + "\n"
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Harness {
        #[command(subcommand)]
        command: TraceCmd,
    }

    /// Runs `args`, every call answered with `answer`: what was called, and what was printed.
    fn ran(args: &[&str], answer: Value) -> (Vec<(String, Value)>, String) {
        let command = Harness::try_parse_from(std::iter::once("trace").chain(args.iter().copied())).map(|h| h.command);
        let (mut calls, mut out) = (Vec::new(), Vec::new());
        let mut call = |method: &str, params: Value| {
            calls.push((method.to_owned(), params));
            Ok(answer.clone())
        };
        run(command.unwrap_or_else(|e| panic!("{e}")), &mut call, &mut out).expect("runs");
        (calls, String::from_utf8(out).expect("utf8"))
    }

    #[test]
    fn record_sends_what_was_given_prints_the_summary_and_opens_it() {
        let answer = json!({"id": "trace-1", "device": "Pixel_9", "bytes": 2048, "artifact": "/p/trace.perfetto-trace", "summary": {
            "template": "cpu", "functions": [{"function": "main", "samples": 3, "pct": 75.0}], "limits": ["a note"],
            "frames": {"count": 10, "over_budget": 2, "budget_ms": 16.667, "p50_ms": 5.0, "p95_ms": 20.0, "worst_ms": 30.0}}});
        let (calls, out) =
            ran(&["record", "Pixel_9", "--seconds", "5", "--template", "cpu", "--app", "com.example", "--open"], answer.clone());
        assert_eq!(
            calls[0],
            ("trace".into(), json!({"device": "Pixel_9", "template": "cpu", "bundle_id": "com.example", "duration_s": 5.0}))
        );
        assert_eq!(calls[1], ("perf_record_open".into(), json!({"id": "trace-1"})));
        for line in ["trace-1 cpu on Pixel_9, 2048 bytes", "frames: 10, 2 over 16.7 ms", " 75.0% main", "note: a note"] {
            assert!(out.contains(line), "{line}: {out}");
        }
        let (calls, out) = ran(&["stop", "trace-1", "--json"], answer.clone());
        assert_eq!(calls, [("trace_stop".to_owned(), json!({"trace_id": "trace-1"}))]);
        assert_eq!(serde_json::from_str::<Value>(&out).expect("json"), answer);
        let (_, out) = ran(&["stop", "trace-1"], json!({"id": "trace-1", "summary": {"no_summary": "nothing ran"}}));
        assert!(out.contains("no summary: nothing ran"), "{out}");
    }

    #[test]
    fn start_and_list_show_what_is_recording() {
        let row =
            json!({"trace_id": "t-1", "state": "recording", "device": "d", "app": "a.b", "max_s": 9.0, "categories": ["sched", "gfx"]});
        let (calls, out) = ran(&["start", "d", "--categories", "sched,gfx", "--max-seconds", "9", "--buffer-mb", "8"], row.clone());
        assert_eq!(
            calls,
            [("trace_start".to_owned(), json!({"device": "d", "categories": ["sched", "gfx"], "buffer_mb": 8, "max_s": 9.0}))]
        );
        assert!(out.contains("t-1 recording sched,gfx of a.b on d, at most 9 s") && out.contains("simee trace stop t-1"), "{out}");
        let (calls, out) = ran(&["list", "d"], json!({"traces": [row]}));
        assert_eq!(calls, [("traces".to_owned(), json!({"device": "d"}))]);
        assert!(out.starts_with("t-1 recording"), "{out}");
        assert_eq!(ran(&["list"], json!({"traces": []})).1, "no traces recording\n");
    }
}
