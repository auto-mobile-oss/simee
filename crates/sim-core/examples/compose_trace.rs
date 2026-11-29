//! Summarizes a Perfetto trace's Compose sections for one process, as `ui_updates`' `trace`
//! source does (docs/research/compose-trace.md):
//!
//! ```text
//! cargo run -p simee-core --example compose_trace -- capture.pftrace <pid> <seconds> [in-process.perfetto-trace]
//! cargo run -p simee-core --example compose_trace -- --sections capture.pftrace <pid>
//! ```
//!
//! `--sections` lists every trace section the process wrote instead, with its count, total time
//! and the fastest, median and 90th-percentile run (what the overhead comparison reads: a median
//! is not moved by the runs a busy host preempted).

use std::collections::BTreeMap;

use simee_core::{compose_trace, perfetto};

fn main() -> Result<(), String> {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let list = args.first().is_some_and(|a| a == "--sections");
    if list {
        args.remove(0);
    }
    let [path, pid, rest @ ..] = args.as_slice() else {
        return Err("usage: compose_trace [--sections] <trace> <pid> <seconds> [in-process trace]".into());
    };
    let pid: u32 = pid.parse().map_err(|_| format!("{pid} isn't a pid"))?;
    let read =
        |path: &String| perfetto::read(&std::fs::read(path).map_err(|e| format!("{path}: {e}"))?).map_err(|e| format!("{path}: {e}"));
    let system = read(path)?;
    if list {
        return sections(&system, pid);
    }
    let seconds: f64 = rest.first().and_then(|s| s.parse().ok()).ok_or("the window's length in seconds is missing")?;
    let in_process = rest.get(1).map(read).transpose()?;
    let s = compose_trace::summarize(&system, in_process.as_ref(), pid, (seconds * 1000.0) as u64, 20);
    println!(
        "window {} ms  frames {}  passes {}  updates {}  update_ms {:.2}  exact {}  named {}",
        s.duration_ms, s.frames, s.passes, s.updates, s.update_ms, s.exact, s.named
    );
    println!("frames with updates: {}", s.per_frame.len());
    for n in &s.nodes {
        println!("{:6} {:9.2} ms  {} ({}:{})  {}", n.updates, n.total_ms, n.name, n.file, n.line, n.causes.join("; "));
    }
    if s.truncated > 0 {
        println!("... {} more", s.truncated);
    }
    for limit in &s.limits {
        println!("limit: {limit}");
    }
    Ok(())
}

/// Every section name the process wrote (digits folded), with its count and total time.
fn sections(trace: &perfetto::Trace, pid: u32) -> Result<(), String> {
    let mut open: BTreeMap<u32, Vec<(String, u64)>> = BTreeMap::new();
    let mut totals: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for p in &trace.prints {
        let mut parts = p.text.splitn(3, '|');
        match (parts.next(), parts.next(), parts.next()) {
            (Some("B"), Some(owner), Some(name)) if owner.parse() == Ok(pid) => {
                let folded: String =
                    name.split(' ').map(|w| if w.chars().all(|c| c.is_ascii_digit()) { "N" } else { w }).collect::<Vec<_>>().join(" ");
                open.entry(p.tid).or_default().push((folded, p.ts));
            }
            (Some("E"), owner, _) if owner.is_none_or(|o| o.trim().parse() == Ok(pid)) => {
                if let Some((name, start)) = open.get_mut(&p.tid).and_then(Vec::pop) {
                    totals.entry(name).or_default().push(p.ts - start);
                }
            }
            _ => {}
        }
    }
    let mut rows: Vec<_> = totals.into_iter().collect();
    rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    println!(" count   total ms   min us   p50 us   p90 us  section");
    for (name, mut runs) in rows {
        runs.sort_unstable();
        let at = |q: usize| runs[(runs.len() - 1) * q / 100] as f64 / 1e3;
        println!("{:6} {:10.2} {:8.1} {:8.1} {:8.1}  {name}", runs.len(), runs.iter().sum::<u64>() as f64 / 1e6, at(0), at(50), at(90));
    }
    Ok(())
}
