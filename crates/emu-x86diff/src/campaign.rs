//! Runs many cases of every form on two engines, on several threads, and shrinks what differs.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emu_x86dec::{Form, Mode};

use crate::case::Case;
use crate::compare::{Difference, PANIC, compare};
use crate::disassemble::listing;
use crate::engine::Engine;
use crate::forms::{self, Group};
use crate::generate::{Generator, group_of, never_made};
use crate::outcome::{End, Outcome};
use crate::rng::Rng;
use crate::shrink::shrink;
use crate::undefined;

#[derive(Clone, Debug)]
pub struct Plan {
    pub modes: Vec<Mode>,
    pub groups: Vec<Group>,
    /// Only forms whose names contain this.
    pub only: Option<String>,
    /// Cases of each form in each mode.
    pub cases: u64,
    pub seed: u64,
    /// This part of the forms, of so many.
    pub shard: (usize, usize),
    pub threads: usize,
    /// Stop taking new forms after this.
    pub limit: Option<Duration>,
    /// Differences to shrink for each form in each mode; the form is left after as many.
    pub failures: usize,
    /// Where to cut a case short for this pair of engines.
    pub cut: Cut,
}

/// How many of a case's instructions two engines can be compared on, when not all, and why.
pub type Cut = fn(&Case) -> Option<(usize, &'static str)>;

/// `case` cut to where `cut` says, and why; as it is when that is everything.
fn shortened(case: Case, cut: Cut) -> (Case, Option<&'static str>) {
    let Some((left, why)) = cut(&case) else { return (case, None) };
    let end = case.instructions().get(left).map_or(case.code.len(), |i| (i.pc() - case.at) as usize);
    (Case { code: case.code[..end].to_vec(), ..case }, Some(why))
}

impl Default for Plan {
    fn default() -> Plan {
        Plan {
            modes: vec![Mode::Bits64, Mode::Bits32, Mode::Bits16],
            groups: Group::ALL.to_vec(),
            only: None,
            cases: 100,
            seed: 1,
            shard: (0, 1),
            threads: 1,
            limit: None,
            failures: 3,
            cut: |_| None,
        }
    }
}

/// A difference, with everything needed to see it again.
#[derive(Clone, Debug)]
pub struct Failure {
    pub form: Form,
    pub mode: Mode,
    /// [`Generator::case`]'s.
    pub seed: u64,
    pub original: Case,
    pub case: Case,
    pub differences: Vec<Difference>,
    pub first: Outcome,
    pub second: Outcome,
    /// What it shrank to came out alike the last time, and this is what the case did the first time.
    pub once: bool,
}

impl Failure {
    /// The instruction to blame, which is the last left, and what it got wrong.
    pub fn kind(&self) -> String {
        let to_blame = self.case.instructions().last().map(|i| i.form());
        let name = to_blame.map_or_else(|| "nothing".into(), |f| format!("{f:?}"));
        let first = self.differences.first().map_or("nothing", |d| d.what.as_str());
        let vector = |o: &Outcome| end_name(&o.end);
        let ends = if first == "end" { format!(": {} and {}", vector(&self.first), vector(&self.second)) } else { String::new() };
        format!("{name}, {first}{ends}")
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "{:?} in {}-bit code, seed {:#x}", self.form, self.mode.bits(), self.seed)?;
        writeln!(f, "  {}", self.case)?;
        write!(f, "{}", listing(&self.case))?;
        for d in &self.differences {
            writeln!(f, "  {d}")?;
        }
        writeln!(f, "  first:  {}", self.first)?;
        writeln!(f, "  second: {}", self.second)?;
        if self.once {
            writeln!(f, "  it didn't happen again")?;
        }
        if self.original != self.case {
            writeln!(f, "  shrunk from {}", self.original)?;
        }
        Ok(())
    }
}

#[derive(Debug, Default)]
pub struct Report {
    pub forms: usize,
    /// Forms the limit left no time for.
    pub not_reached: usize,
    /// Cases run.
    pub cases: u64,
    /// Those of them that were compared in full: neither excused, nor emulated, nor without an answer.
    pub compared: u64,
    /// Cases whose differences the manuals leave to each CPU, by why, and those cut short.
    pub skipped: BTreeMap<String, u64>,
    /// Cases an engine is known not to run ([`forms::cannot_run`]), by form and why.
    pub unsupported: BTreeMap<String, u64>,
    /// The same for a reason nobody listed: these fail the run.
    pub unanswered: BTreeMap<String, u64>,
    /// The first case of each of those, with the reason in full.
    pub silent: BTreeMap<String, (String, Case)>,
    /// Cases with an instruction that KVM ran in software, by form: whether they agree says nothing of the CPU.
    pub emulated: BTreeMap<String, u64>,
    /// Those of them that differ.
    pub emulated_differs: BTreeMap<String, u64>,
    /// Forms that no case compares by nature, with why.
    pub never: Vec<String>,
    /// Forms covered of which no case was compared and nothing says why it can't be: these fail the run.
    pub missed: Vec<String>,
    pub failures: Vec<Failure>,
    /// How the first engine's cases ended, by vector.
    pub ends: BTreeMap<String, u64>,
    /// Time in each thread added up: making cases, running them on each engine, and comparing.
    pub spent: [Duration; 4],
    pub elapsed: Duration,
}

impl Report {
    /// Whether the engines agreed, and it was worth asking: every form covered was compared, or can't be.
    pub fn passed(&self) -> bool {
        self.failures.is_empty() && self.unanswered.is_empty() && self.missed.is_empty() && self.compared > 0
    }

    fn add(&mut self, other: Report) {
        self.forms += other.forms;
        self.cases += other.cases;
        self.compared += other.compared;
        self.failures.extend(other.failures);
        self.never.extend(other.never);
        self.missed.extend(other.missed);
        for (what, first) in other.silent {
            self.silent.entry(what).or_insert(first);
        }
        for (mine, theirs) in [
            (&mut self.skipped, other.skipped),
            (&mut self.unsupported, other.unsupported),
            (&mut self.unanswered, other.unanswered),
            (&mut self.emulated, other.emulated),
            (&mut self.emulated_differs, other.emulated_differs),
            (&mut self.ends, other.ends),
        ] {
            for (what, n) in theirs {
                *mine.entry(what).or_default() += n;
            }
        }
        self.spent.iter_mut().zip(other.spent).for_each(|(a, b)| *a += b);
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // One mistake shows in many forms' cases: a few of each kind are enough to read.
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        for failure in &self.failures {
            let n = kinds.entry(failure.kind()).or_default();
            *n += 1;
            if *n <= 3 {
                writeln!(f, "{failure}")?;
            }
        }
        for (kind, n) in &kinds {
            writeln!(f, "{n} of {kind}")?;
        }
        let seconds = self.elapsed.as_secs_f64();
        let rate = self.cases as f64 / seconds.max(1e-9);
        writeln!(f, "{} cases of {} forms in {seconds:.1} s, {rate:.0} a second", self.cases, self.forms)?;
        writeln!(f, "{} compared in full", self.compared)?;
        let [make, first, second, comparing] = self.spent.map(|d| d.as_secs_f64());
        writeln!(f, "thread seconds: making {make:.1}, first engine {first:.1}, second {second:.1}, comparing {comparing:.1}")?;
        if self.not_reached > 0 {
            writeln!(f, "{} forms not reached in the time given", self.not_reached)?;
        }
        let list = |map: &BTreeMap<String, u64>| map.iter().map(|(k, n)| format!("{k}: {n}")).collect::<Vec<_>>().join(", ");
        writeln!(f, "ended with {}", list(&self.ends))?;
        for (what, cases) in [
            ("left to each CPU", &self.skipped),
            ("known not to run", &self.unsupported),
            ("emulated by KVM, not compared", &self.emulated),
            ("emulated by KVM, and not alike", &self.emulated_differs),
            ("NO ANSWER, for no known reason", &self.unanswered),
        ] {
            if !cases.is_empty() {
                writeln!(f, "{what}: {}", list(cases))?;
            }
        }
        for (why, case) in self.silent.values() {
            write!(f, "{why}, as in\n  {case}\n{}", listing(case))?;
        }
        for (what, forms) in [("never compared", &self.never), ("NOTHING COMPARED of", &self.missed)] {
            if !forms.is_empty() {
                writeln!(f, "{what}: {}", forms.join(", "))?;
            }
        }
        write!(f, "{} differences: {}", self.failures.len(), if self.passed() { "passed" } else { "FAILED" })
    }
}

/// More parts than there are forms: a shard of so many is one form.
const ALONE: usize = 1_000_000;

/// The forms a plan covers, in an order that shards and seeds don't change.
pub fn covered(plan: &Plan) -> Vec<(Mode, Form)> {
    let mut all = Vec::new();
    for &mode in &plan.modes {
        for &form in forms::forms(mode).keys() {
            let named = plan.only.as_ref().is_none_or(|part| format!("{form:?}").contains(part.as_str()));
            if named && group_of(form).is_some_and(|g| plan.groups.contains(&g)) {
                all.push((mode, form));
            }
        }
    }
    let (n, of) = plan.shard;
    all.into_iter().skip(n).step_by(of.max(1)).collect()
}

/// Why a case has no answer to compare, for a pair of engines: a known difference between CPUs, say.
pub type Skip = dyn Fn(&Case, &Outcome, &Outcome, &[Difference]) -> Option<String> + Sync;
pub type Make = dyn Fn() -> Result<Box<dyn Engine>, String> + Sync;

/// Runs the plan; `first` is the real CPU, where there is one. An engine that can't be made or no longer answers is an
/// error, and so is a plan of nothing.
pub fn run(plan: &Plan, first: &Make, second: &Make, skip: &Skip) -> Result<Report, String> {
    let work = covered(plan);
    if work.is_empty() || plan.cases == 0 {
        return Err("the plan has no case of any form".into());
    }
    let stop = AtomicBool::new(false);
    let next = AtomicUsize::new(0);
    let start = Instant::now();
    let total = Mutex::new(Report::default());
    let generators: Vec<(Mode, Generator)> = plan.modes.iter().map(|&m| (m, Generator::new(m, &plan.groups))).collect();
    let worker = || -> Result<(), String> {
        let (mut a, mut b) = (first()?, second()?);
        loop {
            if stop.load(Ordering::Relaxed) || plan.limit.is_some_and(|limit| start.elapsed() > limit) {
                return Ok(());
            }
            let at = next.fetch_add(1, Ordering::Relaxed);
            let Some(&(mode, form)) = work.get(at) else { return Ok(()) };
            // These options and the plan's groups and modes give this form alone.
            let place = format!("--seed {} --shard {}/{ALONE}", plan.seed, plan.shard.0 + at * plan.shard.1.max(1));
            let Some((_, generator)) = generators.iter().find(|(m, _)| *m == mode) else { continue };
            let report = one_form(plan, &place, generator, mode, form, a.as_mut(), b.as_mut(), skip)?;
            total.lock().unwrap_or_else(|e| e.into_inner()).add(report);
        }
    };
    let worker = || worker().inspect_err(|_| stop.store(true, Ordering::Relaxed));
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..plan.threads.max(1)).map(|_| scope.spawn(worker)).collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("a thread panicked".into()))).collect()
    });
    results.into_iter().collect::<Result<(), String>>()?;
    let mut report = total.into_inner().unwrap_or_else(|e| e.into_inner());
    report.not_reached = work.len().saturating_sub(next.load(Ordering::Relaxed).min(work.len()));
    report.elapsed = start.elapsed();
    report.never.sort();
    report.missed.sort();
    report.failures.sort_by_key(|f| (format!("{:?}", f.form), f.mode.bits(), f.seed));
    Ok(report)
}

/// The seed of case `n` of a form.
pub fn case_seed(seed: u64, mode: Mode, form: Form, n: u64) -> u64 {
    Rng::derive(Rng::derive(seed, u64::from(mode.bits()) << 32 | form as u64), n)
}

fn end_name(end: &End) -> String {
    match end {
        End::Vector { vector, .. } => format!("vector {vector}"),
        End::Unsupported(_) => "unsupported".into(),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// Why neither engine's answer says anything, if so.
fn no_answer(a: &Outcome, b: &Outcome) -> Option<String> {
    let why = |o: &Outcome| match &o.end {
        End::Unsupported(why) => Some(why.clone()),
        _ => None,
    };
    // Past the last slot KVM names the exit that such an access makes, and not whose address it was.
    let other = why(b).filter(|w| w == forms::OTHER_SLOTS);
    other.or_else(|| why(a)).or_else(|| why(b))
}

#[allow(clippy::too_many_arguments)]
fn one_form(
    plan: &Plan,
    place: &str,
    generator: &Generator,
    mode: Mode,
    form: Form,
    a: &mut dyn Engine,
    b: &mut dyn Engine,
    skip: &Skip,
) -> Result<Report, String> {
    const TOGETHER: u64 = 64;
    let mut report = Report { forms: 1, ..Report::default() };
    let name = format!("{form:?} in {}-bit code", mode.bits());
    if let Some(why) = never_made(mode, form) {
        report.never.push(format!("{name} ({why})"));
        return Ok(report);
    }
    let count = |map: &mut BTreeMap<String, u64>, what: String| *map.entry(what).or_default() += 1;
    // Whether a case of the form itself was compared, and why one couldn't be.
    let (mut seen, mut because) = (false, None);
    let mut n = 0;
    while n < plan.cases && report.failures.len() < plan.failures {
        let started = Instant::now();
        let some = n..plan.cases.min(n + TOGETHER);
        n = some.end;
        let seed = |n: u64| case_seed(plan.seed, mode, form, n);
        let whole = some.filter_map(|n| Some((n, generator.case(form, seed(n))?)));
        let mut numbers = Vec::new();
        let mut cases = Vec::new();
        for (number, case) in whole {
            let (case, cut) = shortened(case, plan.cut);
            if let Some(why) = cut {
                count(&mut report.skipped, why.into());
                because.get_or_insert(why.to_string());
            }
            if !case.code.is_empty() {
                numbers.push(number);
                cases.push(case);
            }
        }
        let made = Instant::now();
        a.begins(place, &numbers);
        b.begins(place, &numbers);
        let first = a.run(&cases);
        let between = Instant::now();
        let second = b.run(&cases);
        let ran = Instant::now();
        if let Some(why) = a.broken().or_else(|| b.broken()) {
            return Err(format!("{name}: an engine no longer answers: {why}"));
        }
        report.cases += cases.len() as u64;
        for (((case, number), x), y) in cases.iter().zip(numbers).zip(&first).zip(&second) {
            *report.ends.entry(end_name(&x.end)).or_default() += 1;
            let differences = compare(case, x, y);
            let panicked = differences.first().is_some_and(|d| d.what == PANIC);
            if !panicked && let Some(why) = no_answer(x, y) {
                let known = forms::cannot_run(&case.instructions(), &why);
                // KVM's own words after the first few are the instruction's bytes.
                let short = why.split(" (").next().unwrap_or_default();
                let what = format!("{form:?}: {short}");
                if known {
                    because.get_or_insert(short.into());
                } else {
                    report.silent.entry(what.clone()).or_insert_with(|| (why.clone(), case.clone()));
                }
                count(if known { &mut report.unsupported } else { &mut report.unanswered }, what);
                continue;
            }
            // Where the CPU found an invalid opcode KVM only looked at it: a difference there is one.
            if !panicked && (x.emulated || y.emulated) && (differences.is_empty() || !x.is_undefined()) {
                count(&mut report.emulated, format!("{form:?}"));
                if !differences.is_empty() {
                    count(&mut report.emulated_differs, format!("{form:?}"));
                }
                because.get_or_insert("KVM emulates it".into());
                continue;
            }
            if differences.is_empty() {
                report.compared += 1;
                seen = seen || case.instructions().iter().any(|i| i.form() == form);
                continue;
            }
            // What runs from here on is this one, whole or in part.
            a.begins(place, &[number]);
            b.begins(place, &[number]);
            // One of them may only have waited for the host's CPU.
            let hung = [x, y].iter().any(|o| o.end == End::Hang);
            if hung && !panicked && compare(case, &a.run_one(case), &b.run_one(case)).is_empty() {
                continue;
            }
            if !panicked && let Some(why) = skip(case, x, y, &differences) {
                count(&mut report.skipped, why);
                continue;
            }
            if report.failures.len() >= plan.failures {
                break;
            }
            report.failures.push(failure(form, mode, seed(number), case, &differences, [x, y], a, b, skip, plan.cut));
        }
        let parts = [made - started, between - made, ran - between, ran.elapsed()];
        report.spent.iter_mut().zip(parts).for_each(|(all, part)| *all += part);
    }
    match because {
        _ if seen || !report.failures.is_empty() => {}
        Some(why) => report.never.push(format!("{name} ({why})")),
        None => report.missed.push(name),
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn failure(
    form: Form,
    mode: Mode,
    seed: u64,
    original: &Case,
    differences: &[Difference],
    seen: [&Outcome; 2],
    a: &mut dyn Engine,
    b: &mut dyn Engine,
    skip: &Skip,
    cut: Cut,
) -> Failure {
    let mut both = |case: &Case| (a.run_one(case), b.run_one(case));
    let mut ask = |case: &Case| {
        // What is left out may have made another instruction of what follows.
        if cut(case).is_some() {
            return None;
        }
        let (x, y) = both(case);
        let differences = compare(case, &x, &y);
        if differences.first().is_some_and(|d| d.what == PANIC) {
            return Some(PANIC.to_string());
        }
        if no_answer(&x, &y).is_some() || (x.emulated || y.emulated) && !x.is_undefined() {
            return None;
        }
        let skipped = !differences.is_empty() && skip(case, &x, &y, &differences).is_some();
        differences.into_iter().next().filter(|_| !skipped).map(|d| d.what)
    };
    // The fewest instructions from the start that differ at all: the last of them is the one to blame, and
    // what it got wrong is what to hold on to. Later ones only make another difference of it.
    let ends = original.instructions().into_iter().map(|i| ((i.next_pc() - original.at) as usize).min(original.code.len()));
    let first = ends.map(|end| Case { code: original.code[..end].to_vec(), ..original.clone() });
    let found = first.into_iter().find_map(|case| ask(&case).map(|what| (case, what)));
    let (start, what) = found.unwrap_or_else(|| (original.clone(), differences[0].what.clone()));
    // Without a prefix an instruction may leave more undefined (BSWAP of 16 bits), which the rest of the case would use.
    let small = shrink(&start, |case| !undefined::is_used(&case.instructions()) && ask(case).is_some_and(|now| now == what));
    let (first, second) = both(&small);
    let again = compare(&small, &first, &second);
    let original = original.clone();
    if again.is_empty() {
        let ([first, second], case) = (seen.map(Outcome::clone), original.clone());
        return Failure { form, mode, seed, original, case, differences: differences.to_vec(), first, second, once: true };
    }
    Failure { form, mode, seed, original, case: small, differences: again, first, second, once: false }
}

/// Nothing is skipped.
pub fn all(_: &Case, _: &Outcome, _: &Outcome, _: &[Difference]) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use emu_x86cpu::rflags;
    use emu_x86dec::{Insn, Op, Operand};

    use super::*;
    use crate::engine::Planted;
    use crate::interpreter::Interpreter;

    fn model() -> Result<Box<dyn Engine>, String> {
        Ok(Box::new(Interpreter::new(40)))
    }

    fn plan(only: &str) -> Plan {
        let (modes, groups) = (vec![Mode::Bits64], vec![Group::Integer]);
        Plan { modes, groups, only: Some(only.into()), cases: 200, ..Plan::default() }
    }

    /// The interpreter against itself with `bug` in it.
    fn against(plan: &Plan, bug: fn(&Insn, &Case, &mut Outcome)) -> Report {
        let planted = move || Ok(Box::new(Planted { inner: Interpreter::new(40), bug }) as Box<dyn Engine>);
        run(plan, &model, &planted, &all).expect("both engines")
    }

    #[test]
    fn a_run_that_compares_every_form_passes() {
        let report = run(&plan("Add_"), &model, &model, &all).expect("both engines");
        assert!(report.passed(), "{report}");
        assert_eq!(report.compared, report.cases);
    }

    #[test]
    fn a_wrong_index_of_a_bit_scan_is_found() {
        for form in ["Bsf_r32_rm32", "Bsr_r64_rm64"] {
            let report = against(&plan(form), |insn, _, after| {
                if let (Op::Bsf | Op::Bsr, Some(Operand::Reg(r)), End::Vector { vector: 3, .. }) = (insn.op(), insn.operand(0), &after.end)
                    && after.rflags & rflags::ZF == 0
                {
                    after.gpr[r.full_register().number()] ^= 1;
                }
            });
            assert!(!report.failures.is_empty() && !report.passed(), "{form}: {report}");
            for failure in &report.failures {
                let insns = failure.case.instructions();
                assert!(insns.len() == 1 && matches!(insns[0].op(), Op::Bsf | Op::Bsr), "{failure}");
            }
        }
    }

    #[test]
    fn a_panic_of_an_engine_fails_the_run() {
        let report = against(&plan("Add_rm32_r32"), |insn, _, after| {
            if insn.op() == Op::Add {
                *after = Outcome::only(End::Panic("a mistake".into()));
            }
        });
        assert!(!report.passed() && report.failures.iter().all(|f| f.differences[0].what == PANIC), "{report}");
        assert!(!report.failures.is_empty());
    }

    #[test]
    fn an_answer_nobody_gives_fails_the_run_unless_it_is_listed() {
        let none = |insn: &Insn, _: &Case, after: &mut Outcome| {
            if insn.op() == Op::Bswap {
                *after = Outcome::only(End::Unsupported("nobody knows".into()));
            }
        };
        let report = against(&Plan { cases: 4, ..plan("Bswap_r64") }, none);
        assert!(!report.passed() && !report.unanswered.is_empty() && !report.missed.is_empty(), "{report}");
        // The report says which case it was.
        let case = report.silent.values().next().expect("a case").1.to_string();
        assert!(report.to_string().contains(&case), "{report}");
        // What only names a counter or ends every case is listed, and is nothing by itself.
        let int3 = Plan { groups: vec![Group::System, Group::Integer], ..plan("Int3") };
        let report = run(&int3, &model, &model, &all).expect("both engines");
        assert!(!report.passed() && report.missed.is_empty() && report.never.len() == 1, "{report}");
    }

    /// Says that something else ran its cases, and gets RAX wrong but where an opcode was invalid.
    struct Emulates(Interpreter);

    impl Engine for Emulates {
        fn name(&self) -> String {
            "one that emulates".into()
        }

        fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
            let mut out = self.0.run(cases);
            out.iter_mut().for_each(|o| (o.emulated, o.gpr[0]) = (true, o.gpr[0] ^ u64::from(!o.is_undefined())));
            out
        }
    }

    #[test]
    fn an_emulated_answer_is_told_apart() {
        let emulates = || Ok(Box::new(Emulates(Interpreter::new(40))) as Box<dyn Engine>);
        let report = run(&plan("Add_rm32_r32"), &emulates, &model, &all).expect("both engines");
        assert!(report.failures.is_empty() && report.compared == 0 && !report.passed(), "{report}");
        assert!(report.emulated_differs.values().sum::<u64>() > 0 && report.never.len() == 1, "{report}");
    }

    /// Wrong about RAX in the first case it gets, and never again.
    struct Once(Interpreter, bool);

    impl Engine for Once {
        fn name(&self) -> String {
            "one that errs once".into()
        }

        fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
            let mut out = self.0.run(cases);
            if !std::mem::replace(&mut self.1, true) {
                out[0].gpr[0] ^= 1;
            }
            out
        }
    }

    #[test]
    fn a_difference_that_happens_once_is_shown_as_it_was() {
        let errs = || Ok(Box::new(Once(Interpreter::new(40), false)) as Box<dyn Engine>);
        let report = run(&plan("Nopd"), &errs, &model, &all).expect("both engines");
        let [failure] = &report.failures[..] else { panic!("{report}") };
        assert!(failure.once && failure.case == failure.original && failure.differences[0].what == "rax", "{failure}");
        assert!(!report.passed());
    }

    /// Answers a few cases and then no more.
    struct Breaks(Interpreter, u32);

    impl Engine for Breaks {
        fn name(&self) -> String {
            "one that breaks".into()
        }

        fn run(&mut self, cases: &[Case]) -> Vec<Outcome> {
            self.1 += 1;
            self.0.run(cases)
        }

        fn broken(&self) -> Option<String> {
            (self.1 > 2).then(|| "it is".into())
        }
    }

    #[test]
    fn a_run_of_nothing_and_an_engine_that_breaks_are_errors() {
        for nothing in [plan("NoSuchForm"), Plan { cases: 0, ..plan("Add_") }, Plan { shard: (5000, 5001), ..plan("Add_") }] {
            assert!(run(&nothing, &model, &model, &all).is_err());
        }
        let breaks = || Ok(Box::new(Breaks(Interpreter::new(40), 0)) as Box<dyn Engine>);
        let result = run(&Plan { threads: 2, ..plan("Add_") }, &breaks, &model, &all);
        assert!(result.is_err_and(|e| e.contains("it is")));
    }

    #[test]
    fn a_case_is_compared_as_far_as_the_cut() {
        // add rax, rcx; nop; ret
        let case: Case = "64 user code=4801c890c3".parse().expect("a case");
        let cut: Cut = |case| case.instructions().iter().position(|i| i.op() == Op::Ret).map(|n| (n, "a ret"));
        let (short, why) = shortened(case, cut);
        assert_eq!((short.code, why), (vec![0x48, 0x01, 0xc8, 0x90], Some("a ret")));
        let report = run(&Plan { cut, ..plan("Retnq") }, &model, &model, &all).expect("both engines");
        assert!(report.missed.is_empty() && report.never.iter().any(|n| n.contains("a ret")), "{report}");
    }
}
