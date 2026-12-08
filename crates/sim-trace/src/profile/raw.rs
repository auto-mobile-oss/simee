//! A profile as emu writes it: the run's numbers and its samples' raw addresses, unsymbolized.
//!
//! emu samples the vCPUs but has no names for what it finds (the guest's kallsyms and libraries
//! are read over adb), so it writes this file in its state directory and a client (`profile_vm`)
//! reads it back, symbolizes it and writes the folded stacks and the Perfetto trace. Text, one
//! line each:
//!
//! ```text
//! simee-vm-profile 1
//! rate_hz 1000
//! ...                       (more `key value` lines: see [`Stats`])
//! samples
//! <ts_ns> <vcpu> <k|u|i> <end|depth|unmapped|bad|none> <pc hex> <return address hex>...
//! ```
//!
//! A reader skips keys it doesn't know, so a newer emu's extra numbers don't break an older client.

use super::{Mode, Sample, Stop};

const MAGIC: &str = "simee-vm-profile 1";
const SAMPLES: &str = "samples";

/// What a run did, beside its samples.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stats {
    /// The rate asked for, and the rate it ended at (lower when it halved to stay in budget).
    pub requested_hz: u32,
    pub rate_hz: f64,
    pub vcpus: u32,
    /// How long it ran.
    pub duration_ns: u64,
    pub rounds: u64,
    /// Rounds skipped because one ran late.
    pub missed: u64,
    /// Times the rate halved to stay in budget.
    pub slowed: u32,
    /// vCPU reads that got no answer in time.
    pub unreadable: u64,
    /// Samples not kept past the cap.
    pub dropped: u64,
    /// The share of the vCPUs' time spent being sampled instead of running the guest.
    pub overhead: f64,
    /// The mean time one sample held its vCPU out of the guest.
    pub per_sample_ns: u64,
}

fn mode_word(m: Mode) -> &'static str {
    match m {
        Mode::Kernel => "k",
        Mode::User => "u",
        Mode::Idle => "i",
    }
}

fn stop_word(s: Stop) -> &'static str {
    match s {
        Stop::End => "end",
        Stop::Depth => "depth",
        Stop::Unmapped => "unmapped",
        Stop::BadFrame => "bad",
        Stop::NotWalked => "none",
    }
}

/// The file's text.
pub fn write(stats: &Stats, samples: &[Sample]) -> String {
    let mut out = Vec::with_capacity(64 + samples.len() * 64);
    write_to(&mut out, stats, samples).expect("writing to a Vec can't fail");
    String::from_utf8(out).expect("the file is ASCII")
}

/// The file's text, written to `out` a line at a time (give it a `BufWriter`): a long session's
/// text is as large as its samples, so it isn't built in memory.
pub fn write_to(out: &mut impl std::io::Write, stats: &Stats, samples: &[Sample]) -> std::io::Result<()> {
    writeln!(out, "{MAGIC}")?;
    writeln!(out, "requested_hz {}", stats.requested_hz)?;
    writeln!(out, "rate_hz {}", stats.rate_hz)?;
    writeln!(out, "vcpus {}", stats.vcpus)?;
    writeln!(out, "duration_ns {}", stats.duration_ns)?;
    writeln!(out, "rounds {}", stats.rounds)?;
    writeln!(out, "missed {}", stats.missed)?;
    writeln!(out, "slowed {}", stats.slowed)?;
    writeln!(out, "unreadable {}", stats.unreadable)?;
    writeln!(out, "dropped {}", stats.dropped)?;
    writeln!(out, "overhead {}", stats.overhead)?;
    writeln!(out, "per_sample_ns {}", stats.per_sample_ns)?;
    writeln!(out, "{SAMPLES}")?;
    for s in samples {
        write!(out, "{} {} {} {}", s.ts_ns, s.vcpu, mode_word(s.mode), stop_word(s.stop))?;
        for pc in &s.pcs {
            write!(out, " {pc:x}")?;
        }
        writeln!(out)?;
    }
    Ok(())
}

fn num<T: std::str::FromStr>(key: &str, v: &str) -> Result<T, String> {
    v.parse().map_err(|_| format!("profile: {key} is not a number: {v:?}"))
}

/// Reads a file [`write()`] wrote. A line it can't read is an error naming it: a cut file loses
/// its last sample at most, which ends without a newline and is dropped.
pub fn parse(text: &str) -> Result<(Stats, Vec<Sample>), String> {
    let mut lines = text.split_inclusive('\n');
    if lines.next().map(str::trim_end) != Some(MAGIC) {
        return Err("not a simee VM profile (no `simee-vm-profile 1` header)".into());
    }
    let mut stats = Stats::default();
    let mut in_samples = false;
    let mut samples = Vec::new();
    for (i, raw) in lines.enumerate() {
        if !raw.ends_with('\n') {
            // The writer was cut off mid-line.
            break;
        }
        let line = raw.trim_end();
        if !in_samples {
            if line == SAMPLES {
                in_samples = true;
                continue;
            }
            let Some((key, value)) = line.split_once(' ') else { continue };
            match key {
                "requested_hz" => stats.requested_hz = num(key, value)?,
                "rate_hz" => stats.rate_hz = num(key, value)?,
                "vcpus" => stats.vcpus = num(key, value)?,
                "duration_ns" => stats.duration_ns = num(key, value)?,
                "rounds" => stats.rounds = num(key, value)?,
                "missed" => stats.missed = num(key, value)?,
                "slowed" => stats.slowed = num(key, value)?,
                "unreadable" => stats.unreadable = num(key, value)?,
                "dropped" => stats.dropped = num(key, value)?,
                "overhead" => stats.overhead = num(key, value)?,
                "per_sample_ns" => stats.per_sample_ns = num(key, value)?,
                _ => {}
            }
            continue;
        }
        let bad = || format!("profile: line {} is not a sample: {line:?}", i + 2);
        let mut f = line.split(' ');
        let ts_ns = f.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
        let vcpu = f.next().and_then(|v| v.parse().ok()).ok_or_else(bad)?;
        let mode = match f.next() {
            Some("k") => Mode::Kernel,
            Some("u") => Mode::User,
            Some("i") => Mode::Idle,
            _ => return Err(bad()),
        };
        let stop = match f.next() {
            Some("end") => Stop::End,
            Some("depth") => Stop::Depth,
            Some("unmapped") => Stop::Unmapped,
            Some("bad") => Stop::BadFrame,
            Some("none") => Stop::NotWalked,
            _ => return Err(bad()),
        };
        let pcs = f.map(|v| u64::from_str_radix(v, 16).map_err(|_| bad())).collect::<Result<Vec<_>, _>>()?;
        samples.push(Sample { ts_ns, vcpu, mode, pcs, stop });
    }
    if !in_samples {
        return Err("profile: no samples section (the file was cut off before its samples)".into());
    }
    Ok((stats, samples))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stats() -> Stats {
        Stats {
            requested_hz: 1000,
            rate_hz: 500.0,
            vcpus: 2,
            duration_ns: 10_000_000_000,
            rounds: 7000,
            missed: 3,
            slowed: 1,
            unreadable: 2,
            dropped: 0,
            overhead: 0.0125,
            per_sample_ns: 4200,
        }
    }

    fn samples() -> Vec<Sample> {
        vec![
            Sample { ts_ns: 5, vcpu: 0, mode: Mode::Kernel, pcs: vec![0xffff_ffc0_0801_0000, 0xffff_ffc0_0801_0104], stop: Stop::End },
            Sample { ts_ns: 6, vcpu: 1, mode: Mode::User, pcs: vec![0x7000_0010], stop: Stop::Unmapped },
            Sample { ts_ns: 7, vcpu: 1, mode: Mode::Idle, pcs: vec![], stop: Stop::NotWalked },
            Sample { ts_ns: 8, vcpu: 0, mode: Mode::Kernel, pcs: vec![1], stop: Stop::Depth },
            Sample { ts_ns: 9, vcpu: 0, mode: Mode::Kernel, pcs: vec![2], stop: Stop::BadFrame },
        ]
    }

    #[test]
    fn a_profile_reads_back_as_written() {
        let text = write(&stats(), &samples());
        assert!(text.starts_with("simee-vm-profile 1\nrequested_hz 1000\n"), "{text}");
        assert!(text.contains("\n7 1 i none\n"), "{text}");
        assert_eq!(parse(&text).expect("parse"), (stats(), samples()));
    }

    #[test]
    fn unknown_keys_are_skipped_and_a_cut_last_line_is_dropped() {
        let text = write(&stats(), &samples()).replace("rounds 7000\n", "rounds 7000\nfuture_key 12\n");
        let cut = &text[..text.len() - 3];
        let (s, read) = parse(cut).expect("parse");
        assert_eq!(s, stats());
        assert_eq!(read, samples()[..4]);
    }

    #[test]
    fn foreign_and_damaged_files_are_errors_that_say_so() {
        assert!(parse("hello\n").expect_err("foreign").contains("not a simee VM profile"));
        assert!(parse("simee-vm-profile 1\nrate_hz 1\n").expect_err("cut").contains("no samples section"));
        assert!(parse("simee-vm-profile 1\nrounds many\nsamples\n").expect_err("bad number").contains("rounds"));
        let e = parse("simee-vm-profile 1\nsamples\n1 0 x end 10\n").expect_err("bad mode");
        assert!(e.contains("line 3"), "{e}");
        assert!(parse("simee-vm-profile 1\nsamples\n1 0 k end zz\n").is_err());
        assert_eq!(parse("simee-vm-profile 1\nsamples\n").expect("empty").1, []);
    }
}
