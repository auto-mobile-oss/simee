//! `simee memory-watch` (#3085): iOS simulators' footprint sampled on a fixed interval through
//! `memory_sample`, one JSON line per sample with each device's latest and peak reading
//! ([`sim_core::ios_memory::Peaks`]), until `--count` samples or Ctrl+C. A bench starts it before
//! a boot and reads the line it wants: the peak so far at settle, the reading 30 s later.

use std::collections::BTreeMap;
use std::io::Write;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use serde_json::{Value, json};
use sim_core::ios_memory::Peaks;

type Call<'a> = &'a mut dyn FnMut(&str, Value) -> Result<Value>;

/// `simee memory-watch`'s arguments.
#[derive(clap::Args)]
pub struct WatchArgs {
    /// The simulators' UDIDs; none: every running simulator. A device not running yet is in the
    /// lines from its first sample.
    pub devices: Vec<String>,
    /// Milliseconds between samples (at least 100). A peak is only as fine as this: each line
    /// says it.
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(100..))]
    pub interval_ms: u64,
    /// Stop after this many samples; left out, run until Ctrl+C.
    #[arg(long)]
    pub count: Option<u64>,
}

/// Runs `simee memory-watch` on the wall clock.
pub fn watch(a: WatchArgs, call: Call<'_>, out: &mut dyn Write) -> Result<()> {
    let start = Instant::now();
    run(a, call, out, &mut || start.elapsed(), &mut std::thread::sleep)
}

/// The loop, over a clock (`elapsed` since the start) and a `sleep`. Samples fall on a grid of
/// `interval_ms` from the first: one that runs late doesn't shift the rest, and a tick missed
/// entirely is skipped, not made up.
fn run(
    a: WatchArgs,
    call: Call<'_>,
    out: &mut dyn Write,
    elapsed: &mut dyn FnMut() -> Duration,
    sleep: &mut dyn FnMut(Duration),
) -> Result<()> {
    let params = if a.devices.is_empty() { json!({}) } else { json!({"devices": a.devices}) };
    let interval = Duration::from_millis(a.interval_ms);
    let mut peaks = Peaks::new(a.interval_ms);
    loop {
        let at = elapsed();
        let v = call("memory_sample", params.clone())?;
        if v["available"] == false {
            bail!("memory_sample: {}", v["reason"].as_str().unwrap_or("unavailable"));
        }
        let footprints: BTreeMap<String, u64> = v["devices"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| Some((d["udid"].as_str()?.to_owned(), d["footprint_bytes"].as_u64()?)))
            .collect();
        peaks.observe(u64::try_from(at.as_millis()).unwrap_or(u64::MAX), &footprints);
        writeln!(out, "{}", serde_json::to_string(&peaks)?)?;
        out.flush()?;
        if a.count.is_some_and(|c| peaks.samples >= c) {
            return Ok(());
        }
        let now = elapsed();
        let ticks = now.as_nanos() / interval.as_nanos() + 1;
        let next = interval * u32::try_from(ticks).unwrap_or(u32::MAX);
        sleep(next.saturating_sub(now));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    use std::cell::Cell;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        args: WatchArgs,
    }

    fn sample(rows: &[(&str, u64)]) -> Value {
        let devices: Vec<Value> = rows.iter().map(|(u, b)| json!({"udid": u, "footprint_bytes": b, "processes": 1})).collect();
        json!({"available": true, "devices": devices, "host_bytes": rows.iter().map(|r| r.1).sum::<u64>()})
    }

    /// Runs `args` against `answers`, on a clock each sample advances by `cost`; returns the lines,
    /// the calls' params and the sleeps.
    fn script(args: &[&str], answers: Vec<Value>, cost: Duration) -> (Result<Vec<Value>>, Vec<Value>, Vec<Duration>) {
        let a = Cli::try_parse_from(std::iter::once("memory-watch").chain(args.iter().copied())).expect("args").args;
        let mut answers = answers.into_iter();
        let (clock, mut params, mut sleeps) = (Cell::new(Duration::ZERO), Vec::new(), Vec::new());
        let mut out = Vec::new();
        let mut call = |m: &str, p: Value| -> Result<Value> {
            assert_eq!(m, "memory_sample");
            params.push(p);
            clock.set(clock.get() + cost);
            answers.next().ok_or_else(|| anyhow::anyhow!("no answer scripted"))
        };
        let r = run(a, &mut call, &mut out, &mut || clock.get(), &mut |d| {
            sleeps.push(d);
            clock.set(clock.get() + d);
        });
        let lines = r.map(|()| String::from_utf8(out).expect("utf8").lines().map(|l| serde_json::from_str(l).expect("json")).collect());
        (lines, params, sleeps)
    }

    #[test]
    fn each_sample_is_a_line_with_the_peak_so_far() {
        let answers = vec![sample(&[("AA", 100)]), sample(&[("AA", 900), ("BB", 50)]), sample(&[("AA", 300), ("BB", 60)])];
        let (lines, params, _) = script(&["--count", "3", "AA", "BB"], answers, Duration::from_millis(10));
        let lines = lines.expect("ran");
        assert_eq!(lines.len(), 3);
        assert_eq!(params[0], json!({"devices": ["AA", "BB"]}));
        let last = &lines[2];
        assert_eq!((last["interval_ms"].as_u64(), last["samples"].as_u64(), last["at_ms"].as_u64()), (Some(1000), Some(3), Some(2000)));
        assert_eq!((last["devices"]["AA"]["bytes"].as_u64(), last["devices"]["AA"]["peak_bytes"].as_u64()), (Some(300), Some(900)));
        assert_eq!(last["devices"]["AA"]["peak_at_ms"].as_u64(), Some(1000));
        assert_eq!(last["host"]["peak_bytes"].as_u64(), Some(950));
    }

    #[test]
    fn samples_stay_on_the_interval_grid() {
        let answers = vec![sample(&[]), sample(&[]), sample(&[])];
        let (_, params, sleeps) = script(&["--count", "3", "--interval-ms", "500"], answers, Duration::from_millis(120));
        assert_eq!(params[0], json!({}), "no devices: every running simulator");
        // A sample that took 120 ms sleeps the rest of its interval, not a whole one.
        assert_eq!(sleeps, [Duration::from_millis(380), Duration::from_millis(380)]);
        let (_, _, late) = script(&["--count", "2", "--interval-ms", "100"], vec![sample(&[]), sample(&[])], Duration::from_millis(250));
        assert_eq!(late, [Duration::from_millis(50)], "a missed tick is skipped, not made up");
    }

    #[test]
    fn an_unavailable_sampler_is_an_error_with_its_reason() {
        let (r, ..) = script(&["--count", "1"], vec![json!({"available": false, "reason": "only macOS"})], Duration::ZERO);
        assert!(r.expect_err("fails").to_string().contains("only macOS"));
        assert!(Cli::try_parse_from(["memory-watch", "--interval-ms", "10"]).is_err(), "under 100 ms is refused");
    }
}
