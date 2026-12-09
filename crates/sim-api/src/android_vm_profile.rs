//! `profile_vm` on Android (#186): a whole-system profile sampled from the hypervisor. emu kicks
//! every vCPU out of the guest at the rate asked for, walks each one's frame-pointer chain
//! through the guest's page tables while it is stopped, and writes the raw stacks to the AVD's
//! state directory (`sim_android::vm_profile`, `sim_trace::profile::raw`). This symbolizes them
//! with the guest kernel's kallsyms (read over adb as root) and writes the folded stacks (a
//! flame graph's input) and a Perfetto trace beside them. Nothing runs in the guest while it
//! samples. Design: docs/research/vm-profiler.md.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sim_android::{Android, Device};
use sim_trace::profile::folded::{Shares, folded};
use sim_trace::profile::kallsyms::Kallsyms;
use sim_trace::profile::raw::{self, Stats};
use sim_trace::profile::symbolize::{Kind, Symbolizer};
use sim_trace::profile::{Mode, Sample, trace};

/// The window and rate when not given, and their bounds (emu's console's own).
const DEFAULT_SECONDS: u64 = 10;
const MAX_SECONDS: u64 = 600;
const DEFAULT_RATE_HZ: u64 = 1000;
const MIN_RATE_HZ: u64 = 10;
const MAX_RATE_HZ: u64 = 10_000;
/// How many leaf functions `top` lists.
const TOP: usize = 20;

/// What a call asks for, read before the device is.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Options {
    pub(crate) seconds: u64,
    pub(crate) rate_hz: u32,
}

fn whole(p: &Value, name: &str, default: u64, lo: u64, hi: u64) -> Result<u64, String> {
    match p.get(name) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => v.as_u64().filter(|n| (lo..=hi).contains(n)).ok_or_else(|| format!("{name} must be a whole number from {lo} to {hi}")),
    }
}

/// `seconds` (1 to 600) and `rate` (10 to 10,000 Hz).
pub(crate) fn options(p: &Value) -> Result<Options, String> {
    let seconds = whole(p, "seconds", DEFAULT_SECONDS, 1, MAX_SECONDS)?;
    let rate_hz = whole(p, "rate", DEFAULT_RATE_HZ, MIN_RATE_HZ, MAX_RATE_HZ)? as u32;
    Ok(Options { seconds, rate_hz })
}

/// `profile_vm {device, seconds?, rate?}` for a running Android device under simee's emu.
pub fn call(android: &Android, d: &Device, p: &Value) -> Result<Value, String> {
    let Options { seconds, rate_hz } = options(p)?;
    // The symbols first: a profile that can't be named is still taken, and says why.
    let kallsyms = d.adb(android).and_then(|a| a.kallsyms()).and_then(|text| Kallsyms::parse(&text));
    let captured = d.vm_profile(rate_hz, Duration::from_secs(seconds))?;
    let (stats, samples) = raw::parse(&captured.text)?;
    let (kernel, kernel_why) = match kallsyms {
        Ok(k) => (Some(k), None),
        Err(why) => (None, Some(why)),
    };
    let symbolizer = Symbolizer::new(kernel);
    let out = Outputs::beside(&captured.path);
    std::fs::write(&out.folded, folded(&samples, &symbolizer)).map_err(|e| format!("writing {}: {e}", out.folded.display()))?;
    std::fs::write(&out.trace, trace::write(&samples, &symbolizer, |_| trace::Owner::default()))
        .map_err(|e| format!("writing {}: {e}", out.trace.display()))?;
    Ok(report(&stats, &samples, &symbolizer, &captured.path, &out, kernel_why.as_deref()))
}

/// Where the symbolized outputs go: beside emu's raw file.
pub(crate) struct Outputs {
    pub(crate) folded: PathBuf,
    pub(crate) trace: PathBuf,
}

impl Outputs {
    pub(crate) fn beside(raw: &Path) -> Outputs {
        Outputs { folded: raw.with_extension("folded"), trace: raw.with_extension("perfetto-trace") }
    }
}

/// The busy samples' leaf functions, most sampled first.
fn top(samples: &[Sample], symbolizer: &Symbolizer, busy: u64) -> Vec<Value> {
    let mut counts: HashMap<(Arc<str>, Kind), u64> = HashMap::new();
    for s in samples.iter().filter(|s| s.mode != Mode::Idle) {
        let Some(&pc) = s.pcs.first() else { continue };
        let f = symbolizer.frame(pc, false);
        *counts.entry((f.name, f.kind)).or_default() += 1;
    }
    let mut v: Vec<_> = counts.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.0.cmp(&b.0.0)));
    v.into_iter()
        .take(TOP)
        .map(|((name, kind), n)| {
            let kind = match kind {
                Kind::Kernel => "kernel",
                Kind::Native => "native",
                Kind::Jit => "jit",
                Kind::Unknown => "unknown",
            };
            json!({"function": &*name, "kind": kind, "samples": n, "share_of_busy": share(n, busy)})
        })
        .collect()
}

fn share(n: u64, of: u64) -> f64 {
    if of == 0 { 0.0 } else { (n as f64 / of as f64 * 10_000.0).round() / 10_000.0 }
}

pub(crate) fn report(
    stats: &Stats,
    samples: &[Sample],
    symbolizer: &Symbolizer,
    raw_path: &Path,
    out: &Outputs,
    kernel_why: Option<&str>,
) -> Value {
    let shares = Shares::of(samples);
    let busy = shares.kernel + shares.user;
    let mut limits = vec![
        "user-space frames are `[unknown]`: a sample isn't tied to its process's mappings yet (TTBR0's ASID to /proc/<pid>/maps), \
         so native libraries and JIT code are not named; the kernel's share and its functions are"
            .to_owned(),
        "frame pointers only: code built without them ends its stack early (a `[truncated]` root in the folded stacks), and a \
         leaf function without a frame record of its own hides its caller"
            .to_owned(),
        "sample times are nanoseconds on emu's monotonic clock from its start, not the guest's boot clock: the trace doesn't \
         line up with an on-device one"
            .to_owned(),
    ];
    if let Some(why) = kernel_why {
        limits.push(format!("kernel frames are `[unknown]`: {why}"));
    }
    json!({
        "platform": "android",
        "requested_hz": stats.requested_hz,
        "rate_hz": stats.rate_hz,
        "duration_ms": stats.duration_ns / 1_000_000,
        "vcpus": stats.vcpus,
        "rounds": stats.rounds,
        "missed_rounds": stats.missed,
        "slowed": stats.slowed,
        "unreadable": stats.unreadable,
        "dropped": stats.dropped,
        "samples": samples.len(),
        "overhead": {"fraction": stats.overhead, "per_sample_ns": stats.per_sample_ns},
        "shares": {
            "kernel": shares.kernel,
            "user": shares.user,
            "idle": shares.idle,
            "kernel_of_busy": (shares.kernel_of_busy() * 10_000.0).round() / 10_000.0,
        },
        "kernel_symbols": kernel_why.is_none(),
        "top": top(samples, symbolizer, busy),
        "raw": raw_path,
        "folded": out.folded,
        "trace": out.trace,
        "limits": limits,
    })
}

#[cfg(test)]
mod tests {
    use sim_trace::profile::Stop;

    use super::*;

    #[test]
    fn options_default_and_bound_the_window_and_rate() {
        assert_eq!(options(&json!({})), Ok(Options { seconds: 10, rate_hz: 1000 }));
        assert_eq!(options(&json!({"seconds": 3, "rate": 250})), Ok(Options { seconds: 3, rate_hz: 250 }));
        assert_eq!(options(&json!({"seconds": null, "rate": null})), Ok(Options { seconds: 10, rate_hz: 1000 }));
        for (p, says) in [
            (json!({"seconds": 0}), "seconds must be a whole number from 1 to 600"),
            (json!({"seconds": 601}), "seconds must be"),
            (json!({"seconds": 1.5}), "seconds must be"),
            (json!({"rate": 5}), "rate must be a whole number from 10 to 10000"),
            (json!({"rate": "fast"}), "rate must be"),
        ] {
            assert!(options(&p).expect_err("refused").starts_with(says), "{p}");
        }
    }

    const KERNEL: &str =
        "ffffffc008000000 T _text\nffffffc008010000 T __arch_clear_user\nffffffc008010100 T el0_svc\nffffffc008011000 T _etext\n";

    fn samples() -> Vec<Sample> {
        let k = |pcs: Vec<u64>| Sample { ts_ns: 0, vcpu: 0, mode: Mode::Kernel, pcs, stop: Stop::End };
        let mut v = vec![k(vec![0xffff_ffc0_0801_0010, 0xffff_ffc0_0801_0108]); 3];
        v.push(Sample { ts_ns: 1, vcpu: 1, mode: Mode::User, pcs: vec![0x7000_0010], stop: Stop::End });
        v.push(Sample { ts_ns: 2, vcpu: 2, mode: Mode::Idle, pcs: vec![], stop: Stop::NotWalked });
        v
    }

    #[test]
    fn a_report_names_the_hot_kernel_function_and_the_kernels_share() {
        let symbolizer = Symbolizer::new(Some(Kallsyms::parse(KERNEL).expect("kallsyms")));
        let stats =
            Stats { requested_hz: 1000, rate_hz: 1000.0, vcpus: 3, rounds: 2, overhead: 0.0004, per_sample_ns: 400, ..Stats::default() };
        let raw_path = Path::new("/avd/simee/profile-1-0.samples");
        let out = Outputs::beside(raw_path);
        assert_eq!(out.folded, Path::new("/avd/simee/profile-1-0.folded"));
        assert_eq!(out.trace, Path::new("/avd/simee/profile-1-0.perfetto-trace"));
        let r = report(&stats, &samples(), &symbolizer, raw_path, &out, None);
        assert_eq!(r["top"][0], json!({"function": "__arch_clear_user", "kind": "kernel", "samples": 3, "share_of_busy": 0.75}));
        assert_eq!(r["top"][1]["function"], "[unknown]");
        assert_eq!(r["shares"], json!({"kernel": 3, "user": 1, "idle": 1, "kernel_of_busy": 0.75}));
        assert_eq!(
            (r["kernel_symbols"].as_bool(), r["samples"].as_u64(), r["overhead"]["per_sample_ns"].as_u64()),
            (Some(true), Some(5), Some(400))
        );
        assert_eq!(r["limits"].as_array().map(Vec::len), Some(3));
        let folded = folded(&samples(), &symbolizer);
        assert!(folded.contains("el0_svc_[k];__arch_clear_user_[k] 3\n"), "{folded}");
    }

    #[test]
    fn without_kernel_symbols_the_report_says_why() {
        let symbolizer = Symbolizer::new(None);
        let raw_path = Path::new("/p.samples");
        let r = report(&Stats::default(), &samples(), &symbolizer, raw_path, &Outputs::beside(raw_path), Some("no root"));
        assert_eq!(r["kernel_symbols"], false);
        assert_eq!(r["top"][0]["kind"], "unknown");
        assert!(r["limits"][3].as_str().is_some_and(|l| l.ends_with("no root")), "{}", r["limits"]);
    }
}
