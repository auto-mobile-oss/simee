//! Runs many cases of every form on two engines, on several threads, and shrinks what differs.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use emu_x86dec::{Form, Mode};

use crate::case::Case;
use crate::compare::{Difference, compare};
use crate::disassemble::listing;
use crate::engine::Engine;
use crate::forms::{self, Group};
use crate::generate::{Generator, group_of};
use crate::outcome::{End, Outcome};
use crate::rng::Rng;
use crate::shrink::shrink;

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
    pub cases: u64,
    /// Cases with no answer to compare, by why.
    pub skipped: BTreeMap<String, u64>,
    pub failures: Vec<Failure>,
    /// How the first engine's cases ended, by vector.
    pub ends: BTreeMap<String, u64>,
    /// Time in each thread added up: making cases, running them on each engine, and comparing.
    pub spent: [Duration; 4],
    pub elapsed: Duration,
}

impl Report {
    fn add(&mut self, other: Report) {
        self.forms += other.forms;
        self.cases += other.cases;
        self.failures.extend(other.failures);
        for (mine, theirs) in [(&mut self.skipped, other.skipped), (&mut self.ends, other.ends)] {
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
        let [make, first, second, comparing] = self.spent.map(|d| d.as_secs_f64());
        writeln!(f, "thread seconds: making {make:.1}, first engine {first:.1}, second {second:.1}, comparing {comparing:.1}")?;
        if self.not_reached > 0 {
            writeln!(f, "{} forms not reached in the time given", self.not_reached)?;
        }
        let list = |map: &BTreeMap<String, u64>| map.iter().map(|(k, n)| format!("{k}: {n}")).collect::<Vec<_>>().join(", ");
        writeln!(f, "ended with {}", list(&self.ends))?;
        if !self.skipped.is_empty() {
            writeln!(f, "not compared: {}", list(&self.skipped))?;
        }
        write!(f, "{} differences", self.failures.len())
    }
}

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

/// Runs the plan. An engine that can't be made is an error.
pub fn run(plan: &Plan, first: &Make, second: &Make, skip: &Skip) -> Result<Report, String> {
    let work = covered(plan);
    let next = AtomicUsize::new(0);
    let start = Instant::now();
    let total = Mutex::new(Report::default());
    let generators: Vec<(Mode, Generator)> = plan.modes.iter().map(|&m| (m, Generator::new(m, &plan.groups))).collect();
    let worker = || -> Result<(), String> {
        let (mut a, mut b) = (first()?, second()?);
        loop {
            if plan.limit.is_some_and(|limit| start.elapsed() > limit) {
                return Ok(());
            }
            let Some(&(mode, form)) = work.get(next.fetch_add(1, Ordering::Relaxed)) else { return Ok(()) };
            let Some((_, generator)) = generators.iter().find(|(m, _)| *m == mode) else { continue };
            let report = one_form(plan, generator, mode, form, a.as_mut(), b.as_mut(), skip);
            total.lock().unwrap_or_else(|e| e.into_inner()).add(report);
        }
    };
    let results: Vec<Result<(), String>> = std::thread::scope(|scope| {
        let threads: Vec<_> = (0..plan.threads.max(1)).map(|_| scope.spawn(worker)).collect();
        threads.into_iter().map(|t| t.join().unwrap_or_else(|_| Err("a thread panicked".into()))).collect()
    });
    results.into_iter().collect::<Result<(), String>>()?;
    let mut report = total.into_inner().unwrap_or_else(|e| e.into_inner());
    report.not_reached = work.len().saturating_sub(next.load(Ordering::Relaxed).min(work.len()));
    report.elapsed = start.elapsed();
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
    [a, b].into_iter().find_map(|o| match &o.end {
        End::Unsupported(why) => Some(why.clone()),
        _ => None,
    })
}

fn one_form(plan: &Plan, generator: &Generator, mode: Mode, form: Form, a: &mut dyn Engine, b: &mut dyn Engine, skip: &Skip) -> Report {
    const TOGETHER: u64 = 64;
    let mut report = Report { forms: 1, ..Report::default() };
    let mut n = 0;
    while n < plan.cases && report.failures.len() < plan.failures {
        let started = Instant::now();
        let seeds: Vec<u64> = (n..plan.cases.min(n + TOGETHER)).map(|n| case_seed(plan.seed, mode, form, n)).collect();
        n += seeds.len() as u64;
        let (seeds, cases): (Vec<u64>, Vec<Case>) = seeds.into_iter().filter_map(|s| Some((s, generator.case(form, s)?))).unzip();
        let made = Instant::now();
        let first = a.run(&cases);
        let between = Instant::now();
        let second = b.run(&cases);
        let ran = Instant::now();
        report.cases += cases.len() as u64;
        for (((case, seed), x), y) in cases.iter().zip(seeds).zip(&first).zip(&second) {
            *report.ends.entry(end_name(&x.end)).or_default() += 1;
            if let Some(why) = no_answer(x, y) {
                // KVM's own words after the first few are the instruction's bytes.
                let why = why.split(" (").next().unwrap_or_default();
                *report.skipped.entry(format!("{form:?}: {why}")).or_default() += 1;
                continue;
            }
            let differences = compare(case, x, y);
            if differences.is_empty() {
                continue;
            }
            // One of them may only have waited for the host's CPU.
            let hung = [x, y].iter().any(|o| o.end == End::Hang);
            if hung && compare(case, &a.run_one(case), &b.run_one(case)).is_empty() {
                continue;
            }
            if let Some(why) = skip(case, x, y, &differences) {
                *report.skipped.entry(why).or_default() += 1;
                continue;
            }
            if report.failures.len() >= plan.failures {
                break;
            }
            report.failures.push(failure(form, mode, seed, case, &differences, a, b, skip));
        }
        let parts = [made - started, between - made, ran - between, ran.elapsed()];
        report.spent.iter_mut().zip(parts).for_each(|(all, part)| *all += part);
    }
    report
}

#[allow(clippy::too_many_arguments)]
fn failure(
    form: Form,
    mode: Mode,
    seed: u64,
    original: &Case,
    differences: &[Difference],
    a: &mut dyn Engine,
    b: &mut dyn Engine,
    skip: &Skip,
) -> Failure {
    let mut both = |case: &Case| (a.run_one(case), b.run_one(case));
    let mut ask = |case: &Case| {
        let (x, y) = both(case);
        if no_answer(&x, &y).is_some() {
            return None;
        }
        let differences = compare(case, &x, &y);
        let skipped = !differences.is_empty() && skip(case, &x, &y, &differences).is_some();
        differences.into_iter().next().filter(|_| !skipped).map(|d| d.what)
    };
    // The fewest instructions from the start that differ at all: the last of them is the one to blame, and
    // what it got wrong is what to hold on to. Later ones only make another difference of it.
    let ends = original.instructions().into_iter().map(|i| ((i.next_pc() - original.at) as usize).min(original.code.len()));
    let first = ends.map(|end| Case { code: original.code[..end].to_vec(), ..original.clone() });
    let found = first.into_iter().find_map(|case| ask(&case).map(|what| (case, what)));
    let (start, what) = found.unwrap_or_else(|| (original.clone(), differences[0].what.clone()));
    let small = shrink(&start, |case| ask(case).is_some_and(|now| now == what));
    let (first, second) = both(&small);
    let differences = compare(&small, &first, &second);
    Failure { form, mode, seed, original: original.clone(), case: small, differences, first, second }
}

/// Nothing is skipped.
pub fn all(_: &Case, _: &Outcome, _: &Outcome, _: &[Difference]) -> Option<String> {
    None
}
