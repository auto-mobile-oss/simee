//! Guests that run under the platform: entered straight into 64-bit long mode (identity page
//! tables, a GDT, an IDT), each exercising one exit. Skipped, saying why, on a host without the
//! platform; the Windows hypervisor probe workflow runs them on hosted runners.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use crate::{
    Access, ApicMode, Exit, Interrupt, LongMode, MmioAccess, Partition, Register, Segment, Table, Value, Vcpu, available, cpuid_policy,
};

/// Guest RAM at GPA 0: GDT at 0x1000, IDT at 0x2000, code at 0x3000, the interrupt handler at
/// 0x4000, the stack below 0x8000, page tables from 0x9000 (PML4, PDPT, four page directories
/// mapping the first 4 GiB one to one with 2 MiB pages).
const MEM: usize = 0x10000;
const GDT: u64 = 0x1000;
const IDT: u64 = 0x2000;
const CODE: u64 = 0x3000;
const HANDLER: u64 = 0x4000;
const STACK: u64 = 0x8000;
const PML4: u64 = 0x9000;
/// The boot GDT `emu-vmm`'s `x86::boot` uses: null, null, 64-bit code (0x10), flat data (0x18).
const GDT_ENTRIES: [u64; 4] = [0, 0, 0x00af_9b00_0000_ffff, 0x00cf_9300_0000_ffff];

struct Guest {
    partition: Arc<Partition>,
    vcpu: Vcpu,
    /// Held while the guest lives: one partition at a time ([`crate::tests::one_partition`]).
    _one: std::sync::MutexGuard<'static, ()>,
}

fn put(mem: &mut [u8], at: u64, bytes: &[u8]) {
    let at = at as usize;
    mem[at..at + bytes.len()].copy_from_slice(bytes);
}

fn put_u64(mem: &mut [u8], at: u64, v: u64) {
    put(mem, at, &v.to_le_bytes());
}

/// A guest running `code` at [`CODE`] in long mode, with `handler` (if any) behind IDT vector
/// `vector`; `None`, after saying so, on a host without the platform.
fn guest(apic: ApicMode, code: &[u8], handler: Option<(u8, &[u8])>) -> Option<Guest> {
    if let Err(e) = available() {
        println!("skipped: {e}");
        return None;
    }
    let one = crate::tests::one_partition();
    let layout = std::alloc::Layout::from_size_align(MEM, 4096).expect("layout");
    // SAFETY: the layout has a nonzero size.
    let host = unsafe { std::alloc::alloc_zeroed(layout) };
    assert!(!host.is_null(), "out of memory");
    // SAFETY: `host` is a fresh, zeroed allocation of MEM bytes, never freed (leaked: the guest
    // may touch it until the partition is gone, a panic included), and only this slice names it.
    let mem: &'static mut [u8] = unsafe { std::slice::from_raw_parts_mut(host, MEM) };
    for (i, d) in GDT_ENTRIES.iter().enumerate() {
        put_u64(mem, GDT + 8 * i as u64, *d);
    }
    const PRESENT_WRITE: u64 = 0b11;
    const LARGE: u64 = 1 << 7;
    put_u64(mem, PML4, (PML4 + 0x1000) | PRESENT_WRITE);
    for g in 0..4u64 {
        let pd = PML4 + 0x2000 + g * 0x1000;
        put_u64(mem, PML4 + 0x1000 + 8 * g, pd | PRESENT_WRITE);
        for i in 0..512u64 {
            put_u64(mem, pd + 8 * i, ((g << 30) | (i << 21)) | PRESENT_WRITE | LARGE);
        }
    }
    put(mem, CODE, code);
    if let Some((vector, body)) = handler {
        put(mem, HANDLER, body);
        // A 64-bit interrupt gate: offset 15:0, selector 0x10, type 0xE present DPL 0, offset
        // 31:16, then offset 63:32.
        let lo = (HANDLER & 0xffff) | (0x10 << 16) | (0x8e << 40) | (((HANDLER >> 16) & 0xffff) << 48);
        put_u64(mem, IDT + 16 * u64::from(vector), lo);
        put_u64(mem, IDT + 16 * u64::from(vector) + 8, HANDLER >> 32);
    }
    let partition = Partition::new(1, apic).expect("partition");
    // SAFETY: `mem` is page-aligned, MEM bytes (a page multiple) and leaked, so it outlives the
    // mapping.
    unsafe { partition.map(mem.as_ptr(), 0, MEM as u64, Access::RWX).expect("map") };
    let mut vcpu = Vcpu::new(&partition, 0).expect("vcpu");
    let cs = Segment { selector: 0x10, base: 0, limit: 0xffff_ffff, attrs: 0xa09b };
    let ds = Segment { selector: 0x18, base: 0, limit: 0xffff_ffff, attrs: 0xc093 };
    vcpu.set_long_mode(&LongMode {
        rip: CODE,
        rsp: STACK,
        rsi: 0,
        rflags: 2,
        cr0: 0x8000_0011,
        cr3: PML4,
        cr4: 1 << 5,
        efer: (1 << 8) | (1 << 10),
        cs,
        ds,
        gdt: Table { base: GDT, limit: (GDT_ENTRIES.len() * 8 - 1) as u16 },
    })
    .expect("set_long_mode");
    vcpu.set_registers(&[(Register::Idtr, Value::Table(Table { base: IDT, limit: 0xfff }))]).expect("idtr");
    if apic != ApicMode::None {
        // Enabled, BSP, at the architectural base.
        vcpu.set(Register::ApicBase, 0xfee0_0900).expect("apic base");
    }
    Some(Guest { partition, vcpu, _one: one })
}

/// Runs until an exit, canceling the run if it takes more than 10 s (a guest stuck in a loop).
fn run(vcpu: &mut Vcpu) -> Exit {
    let canceler = vcpu.canceler();
    let done = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&done);
    let watchdog = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !flag.load(Ordering::SeqCst) {
            if Instant::now() > deadline {
                let _ = canceler.cancel();
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    });
    let exit = vcpu.run().expect("run");
    done.store(true, Ordering::SeqCst);
    watchdog.join().expect("watchdog");
    exit
}

fn out_byte(exit: Exit) -> (u16, u8) {
    match exit {
        Exit::IoPort { port, write: true, size: 1, rax, .. } => (port, rax as u8),
        other => panic!("expected a one-byte out, got {other:?}"),
    }
}

/// A guest entered in long mode writes 'A' to the serial port: the exit names port 0x3f8 and
/// the byte; completing it moves on to the next `out`, then `hlt`.
#[test]
fn a_long_mode_guest_writes_a_byte_to_the_serial_port() {
    let code = [
        0x66, 0xba, 0xf8, 0x03, // mov dx, 0x3f8
        0xb0, 0x41, // mov al, 'A'
        0xee, // out dx, al
        0xb0, 0x42, // mov al, 'B'
        0xe6, 0xe9, // out 0xe9, al
        0xf4, // hlt
    ];
    let Some(mut g) = guest(ApicMode::None, &code, None) else { return };
    let regs = g.vcpu.registers(&[Register::Cs, Register::Gdtr, Register::Cr3]).expect("registers");
    assert_eq!(regs[0], Value::Segment(Segment { selector: 0x10, base: 0, limit: 0xffff_ffff, attrs: 0xa09b }));
    assert_eq!(regs[1], Value::Table(Table { base: GDT, limit: 31 }));
    assert_eq!(regs[2], Value::U64(PML4));
    assert_eq!(out_byte(run(&mut g.vcpu)), (0x3f8, 0x41));
    g.vcpu.complete_io(0).expect("complete");
    assert_eq!(out_byte(run(&mut g.vcpu)), (0xe9, 0x42));
    g.vcpu.complete_io(0).expect("complete");
    assert_eq!(run(&mut g.vcpu), Exit::Halt);
    drop(g.partition);
}

/// A store to unmapped memory exits with the address; the emulator hands over the width and
/// value, a load through it reads what the handler answers, and the guest goes on past both.
#[test]
fn a_store_to_unmapped_memory_is_an_mmio_exit_with_its_value() {
    let code = [
        0xb8, 0xef, 0xbe, 0xad, 0xde, // mov eax, 0xdeadbeef
        0xbb, 0x00, 0x00, 0x00, 0x10, // mov ebx, 0x1000_0000
        0x89, 0x03, // mov [rbx], eax
        0x8b, 0x0b, // mov ecx, [rbx]
        0x89, 0xc8, // mov eax, ecx
        0xe7, 0xe9, // out 0xe9, eax
        0xf4, // hlt
    ];
    let Some(mut g) = guest(ApicMode::None, &code, None) else { return };
    assert_eq!(run(&mut g.vcpu), Exit::Memory { gpa: 0x1000_0000, access: 1 });
    let mut seen = Vec::new();
    g.vcpu
        .emulate_mmio(&mut |a| {
            seen.push(*a);
            0
        })
        .expect("emulate the store");
    assert_eq!(seen, [MmioAccess { gpa: 0x1000_0000, size: 4, write: true, data: 0xdead_beef }]);
    assert_eq!(run(&mut g.vcpu), Exit::Memory { gpa: 0x1000_0000, access: 0 });
    seen.clear();
    g.vcpu
        .emulate_mmio(&mut |a| {
            seen.push(*a);
            0x1234_5678
        })
        .expect("emulate the load");
    assert_eq!(seen.len(), 1);
    assert_eq!((seen[0].gpa, seen[0].size, seen[0].write), (0x1000_0000, 4, false));
    match run(&mut g.vcpu) {
        Exit::IoPort { port: 0xe9, write: true, size: 4, rax, .. } => assert_eq!(rax as u32, 0x1234_5678),
        other => panic!("expected the out of the loaded value, got {other:?}"),
    }
}

/// An interrupt requested through the platform's local APIC reaches the guest's IDT handler,
/// which says so on port 0xe9.
#[test]
fn an_injected_interrupt_reaches_the_guest_handler() {
    const VECTOR: u8 = 0x30;
    let code = [
        0xb8, 0xf0, 0x00, 0xe0, 0xfe, // mov eax, 0xfee000f0 (the spurious-vector register)
        0xc7, 0x00, 0xff, 0x01, 0x00, 0x00, // mov dword [rax], 0x1ff: software-enable the APIC
        0xfb, // sti
        0xb0, 0x01, // mov al, 1
        0xe6, 0x80, // out 0x80, al: ready
        0xeb, 0xfe, // jmp $
    ];
    let handler = [
        0xb0, 0x5a, // mov al, 0x5a
        0xe6, 0xe9, // out 0xe9, al
        0xeb, 0xfe, // jmp $
    ];
    let Some(mut g) = guest(ApicMode::XApic, &code, Some((VECTOR, &handler))) else { return };
    assert_eq!(out_byte(run(&mut g.vcpu)), (0x80, 1), "the guest didn't get ready");
    g.vcpu.complete_io(0).expect("complete");
    g.partition.request_interrupt(&Interrupt::fixed(VECTOR, 0)).expect("request_interrupt");
    assert_eq!(out_byte(run(&mut g.vcpu)), (0xe9, 0x5a), "the handler didn't run");
}

/// `cpuid` leaf 1 exits; the policy's answer is what the guest reads.
#[test]
fn cpuid_leaf_1_exits_and_the_guest_reads_the_policy() {
    let code = [
        0xb8, 0x01, 0x00, 0x00, 0x00, // mov eax, 1
        0x31, 0xc9, // xor ecx, ecx
        0x0f, 0xa2, // cpuid
        0x89, 0xc8, // mov eax, ecx
        0xe7, 0xe9, // out 0xe9, eax
        0xf4, // hlt
    ];
    let Some(mut g) = guest(ApicMode::XApic, &code, None) else { return };
    let exit = run(&mut g.vcpu);
    let Exit::Cpuid { leaf: 1, subleaf: 0, default } = exit else { panic!("expected cpuid leaf 1, got {exit:?}") };
    assert!(g.vcpu.apply_policy(&exit).expect("apply_policy"));
    let want = cpuid_policy(1, 0, default, ApicMode::XApic)[2];
    assert_ne!(want & (1 << 31), 0);
    assert_eq!(want & (1 << 21), 0);
    match run(&mut g.vcpu) {
        Exit::IoPort { port: 0xe9, size: 4, rax, .. } => assert_eq!(rax as u32, want),
        other => panic!("expected the out of ecx, got {other:?}"),
    }
}
