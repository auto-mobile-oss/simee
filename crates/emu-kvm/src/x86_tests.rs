//! Tests against a real `/dev/kvm` on an x86_64 host (CI's `kvm` job; GitHub's x86_64 runners
//! expose KVM, its arm64 runners don't). They drive tiny real-mode guests through the
//! architecture-neutral half of the crate: opening KVM, memory slots, exits, ioeventfd, irqfd
//! and kicks. Run with `cargo test -p simee-emu-kvm -- --ignored --nocapture` where `/dev/kvm` is
//! accessible.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

use crate::{Exit, Kicks, LongMode, Segment, Table, Vcpu, Vm};

const CODE: u64 = 0x1000;
/// A guest physical address with no memory slot: stores there are MMIO.
const DOORBELL: u64 = 0xd000;

fn vm_with(code: &[u8]) -> (Vm, Vcpu, Arc<GuestRam>) {
    let kvm = crate::open().expect("open /dev/kvm (run where it is accessible)");
    let vm = kvm.create_vm(0).expect("vm");
    let ram = Arc::new(GuestRam::new(0, 0x4000).expect("ram"));
    ram.write(CODE, code).expect("code");
    vm.map_ram(&ram).expect("map");
    let vcpu = vm.create_vcpu(0).expect("vcpu");
    let mut sregs = vcpu.fd.get_sregs().expect("sregs");
    sregs.cs.base = 0;
    sregs.cs.selector = 0;
    vcpu.fd.set_sregs(&sregs).expect("set sregs");
    let regs = kvm_bindings::kvm_regs { rip: CODE, rflags: 2, ..Default::default() };
    vcpu.fd.set_regs(&regs).expect("set regs");
    (vm, vcpu, ram)
}

/// `mov eax, 1; mov ecx, n; l: mov [DOORBELL], eax; dec ecx; jnz l; hlt` in real mode.
fn doorbell_loop(n: u32) -> Vec<u8> {
    let mut c = vec![0x66, 0xb8, 1, 0, 0, 0, 0x66, 0xb9];
    c.extend_from_slice(&n.to_le_bytes());
    c.extend_from_slice(&[0x66, 0xa3]);
    c.extend_from_slice(&(DOORBELL as u16).to_le_bytes());
    c.extend_from_slice(&[0x66, 0x49, 0x75, 0xf8, 0xf4]);
    c
}

/// Runs until HLT, answering MMIO; returns how many MMIO stores reached userspace.
fn run_to_halt(vcpu: &mut Vcpu) -> u64 {
    let mut stores = 0;
    loop {
        match vcpu.run().expect("run") {
            Exit::Hlt => return stores,
            Exit::MmioWrite { addr, data } => {
                assert_eq!((addr, data), (DOORBELL, &[1u8, 0, 0, 0][..]));
                stores += 1;
            }
            Exit::Interrupted => {}
            other => panic!("unexpected exit {other:?}"),
        }
    }
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_guest_runs_and_its_port_and_mmio_accesses_reach_the_vmm() {
    // mov dx, 0x3f8; mov al, 'K'; out dx, al; mov [DOORBELL], al (byte store); hlt
    let code = [0xba, 0xf8, 0x03, 0xb0, b'K', 0xee, 0xa2, 0x00, 0xd0, 0xf4];
    let (_vm, mut vcpu, _ram) = vm_with(&code);
    match vcpu.run().expect("run") {
        Exit::IoOut { port, size, data } => assert_eq!((port, size, data), (0x3f8, 1, &b"K"[..])),
        other => panic!("{other:?}"),
    }
    match vcpu.run().expect("run") {
        Exit::MmioWrite { addr, data } => assert_eq!((addr, data), (DOORBELL, &b"K"[..])),
        other => panic!("{other:?}"),
    }
    assert!(matches!(vcpu.run().expect("run"), Exit::Hlt));
}

/// Runs until HLT with a port device: `read` answers each access of a port read, and every access
/// of a port write is returned as `(port, bytes)`.
fn run_ports(vcpu: &mut Vcpu, mut read: impl FnMut(u16, &mut [u8])) -> Vec<(u16, Vec<u8>)> {
    let mut out = Vec::new();
    loop {
        match vcpu.run().expect("run") {
            Exit::Hlt => return out,
            Exit::IoIn { port, size, data } => data.chunks_exact_mut(size).for_each(|access| read(port, access)),
            Exit::IoOut { port, size, data } => out.extend(data.chunks_exact(size).map(|access| (port, access.to_vec()))),
            Exit::Interrupted => {}
            other => panic!("unexpected exit {other:?}"),
        }
    }
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn port_reads_reach_the_guest_at_each_width() {
    // mov dx, 0x60; in al, dx; out dx, al; in ax, dx; out dx, ax; in eax, dx; out dx, eax; hlt
    let code = [0xba, 0x60, 0x00, 0xec, 0xee, 0xed, 0xef, 0x66, 0xed, 0x66, 0xef, 0xf4];
    let (_vm, mut vcpu, _ram) = vm_with(&code);
    let mut widths = Vec::new();
    let out = run_ports(&mut vcpu, |port, access| {
        assert_eq!(port, 0x60);
        widths.push(access.len());
        access.copy_from_slice(&0x4433_2211u32.to_le_bytes()[..access.len()]);
    });
    assert_eq!(widths, [1, 2, 4]);
    let bytes: Vec<Vec<u8>> = out.into_iter().map(|(_, b)| b).collect();
    assert_eq!(bytes, [vec![0x11], vec![0x11, 0x22], vec![0x11, 0x22, 0x33, 0x44]], "the guest writes back what it read");
}

/// String port instructions, which KVM may hand over several accesses at a time: the device sees
/// each one, at its own width and in order.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn string_port_instructions_are_separate_accesses_in_order() {
    const FROM: u64 = 0x2000;
    const TO: u64 = 0x3000;
    const N: u16 = 300;
    let [n0, n1] = N.to_le_bytes();
    let code = [
        [0xfc, 0xba, 0x70, 0x00].as_slice(),               // cld; mov dx, 0x70
        &[0xbe, 0x00, 0x20, 0xb9, 0x05, 0x00, 0xf3, 0x6e], // mov si, FROM; mov cx, 5; rep outsb
        &[0xbe, 0x00, 0x20, 0xb9, 0x02, 0x00, 0xf3, 0x6f], // mov si, FROM; mov cx, 2; rep outsw
        &[0xbf, 0x00, 0x30, 0xb9, n0, n1, 0xf3, 0x6d],     // mov di, TO; mov cx, N; rep insw
        &[0xf4],
    ]
    .concat();
    let (_vm, mut vcpu, ram) = vm_with(&code);
    ram.write(FROM, b"hello").expect("source");
    let mut next = 0u16;
    let out = run_ports(&mut vcpu, |port, access| {
        assert_eq!((port, access.len()), (0x70, 2));
        access.copy_from_slice(&next.to_le_bytes());
        next += 1;
    });
    let want: Vec<(u16, Vec<u8>)> = [b"h".as_slice(), b"e", b"l", b"l", b"o", b"he", b"ll"].iter().map(|b| (0x70, b.to_vec())).collect();
    assert_eq!(out, want);
    assert_eq!(next, N, "one device read per word");
    let words: Vec<u16> = (0..u64::from(N)).map(|i| ram.read_u16(TO + 2 * i).expect("word")).collect();
    assert_eq!(words, (0..N).collect::<Vec<_>>());
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_triple_fault_is_an_exit_with_registers_to_show() {
    let (_vm, mut vcpu, _ram) = vm_with(&[0x0f, 0x0b]); // ud2
    // No vector fits the IDT, so the #UD can't be delivered, nor the faults that follow.
    let mut sregs = vcpu.fd.get_sregs().expect("sregs");
    sregs.idt.limit = 0;
    vcpu.fd.set_sregs(&sregs).expect("set sregs");
    assert!(matches!(vcpu.run().expect("run"), Exit::TripleFault));
    assert!(vcpu.describe().starts_with("rip 0x"), "{}", vcpu.describe());
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn code_outside_memory_is_an_internal_error_that_says_why() {
    let (_vm, mut vcpu, _ram) = vm_with(&[0xea, 0x00, 0xd0, 0x00, 0x00]); // jmp 0:DOORBELL
    match vcpu.run().expect("run") {
        Exit::Other(what) => assert!(what.contains("couldn't emulate"), "{what}"),
        other => panic!("{other:?}"),
    }
    assert!(vcpu.describe().starts_with("rip 0xd000 "), "{}", vcpu.describe());
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn ioeventfd_stores_never_leave_the_kernel_and_other_values_still_exit() {
    const N: u32 = 1000;
    let (vm, mut vcpu, _ram) = vm_with(&doorbell_loop(N));
    // The guest stores 1: a notifier for 2 doesn't match, so every store exits.
    let other = vm.ioeventfd(DOORBELL, Some(2)).expect("ioeventfd");
    assert_eq!(run_to_halt(&mut vcpu), u64::from(N));
    assert!(!other.drain(), "a non-matching store doesn't signal");

    let (vm, mut vcpu, _ram) = vm_with(&doorbell_loop(N));
    let bell = vm.ioeventfd(DOORBELL, Some(1)).expect("ioeventfd");
    assert_eq!(run_to_halt(&mut vcpu), 0, "no store reached userspace");
    assert!(bell.drain(), "signaled");
    assert!(!bell.drain(), "drained in one read (an eventfd counts)");
}

/// What a virtio QueueNotify costs the vCPU: a store that exits to userspace (emu's path on
/// Hypervisor.framework) against one ioeventfd completes in the kernel.
/// `cargo test --release -p simee-emu-kvm notify_cost -- --ignored --nocapture`
#[test]
#[ignore = "needs /dev/kvm (x86_64); benchmark"]
fn notify_cost() {
    const N: u32 = 200_000;
    let per = |ioeventfd: bool| -> f64 {
        let mut best = f64::MAX;
        for _ in 0..3 {
            let (vm, mut vcpu, _ram) = vm_with(&doorbell_loop(N));
            let _bell = ioeventfd.then(|| vm.ioeventfd(DOORBELL, Some(1)).expect("ioeventfd"));
            let t = Instant::now();
            let exits = run_to_halt(&mut vcpu);
            let ns = t.elapsed().as_nanos() as f64 / f64::from(N);
            assert_eq!(exits, if ioeventfd { 0 } else { u64::from(N) });
            best = best.min(ns);
        }
        best
    };
    let user = per(false);
    let kernel = per(true);
    println!("notify_cost: MMIO exit to userspace {user:.0} ns per store; ioeventfd {kernel:.0} ns per store ({:.1}x)", user / kernel);
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn memory_slots_map_unmap_and_refuse_overlaps() {
    let kvm = crate::open().expect("open");
    let vm = kvm.create_vm(0).expect("vm");
    let ram = GuestRam::new(0x10_0000, 0x10_0000).expect("ram");
    vm.map_ram(&ram).expect("map");
    let other = GuestRam::new(0x18_0000, 0x10_0000).expect("ram");
    assert!(vm.map_ram(&other).is_err(), "overlap");
    let blob = ram.host_range(0x10_0000, 0x1000).expect("range");
    assert!(vm.map_raw(blob, 0x40_0000).is_ok(), "the same host memory may appear twice");
    vm.unmap_raw(0x40_0000, 0x1000).expect("unmap");
    assert!(vm.unmap_raw(0x40_0000, 0x1000).is_err(), "already unmapped");
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn irqfds_register_on_an_in_kernel_irqchip() {
    let kvm = crate::open().expect("open");
    let vm = kvm.create_vm(0).expect("vm");
    assert!(vm.irqfd(5).is_err(), "no irqchip yet");
    vm.fd.create_irq_chip().expect("irqchip");
    let line = vm.irqfd(5).expect("irqfd");
    line.signal().expect("signal");
    vm.set_irq_line(6, true).expect("irq line");
    vm.set_irq_line(6, false).expect("irq line");
}

/// A vCPU idling in the guest (a `jmp $` spin, as close to KVM_RUN never returning as a test
/// guest gets) is forced out by a kick.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_kick_forces_a_running_vcpu_out() {
    let (_vm, mut vcpu, _ram) = vm_with(&[0xeb, 0xfe]);
    let kicks = Arc::new(Kicks::new(1).expect("kicks"));
    let stop = Arc::new(AtomicBool::new(false));
    let t = std::thread::spawn({
        let (kicks, stop) = (kicks.clone(), stop.clone());
        move || {
            let _running = kicks.register(0);
            let mut runs = 0;
            while !stop.load(Ordering::SeqCst) {
                runs += 1;
                assert!(matches!(vcpu.run().expect("run"), Exit::Interrupted));
            }
            runs
        }
    });
    std::thread::sleep(Duration::from_millis(50));
    stop.store(true, Ordering::SeqCst);
    let start = Instant::now();
    while !t.is_finished() {
        assert!(start.elapsed() < Duration::from_secs(5), "the vCPU never left the guest");
        kicks.kick_running();
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(t.join().expect("vcpu thread") >= 1);
}

const PML4: u64 = 0x2000;
const STACK: u64 = 0x8000;

/// A VM with 64 KiB of memory and `cpus` vCPUs in 64-bit mode at [`CODE`], as a kernel is entered:
/// CPUID, firmware state, then long mode. The first 2 MiB are mapped one-to-one.
fn long_mode_vm(cpus: u32, code: &[u8], prepare: impl FnOnce(&Vm)) -> (Vm, Vec<Vcpu>, Arc<GuestRam>) {
    let kvm = crate::open().expect("open");
    let vm = kvm.create_vm(0).expect("vm");
    prepare(&vm);
    let ram = Arc::new(GuestRam::new(0, 0x1_0000).expect("ram"));
    ram.write(CODE, code).expect("code");
    for (at, entry) in [(PML4, 0x3000 | 3), (0x3000, 0x4000 | 3), (0x4000, 0x83u64)] {
        ram.write(at, &entry.to_le_bytes()).expect("page table");
    }
    vm.map_ram(&ram).expect("map");
    let flat = |selector, attrs| Segment { selector, base: 0, limit: 0xffff_ffff, attrs };
    let state = LongMode {
        rip: CODE,
        rsp: STACK,
        rsi: 0x7000,
        rflags: 2,
        cr0: 0x8000_0011,
        cr3: PML4,
        cr4: 1 << 5,
        efer: 1 << 8 | 1 << 10,
        cs: flat(0x10, 0xa09b),
        ds: flat(0x18, 0xc093),
        gdt: Table { base: 0x500, limit: 31 },
    };
    let host = kvm.supported_cpuid().expect("cpuid");
    let vcpus = (0..cpus)
        .map(|i| {
            let v = vm.create_vcpu(u64::from(i)).expect("vcpu");
            v.set_cpuid(&host, i, cpus, kvm.tsc_deadline()).expect("set cpuid");
            v.set_firmware_state().expect("firmware state");
            v.set_long_mode(&state).expect("long mode");
            v
        })
        .collect();
    (vm, vcpus, ram)
}

/// The guest's own view: it executes `cpuid` and 64-bit instructions, and writes what it sees to a
/// port.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn each_vcpu_enters_64_bit_code_with_its_own_apic_id() {
    const OUT: [u8; 6] = [0xba, 0x70, 0x00, 0x00, 0x00, 0xef]; // mov edx, 0x70; out dx, eax
    let code = [
        [0x89, 0xf0].as_slice(), // mov eax, esi: the entry's rsi
        &OUT,
        // mov eax, 1; cpuid; mov eax, ebx: the initial APIC ID is the top byte
        &[0xb8, 1, 0, 0, 0, 0x0f, 0xa2, 0x89, 0xd8],
        &OUT,
        // mov eax, 0xb; mov ecx, 1; cpuid; mov eax, edx: the x2APIC ID
        &[0xb8, 0xb, 0, 0, 0, 0xb9, 1, 0, 0, 0, 0x0f, 0xa2, 0x89, 0xd0],
        &OUT,
        // mov rax, 0x1234567800000000; shr rax, 32: only 64-bit code has these
        &[0x48, 0xb8, 0, 0, 0, 0, 0x78, 0x56, 0x34, 0x12, 0x48, 0xc1, 0xe8, 0x20],
        &OUT,
        &[0xf4],
    ]
    .concat();
    let has_topology = crate::open().expect("open").supported_cpuid().expect("cpuid")[0].eax >= 0xb;
    let (_vm, vcpus, _ram) = long_mode_vm(3, &code, |_| {});
    for (i, mut vcpu) in vcpus.into_iter().enumerate() {
        let out = run_ports(&mut vcpu, |port, _| panic!("unexpected read of port {port:#x}"));
        let seen: Vec<u32> = out.iter().map(|(_, b)| u32::from_le_bytes(b[..].try_into().expect("4 bytes"))).collect();
        assert_eq!(seen[0], 0x7000, "rsi");
        assert_eq!(seen[1] >> 24, i as u32, "leaf 1");
        if has_topology {
            assert_eq!(seen[2], i as u32, "leaf 0xb");
        }
        assert_eq!(seen[3], 0x1234_5678);
        assert!(vcpu.describe().contains("cs 0x10 cr0 0x80000011"), "{}", vcpu.describe());
    }
}
