//! The comparison harness itself, on any host: it finds a difference when there is one, and the
//! interpreter agrees with itself with and without what it keeps between instructions. A second
//! executor of the same instructions, the translator, is compared with the interpreter the same
//! way (`simee_emu_a64diff::corpus::compare_all`).

use simee_emu_a64diff::corpus::{compare_all, faults, stack};
use simee_emu_a64diff::{Access, Allowed, Executor, Flow, Image, Interpreter, Outcome, Random, Run, State, compare, run_of};

/// An executor that is the interpreter but for a bit it gets wrong.
struct Broken {
    inner: Interpreter,
    wrong: fn(&mut Run, &mut Image),
}

impl Executor for Broken {
    fn name(&self) -> String {
        "broken".into()
    }
    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run {
        let mut run = self.inner.run(words, state, image);
        (self.wrong)(&mut run, image);
        run
    }
}

fn image() -> Image {
    let mut random = Random(7);
    Image::new((0..simee_emu_a64diff::MEMORY).map(|_| random.next() as u8).collect())
}

#[test]
fn a_wrong_register_flag_vector_or_byte_is_found() {
    let add = [0x8b02_0020u32]; // add x0, x1, x2
    let mut state = State::new();
    state.x[1] = 5;
    state.x[2] = 6;
    type Wrong = fn(&mut Run, &mut Image);
    let wrongs: [(&str, Wrong); 6] = [
        ("  x0:", |r, _| r.state.x[0] ^= 1 << 40),
        ("  nzcv:", |r, _| r.state.nzcv ^= 1 << 30),
        ("  v9:", |r, _| r.state.v[9] ^= 1 << 100),
        ("  fpsr:", |r, _| r.state.fpsr ^= 1),
        ("  memory:", |_, i| i.bytes[simee_emu_a64diff::BASE] ^= 1),
        ("  outcome:", |r, _| r.outcome = Outcome::Undefined),
    ];
    for (what, wrong) in wrongs {
        let mut broken = Broken { inner: Interpreter::new(), wrong };
        let found = compare(&mut Interpreter::new(), &mut broken, &add, &state, &image(), &Allowed::default());
        assert!(found.is_some_and(|text| text.contains(what)), "{what} not found");
    }
    // The same executor twice has nothing to report.
    let none = compare(&mut Interpreter::new(), &mut Interpreter::cold(), &add, &state, &image(), &Allowed::default());
    assert_eq!(none, None);
}

#[test]
fn what_is_allowed_to_differ_is_not_reported() {
    let add = [0x8b02_0020u32];
    let state = State::new();
    let mut flags = Broken { inner: Interpreter::new(), wrong: |r, _| r.state.nzcv ^= 1 << 30 };
    let allowed = Allowed { nzcv: 1 << 30, ..Allowed::default() };
    assert_eq!(compare(&mut Interpreter::new(), &mut flags, &add, &state, &image(), &allowed), None);
    let mut memory = Broken { inner: Interpreter::new(), wrong: |_, i| i.bytes[simee_emu_a64diff::BASE] ^= 1 };
    let allowed = Allowed { memory: Some(simee_emu_a64diff::BASE..simee_emu_a64diff::BASE + 1), ..Allowed::default() };
    assert_eq!(compare(&mut Interpreter::new(), &mut memory, &add, &state, &image(), &allowed), None);
}

#[test]
fn the_interpreter_agrees_with_itself_without_its_caches() {
    // What the interpreter keeps is what is under test, so a few cases of each group are enough, and
    // forgetting it for each takes a while: the rounds are not the nightly run's.
    let seed = run_of("interpreter against a cold interpreter", 1).0;
    let rounds = 1;
    let report = compare_all(&mut Interpreter::new(), &mut Interpreter::cold(), seed, rounds, &|_| true);
    println!("{} groups, {} instructions compared", report.groups, report.compared);
    report.assert_clean(seed, rounds);
    assert!(report.groups > 2700, "{}", report.groups);
}

#[test]
fn an_access_to_a_page_that_isnt_there_is_a_fault_and_changes_nothing() {
    let mut image = image();
    // BASE is in page 32 of the memory: that page is nothing, the next one read only.
    image.access[32] = Access::Nothing;
    image.access[33] = Access::ReadOnly;
    let at = simee_emu_a64diff::DATA + 32 * 0x1000;
    let mut state = State::new();
    state.x[1] = at - 8;
    state.x[0] = 0x1122_3344_5566_7788;
    let before = image.clone();
    let first = state.clone();
    let run = |word: u32, state: &State, image: &mut Image| Interpreter::new().run(&[word], state, image);
    // ldr x3, [x1]: fine, 8 bytes before the page. ldr x3, [x1, #8]: the page.
    assert_eq!(run(0xf940_0023, &state, &mut image.clone()).outcome, Outcome::Done);
    let loaded = run(0xf940_0423, &state, &mut image);
    assert!(matches!(loaded.outcome, Outcome::Fault { address, write: false, .. } if address == at), "{:?}", loaded.outcome);
    // str x0, [x1, #8] to the page that isn't there, and to the one that may only be read.
    let stored = run(0xf900_0420, &state, &mut image);
    assert!(matches!(stored.outcome, Outcome::Fault { address, write: true, .. } if address == at), "{:?}", stored.outcome);
    state.x[1] = at + 0x1000;
    let stored = run(0xf900_0020, &state, &mut image);
    assert!(matches!(stored.outcome, Outcome::Fault { write: true, .. }), "{:?}", stored.outcome);
    assert_eq!(image.bytes, before.bytes);
    assert_eq!(loaded.state, first);
    // `udf #0`.
    assert_eq!(run(0, &state, &mut image).outcome, Outcome::Undefined);
}

/// The interpreter, counting what its runs came to.
struct Counting(Interpreter, std::collections::BTreeMap<&'static str, u64>);

impl Executor for Counting {
    fn name(&self) -> String {
        "counting".into()
    }
    fn run(&mut self, words: &[u32], state: &State, image: &mut Image) -> Run {
        let run = self.0.run(words, state, image);
        let what = match run.outcome {
            Outcome::Done => "done",
            Outcome::Fault { why: simee_emu_a64diff::Refusal::Alignment, .. } => "alignment",
            Outcome::Fault { write: true, .. } => "write fault",
            Outcome::Fault { .. } => "read fault",
            Outcome::Undefined => "undefined",
            Outcome::Trap { .. } => "trap",
        };
        *self.1.entry(what).or_default() += 1;
        run
    }
}

#[test]
fn the_interpreter_agrees_with_itself_on_faults() {
    let seed = run_of("faults, interpreter against a cold interpreter", 2).0;
    let rounds = 2;
    let mut counting = Counting(Interpreter::new(), Default::default());
    let report = faults::compare_all(&mut counting, &mut Interpreter::cold(), seed, rounds, &|_| true);
    println!("{:?}", counting.1);
    for what in ["done", "alignment", "write fault", "read fault"] {
        assert!(counting.1.get(what).copied().unwrap_or(0) > 20, "{what}: {:?}", counting.1);
    }
    println!("{} groups, {} accesses compared", report.groups, report.compared);
    report.assert_clean(seed, rounds);
    assert!(report.groups > 600, "{}", report.groups);
}

#[test]
fn the_interpreter_agrees_with_itself_on_stack_pointer_operands() {
    let seed = run_of("stack pointer operands, interpreter against a cold interpreter", 4).0;
    let report = stack::compare_all(&mut Interpreter::new(), &mut Interpreter::cold(), seed, 4, &|_| true);
    println!("{} groups, {} instructions compared", report.groups, report.compared);
    report.assert_clean(seed, 4);
    assert!(report.groups > 40, "{}", report.groups);
}

#[test]
fn programs_that_branch_agree_with_the_interpreter_cold_and_warm() {
    use simee_emu_a64diff::flow::{compare_flows, program, shrink, start};
    let (seed, rounds) = run_of("branching programs, interpreter against itself", 300);
    compare_flows(&mut Interpreter::new(), &mut Interpreter::cold(), seed, rounds).assert_clean(seed, rounds);
    // The programs are what they say: every word decodes, and none leaves its page.
    let mut random = Random::of(seed, "shape");
    let image = image();
    for _ in 0..50 {
        let words = program(&mut random, 200);
        assert!(words.iter().all(|&w| emu_a64dec::decode(w).is_some()));
        let mut run = image.clone();
        let done = Interpreter::new().run_flow(&words, 2000, &start(&mut random), &mut run);
        assert_eq!(done.outcome, Outcome::Done, "{words:08x?}");
    }
    // A wrong executor is found, and shrunk to the words that matter.
    struct Skewed(Interpreter);
    impl Executor for Skewed {
        fn name(&self) -> String {
            "skewed".into()
        }
        fn run(&mut self, w: &[u32], s: &State, i: &mut Image) -> Run {
            self.run_flow(w, w.len(), s, i)
        }
    }
    impl Flow for Skewed {
        fn run_flow(&mut self, w: &[u32], steps: usize, s: &State, i: &mut Image) -> Run {
            let mut run = self.0.run_flow(w, steps, s, i);
            // Gets a taken CBZ wrong: a stand-in for a branch the translator links badly.
            if w.iter().any(|&x| x & 0x7f00_0000 == 0x3400_0000) {
                run.state.x[7] ^= 1;
            }
            run
        }
    }
    let state = start(&mut random);
    let words = program(&mut random, 200);
    let mut with_cbz = words.clone();
    with_cbz[10] = 0xb400_0040;
    let (small, _) = shrink(&mut Interpreter::new(), &mut Skewed(Interpreter::new()), &with_cbz, 400, &state, &image);
    assert_eq!(small.iter().filter(|&&w| w != 0xd503_201f).count(), 1, "{small:08x?}");
}
