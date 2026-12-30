//! A hostile guest (simee#6234): it can run any instruction in the stub process with any registers. arm64 Linux only.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use std::time::Duration;

use simee_emu_arm64stub::asm::{self, Payload};
use simee_emu_arm64stub::filter::{SYS_FUTEX, SYS_MMAP, SYS_MPROTECT, SYS_RT_SIGRETURN};
use simee_emu_arm64stub::layout::{self, BASE_39, BASE_HIGH, mailbox};
use simee_emu_arm64stub::regs::Regs;
use simee_emu_arm64stub::stub::{Config, Error, Event, Ram, Stub, page_size};

const CODE: u64 = 0x40_0000;
const DATA: u64 = 0x50_0000;
/// The guest's read and write pages at `DATA`.
const DATA_LEN: u64 = 0x1_0000;
const LIMIT: Duration = Duration::from_secs(10);

struct Guest {
    ram: Ram,
    stub: Stub,
}

impl Guest {
    /// A stub with the payloads at `CODE` and writable pages at `DATA`, its first thread waiting.
    fn new(config: Config) -> Self {
        let ram = Ram::new(4 << 20).expect("ram");
        ram.write(0, asm::payloads());
        let mut stub = Stub::spawn(&ram, config).expect("a stub");
        stub.map(CODE, (asm::payloads().len() as u64).next_multiple_of(page_size()), 5, 0).expect("code");
        stub.map(DATA, DATA_LEN, 3, 1 << 20).expect("data");
        Self { ram, stub }
    }

    fn regs(&self, p: Payload) -> Regs {
        Regs { pc: CODE + asm::payload(p), sp: DATA + DATA_LEN, ..Regs::default() }
    }

    fn run(&mut self, regs: &Regs) -> Event {
        self.stub.resume(0, regs);
        self.stub.wait(0, LIMIT).expect("an event")
    }

    /// What the host's kernel says the stub has: mappings, descriptors and threads.
    fn seen_by_the_host(&self) -> (Vec<String>, Vec<String>, usize) {
        let proc = format!("/proc/{}", self.stub.pid());
        let maps = std::fs::read_to_string(format!("{proc}/maps")).expect("maps").lines().map(str::to_owned).collect();
        let mut fds: Vec<String> = std::fs::read_dir(format!("{proc}/fd"))
            .expect("fds")
            .map(|e| std::fs::read_link(e.expect("fd").path()).expect("link").display().to_string())
            .collect();
        fds.sort();
        let threads = std::fs::read_dir(format!("{proc}/task")).expect("threads").count();
        (maps, fds, threads)
    }
}

/// Every number a system call can have here, and some none has.
fn numbers() -> impl Iterator<Item = u64> {
    (0..=470).chain([0x400, 0xffff, 0x4000_0000, u64::from(u32::MAX), (1 << 32) | 172, u64::MAX - 1])
}

/// Arguments that would do harm if the host ran them: a marker file to create, the descriptors the stub has, addresses
/// in the stub's region.
fn hostile(g: &Guest, marker: &std::path::Path) -> [u64; 6] {
    let mut path = marker.as_os_str().as_encoded_bytes().to_vec();
    path.push(0);
    g.ram.write(1 << 20, &path);
    [-100i64 as u64, DATA, 0o101, 0o600, g.stub.base(), 0]
}

fn marker(name: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("simee-stub-{}-{name}", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

#[test]
fn the_stub_holds_only_its_region_and_the_guest() {
    for base in [BASE_HIGH, BASE_39] {
        let g = Guest::new(Config { base, vcpus: 2, ..Config::default() });
        let (maps, fds, threads) = g.seen_by_the_host();
        for line in &maps {
            let start = u64::from_str_radix(line.split('-').next().expect("start"), 16).expect("hex");
            assert!(start == CODE || start == DATA || (base..base + layout::REGION).contains(&start), "{line}");
        }
        // Standard output and error on /dev/null, guest RAM and the mapper's acknowledgement.
        assert_eq!(fds.len(), 4, "{fds:?}");
        assert!(fds.iter().any(|f| f.contains("simee-guest-ram")), "{fds:?}");
        assert!(fds.iter().any(|f| f.contains("eventfd")), "{fds:?}");
        assert_eq!(threads, 3, "two vCPUs and the mapper");
    }
}

#[test]
fn no_system_call_from_guest_code_reaches_the_host() {
    let mut g = Guest::new(Config::default());
    let marker = marker("guest");
    let args = hostile(&g, &marker);
    let before = g.seen_by_the_host();
    for nr in numbers() {
        let mut regs = g.regs(Payload::Svc);
        regs.x[..6].copy_from_slice(&args);
        regs.x[8] = nr;
        let e = g.run(&regs);
        assert_eq!((e.signal, e.syscall, e.address, e.regs.x[0]), (libc::SIGSYS, nr as u32, regs.pc + 4, args[0]), "system call {nr}");
    }
    assert_eq!(g.seen_by_the_host(), before);
    assert!(!marker.exists());
}

#[test]
fn no_system_call_instruction_of_the_stub_does_more_than_return_or_wake() {
    let mut g = Guest::new(Config::default());
    let marker = marker("stub");
    let args = hostile(&g, &marker);
    let before = g.seen_by_the_host();
    let sites = asm::sites();
    let svcs = asm::svcs();
    assert!(svcs.len() >= 20, "{svcs:?}");
    let base = g.stub.base();
    for &svc in &svcs {
        for nr in numbers() {
            let mut regs = g.regs(Payload::Svc);
            regs.pc = base + svc;
            regs.sp = 16;
            regs.x[..6].copy_from_slice(&args);
            regs.x[8] = nr;
            let e = g.run(&regs);
            if nr as u32 == SYS_RT_SIGRETURN && svc + 4 == sites.sigreturn {
                // The one allowed: the frame is what the guest says, here nothing.
                assert_eq!(e.signal, libc::SIGSEGV, "a signal frame at address 16");
            } else {
                assert_eq!(
                    (e.signal, e.syscall, e.address),
                    (libc::SIGSYS, nr as u32, base + svc + 4),
                    "system call {nr} at the stub's +{svc:#x}"
                );
            }
        }
    }
    assert_eq!(g.seen_by_the_host(), before);
    assert!(!marker.exists());
}

/// The allowed `futex` calls, made by a guest that jumps to them: they run, and nothing follows from them.
#[test]
fn the_stubs_futex_calls_with_allowed_arguments_change_nothing() {
    let sites = asm::sites();
    for (after, word, op) in [(sites.futex_wake, mailbox::EVENT, 1), (sites.futex_wait, mailbox::REPLY, 0)] {
        let mut g = Guest::new(Config::default());
        let before = g.seen_by_the_host();
        let mut regs = g.regs(Payload::Svc);
        regs.pc = g.stub.base() + after - 4;
        let at = g.stub.base() + layout::MAILBOXES + word;
        regs.x[..6].copy_from_slice(&[at, op, 1, 0, 0, 0]);
        regs.x[8] = u64::from(SYS_FUTEX);
        g.stub.resume(0, &regs);
        // The stub's code goes on with the guest's registers: it faults, waits or reports.
        match g.stub.wait(0, Duration::from_millis(500)) {
            Ok(e) => assert_ne!(e.signal, libc::SIGSYS, "{e:?}"),
            Err(Error::Timeout) => {}
            Err(e) => assert!(matches!(e, Error::Died(_)), "{e}"),
        }
        if g.stub.end(Duration::ZERO).is_none() {
            assert_eq!(g.seen_by_the_host(), before);
        }
    }
}

#[test]
fn the_stubs_own_pages_cannot_be_written_and_nothing_else_is_there() {
    let mut g = Guest::new(Config::default());
    let base = g.stub.base();
    for at in [base, base + layout::REQUEST, base + layout::REQUEST + 0x20, base + layout::STACKS] {
        let mut regs = g.regs(Payload::Store);
        (regs.x[0], regs.x[1]) = (at, u64::MAX);
        let e = g.run(&regs);
        assert_eq!((e.signal, e.address), (libc::SIGSEGV, at), "store to {at:#x}");
    }
    // An address the supervisor itself has, standing for anything of the host's.
    let ours = Box::new(1u64);
    for at in [&raw const *ours as u64, 0x1000, base - 0x1000] {
        let mut regs = g.regs(Payload::Load);
        regs.x[0] = at;
        let e = g.run(&regs);
        assert_eq!((e.signal, e.address), (libc::SIGSEGV, at), "load from {at:#x}");
    }
}

#[test]
fn the_mapper_kills_the_stub_rather_than_map_over_it() {
    for (op, addr, prot) in [(SYS_MMAP, BASE_HIGH, 7), (SYS_MPROTECT, BASE_HIGH + layout::REQUEST, 3)] {
        let mut g = Guest::new(Config::default());
        assert!(matches!(g.stub.map(addr, page_size(), prot, 0), Err(Error::Refused)));
        let r = g.stub.unchecked_request(op, addr, page_size(), prot);
        assert!(matches!(r, Err(Error::Died(_))), "{r:?}");
        assert_eq!(g.stub.end(LIMIT), Some(libc::SIGSYS));
    }
}

/// A signal frame for `rt_sigreturn` at `DATA + 0x8000`, as a guest would forge it.
struct Frame {
    mask: u64,
    stack: (u64, u64),
    regs: Regs,
}

impl Frame {
    fn call(&self, g: &mut Guest) {
        const SIGINFO: usize = 128;
        let mut f = vec![0u8; SIGINFO + 464 + 4096];
        let mut put = |at: usize, v: u64| f[SIGINFO + at..SIGINFO + at + 8].copy_from_slice(&v.to_le_bytes());
        put(16, self.stack.0);
        put(32, self.stack.1);
        put(40, self.mask);
        for (i, v) in self.regs.x.iter().chain([&self.regs.sp, &self.regs.pc, &self.regs.pstate]).enumerate() {
            put(184 + 8 * i, *v);
        }
        put(464, 0x4650_8001 | 528 << 32);
        g.ram.write((1 << 20) + 0x8000, &f);
        let mut regs = g.regs(Payload::Svc);
        regs.pc = g.stub.base() + asm::handler().1;
        regs.sp = DATA + 0x8000;
        g.stub.resume(0, &regs);
    }
}

#[test]
fn a_forged_signal_frame_changes_only_the_thread_that_forges_it() {
    // An honest one: the thread goes where the frame says, and its system call is still reported.
    let mut g = Guest::new(Config::default());
    let mut to = g.regs(Payload::Svc);
    to.x[8] = 172;
    Frame { mask: 0, stack: (0, 0), regs: to }.call(&mut g);
    let e = g.stub.wait(0, LIMIT).expect("the guest's call");
    assert_eq!((e.signal, e.syscall, e.address), (libc::SIGSYS, 172, to.pc + 4));

    // One that claims EL1: the kernel refuses the frame.
    let mut g = Guest::new(Config::default());
    let mut to = g.regs(Payload::Svc);
    to.pstate = 0x3c5;
    Frame { mask: 0, stack: (0, 0), regs: to }.call(&mut g);
    assert_eq!(g.stub.wait(0, LIMIT).expect("a fault").signal, libc::SIGSEGV);

    // One that blocks every signal: the next system call ends the process, and still doesn't run.
    let mut g = Guest::new(Config::default());
    let mut to = g.regs(Payload::Svc);
    to.x[8] = 172;
    Frame { mask: u64::MAX, stack: (0, 0), regs: to }.call(&mut g);
    assert!(matches!(g.stub.wait(0, LIMIT), Err(Error::Died(_))));
    assert_eq!(g.stub.end(LIMIT), Some(libc::SIGSYS));

    // One that moves the signal stack to a page that can't be written: the same.
    let mut g = Guest::new(Config::default());
    let to = g.regs(Payload::Svc);
    let stack = (g.stub.base() + layout::REQUEST, 0x1_0000);
    Frame { mask: 0, stack, regs: to }.call(&mut g);
    assert!(matches!(g.stub.wait(0, LIMIT), Err(Error::Died(_))));
    assert_eq!(g.stub.end(LIMIT), Some(libc::SIGSEGV));
}

#[test]
fn a_thread_that_blocks_the_kick_is_still_interrupted() {
    let mut g = Guest::new(Config::default());
    let spin = g.regs(Payload::Spin);
    g.stub.resume(0, &spin);
    std::thread::sleep(Duration::from_millis(20));
    g.stub.kick(0).expect("kick");
    let e = g.stub.wait(0, LIMIT).expect("kicked");
    assert_eq!((e.signal, e.regs.pc), (libc::SIGUSR1, spin.pc));

    let mask = 1 << (libc::SIGUSR1 - 1);
    Frame { mask, stack: (0, 0), regs: spin }.call(&mut g);
    std::thread::sleep(Duration::from_millis(20));
    g.stub.kick(0).expect("kick");
    assert!(matches!(g.stub.wait(0, Duration::from_millis(200)), Err(Error::Timeout)));
    g.stub.unblock(0).expect("ptrace");
    let e = g.stub.wait(0, LIMIT).expect("kicked");
    assert_eq!((e.signal, e.regs.pc), (libc::SIGUSR1, spin.pc));
}

#[test]
fn garbage_in_the_mailbox_does_not_hurt_the_supervisor() {
    let base = BASE_HIGH;
    for word in (0..0x360).step_by(8) {
        let mut g = Guest::new(Config::default());
        let mut regs = g.regs(Payload::Store);
        (regs.x[0], regs.x[1]) = (base + layout::MAILBOXES + word, u64::MAX - 1);
        g.stub.resume(0, &regs);
        // Whatever comes back, or nothing: no panic, and the stub goes away when dropped.
        let _ = g.stub.wait(0, Duration::from_millis(100));
    }
}

#[test]
fn two_threads_of_a_stub_run_and_stop_apart() {
    for spin in [0, 20_000] {
        let mut g = Guest::new(Config { vcpus: 2, spin, ..Config::default() });
        let spinning = g.regs(Payload::Spin);
        g.stub.resume(1, &spinning);
        for nr in 0..200 {
            let mut regs = g.regs(Payload::Svc);
            regs.x[8] = nr;
            regs.tpidr = nr * 3;
            let e = g.run(&regs);
            assert_eq!((e.syscall, e.regs.tpidr), (nr as u32, nr * 3));
        }
        g.stub.kick(1).expect("kick");
        assert_eq!(g.stub.wait(1, LIMIT).expect("kicked").signal, libc::SIGUSR1);
    }
}

/// A guest process's `fork` is the stub's `fork`: the child must accept the parent's signed pointers.
#[test]
fn a_fork_keeps_the_pointer_authentication_keys() {
    const HWCAP_PACA: u64 = 1 << 30;
    // SAFETY: a plain query.
    if unsafe { libc::getauxval(libc::AT_HWCAP) } & HWCAP_PACA == 0 {
        eprintln!("this host has no pointer authentication");
        return;
    }
    fn sign(pointer: u64) -> u64 {
        let signed: u64;
        // SAFETY: `pacia1716` signs x17 with the modifier in x16 and touches nothing else.
        unsafe { std::arch::asm!("hint #8", inout("x17") pointer => signed, in("x16") 7u64, options(nomem, nostack)) };
        signed
    }
    let pointer = sign as *const () as u64;
    let signed = sign(pointer);
    assert_ne!(signed, pointer, "signed");
    // SAFETY: the child only computes and exits.
    let status = unsafe {
        let child = libc::fork();
        if child == 0 {
            libc::_exit(i32::from(sign(pointer) != signed));
        }
        let mut status = 0;
        assert_eq!(libc::waitpid(child, &mut status, 0), child);
        status
    };
    assert_eq!(status, 0, "the child signs as the parent does");
}
