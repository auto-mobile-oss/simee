//! `x86-diff`: cases on a real CPU, against itself or simee's interpreter.
//!
//! ```text
//! x86-diff run [--with kvm|interpreter] [--cases N] [--seconds N] [--groups integer,sse] [--modes 64,32,16]
//!              [--only FORM] [--seed N] [--shard K/N] [--threads N] [--failures N]
//! x86-diff case '64 user code=4801c8 rax=1'
//! x86-diff cases FILE
//! x86-diff exits [--groups ...] [--modes ...]
//! ```

use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use emu_x86dec::Mode;
use simee_emu_x86diff::campaign::Plan;
use simee_emu_x86diff::forms::Group;

fn main() -> ExitCode {
    // The first few panics are enough: each is a difference in the report too.
    let usual = std::panic::take_hook();
    let told = AtomicUsize::new(0);
    std::panic::set_hook(Box::new(move |panic| {
        if told.fetch_add(1, Ordering::Relaxed) < 20 {
            usual(panic);
        }
    }));
    let mut args = std::env::args().skip(1);
    let command = args.next().unwrap_or_default();
    let rest: Vec<String> = args.collect();
    let result = match command.as_str() {
        "run" => options(&rest).and_then(|(plan, with)| real::run(&plan, &with)),
        "exits" => options(&rest).and_then(|(plan, _)| real::exits(&plan)),
        "case" => real::case(&rest.join(" ")),
        "cases" => cases(&rest),
        _ => Err("x86-diff run | case '...' | exits: src/main.rs has the options".into()),
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("x86-diff: {e}");
            ExitCode::from(2)
        }
    }
}

/// Every line of a file that is neither empty nor a comment.
fn cases(files: &[String]) -> Result<bool, String> {
    let mut same = true;
    for file in files {
        let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
        for line in text.lines().filter(|l| !l.is_empty() && !l.starts_with('#')) {
            println!("{line}");
            same &= real::case(line).map_err(|e| format!("{line}: {e}"))?;
        }
    }
    Ok(same)
}

fn options(args: &[String]) -> Result<(Plan, String), String> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let mut plan = Plan { threads, ..Plan::default() };
    let mut with = "kvm".to_string();
    let mut args = args.iter();
    while let Some(name) = args.next() {
        let value = args.next().ok_or_else(|| format!("{name} needs a value"))?;
        let number = || value.parse::<u64>().map_err(|e| format!("{name} {value}: {e}"));
        match name.as_str() {
            "--with" => with.clone_from(value),
            "--cases" => plan.cases = number()?,
            "--seconds" => plan.limit = Some(Duration::from_secs(number()?)),
            "--seed" => plan.seed = number()?,
            "--threads" => plan.threads = number()? as usize,
            "--failures" => plan.failures = number()? as usize,
            "--only" => plan.only = Some(value.clone()),
            "--shard" => {
                let (k, n) = value.split_once('/').ok_or("--shard takes K/N")?;
                let part = |s: &str| s.parse::<usize>().map_err(|e| format!("--shard {value}: {e}"));
                plan.shard = (part(k)?, part(n)?);
                if plan.shard.0 >= plan.shard.1 {
                    return Err(format!("--shard {value}: there are parts 0/N to N-1/N"));
                }
            }
            "--groups" => {
                let find = |s: &str| Group::ALL.into_iter().find(|g| g.name() == s).ok_or_else(|| format!("no group {s}"));
                plan.groups = value.split(',').map(find).collect::<Result<_, _>>()?;
            }
            "--modes" => {
                let find = |s: &str| [Mode::Bits64, Mode::Bits32, Mode::Bits16].into_iter().find(|m| m.bits().to_string() == s);
                plan.modes = value.split(',').map(|s| find(s).ok_or_else(|| format!("no mode {s}"))).collect::<Result<_, _>>()?;
            }
            _ => return Err(format!("no option {name}")),
        }
    }
    Ok((plan, with))
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod real {
    use std::collections::BTreeMap;

    use simee_emu_x86diff::campaign::{self, Plan, case_seed, covered};
    use simee_emu_x86diff::case::Case;
    use simee_emu_x86diff::compare::compare;
    use simee_emu_x86diff::disassemble::listing;
    use simee_emu_x86diff::engine::Engine;
    use simee_emu_x86diff::generate::Generator;
    use simee_emu_x86diff::interpreter::Interpreter;
    use simee_emu_x86diff::kvm::{Kvm, host_cpu, is_amd};
    use simee_emu_x86diff::leeway::{amd_cut, amd_itself, intel_cut, leeway, on_amd, pointers_cut};
    use simee_emu_x86diff::outcome::End;

    fn kvm() -> Result<Kvm, String> {
        Kvm::new().map_err(|e| e.to_string())
    }

    pub fn run(plan: &Plan, with: &str) -> Result<bool, String> {
        println!("{}; seed {}, {} cases a form, {} threads", host_cpu(), plan.seed, plan.cases, plan.threads);
        let first = kvm()?;
        let bits = first.physical_bits;
        if !first.counts() {
            println!("this kernel doesn't count what KVM emulates (KVM_GET_STATS_FD): such cases aren't told apart");
        }
        drop(first);
        let real = || kvm().map(|k| Box::new(k) as Box<dyn Engine>);
        let interpreter = move || Ok(Box::new(Interpreter::new(bits).on_amd(is_amd())) as Box<dyn Engine>);
        let report = match with {
            "kvm" if is_amd() => campaign::run(&Plan { cut: pointers_cut, ..plan.clone() }, &real, &real, &amd_itself)?,
            "kvm" => campaign::run(plan, &real, &real, &campaign::all)?,
            "interpreter" if is_amd() => campaign::run(&Plan { cut: amd_cut, ..plan.clone() }, &real, &interpreter, &on_amd)?,
            "interpreter" => campaign::run(&Plan { cut: intel_cut, ..plan.clone() }, &real, &interpreter, &leeway)?,
            _ => return Err(format!("no engine {with}")),
        };
        println!("{report}");
        Ok(report.passed())
    }

    pub fn case(text: &str) -> Result<bool, String> {
        let case: Case = text.parse()?;
        let mut kvm = kvm()?;
        let mut interpreter = Interpreter::new(kvm.physical_bits).on_amd(is_amd());
        print!("{}", listing(&case));
        // The host may not have run the vCPU in the time it had.
        let runs = (0..5).map(|_| kvm.alone(&case));
        let last = runs.reduce(|a, b| if a.0.end == End::Hang { b } else { a });
        let (real, counters) = last.ok_or("no run")?;
        println!("{}: {real}", kvm.name());
        if let Some(c) = counters {
            println!("  {} exits, {} instructions emulated by KVM", c.exits, c.emulated);
        }
        let ours = interpreter.run_one(&case);
        println!("{}: {ours}", interpreter.name());
        let differences = compare(&case, &real, &ours);
        differences.iter().for_each(|d| println!("  {d}"));
        if real.emulated && !real.is_undefined() {
            println!("  KVM ran an instruction of it: this isn't the CPU's answer");
            return Ok(true);
        }
        let known = if is_amd() { on_amd(&case, &real, &ours, &differences) } else { leeway(&case, &real, &ours, &differences) };
        if let Some(why) = known.as_ref().filter(|_| !differences.is_empty()) {
            println!("  known: {why}");
        }
        Ok(differences.is_empty() || known.is_some())
    }

    /// Which forms leave the guest, and which of those KVM runs in software.
    pub fn exits(plan: &Plan) -> Result<bool, String> {
        let mut kvm = kvm()?;
        println!("{}", host_cpu());
        if covered(plan).is_empty() {
            return Err("the plan has no case of any form".into());
        }
        let plain: Case = "64 user code=90".parse()?;
        let mut least = |case: &Case| {
            let mut runs = (0..4).filter_map(|_| {
                let (outcome, counters) = kvm.alone(case);
                counters.map(|c| (c, outcome.end))
            });
            let first = runs.next()?;
            // An interrupt of the host's is an exit too: the least of a few runs is the instruction's own.
            Some(runs.fold(first, |a, b| if b.0.exits < a.0.exits { b } else { a }))
        };
        let Some((base, _)) = least(&plain) else { return Err("this kernel doesn't count exits (KVM_GET_STATS_FD)".into()) };
        println!("a nop: {} exits", base.exits);
        let mut found: BTreeMap<String, (u64, u64, u64, String)> = BTreeMap::new();
        for &mode in &plan.modes {
            let generator = Generator::new(mode, &plan.groups);
            for (_, form) in covered(&Plan { modes: vec![mode], ..plan.clone() }) {
                let single = (0..400).filter_map(|n| generator.case(form, case_seed(plan.seed, mode, form, n)));
                for case in single.filter(|c| c.instructions().len() == 1).take(12) {
                    let Some((c, end)) = least(&case) else { continue };
                    let (exits, emulated) = (c.exits.saturating_sub(base.exits), c.emulated.saturating_sub(base.emulated));
                    if exits == 0 && emulated == 0 {
                        continue;
                    }
                    let how = match end {
                        End::Vector { vector: 3, .. } => "ran".to_string(),
                        End::Vector { vector, .. } => format!("vector {vector}"),
                        other => format!("{other:?}"),
                    };
                    let entry = found.entry(format!("{form:?} {} {how}", mode.bits())).or_insert((0, 0, 0, case.to_string()));
                    *entry = (entry.0 + 1, entry.1.max(exits), entry.2.max(emulated), std::mem::take(&mut entry.3));
                }
            }
        }
        println!("form, mode and end\tcases of 12\tmost exits\tmost emulated\tone case");
        for (name, (cases, exits, emulated, case)) in &found {
            println!("{name}\t{cases}\t{exits}\t{emulated}\t{case}");
        }
        Ok(true)
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
mod real {
    use simee_emu_x86diff::campaign::Plan;
    use simee_emu_x86diff::case::Case;
    use simee_emu_x86diff::disassemble::listing;
    use simee_emu_x86diff::engine::Engine;
    use simee_emu_x86diff::interpreter::Interpreter;

    const NONE: &str = "the real CPU needs x86-64 Linux with /dev/kvm";

    pub fn run(_: &Plan, _: &str) -> Result<bool, String> {
        Err(NONE.into())
    }

    pub fn exits(_: &Plan) -> Result<bool, String> {
        Err(NONE.into())
    }

    /// Without a real CPU, what the interpreter does.
    pub fn case(text: &str) -> Result<bool, String> {
        let case: Case = text.parse()?;
        print!("{}", listing(&case));
        let mut interpreter = Interpreter::new(40);
        println!("{}: {}", interpreter.name(), interpreter.run_one(&case));
        Ok(true)
    }
}
