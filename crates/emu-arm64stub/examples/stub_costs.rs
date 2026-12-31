//! What a stopped guest thread costs through the stub, and through `ptrace` instead: nanoseconds for one trapped system
//! call or one page fault, the median, least and greatest of 9 rounds. arm64 Linux only;
//! `.github/workflows/arm64-stub-gate.yml` runs it (docs/research/arm64-translator.md).
//!
//! `stub_costs trap <unpinned|one|two>` is one sample for `scripts/bench/arm64-trap.sh`: a trapped call and a page fault
//! through the stub at its default spin, with the supervisor and the stub's threads left to the host's scheduler, on
//! one processor, or on two. It uses the crate's public API only, so that the script can build this file against an
//! older crate too.

#[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
fn main() {
    eprintln!("stub_costs: arm64 Linux only");
    std::process::exit(2);
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn main() {
    lab::main();
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod lab {
    use std::time::{Duration, Instant};

    use simee_emu_arm64stub::asm::{self, Payload};
    use simee_emu_arm64stub::regs::Regs;
    use simee_emu_arm64stub::stub::{Config, Ram, Stub, page_size};

    const CODE: u64 = 0x40_0000;
    const TOUCH: u64 = 0x1000_0000;
    const ROUNDS: usize = 9;
    const ANSWER: u64 = 0x5eed;
    const LIMIT: Duration = Duration::from_secs(20);

    fn guest(spin: u64, ram_len: u64) -> (Ram, Stub) {
        let ram = Ram::new(ram_len).expect("ram");
        ram.write(0, asm::payloads());
        let mut stub = Stub::spawn(&ram, Config { spin, ..Config::default() }).expect("a stub");
        stub.map(CODE, (asm::payloads().len() as u64).next_multiple_of(page_size()), 5, 0).expect("code");
        (ram, stub)
    }

    /// Which processors the supervisor and the stub's threads may use.
    #[derive(Clone, Copy)]
    struct Placement {
        supervisor: usize,
        stub: usize,
    }

    fn set_affinity(tid: i32, set: &libc::cpu_set_t) {
        // SAFETY: a set in a local of the size given; `tid` is a thread of ours or of our stub's.
        assert_eq!(unsafe { libc::sched_setaffinity(tid, size_of_val(set), set) }, 0, "affinity of {tid}");
    }

    fn affinity() -> libc::cpu_set_t {
        // SAFETY: a set of this thread, in a local of the size given.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            assert_eq!(libc::sched_getaffinity(0, size_of_val(&set), &mut set), 0);
            set
        }
    }

    fn only(cpu: usize) -> libc::cpu_set_t {
        // SAFETY: a zeroed set, then one processor the host said this thread may use.
        unsafe {
            let mut set: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(cpu, &mut set);
            set
        }
    }

    /// Puts this thread and every thread of the stub where `at` says.
    fn place(stub: &Stub, at: Option<Placement>) {
        let Some(at) = at else { return };
        set_affinity(0, &only(at.supervisor));
        let pid = stub.thread(0).0;
        for task in std::fs::read_dir(format!("/proc/{pid}/task")).expect("the stub's threads") {
            let tid = task.expect("a thread").file_name().to_string_lossy().parse().expect("a thread's number");
            set_affinity(tid, &only(at.stub));
        }
    }

    fn calls(spin: u64, n: u64, forked: bool) -> f64 {
        calls_at(spin, n, forked, None)
    }

    fn calls_at(spin: u64, n: u64, forked: bool, at: Option<Placement>) -> f64 {
        let (_ram, mut stub) = guest(spin, 1 << 20);
        if forked {
            stub = stub.fork().expect("fork");
        }
        place(&stub, at);
        let mut trapped = 0;
        let mut regs = Regs { pc: CODE + asm::payload(Payload::Calls), ..Regs::default() };
        (regs.x[19], regs.x[20]) = (n, ANSWER);
        let start = Instant::now();
        stub.resume(0, &regs);
        loop {
            let e = stub.wait(0, LIMIT).expect("a call");
            assert_eq!(e.signal, libc::SIGSYS);
            if e.syscall != 173 {
                assert_eq!(e.regs.x[19], 0, "an answer was lost");
                break;
            }
            trapped += 1;
            let mut regs = e.regs;
            regs.x[0] = ANSWER;
            stub.resume(0, &regs);
        }
        let ns = start.elapsed().as_nanos() as f64 / n as f64;
        assert_eq!(trapped, n, "not every call was trapped");
        ns
    }

    fn faults(spin: u64, pages: u64) -> f64 {
        faults_at(spin, pages, None)
    }

    fn faults_at(spin: u64, pages: u64, at: Option<Placement>) -> f64 {
        let page = page_size();
        let (_ram, mut stub) = guest(spin, (pages + 16) * page);
        place(&stub, at);
        let mut regs = Regs { pc: CODE + asm::payload(Payload::Touch), ..Regs::default() };
        (regs.x[0], regs.x[19], regs.x[21]) = (TOUCH, pages, page);
        let start = Instant::now();
        stub.resume(0, &regs);
        let mut seen = 0;
        loop {
            let e = stub.wait(0, LIMIT).expect("a fault");
            if e.signal == libc::SIGSYS {
                break;
            }
            assert_eq!((e.signal, e.address), (libc::SIGSEGV, TOUCH + seen * page));
            stub.map(TOUCH + seen * page, page, 3, (seen + 8) * page).expect("map");
            seen += 1;
            stub.resume(0, &e.regs);
        }
        assert_eq!(seen, pages);
        start.elapsed().as_nanos() as f64 / pages as f64
    }

    /// The alternative with no stub code at all: the supervisor traces the thread, and `PTRACE_SYSEMU` stops it at
    /// each system call without running it.
    fn traced(n: u64) -> f64 {
        const PTRACE_SYSEMU: libc::c_uint = 31;
        // SAFETY: the child makes system calls and exits; the parent reads and writes its registers through `ptrace`,
        // with a local of the size it says.
        unsafe {
            let child = libc::fork();
            assert!(child >= 0);
            if child == 0 {
                libc::ptrace(libc::PTRACE_TRACEME, 0, 0, 0);
                libc::raise(libc::SIGSTOP);
                loop {
                    libc::syscall(libc::SYS_getppid);
                }
            }
            let mut status = 0;
            assert_eq!(libc::waitpid(child, &mut status, 0), child);
            let mut regs = [0u64; 34];
            let mut iov = libc::iovec { iov_base: regs.as_mut_ptr().cast(), iov_len: size_of_val(&regs) };
            let start = Instant::now();
            for _ in 0..n {
                assert_eq!(libc::ptrace(PTRACE_SYSEMU as _, child, 0, 0), 0);
                assert_eq!(libc::waitpid(child, &mut status, 0), child);
                assert_eq!(libc::ptrace(libc::PTRACE_GETREGSET, child, 1, &raw mut iov), 0);
                regs[0] = ANSWER;
                assert_eq!(libc::ptrace(libc::PTRACE_SETREGSET, child, 1, &raw mut iov), 0);
            }
            let ns = start.elapsed().as_nanos() as f64 / n as f64;
            libc::kill(child, libc::SIGKILL);
            libc::waitpid(child, &mut status, 0);
            ns
        }
    }

    /// What `fork` costs, in ns, with `pages` separate guest mappings to copy.
    fn forks(pages: u64) -> f64 {
        let page = page_size();
        let (_ram, mut stub) = guest(20_000, (pages + 16) * page);
        for i in 0..pages {
            // A page apart, so that no two merge.
            stub.map(TOUCH + 2 * i * page, page, 3, (i + 8) * page).expect("map");
        }
        let mut ns = 0;
        const N: u32 = 20;
        for _ in 0..N {
            let start = Instant::now();
            let child = stub.fork().expect("fork");
            ns += start.elapsed().as_nanos();
            drop(child);
        }
        ns as f64 / f64::from(N)
    }

    fn spawns() -> f64 {
        let ram = Ram::new(1 << 20).expect("ram");
        let mut ns = 0;
        const N: u32 = 20;
        for _ in 0..N {
            let start = Instant::now();
            let stub = Stub::spawn(&ram, Config::default()).expect("a stub");
            ns += start.elapsed().as_nanos();
            drop(stub);
        }
        ns as f64 / f64::from(N)
    }

    /// The median of 5 batches, each in a new stub, after one that isn't counted.
    fn sample(mut batch: impl FnMut() -> f64) -> f64 {
        batch();
        let mut v: Vec<f64> = (0..5).map(|_| batch()).collect();
        v.sort_by(f64::total_cmp);
        v[2]
    }

    fn trap(placement: &str) {
        let all = affinity();
        // SAFETY: reads a set this thread has.
        let mut allowed = (0..libc::CPU_SETSIZE as usize).filter(|&cpu| unsafe { libc::CPU_ISSET(cpu, &all) });
        let first = allowed.next().expect("a processor");
        let at = match placement {
            "unpinned" => None,
            "one" => Some(Placement { supervisor: first, stub: first }),
            "two" => Some(Placement { supervisor: first, stub: allowed.next().expect("a second processor") }),
            other => panic!("no placement {other}"),
        };
        let spin = Config::default().spin;
        println!("call_ns\t{:.0}", sample(|| calls_at(spin, 20_000, false, at)));
        set_affinity(0, &all);
        println!("fault_ns\t{:.0}", sample(|| faults_at(spin, 4000, at)));
        set_affinity(0, &all);
    }

    fn report(name: &str, mut arm: impl FnMut() -> f64) {
        arm();
        let mut v: Vec<f64> = (0..ROUNDS).map(|_| arm()).collect();
        v.sort_by(f64::total_cmp);
        println!("{name}\t{:.0}\t{:.0}\t{:.0}", v[ROUNDS / 2], v[0], v[ROUNDS - 1]);
    }

    /// Keeps this thread, and what it starts, on one CPU, or gives it back all of `before`.
    fn pin(before: Option<&libc::cpu_set_t>) -> libc::cpu_set_t {
        // SAFETY: sets of this thread, in locals of the size given.
        unsafe {
            let mut old: libc::cpu_set_t = std::mem::zeroed();
            assert_eq!(libc::sched_getaffinity(0, size_of_val(&old), &mut old), 0);
            let mut one: libc::cpu_set_t = std::mem::zeroed();
            libc::CPU_SET(0, &mut one);
            let new = before.unwrap_or(&one);
            assert_eq!(libc::sched_setaffinity(0, size_of_val(new), new), 0);
            old
        }
    }

    pub fn main() {
        let args: Vec<String> = std::env::args().skip(1).collect();
        if let [mode, placement] = args.as_slice()
            && mode == "trap"
        {
            return trap(placement);
        }
        println!("# page size {}", page_size());
        println!("arm\tmedian_ns\tmin_ns\tmax_ns");
        for (how, spin, n) in [("spinning", u64::MAX, 50_000), ("spinning, then asleep", 20_000, 50_000), ("asleep", 0, 10_000)] {
            report(&format!("trapped call answered by the supervisor, {how}"), || calls(spin, n, false));
            report(&format!("page fault filled through the supervisor and the mapper, {how}"), || faults(spin, 1000));
        }
        report("trapped call answered by ptrace (PTRACE_SYSEMU)", || traced(10_000));
        report("trapped call in a forked stub, spinning, then asleep", || calls(20_000, 50_000, true));
        report("a new stub", spawns);
        for pages in [1, 500, 4000] {
            report(&format!("fork of a stub with {pages} guest mappings"), || forks(pages));
        }
        let all = pin(None);
        report("trapped call answered by the supervisor, asleep, one CPU", || calls(0, 10_000, false));
        report("page fault filled through the supervisor and the mapper, asleep, one CPU", || faults(0, 1000));
        report("trapped call answered by ptrace (PTRACE_SYSEMU), one CPU", || traced(10_000));
        pin(Some(&all));
    }
}
