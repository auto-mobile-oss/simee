//! A hostile guest (simee#6234): it can run any instruction in the stub process with any registers. arm64 Linux only.
#![cfg(all(target_os = "linux", target_arch = "aarch64"))]

use std::time::Duration;

use simee_emu_arm64stub::asm::{self, Payload};
use simee_emu_arm64stub::filter::{SYS_CLONE, SYS_FUTEX, SYS_MMAP, SYS_MPROTECT, SYS_RECVMSG, SYS_RT_SIGRETURN};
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

    /// The same as a forked stub, its parent gone.
    fn forked(config: Config) -> Self {
        let mut g = Self::new(config);
        g.stub = g.stub.fork().expect("a fork");
        g
    }

    /// Both ways a stub starts: every test of what a guest can do runs in each.
    fn both(config: Config) -> [Self; 2] {
        [Self::new(config), Self::forked(config)]
    }

    fn read<const N: usize>(&self, at: u64) -> [u8; N] {
        let mut data = [0; N];
        self.ram.read((1 << 20) + (at - DATA), &mut data);
        data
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
        for g in Guest::both(Config { base, vcpus: 2, ..Config::default() }) {
            let (maps, fds, threads) = g.seen_by_the_host();
            for line in &maps {
                let start = u64::from_str_radix(line.split('-').next().expect("start"), 16).expect("hex");
                assert!(start == CODE || start == DATA || (base..base + layout::REGION).contains(&start), "{line}");
            }
            // The supervisor's socket, standard output and error on /dev/null, guest RAM and the acknowledgement.
            assert_eq!(fds.len(), 5, "{fds:?}");
            assert!(fds.iter().any(|f| f.contains("simee-guest-ram")), "{fds:?}");
            assert!(fds.iter().any(|f| f.contains("eventfd")), "{fds:?}");
            assert!(fds.iter().any(|f| f.starts_with("socket:")), "{fds:?}");
            assert_eq!(threads, 4, "the forker, two vCPUs and the mapper");
            // Every thread is filtered: the forker once, the others by it and their own.
            let mut filters: Vec<String> = std::fs::read_dir(format!("/proc/{}/task", g.stub.pid()))
                .expect("threads")
                .map(|t| {
                    let status = std::fs::read_to_string(t.expect("thread").path().join("status")).expect("status");
                    let field = |name| status.lines().find_map(|l| l.strip_prefix(name)).map(str::trim).map(str::to_owned);
                    assert_eq!(field("Seccomp:").as_deref(), Some("2"));
                    field("Seccomp_filters:").unwrap_or_default()
                })
                .collect();
            filters.sort();
            // Docker's own profile, and any the host puts on everything, add the same to each.
            let count: Vec<u32> = filters.iter().filter_map(|f| f.parse().ok()).collect();
            if count.len() == 4 {
                assert_eq!(count[1..], [count[0] + 1; 3], "{count:?}");
            }
        }
    }
}

#[test]
fn no_system_call_from_guest_code_reaches_the_host() {
    for mut g in Guest::both(Config::default()) {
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
}

#[test]
fn no_system_call_instruction_of_the_stub_does_more_than_return_or_wake() {
    for mut g in Guest::both(Config::default()) {
        let marker = marker("stub");
        let args = hostile(&g, &marker);
        let before = g.seen_by_the_host();
        let sites = asm::sites();
        let svcs = asm::svcs();
        assert!(svcs.len() >= 35, "{svcs:?}");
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
}

/// What the forker's filter allows with the arguments it allows, asked by a guest: its own filter has none of it.
#[test]
fn a_guest_making_the_forkers_calls_is_trapped() {
    for mut g in Guest::both(Config::default()) {
        let base = g.stub.base();
        let before = g.seen_by_the_host();
        for (nr, args) in [
            (SYS_CLONE, [layout::CLONE_FORK_FLAGS, 0, 0, 0, 0, 0]),
            (SYS_CLONE, [layout::CLONE_THREAD_FLAGS, 0, 0, 0, 0, 0]),
            (SYS_RECVMSG, [layout::fd::CONTROL, base + layout::FORK_PAGE, 0, 0, 0, 0]),
            (SYS_MMAP, [base + layout::MAILBOXES, layout::SHARED_LEN, 3, 0x11, layout::fd::NEW_CHANNEL, layout::SHARED_LEN]),
        ] {
            for &svc in &asm::svcs() {
                let mut regs = g.regs(Payload::Svc);
                regs.pc = base + svc;
                regs.x[..6].copy_from_slice(&args);
                regs.x[8] = u64::from(nr);
                let e = g.run(&regs);
                assert_eq!((e.signal, e.syscall, e.address), (libc::SIGSYS, nr, base + svc + 4), "{nr} at +{svc:#x}");
            }
        }
        assert_eq!(g.seen_by_the_host(), before);
    }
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
    for word in (0..0x370).step_by(8) {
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

fn hwcap(bit: u64) -> bool {
    // SAFETY: a plain query.
    unsafe { libc::getauxval(libc::AT_HWCAP) & bit != 0 }
}

/// Signs a pointer with a stub process's own key.
fn sign(g: &mut Guest) -> u64 {
    let mut regs = g.regs(Payload::Sign);
    (regs.x[16], regs.x[17]) = (7, CODE);
    let e = g.run(&regs);
    assert_eq!(e.signal, libc::SIGSYS, "{e:?}");
    e.regs.x[17]
}

/// A guest process's `fork` is the stub's: the child must accept the parent's signed pointers. A new stub has keys of
/// its own.
#[test]
fn a_fork_keeps_the_pointer_authentication_keys() {
    if !hwcap(1 << 30) {
        eprintln!("this host has no pointer authentication");
        return;
    }
    let mut g = Guest::new(Config::default());
    let parents = sign(&mut g);
    assert_ne!(parents, CODE, "signed");
    let child = g.stub.fork().expect("a fork");
    let parent = std::mem::replace(&mut g.stub, child);
    assert_eq!(sign(&mut g), parents);
    drop(parent);
    let mut other = Guest::new(Config::default());
    assert_ne!(sign(&mut other), parents, "another stub's keys");
}

/// What a guest at `DATA` reads.
fn load(g: &mut Guest, at: u64) -> Event {
    let mut regs = g.regs(Payload::Load);
    regs.x[0] = at;
    g.run(&regs)
}

#[test]
fn a_fork_has_the_parents_mappings_and_then_its_own() {
    let mut g = Guest::new(Config { vcpus: 2, ..Config::default() });
    // A thread of the parent keeps running meanwhile.
    let spinning = g.regs(Payload::Spin);
    g.stub.resume(1, &spinning);
    let before = g.seen_by_the_host();
    let mut child = g.stub.fork().expect("a fork");
    assert_eq!(g.seen_by_the_host(), before, "the parent is as it was");
    assert_ne!(child.pid(), g.stub.pid());

    // Guest RAM is the same pages.
    g.ram.write(1 << 20, &77u64.to_le_bytes());
    let mut parent = std::mem::replace(&mut g.stub, child);
    assert_eq!(load(&mut g, DATA).regs.x[1], 77);
    // Unmapping and protecting in one leaves the other.
    g.stub.unmap(DATA, page_size()).expect("unmap");
    assert_eq!(load(&mut g, DATA).signal, libc::SIGSEGV);
    child = std::mem::replace(&mut g.stub, parent);
    assert_eq!(load(&mut g, DATA).regs.x[1], 77);
    g.stub.protect(DATA + page_size(), page_size(), 1).expect("protect");
    parent = std::mem::replace(&mut g.stub, child);
    let mut regs = g.regs(Payload::Store);
    (regs.x[0], regs.x[1]) = (DATA + page_size(), 5);
    assert_eq!(g.run(&regs).signal, libc::SIGSYS, "still writable in the child");

    // Every word of the child's mailbox is its own: the parent's thread doesn't see it, and still stops when kicked.
    for word in (0..0x370).step_by(8) {
        let mut regs = g.regs(Payload::Store);
        (regs.x[0], regs.x[1]) = (g.stub.base() + layout::MAILBOXES + 4096 + word, u64::MAX);
        g.stub.resume(0, &regs);
        let _ = g.stub.wait(0, LIMIT);
    }
    parent.kick(1).expect("kick");
    let e = parent.wait(1, LIMIT).expect("kicked");
    assert_eq!((e.signal, e.regs.pc), (libc::SIGUSR1, spinning.pc));

    // The child goes on when the parent is gone, and can fork in turn.
    drop(parent);
    let mut grandchild = g.stub.fork().expect("a fork of the fork");
    std::mem::swap(&mut g.stub, &mut grandchild);
    drop(grandchild);
    assert_eq!(load(&mut g, DATA + 8).signal, libc::SIGSEGV, "as unmapped as its parent");
    assert_eq!(load(&mut g, DATA + page_size()).regs.x[1], 5);
    let spin = g.regs(Payload::Spin);
    g.stub.resume(1, &spin);
    g.stub.kick(1).expect("kick");
    assert_eq!(g.stub.wait(1, LIMIT).expect("kicked").signal, libc::SIGUSR1);
}

/// The one memory the forker uses is the guest's to write: the forker writes it again for each message.
#[test]
fn garbage_on_the_fork_page_does_not_stop_a_fork() {
    let mut g = Guest::new(Config::default());
    for word in (0..0xa0).step_by(8) {
        let mut regs = g.regs(Payload::Store);
        (regs.x[0], regs.x[1]) = (g.stub.base() + layout::FORK_PAGE + word, u64::MAX);
        assert_eq!(g.run(&regs).signal, libc::SIGSYS);
    }
    // Either way the supervisor is told, and the parent's mappings and descriptors are as they were.
    let before = g.seen_by_the_host();
    match g.stub.fork() {
        Ok(child) => {
            drop(child);
            assert_eq!(g.seen_by_the_host(), before);
        }
        Err(e) => eprintln!("the fork was refused: {e}"),
    }
}

#[test]
fn a_forked_mapper_still_kills_rather_than_map_over_the_region() {
    let mut g = Guest::forked(Config::default());
    let r = g.stub.unchecked_request(SYS_MPROTECT, BASE_HIGH + layout::REQUEST, page_size(), 3);
    assert!(matches!(r, Err(Error::Died(_))), "{r:?}");
    assert_eq!(g.stub.end(LIMIT), Some(libc::SIGSYS));
}

#[test]
fn a_dead_stub_does_not_fork() {
    let mut g = Guest::new(Config::default());
    let _ = g.stub.unchecked_request(SYS_MMAP, BASE_HIGH, page_size(), 7);
    assert_eq!(g.stub.end(LIMIT), Some(libc::SIGSYS));
    assert!(g.stub.fork().is_err());
}

/// Vector registers of `seed`'s own.
fn vectors(seed: u64) -> [[u64; 2]; 32] {
    std::array::from_fn(|i| [seed + 2 * i as u64, seed + 2 * i as u64 + 1])
}

/// Two guest threads taking turns on one stub thread: each sees its own registers and none of the other's.
#[test]
fn vector_registers_follow_the_guest_thread() {
    for mut g in Guest::both(Config::default()) {
        // A thread loads its registers from memory: the supervisor sees them.
        let a = vectors(0x1000);
        let bytes: Vec<u8> = a.as_flattened().iter().flat_map(|w| w.to_le_bytes()).collect();
        g.ram.write(1 << 20, &bytes);
        let mut regs = g.regs(Payload::VectorsLoad);
        (regs.x[0], regs.x[1]) = (DATA, 0x1f);
        let first = g.run(&regs);
        assert_eq!((first.signal, first.regs.v, first.regs.fpsr), (libc::SIGTRAP, a, 0x1f));
        // Another, with others, stores what it has.
        let mut regs = g.regs(Payload::VectorsStore);
        regs.x[0] = DATA + 0x1000;
        (regs.v, regs.fpsr) = (vectors(0x2000), 1);
        let second = g.run(&regs);
        assert_eq!((second.regs.v, second.regs.x[1]), (vectors(0x2000), 1));
        let stored: [u8; 512] = g.read(DATA + 0x1000);
        let want: Vec<u8> = vectors(0x2000).as_flattened().iter().flat_map(|w| w.to_le_bytes()).collect();
        assert_eq!(stored.as_slice(), want);
        // The first again, as the supervisor kept it.
        let mut regs = first.regs;
        regs.pc = CODE + asm::payload(Payload::VectorsStore);
        regs.x[0] = DATA + 0x2000;
        g.run(&regs);
        assert_eq!(g.read::<512>(DATA + 0x2000).as_slice(), bytes);
    }
}

/// A guest told of no SVE runs it all the same on a host that has it: the next guest thread on the stub thread gets
/// none of those registers, and the supervisor hears they were used.
#[test]
fn scalable_vector_registers_do_not_pass_to_the_next_thread() {
    if !hwcap(1 << 22) {
        eprintln!("this host has no SVE: nothing tested");
        return;
    }
    let length: u64;
    // SAFETY: the vector length in bytes, into a register.
    unsafe { std::arch::asm!(".arch_extension sve", "rdvl {}, #1", ".arch_extension nosve", out(reg) length, options(nomem, nostack)) };
    eprintln!("SVE with {length} byte vectors");
    let predicate = (length / 8) as usize;
    for mut g in Guest::both(Config::default()) {
        let quiet = g.regs(Payload::Svc);
        assert!(!g.run(&quiet).sve);
        let filled = g.run(&g.regs(Payload::SveFill));
        assert_eq!((filled.signal, filled.sve), (libc::SIGTRAP, true));
        assert_eq!(filled.regs.v, [[0x5a5a_5a5a_5a5a_5a5a; 2]; 32], "the low 128 bits are FP and SIMD's, and kept");

        let mut regs = g.regs(Payload::SveStore);
        (regs.x[0], regs.x[1]) = (DATA, DATA + 0x2000);
        g.ram.write(1 << 20, &[0xee; 0x4000]);
        g.run(&regs);
        let predicates: [u8; 17 * 32] = g.read(DATA);
        assert!(predicates[..17 * predicate].iter().all(|&b| b == 0), "predicates and FFR: {predicates:x?}");
        for n in 0..32 * length {
            assert_eq!(g.read::<1>(DATA + 0x2000 + n), [0], "byte {n} of the registers");
        }
        // The one that used it, resumed, keeps what a system call would.
        let mut regs = filled.regs;
        regs.pc = CODE + asm::payload(Payload::VectorsStore);
        regs.x[0] = DATA + 0x6000;
        g.run(&regs);
        assert_eq!(g.read::<512>(DATA + 0x6000), [0x5a; 512]);
    }
}

/// The handler reads a frame's records to cut them off. A guest can call it with records of its own making: it stops.
#[test]
fn the_handler_stops_at_records_that_lead_nowhere() {
    for size in [0u32, 7, 8, 16, u32::MAX] {
        let mut g = Guest::new(Config::default());
        const CONTEXT: u64 = 464;
        g.ram.write((1 << 20) + CONTEXT, &(0x4650_8001u64 | 528 << 32).to_le_bytes());
        g.ram.write((1 << 20) + CONTEXT + 528, &(0x5356_4501u64 | u64::from(size) << 32).to_le_bytes());
        let mut regs = g.regs(Payload::Svc);
        regs.pc = g.stub.base() + asm::handler().0;
        regs.sp = g.stub.base() + layout::STACKS + layout::STACK_GAP + layout::STACK_LEN - 16;
        (regs.x[0], regs.x[1], regs.x[2]) = (libc::SIGBUS as u64, DATA, DATA);
        let e = g.run(&regs);
        assert_eq!((e.signal, e.sve), (libc::SIGBUS, size > 16), "{size}");
    }
}

/// With its keys off a stub signs nothing, spawned or forked, so what a guest told of no pointer authentication runs
/// is a no-op in every process. No filter lets guest code turn them on again (`prctl` traps).
#[test]
fn a_stub_without_pointer_authentication_signs_nothing() {
    for mut g in Guest::both(Config { no_pac: true, ..Config::default() }) {
        assert_eq!(sign(&mut g), CODE);
        // PR_PAC_SET_ENABLED_KEYS, all four on.
        let mut regs = g.regs(Payload::Svc);
        (regs.x[8], regs.x[0], regs.x[1], regs.x[2]) = (167, 60, 0xf, 0xf);
        let e = g.run(&regs);
        assert_eq!((e.signal, e.syscall), (libc::SIGSYS, 167), "{e:?}");
        assert_eq!(sign(&mut g), CODE);
    }
}
