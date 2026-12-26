//! Small guests, each run by every engine there is on this host: the way into long mode, faults, interrupts, `hlt`, system
//! calls, and code that changes itself.

mod rig;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use emu_hvf::{GuestRam, RamRange};
use emu_x86cpu::{CpuModel, CpuState};
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Clock, End, Engine, Message, host_model, tsc_hz};

#[test]
fn the_way_from_a_reset_to_long_mode() {
    const REAL: u64 = 0x8000;
    // As a boot loader does it: real mode, protected mode, then paging and a far jump into 64-bit code.
    let real = assemble(16, REAL, |a| {
        a.cli()?;
        a.xor(eax, eax)?;
        a.mov(ds, eax)?;
        a.mov(dword_ptr(0x7000), 0x3f | (GDT as i32) << 16)?;
        a.mov(word_ptr(0x7004), 0)?;
        a.lgdt(fword_ptr(0x7000))?;
        a.mov(eax, cr0)?;
        a.or(eax, 1)?;
        a.mov(cr0, eax)?;
        // jmp 38h:8100h, into 32-bit code.
        a.db(&[0x66, 0xea, 0x00, 0x81, 0x00, 0x00, 0x38, 0x00])
    });
    let protected = assemble(32, REAL + 0x100, |a| {
        a.mov(eax, i32::from(KDATA))?;
        a.mov(ds, eax)?;
        a.mov(ss, eax)?;
        a.mov(eax, 0xa0)?;
        a.mov(cr4, eax)?;
        a.mov(eax, ROOT as i32)?;
        a.mov(cr3, eax)?;
        a.mov(ecx, 0xc000_0080u32)?;
        a.rdmsr()?;
        a.or(eax, 0x100)?;
        a.wrmsr()?;
        a.mov(eax, cr0)?;
        a.or(eax, 0x8000_0000u32)?;
        a.mov(cr0, eax)?;
        // jmp 8:CODE
        a.db(&[0xea, 0x00, 0x00, 0x10, 0x00, 0x08, 0x00])
    });
    let long = assemble(64, CODE, |a| {
        a.mov(ecx, 0xc000_0080u32)?;
        a.rdmsr()?;
        say(a, eax)?;
        a.mov(rbx, 0x1_0000_0000u64)?;
        a.shr(rbx, 20)?;
        say(a, ebx)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &long);
        g.ram.write(REAL, &real).expect("in RAM");
        g.ram.write(REAL + 0x100, &protected).expect("in RAM");
        let mut s = CpuState::reset(true);
        s.seg[emu_x86cpu::seg::CS].base = 0;
        s.seg[emu_x86cpu::seg::CS].selector = 0;
        s.rip = REAL;
        g.machine.set_boot_state(s).expect("before it runs");
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0x500, 0x1000]), "{engine:?}");
    }
}

/// The handler maps the page it was called for, so the instruction is run again and does its work.
#[test]
fn a_page_fault_is_fixed_and_the_instruction_runs_again() {
    const MISSING: u64 = 0x18_0000;
    let entry = TABLE + (MISSING >> 12) * 8;
    let ran = run(|a| {
        let mut handler = a.create_label();
        gate(a, 14, handler, 0)?;
        a.mov(qword_ptr(entry), 0)?;
        a.invlpg(byte_ptr(MISSING))?;
        a.mov(ecx, 5)?;
        a.mov(dword_ptr(MISSING + 0x123), 0x4567)?;
        a.add(dword_ptr(MISSING + 0x123), ecx)?;
        a.mov(ebx, dword_ptr(MISSING + 0x123))?;
        say(a, ebx)?;
        a.mov(rbx, qword_ptr(entry))?;
        say(a, ebx)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.push(rax)?;
        a.push(rdx)?;
        a.mov(rax, qword_ptr(rsp + 16))?;
        say(a, eax)?;
        a.mov(rax, cr2)?;
        say(a, eax)?;
        a.mov(qword_ptr(entry), (MISSING | 3) as i32)?;
        a.pop(rdx)?;
        a.pop(rax)?;
        a.add(rsp, 8)?;
        a.iretq()
    });
    // A write to a page that isn't there; then the entry has its accessed and dirty bits.
    assert_eq!(ran.said, [2, MISSING as u32 + 0x123, 0x456c, MISSING as u32 | 0x63]);
}

/// SDM volume 2B, "POPF/POPFD/POPFQ", in 64-bit mode at privilege level 0: every flag but VM, VIF and VIP comes from the stack, RF is
/// cleared, and the bits without a name stay.
#[test]
fn popfq_loads_the_flags_it_may_and_a_single_step_comes_after_the_next_instruction() {
    const TF: u32 = 1 << 8;
    const LOADED: u32 = 0x24_7ed5;
    let values: Vec<u32> = (0..32).map(|bit| 1 << bit).chain([0, LOADED, u32::MAX]).map(|v| v & !TF).collect();
    let ran = run(|a| {
        for v in &values {
            a.mov(eax, *v)?;
            a.push(rax)?;
            a.popfq()?;
            a.pushfq()?;
            a.pop(rbx)?;
            a.push(0)?;
            a.popfq()?;
            say(a, ebx)?;
        }
        let (mut handler, mut after) = (a.create_label(), a.create_label());
        gate(a, 1, handler, 0)?;
        a.push(TF as i32)?;
        a.popfq()?;
        a.mov(ebx, 0x1234)?;
        a.set_label(&mut after)?;
        a.mov(ebx, 0x5678)?;
        say(a, ebx)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.push(rax)?;
        a.push(rcx)?;
        a.push(rdx)?;
        a.mov(rax, qword_ptr(rsp + 24))?;
        a.lea(rcx, qword_ptr(after))?;
        a.sub(rax, rcx)?;
        say(a, eax)?;
        say(a, ebx)?;
        a.and(qword_ptr(rsp + 40), !(TF as i32))?;
        a.pop(rdx)?;
        a.pop(rcx)?;
        a.pop(rax)?;
        a.iretq()
    });
    let expect = values.iter().map(|v| v & LOADED | 2).chain([0, 0x1234, 0x5678]);
    assert_eq!(ran.said, expect.collect::<Vec<u32>>());
}

/// The host may keep the vCPU's thread waiting at any point, and a period that is over by then is one more interrupt: when the tenth
/// handler returns, IF is on until `cli`. So the guest counts its halts, and says how many interrupts there were and when each halt
/// ended. No delay brings the tenth interrupt before ten periods are over, or an eleventh before eleven.
#[test]
fn a_periodic_timer_ends_every_halt() {
    const HALTS: u32 = 10;
    /// Of the crystal's 1 MHz: 2 ms.
    const PERIOD: u32 = 2000;
    let code = assemble(64, CODE, |a| {
        // The TSC without its low bits, so that 32 of them last for minutes.
        let say_when = |a: &mut CodeAssembler| {
            now(a)?;
            a.shr(rax, 10)?;
            say(a, eax)
        };
        let (mut handler, mut again) = (a.create_label(), a.create_label());
        gate(a, 0x40, handler, 0)?;
        apic_on(a)?;
        // Divide by 1, periodic.
        a.mov(dword_ptr(rsi + 0x3e0), 0xb)?;
        a.mov(dword_ptr(rsi + 0x320), 1 << 17 | 0x40)?;
        a.xor(edi, edi)?;
        a.mov(ebx, HALTS)?;
        say_when(a)?;
        a.mov(dword_ptr(rsi + 0x380), PERIOD)?;
        a.set_label(&mut again)?;
        a.sti()?;
        a.hlt()?;
        a.cli()?;
        say_when(a)?;
        a.dec(ebx)?;
        a.jnz(again)?;
        say(a, edi)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.inc(edi)?;
        a.mov(dword_ptr(rsi + 0xb0), 0)?;
        a.iretq()
    });
    let period = (tsc_hz() * u64::from(PERIOD) / 1_000_000) >> 10;
    for engine in engines() {
        // Whether the period is too long shows only when the host is in time. That is asked of one halt in all the runs, and a longer
        // period can't look like a shorter one: a halt that ends late never makes the time since the start less.
        let in_time = (0..20).any(|_| {
            let begin = Instant::now();
            let ran = Guest::new(engine, &code).run();
            let took = begin.elapsed();
            assert_eq!((&ran.end, ran.said.len()), (&End::Stopped, HALTS as usize + 2), "{engine:?}: {ran:?}");
            let (ticks, times) = ran.said.split_last().expect("what it said");
            let since: Vec<u64> = times[1..].iter().map(|t| t.wrapping_sub(times[0]).into()).collect();
            assert!(*ticks >= HALTS, "{engine:?}: {ticks} interrupts ended {HALTS} halts");
            // By the guest's clock but for what is rounded, and by the host's but for its rate, which was measured.
            let last = (u64::from(*ticks), &since[HALTS as usize - 1]);
            let early = (1..).zip(&since).chain([last]).find(|(n, t)| *t * 100 < n * period * 99);
            assert_eq!(early, None, "{engine:?}: so many periods of {period} weren't over then, {ticks} at the end: {since:?}");
            assert!(took >= Duration::from_micros(u64::from(PERIOD)) * *ticks * 9 / 10, "{engine:?}: {ticks} periods took {took:?}");
            (1..).zip(&since).any(|(n, t)| *t < 2 * n * period)
        });
        assert!(in_time, "{engine:?}: no halt ended before two periods were over");
    }
}

/// Nothing in the loop leaves the guest, so the interrupt has to come to it.
#[test]
fn a_deadline_stops_a_loop() {
    let ran = run(|a| {
        let (mut handler, mut done, mut spin) = (a.create_label(), a.create_label(), a.create_label());
        gate(a, 0x41, handler, 0)?;
        apic_on(a)?;
        a.mov(dword_ptr(rsi + 0x320), 2 << 17 | 0x41)?;
        a.rdtsc()?;
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        a.add(rax, (tsc_hz() / 200) as i32)?;
        a.mov(rbp, rax)?;
        a.mov(rdx, rax)?;
        a.shr(rdx, 32)?;
        a.mov(ecx, 0x6e0)?;
        a.wrmsr()?;
        a.sti()?;
        a.set_label(&mut spin)?;
        a.inc(rdi)?;
        a.jmp(spin)?;
        a.set_label(&mut handler)?;
        a.rdtsc()?;
        a.shl(rdx, 32)?;
        a.or(rax, rdx)?;
        a.xor(ebx, ebx)?;
        a.cmp(rax, rbp)?;
        a.setae(bl)?;
        say(a, ebx)?;
        a.jmp(done)?;
        a.set_label(&mut done)?;
        exit(a)
    });
    assert_eq!(ran.said, [1], "not before the deadline");
}

/// The deadline is a value of the guest's counter, so it comes sooner when the guest sets that forward.
#[test]
fn a_new_counter_moves_the_deadline() {
    const FAR: u32 = 1 << 20;
    let begin = Instant::now();
    let ran = run(|a| {
        let mut handler = a.create_label();
        gate(a, 0x41, handler, 0)?;
        apic_on(a)?;
        a.mov(dword_ptr(rsi + 0x320), 2 << 17 | 0x41)?;
        // Over 2^52 ticks from now: weeks.
        a.rdtsc()?;
        a.add(edx, FAR as i32)?;
        a.mov(ecx, 0x6e0)?;
        a.wrmsr()?;
        // A hundredth of a second before it.
        a.sub(eax, (tsc_hz() / 100) as i32)?;
        a.sbb(edx, 0)?;
        a.mov(ecx, 0x10)?;
        a.wrmsr()?;
        a.sti()?;
        a.hlt()?;
        a.ud2()?;
        a.set_label(&mut handler)?;
        a.rdtsc()?;
        a.shr(edx, 20)?;
        say(a, edx)?;
        exit(a)
    });
    assert_eq!((ran.end, ran.said), (End::Stopped, vec![1]));
    assert!(begin.elapsed() >= Duration::from_millis(9), "it came after {:?}", begin.elapsed());
}

/// The value that was set and TSC_AUX, in halves of registers whose other halves are cleared, and no flag changes.
#[test]
fn the_counter_goes_on_from_what_was_set() {
    let ran = run(|a| {
        wrmsr(a, 0xc000_0103, 77)?;
        wrmsr(a, 0x10, 0x5_ffff_0000)?;
        for aux in [false, true] {
            a.mov(rax, -1i64)?;
            a.mov(rcx, rax)?;
            a.mov(rdx, rax)?;
            // CF is on, in the host's flags alone.
            a.add(rbx, 0)?;
            a.stc()?;
            if aux {
                a.rdtscp()?
            } else {
                a.rdtsc()?
            }
            a.setc(bl)?;
            a.movzx(ebx, bl)?;
            a.mov(rdi, rax)?;
            a.mov(rbp, rdx)?;
            // `say` uses RAX and RDX.
            say(a, ebx)?;
            a.mov(rax, rdi)?;
            a.or(rax, rbp)?;
            a.shr(rax, 32)?;
            say(a, eax)?;
            a.shl(rbp, 32)?;
            a.or(rdi, rbp)?;
            a.mov(rsi, 0x5_ffff_0000u64)?;
            // Less than a minute has gone by, and more than nothing.
            a.sub(rdi, rsi)?;
            a.shr(rdi, 38)?;
            say(a, edi)?;
        }
        say(a, ecx)?;
        a.shr(rcx, 32)?;
        say(a, ecx)?;
        exit(a)
    });
    assert_eq!(ran.said, [1, 0, 0, 1, 0, 0, 77, 0]);
}

/// A counter that the timers' thread sees far ahead of the vCPU, which asks `behind` times before it is there too.
struct Apart {
    behind: u64,
    asked: AtomicU64,
}

const DEADLINE: u64 = 5000;

impl Clock for Apart {
    fn now(&self) -> Option<u64> {
        if std::thread::current().name() == Some("x86 timers") {
            return Some(DEADLINE + 1);
        }
        Some(if self.asked.fetch_add(1, Ordering::Relaxed) < self.behind { DEADLINE - 1 } else { DEADLINE + 1 })
    }
}

/// The alarm rings, and the vCPU finds that it isn't time yet: it has to ring again.
#[test]
fn a_timer_that_rings_early_is_not_lost() {
    let code = assemble(64, CODE, |a| {
        let (mut handler, mut spin) = (a.create_label(), a.create_label());
        gate(a, 0x41, handler, 0)?;
        apic_on(a)?;
        a.mov(dword_ptr(rsi + 0x320), 2 << 17 | 0x41)?;
        wrmsr(a, 0x6e0, DEADLINE)?;
        a.sti()?;
        a.set_label(&mut spin)?;
        a.inc(rdi)?;
        a.jmp(spin)?;
        a.set_label(&mut handler)?;
        say(a, ecx)?;
        exit(a)
    });
    for engine in engines() {
        let clock = Arc::new(Apart { behind: 100, asked: AtomicU64::new(0) });
        let ran = Guest::with_clock(engine, &code, clock.clone()).run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0x6e0]), "{engine:?}");
        assert!(clock.asked.load(Ordering::Relaxed) > clock.behind, "{engine:?}: it came before its time");
    }
}

/// Goes on by 10 us each time somebody looks.
struct Jumps(AtomicU64);

impl Clock for Jumps {
    fn now(&self) -> Option<u64> {
        let now = self.0.fetch_add(tsc_hz() / 100_000, Ordering::Relaxed);
        assert!(now < tsc_hz() * 3600, "it is asked for ever");
        Some(now)
    }
}

/// A period of 1 us is over again whenever the timer is set.
#[test]
fn a_timer_too_fast_to_follow_leaves_time_for_the_guest() {
    let code = assemble(64, CODE, |a| {
        let mut spin = a.create_label();
        apic_on(a)?;
        a.mov(dword_ptr(rsi + 0x3e0), 0xb)?;
        a.mov(dword_ptr(rsi + 0x320), 1 << 17 | 0x40)?;
        a.mov(dword_ptr(rsi + 0x380), 1)?;
        a.mov(ecx, 100)?;
        a.set_label(&mut spin)?;
        a.dec(ecx)?;
        a.jnz(spin)?;
        say(a, ecx)?;
        exit(a)
    });
    for engine in engines() {
        let ran = Guest::with_clock(engine, &code, Arc::new(Jumps(AtomicU64::new(0)))).run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0]), "{engine:?}");
    }
}

/// Other host memory at an address that had code: a function there answers for the memory that is there now.
#[test]
fn code_in_host_memory_goes_with_it() {
    const WINDOW: u64 = 0x1000_0000;
    let code = assemble(64, CODE, |a| {
        let (mut again, mut wait) = (a.create_label(), a.create_label());
        a.xor(ebx, ebx)?;
        a.set_label(&mut again)?;
        a.mov(rcx, WINDOW)?;
        a.call(rcx)?;
        say(a, eax)?;
        a.inc(ebx)?;
        a.set_label(&mut wait)?;
        a.in_(al, TOLD as i32)?;
        a.cmp(al, bl)?;
        a.jb(wait)?;
        a.cmp(ebx, 3)?;
        a.jb(again)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let window = |n: u8| {
            let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"));
            // mov eax, n; ret
            ram.write(0, &[0xb8, n, 0, 0, 0, 0xc3]).expect("in RAM");
            Arc::new(RamRange::new(ram, 0, 1 << 16).expect("in RAM"))
        };
        g.machine.map_host(window(0), WINDOW).expect("nothing is there");
        let ran = g.run_beside(|| {
            for n in 1..=3u8 {
                while g.ports.said.lock().expect("no panic").len() < usize::from(n) {
                    std::thread::yield_now();
                }
                g.machine.unmap_host(WINDOW, 1 << 16).expect("mapped");
                g.machine.map_host(window(n), WINDOW).expect("nothing is there");
                g.ports.told.store(n, Ordering::SeqCst);
            }
        });
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0, 1, 2]), "{engine:?}");
    }
}

/// The local APIC's page over RAM that the guest has used: its registers are there while it is, and the RAM is as it was after.
#[test]
fn the_local_apic_hides_ram() {
    const PAGE: u64 = 0x18_0000;
    let ran = run(|a| {
        let base = |a: &mut CodeAssembler, page: u64| wrmsr(a, 0x1b, page | 0x900);
        // The version register, and one that takes a write: the task priority.
        let both = |a: &mut CodeAssembler| {
            a.mov(ebx, dword_ptr(PAGE + 0x30))?;
            say(a, ebx)?;
            a.mov(ebx, dword_ptr(PAGE + 0x80))?;
            say(a, ebx)
        };
        a.mov(dword_ptr(PAGE + 0x30), 0x1234)?;
        a.mov(dword_ptr(PAGE + 0x80), 0x5678)?;
        both(a)?;
        base(a, PAGE)?;
        a.mov(dword_ptr(PAGE + 0x80), 0x21)?;
        a.lock().add(dword_ptr(PAGE + 0x80), 1)?;
        both(a)?;
        base(a, APIC)?;
        both(a)?;
        exit(a)
    });
    assert_eq!(ran.said, [0x1234, 0x5678, emu_lapic::VERSION, 0x22, 0x1234, 0x5678]);
}

/// No block has an SSE instruction while CR0.TS is set, and one has it again after.
#[test]
fn what_was_interpreted_in_one_mode_is_translated_in_another() {
    const ROUNDS: u32 = 5000;
    let code = assemble(64, CODE, |a| {
        let (mut handler, mut again) = (a.create_label(), a.create_label());
        gate(a, 7, handler, 0)?;
        a.mov(ecx, ROUNDS)?;
        a.mov(rax, cr0)?;
        a.or(eax, 8)?;
        a.mov(cr0, rax)?;
        a.set_label(&mut again)?;
        a.movdqa(xmm0, xmm1)?;
        a.dec(ecx)?;
        a.jnz(again)?;
        say(a, ecx)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.clts()?;
        a.iretq()
    });
    for engine in engines() {
        let ran = Guest::new(engine, &code).run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0]), "{engine:?}");
        assert!(engine == Engine::Interpret || ran.counters.interpreted < 1000, "{:?}", ran.counters);
    }
}

/// A device's length may be anything.
#[test]
fn a_write_past_the_end_of_memory_is_clamped() {
    for engine in engines() {
        let g = Guest::new(engine, &assemble(64, CODE, exit));
        let (done, wait) = std::sync::mpsc::channel();
        let machine = g.machine.clone();
        std::thread::spawn(move || {
            machine.ram_written(CODE, u64::MAX);
            machine.ram_written(u64::MAX, u64::MAX);
            done.send(())
        });
        wait.recv_timeout(Duration::from_secs(20)).expect("it goes through all addresses");
    }
}

#[test]
fn system_calls_from_user_mode() {
    let ran = run(|a| {
        let (mut user, mut system, mut again, mut fault) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        gate(a, 13, fault, 0)?;
        wrmsr(a, 0xc000_0081, 0x18 << 48 | u64::from(KCODE) << 32)?;
        a.lea(rax, qword_ptr(system))?;
        a.mov(rdx, rax)?;
        a.shr(rdx, 32)?;
        a.mov(ecx, 0xc000_0082u32)?;
        a.wrmsr()?;
        wrmsr(a, 0xc000_0084, 0x200)?;
        a.push(i32::from(UDATA))?;
        a.push(0x18_0000)?;
        a.push(0x202)?;
        a.push(i32::from(UCODE))?;
        a.lea(rax, qword_ptr(user))?;
        a.push(rax)?;
        a.iretq()?;

        a.set_label(&mut user)?;
        a.mov(ebx, 1000)?;
        a.xor(edi, edi)?;
        a.set_label(&mut again)?;
        a.mov(eax, ebx)?;
        a.syscall()?;
        a.add(edi, eax)?;
        a.dec(ebx)?;
        a.jne(again)?;
        // Only the kernel may: #GP, which ends the test.
        a.cli()?;

        a.set_label(&mut system)?;
        a.mov(r8, rsp)?;
        a.mov(esp, KERNEL_STACK as u32)?;
        a.push(rcx)?;
        a.push(r11)?;
        a.add(eax, eax)?;
        a.pop(r11)?;
        a.pop(rcx)?;
        a.mov(rsp, r8)?;
        a.sysretq()?;

        a.set_label(&mut fault)?;
        say(a, edi)?;
        a.mov(rax, qword_ptr(rsp + 16))?;
        say(a, eax)?;
        a.mov(rax, qword_ptr(rsp + 40))?;
        say(a, eax)?;
        a.lea(rax, qword_ptr(rsp + 48))?;
        say(a, eax)?;
        exit(a)
    });
    assert_eq!(
        ran.said,
        [1000 * 1001, u32::from(UCODE), u32::from(UDATA), KERNEL_STACK as u32],
        "the sum, and the frame on the TSS's stack"
    );
}

/// To the 64-bit code at `user` for the first time, on a stack of its own.
fn to_user(a: &mut CodeAssembler, user: CodeLabel) -> Result<(), IcedError> {
    a.push(i32::from(UDATA))?;
    a.push(0x18_0000)?;
    a.push(0x202)?;
    a.push(i32::from(UCODE))?;
    a.lea(rax, qword_ptr(user))?;
    a.push(rax)?;
    a.iretq()
}

/// LSTAR at `system`, and an FMASK without TF.
fn calls_go_to(a: &mut CodeAssembler, system: CodeLabel) -> Result<(), IcedError> {
    a.lea(rax, qword_ptr(system))?;
    a.xor(edx, edx)?;
    a.mov(ecx, 0xc000_0082u32)?;
    a.wrmsr()?;
    wrmsr(a, 0xc000_0084, 0x4_0200)
}

/// One page of user code at three addresses of one process, which adds up every RIP that it or the kernel gets to see, and calls another of
/// the three. Then a store by one of the addresses changes it for all.
#[test]
fn a_page_of_user_code_at_three_addresses() {
    const FRAME: u64 = 0x15_0000;
    const AT: [u64; 3] = [FRAME + 0x40, 0x16_1040, 0x17_0040];
    const ROUNDS: u32 = 700;
    let code = assemble(64, CODE, |a| {
        let (mut user, mut system) = (a.create_label(), a.create_label());
        let (mut undefined, mut missing, mut end) = (a.create_label(), a.create_label(), a.create_label());
        gate(a, 6, undefined, 0)?;
        gate(a, 14, missing, 0)?;
        gate(a, 13, end, 0)?;
        wrmsr(a, 0xc000_0081, 0x18 << 48 | u64::from(KCODE) << 32)?;
        calls_go_to(a, system)?;
        to_user(a, user)?;

        a.set_label(&mut user)?;
        a.mov(esi, 0x4000_0000)?;
        for again in [false, true] {
            let mut round = a.create_label();
            a.xor(edi, edi)?;
            a.mov(ebx, ROUNDS)?;
            a.set_label(&mut round)?;
            for (at, other) in AT.into_iter().zip(AT.into_iter().cycle().skip(1)) {
                a.mov(r15d, other as u32 + 0x80)?;
                a.mov(eax, at as u32)?;
                a.call(rax)?;
            }
            a.dec(ebx)?;
            a.jne(round)?;
            if !again {
                a.mov(r12d, edi)?;
                a.mov(dword_ptr(AT[1] + 50), 0x5_0000)?;
                a.xor(eax, eax)?;
                a.cpuid()?;
            }
        }
        a.cli()?;

        a.set_label(&mut system)?;
        a.add(rdi, rcx)?;
        a.sysretq()?;
        a.set_label(&mut missing)?;
        a.add(rsp, 8)?;
        a.set_label(&mut undefined)?;
        a.add(rdi, qword_ptr(rsp))?;
        a.add(qword_ptr(rsp), 2)?;
        a.iretq()?;
        a.set_label(&mut end)?;
        say(a, r12d)?;
        say(a, edi)?;
        exit(a)
    });
    #[rustfmt::skip]
    let routine = [
        0xe8, 0, 0, 0, 0, // call to the next
        0x58, 0x48, 0x01, 0xc7, // pop rax; add rdi, rax
        0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x01, 0xc7, // lea rax, [rip]; add rdi, rax
        0xb9, 3, 0, 0, 0, 0xff, 0xc9, 0x75, 0xfc, // mov ecx, 3; again: dec ecx; jne again
        0x0f, 0x0b, 0x8b, 0x06, 0x0f, 0x05, // ud2; mov eax, [rsi]; syscall
        0x41, 0xff, 0xd7, 0x48, 0x8d, 0x05, 0, 0, 0, 0, 0x48, 0x01, 0xc7, // call r15; lea rax, [rip]; add rdi, rax
        0x48, 0x81, 0xc7, 0, 0, 1, 0, 0xc3, // add rdi, 10000h; ret
    ];
    let sum = |more: u32| {
        AT.iter().map(|&at| (6 * at as u32 + 5 + 16 + 28 + 30 + 34 + 44 + more).wrapping_mul(ROUNDS)).fold(0, u32::wrapping_add)
    };
    for engine in engines() {
        let g = Guest::new(engine, &code);
        g.ram.write(AT[0], &routine).expect("in RAM");
        g.ram.write(AT[0] + 0x80, &[0xc3]).expect("in RAM");
        for at in AT {
            g.word(TABLE + 8 * (at >> 12), FRAME | 7);
        }
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![sum(0x1_0000), sum(0x5_0000)]), "{engine:?}");
    }
}

/// SS keeps the RPL of STAR's selector and CS doesn't (SDM 2B, SYSCALL), as on the CPUs that `emu-x86diff`'s tests/calls.rs asks.
#[test]
fn a_system_call_takes_the_stack_segment_as_star_has_it() {
    for rpl in 0..4u16 {
        let ran = run(|a| {
            let (mut user, mut system, mut again, mut fault) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
            gate(a, 13, fault, 0)?;
            wrmsr(a, 0xc000_0081, u64::from(0x18 | rpl) << 48 | u64::from(KCODE | rpl) << 32)?;
            calls_go_to(a, system)?;
            to_user(a, user)?;

            a.set_label(&mut user)?;
            a.mov(ebx, 1000)?;
            a.xor(esi, esi)?;
            a.mov(edi, -1)?;
            a.xor(ebp, ebp)?;
            a.set_label(&mut again)?;
            a.syscall()?;
            // The user's own.
            a.mov(eax, ss)?;
            a.or(ebp, eax)?;
            a.dec(ebx)?;
            a.jne(again)?;
            a.cli()?;

            // All the bits that were on in one of the calls, and those that were in each.
            a.set_label(&mut system)?;
            a.mov(eax, ss)?;
            a.mov(edx, cs)?;
            a.shl(edx, 16)?;
            a.or(eax, edx)?;
            a.or(esi, eax)?;
            a.and(edi, eax)?;
            a.sysretq()?;

            a.set_label(&mut fault)?;
            say(a, esi)?;
            say(a, edi)?;
            say(a, ebp)?;
            exit(a)
        });
        let kernel = u32::from(KCODE) << 16 | u32::from(KDATA | rpl);
        assert_eq!(ran.said, [kernel, kernel, u32::from(UDATA)], "RPL {rpl}");
    }
}

/// A SYSRET that loads TF and a SYSCALL that leaves it on have their #DB before the next instruction, a POPF and an IRET after it.
#[test]
fn a_single_step_through_system_calls() {
    let ran = run(|a| {
        let (mut user, mut system, mut trap, mut goes_on) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        gate(a, 1, trap, 0)?;
        wrmsr(a, 0xc000_0081, 0x18 << 48 | u64::from(KCODE) << 32)?;
        calls_go_to(a, system)?;
        a.xor(edi, edi)?;
        a.lea(rcx, qword_ptr(user))?;
        a.mov(r11d, 0x302)?;
        a.sysretq()?;

        a.set_label(&mut user)?;
        a.nop()?;
        a.nop()?;
        a.push(0x302)?;
        a.popfq()?;
        a.syscall()?;

        a.set_label(&mut system)?;
        a.nop()?;
        a.ud2()?;

        // Says how far behind `user` or, in the kernel, `system` it came, and DR6.BS. The second one ends the steps, and the third all.
        a.set_label(&mut trap)?;
        a.lea(rsi, qword_ptr(user))?;
        a.lea(rbp, qword_ptr(system))?;
        a.test(byte_ptr(rsp + 8), 3)?;
        a.cmove(rsi, rbp)?;
        a.mov(rbx, qword_ptr(rsp))?;
        a.sub(rbx, rsi)?;
        a.mov(rax, dr6)?;
        a.and(eax, 0x4000)?;
        a.or(ebx, eax)?;
        say(a, ebx)?;
        a.inc(edi)?;
        a.cmp(edi, 2)?;
        a.jb(goes_on)?;
        a.and(dword_ptr(rsp + 16), !0x100)?;
        a.cmp(edi, 3)?;
        a.jb(goes_on)?;
        exit(a)?;
        a.set_label(&mut goes_on)?;
        a.iretq()
    });
    assert_eq!((ran.end, ran.said), (End::Stopped, vec![0x4000, 0x4001, 0x4000]));
}

#[test]
fn a_level_interrupt_of_the_boards() {
    let code = assemble(64, CODE, |a| {
        let mut handler = a.create_label();
        gate(a, 0x51, handler, 0)?;
        apic_on(a)?;
        a.xor(edi, edi)?;
        // The read brings the interrupt, which waits for IF, and then for the instruction after sti.
        a.in_(al, ASK)?;
        a.mov(ebx, 1)?;
        a.nop()?;
        a.sti()?;
        a.mov(ebx, 2)?;
        a.mov(ebx, 3)?;
        a.cli()?;
        say(a, edi)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.mov(edi, ebx)?;
        a.mov(dword_ptr(rsi + 0xb0), 0)?;
        a.iretq()
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let message = Message { vector: 0x51, dest: 0, logical: false, delivery: 0, level: true };
        *g.ports.answer.lock().expect("no panic") = Some(message);
        assert!(!g.machine.interrupt(message), "its APIC is off yet");
        assert_eq!(g.run().said, [2], "{engine:?}");
        assert_eq!(*g.ports.eois.lock().expect("no panic"), [0x51]);
        assert_eq!(*g.ports.taken.lock().expect("no panic"), [true]);
        assert!(!g.machine.interrupt(Message { dest: 5, ..message }) && !g.machine.interrupt(Message { vector: 5, ..message }));
    }
}

/// Another thread wakes the guest from `hlt`, many times: a wake that got lost hangs it.
#[test]
fn interrupts_from_another_thread_wake_it() {
    const ROUNDS: u32 = 500;
    let code = assemble(64, CODE, |a| {
        let (mut handler, mut again) = (a.create_label(), a.create_label());
        gate(a, 0x52, handler, 0)?;
        apic_on(a)?;
        a.xor(edi, edi)?;
        a.set_label(&mut again)?;
        say(a, edi)?;
        a.sti()?;
        a.hlt()?;
        a.cli()?;
        a.cmp(edi, ROUNDS)?;
        a.jb(again)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.inc(edi)?;
        a.mov(dword_ptr(rsi + 0xb0), 0)?;
        a.iretq()
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let ran = g.run_beside(|| {
            for i in 0..ROUNDS {
                while g.ports.said.lock().expect("no panic").len() <= i as usize {
                    std::thread::yield_now();
                }
                g.machine.interrupt(Message { vector: 0x52, dest: 0, logical: false, delivery: 0, level: false });
            }
        });
        assert_eq!(ran.said, (0..ROUNDS).collect::<Vec<_>>(), "{engine:?}");
    }
}

#[test]
fn code_that_changes_itself() {
    let ran = run(|a| {
        let (mut again, mut patch) = (a.create_label(), a.create_label());
        a.lea(rcx, qword_ptr(patch))?;
        a.xor(edi, edi)?;
        a.xor(ebx, ebx)?;
        a.set_label(&mut again)?;
        a.inc(edi)?;
        // Over the immediate of the instruction right behind it.
        a.mov(dword_ptr(rcx + 1), edi)?;
        a.set_label(&mut patch)?;
        a.mov(eax, 0x1000_0000)?;
        a.add(ebx, eax)?;
        a.cmp(edi, 100)?;
        a.jb(again)?;
        say(a, ebx)?;
        exit(a)
    });
    assert_eq!(ran.said, [5050]);
}

/// What generated code was allowed to do goes when CR0.WP or CR4.SMAP is turned on, which flushes no TLB entry.
#[test]
fn write_protection_and_smap_count_from_the_next_instruction() {
    const READ_ONLY: u64 = 0x18_0000;
    const USER: u64 = 0x18_1000;
    const WP: i32 = 1 << 16;
    const SMAP: i32 = 1 << 21;
    let code = assemble(64, CODE, |a| {
        let mut handler = a.create_label();
        let (mut store, mut load) = (a.create_label(), a.create_label());
        // Calls `function`, which faults, and goes on behind the call.
        let faults = |a: &mut CodeAssembler, function| {
            let mut after = a.create_label();
            a.lea(r12, qword_ptr(after))?;
            a.call(function)?;
            a.set_label(&mut after)
        };
        let often = |a: &mut CodeAssembler, function| {
            let mut again = a.create_label();
            a.mov(ecx, 20)?;
            a.set_label(&mut again)?;
            a.call(function)?;
            a.dec(ecx)?;
            a.jnz(again)
        };
        gate(a, 14, handler, 0)?;
        a.mov(rbp, rsp)?;

        a.mov(rbx, cr0)?;
        a.and(ebx, !WP)?;
        a.mov(cr0, rbx)?;
        a.mov(edi, READ_ONLY as u32 + 8)?;
        often(a, store)?;
        a.or(ebx, WP)?;
        a.mov(cr0, rbx)?;
        a.mov(ecx, 99)?;
        faults(a, store)?;
        a.call(load)?;
        say(a, eax)?;

        a.mov(edi, USER as u32)?;
        often(a, load)?;
        often(a, store)?;
        a.mov(rbx, cr4)?;
        a.or(ebx, SMAP)?;
        a.mov(cr4, rbx)?;
        faults(a, load)?;
        faults(a, store)?;
        a.stac()?;
        often(a, load)?;
        say(a, eax)?;
        a.clac()?;
        faults(a, load)?;
        exit(a)?;

        a.set_label(&mut store)?;
        a.mov(dword_ptr(rdi), ecx)?;
        a.ret()?;
        a.set_label(&mut load)?;
        a.mov(eax, dword_ptr(rdi))?;
        a.ret()?;
        a.set_label(&mut handler)?;
        a.pop(rax)?;
        say(a, eax)?;
        a.mov(rsp, rbp)?;
        a.jmp(r12)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        // The stack and the tables are the kernel's.
        for page in 0..512 {
            g.word(TABLE + 8 * page, page << 12 | 3);
        }
        g.word(TABLE + 8 * (READ_ONLY >> 12), READ_ONLY | 1);
        g.word(TABLE + 8 * (USER >> 12), USER | 7);
        let ran = g.run();
        // Error codes: a write to a page that is there is 3, a read 1.
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![3, 1, 1, 3, 1, 1]), "{engine:?}");
    }
}

/// `lock add` and `xchg` to a function's own bytes: over the end of a cache line, of a page, and in one line.
#[test]
fn a_locked_store_over_a_line_or_a_page_changes_code() {
    const PLACES: [u64; 3] = [0x12_003d, 0x12_0ffd, 0x12_2003];
    let code = assemble(64, CODE, |a| {
        for place in PLACES {
            a.mov(rdi, place)?;
            a.call(rdi)?;
            say(a, eax)?;
            a.lock().add(dword_ptr(rdi + 1), 0x100)?;
            a.call(rdi)?;
            say(a, eax)?;
            a.mov(ecx, 0x7654_3210)?;
            a.xchg(dword_ptr(rdi + 1), ecx)?;
            say(a, ecx)?;
            a.call(rdi)?;
            say(a, eax)?;
        }
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        for place in PLACES {
            // mov eax, 11223344h; ret
            g.ram.write(place, &[0xb8, 0x44, 0x33, 0x22, 0x11, 0xc3]).expect("in RAM");
        }
        let ran = g.run();
        let each = [0x1122_3344, 0x1122_3444, 0x1122_3444, 0x7654_3210];
        assert_eq!((ran.end, ran.said), (End::Stopped, each.repeat(PLACES.len())), "{engine:?}");
        assert_eq!(ran.counters.split_locks, 4, "{engine:?}: the last place is in one line");
    }
}

/// `mov eax, imm32` whose last two bytes are in the next page, called often enough to be known: the first of its block, and behind a `nop`.
#[test]
fn an_instruction_over_two_pages_changes_with_the_second() {
    const PLACE: u64 = 0x12_0ffd;
    const SECOND: u64 = 0x12_1000;
    const OTHER: u64 = 0x12_4000;
    const ENTRY: u64 = TABLE + 8 * (SECOND >> 12);
    const NX: u64 = 1 << 63;
    let code = assemble(64, CODE, |a| {
        let mut handler = a.create_label();
        let often = |a: &mut CodeAssembler| {
            for place in [PLACE, PLACE - 1] {
                let mut again = a.create_label();
                a.mov(rdi, place)?;
                a.mov(ecx, 20)?;
                a.set_label(&mut again)?;
                a.xor(eax, eax)?;
                a.call(rdi)?;
                a.dec(ecx)?;
                a.jnz(again)?;
                say(a, eax)?;
            }
            Ok::<_, IcedError>(())
        };
        let map = |a: &mut CodeAssembler, entry: u64| {
            a.mov(rax, entry)?;
            a.mov(qword_ptr(ENTRY), rax)?;
            a.invlpg(byte_ptr(SECOND))
        };
        gate(a, 14, handler, 0)?;
        often(a)?;
        a.mov(byte_ptr(SECOND), 0x55)?;
        often(a)?;
        map(a, OTHER | 7)?;
        often(a)?;
        // The handler gives it the first page again.
        map(a, 0)?;
        often(a)?;
        map(a, NX | OTHER | 7)?;
        often(a)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.pop(rax)?;
        say(a, eax)?;
        a.mov(rax, cr2)?;
        say(a, eax)?;
        a.mov(rax, qword_ptr(rsp))?;
        say(a, eax)?;
        a.mov(qword_ptr(ENTRY), SECOND as i32 | 7)?;
        a.iretq()
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        // nop; mov eax, 11223344h; ret
        g.ram.write(PLACE - 1, &[0x90, 0xb8, 0x44, 0x33, 0x22, 0x11, 0xc3]).expect("in RAM");
        g.ram.write(OTHER, &[0x88, 0x77, 0xc3]).expect("in RAM");
        let ran = g.run();
        let (first, stored, other) = (0x1122_3344, 0x1155_3344, 0x7788_3344);
        let mut said = vec![first, first, stored, stored, other, other];
        // A fetch from a page that isn't there, and from one that has no code (SDM 5.7).
        for error in [0x10, 0x11] {
            said.extend([error, SECOND as u32, PLACE as u32, stored, stored]);
        }
        assert_eq!((ran.end, ran.said), (End::Stopped, said), "{engine:?}");
    }
}

/// A fetch from the next page would set the accessed bit of its entry.
#[test]
fn an_instruction_that_ends_with_its_page_leaves_the_next_alone() {
    const PAGES: [u64; 4] = [0x120, 0x122, 0x124, 0x126];
    const ACCESSED: u64 = 0x20;
    let entry = |page: u64| TABLE + 8 * (page + 1);
    let last = |page: u64, len: u64| ((page + 1) << 12) - len;
    let code = assemble(64, CODE, |a| {
        let often = |a: &mut CodeAssembler, go: &dyn Fn(&mut CodeAssembler) -> Result<(), IcedError>| {
            let mut again = a.create_label();
            a.mov(ebx, 20)?;
            a.set_label(&mut again)?;
            go(a)?;
            a.dec(ebx)?;
            a.jnz(again)
        };
        let call = |at: u64| {
            move |a: &mut CodeAssembler| {
                a.mov(rdi, at)?;
                a.call(rdi)
            }
        };
        often(a, &call(last(PAGES[0], 1)))?;
        often(a, &|a| {
            let mut after = a.create_label();
            a.lea(rcx, qword_ptr(after))?;
            a.mov(rdi, last(PAGES[1], 2))?;
            a.jmp(rdi)?;
            a.set_label(&mut after)?;
            a.nop()
        })?;
        // No block has an IRET.
        often(a, &|a| {
            let mut after = a.create_label();
            a.mov(rax, rsp)?;
            a.push(i32::from(KDATA))?;
            a.push(rax)?;
            a.pushfq()?;
            a.push(i32::from(KCODE))?;
            a.lea(rax, qword_ptr(after))?;
            a.push(rax)?;
            a.mov(rdi, last(PAGES[2], 2))?;
            a.jmp(rdi)?;
            a.set_label(&mut after)?;
            a.nop()
        })?;
        // One that went on there, and is another now.
        often(a, &call(last(PAGES[3], 3)))?;
        a.mov(rbx, qword_ptr(entry(PAGES[3])))?;
        say(a, ebx)?;
        a.mov(qword_ptr(entry(PAGES[3])), ((PAGES[3] + 1) << 12 | 7) as i32)?;
        a.invlpg(byte_ptr((PAGES[3] + 1) << 12))?;
        a.mov(byte_ptr(last(PAGES[3], 3)), 0xc3u32)?;
        often(a, &call(last(PAGES[3], 3)))?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        // ret; jmp rcx; iretq; and mov eax, 11223344h with a ret behind it.
        let ends: [&[u8]; 4] = [&[0xc3], &[0xff, 0xe1], &[0x48, 0xcf], &[0xb8, 0x44, 0x33]];
        for (page, bytes) in PAGES.into_iter().zip(ends) {
            g.ram.write(last(page, bytes.len() as u64), bytes).expect("in RAM");
        }
        g.ram.write((PAGES[3] + 1) << 12, &[0x22, 0x11, 0xc3]).expect("in RAM");
        let ran = g.run();
        let used = ((PAGES[3] + 1) << 12 | 7 | ACCESSED) as u32;
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![used]), "{engine:?}");
        for page in PAGES {
            assert_eq!(g.peek(entry(page)) & ACCESSED, 0, "{engine:?}: the page after {page:x}");
        }
    }
}

/// A page table entry that is run as code: `add eax, 0x1500; add [rax], al`, a prefix, and `ret` in the next one. Its
/// accessed bit makes the first an `and`.
#[test]
fn a_walk_changes_code() {
    const PAGE: u64 = 0x188;
    let code = assemble(64, CODE, |a| {
        let mut again = a.create_label();
        a.mov(esi, 3)?;
        a.set_label(&mut again)?;
        a.mov(eax, 0x10_0000)?;
        a.mov(ecx, (TABLE + 8 * PAGE) as u32)?;
        a.call(rcx)?;
        say(a, eax)?;
        a.dec(esi)?;
        a.jnz(again)?;
        a.mov(rbx, qword_ptr(PAGE << 12))?;
        a.mov(eax, 0x10_0000)?;
        a.call(rcx)?;
        say(a, eax)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        g.word(TABLE + 8 * PAGE, 0x4100_0000_0015_0005);
        g.word(TABLE + 8 * (PAGE + 1), 0xc3);
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0x10_1500, 0x10_1500, 0x10_1500, 0]), "{engine:?}");
        assert_eq!(g.peek(TABLE + 8 * PAGE) & 0x60, 0x20);
    }
}

#[test]
fn a_triple_fault_ends_the_machine() {
    // No gate is present.
    let ran = run(|a| {
        a.mov(ebx, 0x1234)?;
        a.ud2()
    });
    let End::Shutdown(why) = ran.end else { panic!("{ran:?}") };
    assert!(why.contains(&format!("rip {:x}", CODE + 5)) && why.contains("rbx 1234"), "{why}");
}

#[test]
fn a_task_switch_ends_the_machine_and_says_so() {
    // jmp 30h:0 in 32-bit code. The descriptor there is a TSS that isn't busy.
    let code = [0xea, 0, 0, 0, 0, 0x30, 0];
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let mut s = CpuState::reset(true);
        s.cr0 |= emu_x86cpu::cr0::PE;
        s.gdt = emu_x86cpu::Table { base: GDT, limit: 0x3f };
        s.seg[emu_x86cpu::seg::CS] = emu_x86cpu::Segment { selector: KCODE, attrs: 0xc09b, limit: u32::MAX, base: 0 };
        s.rip = CODE;
        g.machine.set_boot_state(s).expect("before it runs");
        let End::Shutdown(why) = g.run().end else { panic!("it went on") };
        assert!(why.starts_with("a task switch") && why.contains(&format!("rip {CODE:x} ")), "{why}");
    }
}

#[test]
fn a_vcpu_runs_once() {
    let g = Guest::new(Engine::Interpret, &assemble(64, CODE, exit));
    g.run();
    assert!(g.machine.run(0, &*g.ports).is_err() && g.machine.run(1, &*g.ports).is_err());
    assert!(g.machine.set_boot_state(CpuState::reset(true)).is_err(), "nobody would see it");
}

/// `pop` to an address that rsp is in counts from rsp after it (SDM 2B, POP), and the 8 more don't fit a displacement every time.
/// 4 GiB below, where a displacement that wrapped would lead, there is memory too.
#[test]
fn a_pop_to_the_farthest_address_from_the_stack() {
    const FARTHER: u64 = 0x8000;
    let tables = ROOT + 0x1000;
    for (d, indexed) in [0x7fff_fff7, 0x7fff_fff8, 0x7fff_ffff].into_iter().flat_map(|d| [(d, false), (d, true)]) {
        let code = assemble(64, CODE, |a| {
            a.mov(rsp, 0x1_0018_0000u64)?;
            a.xor(eax, eax)?;
            if indexed {
                a.pop(qword_ptr(rsp + rax + d))?
            } else {
                a.pop(qword_ptr(rsp + d))?
            }
            a.sub(rsp, 8)?;
            say(a, esp)?;
            exit(a)
        });
        for engine in engines() {
            let g = Guest::new(engine, &code);
            // 4 GiB on is all as from 0, and so is 2 GiB on. The second 2 MiB are 6 GiB on.
            for gib in [2, 4] {
                g.word(tables + 8 * gib, LARGE | 7);
            }
            g.word(tables + 8 * 6, FARTHER | 7);
            g.word(FARTHER, 0x20_0000 | 0x87);
            g.word(0x18_0000, 0x1122_3344_5566_7788);
            let ran = g.run();
            assert_eq!((ran.end, ran.said), (End::Stopped, vec![0x18_0000]), "{engine:?}");
            assert_eq!(g.peek(0x18_0000 + 8 + d as u64 - 0x8000_0000 + 0x20_0000), 0x1122_3344_5566_7788, "{engine:?}: {d:#x}");
        }
    }
}

/// Each random number instruction that CPUID offers here gives other numbers each time, in every size, with CF alone set. Code
/// before and after it is translated where that engine runs, and has its registers and flags from it.
#[test]
fn random_numbers_are_there_where_cpuid_says_so() {
    let model = host_model(40);
    for (offered, name, last) in [(model.rdrand, "rdrand", 0xf0u8), (model.rdseed, "rdseed", 0xf8)] {
        if !offered {
            eprintln!("this host has no {name}");
            continue;
        }
        let ran = run(|a| {
            // Of 32, 16 and 64 bits, into rbx. Until there is one: a loop, as programs have it.
            for prefix in [&[][..], &[0x66], &[0x48]] {
                for _ in 0..2 {
                    a.mov(rbp, rbx)?;
                    let mut again = a.create_label();
                    a.set_label(&mut again)?;
                    a.mov(rbx, -1i64)?;
                    a.push(0x8d7)?;
                    a.popfq()?;
                    a.db(&[prefix, &[0x0f, 0xc7, last | 3]].concat())?;
                    a.pushfq()?;
                    a.pop(rcx)?;
                    a.jnc(again)?;
                }
                a.and(ecx, 0x8d5)?;
                say(a, ecx)?;
                // Not the one before it.
                a.xor(eax, eax)?;
                a.cmp(rbx, rbp)?;
                a.setne(al)?;
                say(a, eax)?;
                // What is above it: nothing after 32 bits, what was there after 16.
                a.mov(rcx, rbx)?;
                a.shr(rcx, if prefix == [0x66] { 16 } else { 32 })?;
                if prefix != [0x48] {
                    say(a, ecx)?;
                }
            }
            exit(a)
        });
        // Two numbers of 16 bits are the same once in 65,536 runs, which is why nothing is said of those.
        let [flags32, differs32, above32, flags16, _, above16, flags64, differs64] = ran.said[..] else { panic!("{name}: {ran:x?}") };
        assert_eq!((flags32, flags16, flags64), (1, 1, 1), "{name}: CF, and no other");
        assert_eq!((differs32, differs64), (1, 1), "{name}: the same number twice");
        assert_eq!((above32, above16), (0, 0xffff_ffff), "{name}: the rest of the register");
    }
}

/// A CPU without them says so in CPUID and raises #UD, whatever the host has.
#[test]
fn a_guest_without_random_numbers_gets_ud() {
    let code = assemble(64, CODE, |a| {
        let mut handler = a.create_label();
        gate(a, 6, handler, 0)?;
        a.mov(eax, 1)?;
        a.xor(ecx, ecx)?;
        a.cpuid()?;
        a.shr(ecx, 30)?;
        a.and(ecx, 1)?;
        say(a, ecx)?;
        a.mov(eax, 7)?;
        a.xor(ecx, ecx)?;
        a.cpuid()?;
        a.shr(ebx, 18)?;
        a.and(ebx, 1)?;
        say(a, ebx)?;
        a.mov(ebx, 0x1234)?;
        a.db(&[0x0f, 0xc7, 0xf3, 0x0f, 0xc7, 0xfb])?;
        say(a, ebx)?;
        exit(a)?;
        a.set_label(&mut handler)?;
        a.push(rax)?;
        a.push(rdx)?;
        a.mov(eax, 6)?;
        say(a, eax)?;
        a.pop(rdx)?;
        a.pop(rax)?;
        a.add(qword_ptr(rsp), 3)?;
        a.iretq()
    });
    for engine in engines() {
        let model = CpuModel::android(40, Some(tsc_hz()));
        let ran = Guest::with_model(engine, Size::default(), &code, Arc::new(Hosts), model).run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![0, 0, 6, 6, 0x1234]), "{engine:?}");
    }
}
