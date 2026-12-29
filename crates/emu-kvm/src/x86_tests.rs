//! Tests against a real `/dev/kvm` on an x86_64 host (CI's `kvm` job; GitHub's x86_64 runners
//! expose KVM, its arm64 runners don't). They drive tiny real-mode guests through the
//! architecture-neutral half of the crate: opening KVM, memory slots, exits, ioeventfd, irqfd
//! and kicks. Run with `cargo test -p simee-emu-kvm -- --ignored --nocapture` where `/dev/kvm` is
//! accessible.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use emu_hvf::GuestRam;

use crate::{Exit, Kicks, LongMode, Msi, Segment, Table, Vcpu, Vm};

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

/// A device's own eventfd: the kernel rings it, for as long as the VM lives.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_store_rings_an_eventfd_the_caller_brought() {
    const N: u32 = 1000;
    let (vm, mut vcpu, _ram) = vm_with(&doorbell_loop(N));
    let mine = vmm_sys_util::eventfd::EventFd::new(vmm_sys_util::eventfd::EFD_NONBLOCK).expect("eventfd");
    // SAFETY: `mine` owns the descriptor and outlives the borrow.
    let fd = unsafe { std::os::fd::BorrowedFd::borrow_raw(std::os::fd::AsRawFd::as_raw_fd(&mine)) };
    vm.ioeventfd_to(fd, DOORBELL, None).expect("ioeventfd");
    assert_eq!(run_to_halt(&mut vcpu), 0, "no store reached userspace");
    assert_eq!(mine.read().expect("rung"), u64::from(N), "every store counted");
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

/// One kick is enough for a vCPU that never leaves the guest by itself (a `jmp $` spin), wherever
/// it lands: before the first entry, inside, or, over thousands of kicks sent the moment the vCPU
/// is about to go back in, just before `KVM_RUN` (where a signal alone would be lost).
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_single_kick_always_forces_a_vcpu_out() {
    const KICKS: u64 = 20_000;
    let (_vm, vcpu, _ram) = vm_with(&[0xeb, 0xfe]);
    let kicks = Arc::new(Kicks::new(1).expect("kicks"));
    let outs = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let (registered, wait) = channel();
    let t = std::thread::spawn({
        let (kicks, outs, stop) = (kicks.clone(), outs.clone(), stop.clone());
        move || {
            let mut vcpu = kicks.register(0, vcpu);
            assert_eq!(kicks.kick_running(), 1, "its own thread kicks it too");
            assert!(matches!(vcpu.run().expect("run"), Exit::Interrupted), "kicked before it went in");
            registered.send(()).expect("the test waits");
            while !stop.load(Ordering::SeqCst) {
                assert!(matches!(vcpu.run().expect("run"), Exit::Interrupted));
                outs.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    wait.recv().expect("the vCPU registered");
    // A kick can make it leave twice (the flag as it goes in, then the signal), so count from here.
    for n in 1..=KICKS {
        let before = outs.load(Ordering::SeqCst);
        assert_eq!(kicks.kick_running(), 1);
        let start = Instant::now();
        while outs.load(Ordering::SeqCst) == before {
            assert!(start.elapsed() < Duration::from_secs(5), "kick {n} was lost");
            std::hint::spin_loop();
        }
    }
    stop.store(true, Ordering::SeqCst);
    kicks.kick_running();
    t.join().expect("vcpu thread");
    assert_eq!(kicks.kick_running(), 0, "the thread unregistered as it ended");
}

const PML4: u64 = 0x2000;
/// vCPU 0's stack top; each further vCPU's is a page above.
const STACK: u64 = 0x8000;
const GDT: u64 = 0x500;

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
    for (at, descriptor) in [(GDT + 0x10, 0x00af_9b00_0000_ffffu64), (GDT + 0x18, 0x00cf_9300_0000_ffff)] {
        ram.write(at, &descriptor.to_le_bytes()).expect("gdt");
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
        gdt: Table { base: GDT, limit: 31 },
    };
    let host = kvm.supported_cpuid().expect("cpuid");
    let vcpus = (0..cpus)
        .map(|i| {
            let v = vm.create_vcpu(u64::from(i)).expect("vcpu");
            v.set_cpuid(&host, i, cpus, kvm.tsc_deadline()).expect("set cpuid");
            v.set_firmware_state().expect("firmware state");
            v.set_long_mode(&LongMode { rsp: STACK + 0x1000 * u64::from(i), ..state }).expect("long mode");
            // With the local APIC in the kernel, only vCPU 0 would start without an INIT and SIPI.
            v.fd.set_mp_state(kvm_bindings::kvm_mp_state { mp_state: kvm_bindings::KVM_MP_STATE_RUNNABLE }).expect("mp state");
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

/// Vectors with a handler in [`Interrupts`]'s guest.
const VECTORS: std::ops::Range<u8> = 0x41..0x45;
const IDT: u64 = 0x6000;

#[derive(Debug, PartialEq, Eq)]
enum Event {
    /// The vCPU takes interrupts now.
    Ready,
    /// The guest's handler for a vector ran on this vCPU, by its own APIC ID.
    Took(u8),
    Eoi(u8),
}

/// Two vCPUs on threads of their own with their x2APICs on, halted until an interrupt. Each reports
/// what it takes.
struct Interrupts {
    vm: Vm,
    events: Receiver<(usize, Event)>,
    threads: Vec<std::thread::JoinHandle<()>>,
    kicks: Arc<Kicks>,
    stop: Arc<AtomicBool>,
}

impl Interrupts {
    fn start() -> Interrupts {
        let wrmsr = |msr: u32, value: u32| {
            // mov ecx, msr; mov eax, value; xor edx, edx; wrmsr
            [[0xb9].as_slice(), &msr.to_le_bytes(), &[0xb8], &value.to_le_bytes(), &[0x31, 0xd2, 0x0f, 0x30]].concat()
        };
        let code = [
            [0x0f, 0x01, 0x1c, 0x25, 0x00, 0x06, 0x00, 0x00].as_slice(), // lidt [0x600]
            // mov ecx, 0x1b; rdmsr; or eax, 0xc00; wrmsr: x2APIC mode
            &[0xb9, 0x1b, 0, 0, 0, 0x0f, 0x32, 0x0d, 0x00, 0x0c, 0, 0, 0x0f, 0x30],
            &wrmsr(0x80f, 0x1ff),               // the APIC's software enable
            &[0xfb, 0xba, 0x70, 0, 0, 0, 0xef], // sti; mov edx, 0x70; out dx, eax
            &[0xf4, 0xeb, 0xfd],                // l: hlt; jmp l
        ]
        .concat();
        let (vm, vcpus, ram) = long_mode_vm(2, &code, |vm| {
            vm.reserve_real_mode_pages(0xfffb_c000).expect("reserved pages");
            vm.split_irqchip().expect("split irqchip");
        });
        ram.write(0x600, &[&0xfffu16.to_le_bytes()[..], &IDT.to_le_bytes()].concat()).expect("idtr");
        for v in VECTORS {
            let handler = 0x5000 + 0x40 * u64::from(v - VECTORS.start);
            let code = [
                // mov ecx, 0x802; rdmsr; shl eax, 8; mov al, v; mov edx, 0x71; out dx, eax
                [0xb9, 0x02, 0x08, 0, 0, 0x0f, 0x32, 0xc1, 0xe0, 0x08, 0xb0, v, 0xba, 0x71, 0, 0, 0, 0xef].as_slice(),
                &wrmsr(0x80b, 0), // EOI
                &[0x48, 0xcf],    // iretq
            ]
            .concat();
            ram.write(handler, &code).expect("handler");
            // A present 64-bit interrupt gate through the code segment, for a handler below 64 KiB.
            let gate = handler | 0x10 << 16 | 0x8e00 << 32;
            ram.write(IDT + 16 * u64::from(v), &gate.to_le_bytes()).expect("gate");
        }
        let (send, events) = channel();
        let kicks = Arc::new(Kicks::new(2).expect("kicks"));
        let stop = Arc::new(AtomicBool::new(false));
        let threads = vcpus
            .into_iter()
            .enumerate()
            .map(|(i, vcpu)| {
                let (send, kicks, stop, ram) = (send.clone(), kicks.clone(), stop.clone(), ram.clone());
                std::thread::spawn(move || {
                    let _ram = ram;
                    let mut vcpu = kicks.register(i, vcpu);
                    while !stop.load(Ordering::SeqCst) {
                        let event = match vcpu.run().expect("run") {
                            Exit::IoOut { port: 0x70, .. } => Event::Ready,
                            Exit::IoOut { port: 0x71, data, .. } => {
                                assert_eq!(usize::from(data[1]), i, "the handler's APIC ID");
                                Event::Took(data[0])
                            }
                            Exit::IoapicEoi { vector } => Event::Eoi(vector),
                            Exit::Interrupted => continue,
                            other => panic!("vcpu{i}: unexpected exit {other:?}"),
                        };
                        let _ = send.send((i, event));
                    }
                })
            })
            .collect();
        let g = Interrupts { vm, events, threads, kicks, stop };
        let mut ready = [g.next(), g.next()];
        ready.sort_by_key(|e| e.0);
        assert_eq!(ready, [(0, Event::Ready), (1, Event::Ready)]);
        g
    }

    fn next(&self) -> (usize, Event) {
        self.events.recv_timeout(Duration::from_secs(5)).expect("an interrupt within 5 s")
    }

    fn send(&self, msi: Msi) {
        assert!(self.vm.signal_msi(msi).expect("signal msi"), "a local APIC took {msi:x?}");
    }
}

impl Drop for Interrupts {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.kicks.kick_running();
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

/// A fixed, edge-triggered message for `vector` on vCPU `cpu`.
fn msi(vector: u8, cpu: u64) -> Msi {
    Msi { addr: 0xfee0_0000 | cpu << 12, data: u32::from(vector) }
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_message_arrives_at_the_vector_and_cpu_it_names() {
    let g = Interrupts::start();
    for (vector, cpu) in [(0x41, 0), (0x41, 1), (0x44, 0), (0x42, 1)] {
        g.send(msi(vector, cpu));
        assert_eq!(g.next(), (cpu as usize, Event::Took(vector)));
    }
    assert!(!g.vm.signal_msi(msi(0x41, 7)).expect("signal"), "no such CPU");
}

#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn an_irqfd_sends_the_message_its_route_has() {
    let g = Interrupts::start();
    let (a, b) = (g.vm.msi_line().expect("line"), g.vm.msi_line().expect("line"));
    g.vm.route_msi(&a, Some(msi(0x41, 0))).expect("route");
    g.vm.route_msi(&b, Some(msi(0x42, 1))).expect("route");
    b.notifier().signal().expect("signal");
    assert_eq!(g.next(), (1, Event::Took(0x42)));
    a.notifier().signal().expect("signal");
    assert_eq!(g.next(), (0, Event::Took(0x41)));
    // The guest moves the interrupt to the other CPU and another vector.
    g.vm.route_msi(&a, Some(msi(0x43, 1))).expect("route");
    a.notifier().signal().expect("signal");
    assert_eq!(g.next(), (1, Event::Took(0x43)));
    // Without a route, and then freed (which waits for the signal's worker): nothing arrives, and
    // the other line still works.
    g.vm.route_msi(&a, None).expect("unroute");
    a.notifier().signal().expect("signal");
    g.vm.free_msi_line(a).expect("free");
    b.notifier().signal().expect("signal");
    assert_eq!(g.next(), (1, Event::Took(0x42)));
}

/// What one interrupt costs the thread that raises it, as a message (`KVM_SIGNAL_MSI`, what a virtio
/// queue's vector does) and through an irqfd, and how long until the halted vCPU's handler ran.
/// Medians, the two taking turns so a noisy host hits both.
/// `cargo test --release -p simee-emu-kvm interrupt_cost -- --ignored --nocapture`
#[test]
#[ignore = "needs /dev/kvm (x86_64); benchmark"]
fn interrupt_cost() {
    const N: usize = 10_000;
    let g = Interrupts::start();
    let line = g.vm.msi_line().expect("line");
    g.vm.route_msi(&line, Some(msi(0x42, 1))).expect("route");
    let mut took = [const { (Vec::new(), Vec::new()) }; 2];
    for i in 0..2 * N {
        let t = Instant::now();
        if i % 2 == 0 {
            g.send(msi(0x41, 1));
        } else {
            line.notifier().signal().expect("signal");
        }
        let sent = t.elapsed();
        assert_eq!(g.next(), (1, Event::Took(0x41 + (i % 2) as u8)));
        took[i % 2].0.push(sent.as_nanos());
        took[i % 2].1.push(t.elapsed().as_nanos());
    }
    for (way, (mut sent, mut handled)) in ["message", "irqfd"].into_iter().zip(took) {
        sent.sort_unstable();
        handled.sort_unstable();
        println!("interrupt_cost: {way}: {} ns to raise, {} ns until handled (medians of {N})", sent[N / 2], handled[N / 2]);
    }
}

/// What the IOAPIC does with a line that stays raised: send again after each EOI.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_routed_level_interrupt_reports_every_eoi_and_an_edge_one_none() {
    let g = Interrupts::start();
    let level = Msi { data: 0xc000 | 0x41, ..msi(0x41, 1) };
    g.vm.route_ioapic(9, Some(level)).expect("route");
    for _ in 0..3 {
        g.send(level);
        assert_eq!(g.next(), (1, Event::Took(0x41)));
        assert_eq!(g.next(), (1, Event::Eoi(0x41)));
    }
    for _ in 0..2 {
        g.send(msi(0x42, 1));
        assert_eq!(g.next(), (1, Event::Took(0x42)), "no EOI exit in between");
    }
    assert!(g.vm.route_ioapic(24, Some(level)).is_err(), "past the IOAPIC's inputs");
}

/// The guest's own RDTSC follows the offset, on every vCPU, and a deadline put away and armed again
/// reads back.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_vcpus_tsc_is_the_hosts_plus_its_offset() {
    // rdtsc; mov edx, 0x70; out dx, eax: the low half is enough for a counter near zero.
    const OUT: [u8; 8] = [0x0f, 0x31, 0xba, 0x70, 0x00, 0x00, 0x00, 0xef];
    let (vm, vcpus, _ram) = long_mode_vm(2, &OUT, |vm| vm.split_irqchip().expect("irqchip"));
    let mhz = u64::from(vcpus[0].tsc_khz().expect("khz")) / 1000;
    assert!((500..10_000).contains(&mhz), "{mhz} MHz");
    let zero = crate::host_tsc();
    for (i, mut vcpu) in vcpus.into_iter().enumerate() {
        assert!(vcpu.has_tsc_offset(), "Linux 5.16 or newer");
        let ahead = 1_000_000 * (i as u64 + 1);
        vcpu.set_tsc_offset(ahead.wrapping_sub(zero)).expect("offset");
        assert!(!vcpu.is_idle().expect("state"), "it hasn't halted");
        assert_eq!(vcpu.tsc_deadline().expect("deadline"), None);
        let read = match vcpu.run().expect("run") {
            Exit::IoOut { port: 0x70, data, .. } => u64::from(u32::from_le_bytes(data.try_into().expect("4 bytes"))),
            other => panic!("{other:?}"),
        };
        let now = crate::host_tsc() - zero;
        assert!((ahead..=ahead + now).contains(&read), "vCPU {i} read {read}, not {ahead} plus at most {now}");
    }
    let at = vm.clock_ns().expect("clock");
    vm.set_clock_ns(at + 3_600_000_000_000).expect("set");
    let moved = vm.clock_ns().expect("clock") - at;
    assert!((3_600_000_000_000..3_601_000_000_000).contains(&moved), "{moved}");
}

/// A guest that writes to each page of a new mapping stops at each of them; not where the VM has filled
/// it first. And the spare vCPU that takes leaves the guest's clock as good as it was.
///
/// Where KVM has no accessed bits in its second-level page tables, the guest still stops at each: KVM
/// (Linux 7.0's `mark_spte_for_access_track`) gives a page filled ahead no access, to see when the guest
/// first uses it. `kvm_intel.eptad` says which. It is off on GitHub's Xeon Platinum 8573C (#5591).
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_mapping_made_ready_stops_the_guest_at_none_of_its_pages() {
    const AT: u64 = 0x10_0000;
    const LEN: u64 = 0x10_0000;
    // mov ebx, AT; mov ecx, 256; l: mov [rbx], ecx; add ebx, 4096; dec ecx; jnz l; mov dx, 0x70; out dx, al
    const FILL: [u8; 27] =
        [0xbb, 0, 0, 0x10, 0, 0xb9, 0, 1, 0, 0, 0x89, 0x0b, 0x81, 0xc3, 0, 0x10, 0, 0, 0xff, 0xc9, 0x75, 0xf4, 0x66, 0xba, 0x70, 0, 0xee];
    let exits = |ready: bool| {
        let (vm, mut vcpus, ram) = long_mode_vm(1, &FILL, |vm| vm.split_irqchip().expect("irqchip"));
        if ready {
            assert!(vm.can_make_ready(), "Linux 6.11 or newer");
            let kvm = crate::open().expect("open");
            let spare = vm.create_vcpu(crate::SPARE_VCPU).expect("spare");
            spare.set_cpuid(&kvm.supported_cpuid().expect("cpuid"), 0, 1, kvm.tsc_deadline()).expect("cpuid");
            vm.set_spare_vcpu(spare);
        }
        // SAFETY: a new descriptor of an anonymous file, owned by `file` alone.
        let file = unsafe {
            let fd = libc::memfd_create(c"blob".as_ptr(), libc::MFD_CLOEXEC);
            assert!(fd >= 0, "memfd");
            <std::fs::File as std::os::fd::FromRawFd>::from_raw_fd(fd)
        };
        file.set_len(LEN).expect("size");
        let blob = GuestRam::map_shared(AT, LEN, std::os::fd::AsFd::as_fd(&file), 0).expect("blob");
        let host = blob.host_range(AT, LEN as usize).expect("range");
        let ahead = 5_000_000u64.wrapping_sub(crate::host_tsc());
        vcpus[0].set_tsc_offset(ahead).expect("offset");
        vm.set_spare_tsc_offset(ahead).expect("the spare's offset");
        vm.map_raw(host, AT).expect("map");
        vm.make_ready(host, AT);
        let counters = vcpus[0].counters().expect("counters").expect("Linux 5.14 or newer");
        assert!(matches!(vcpus[0].run().expect("run"), Exit::IoOut { port: 0x70, .. }));
        let mut last = [0; 4];
        blob.read(AT + LEN - 0x1000, &mut last).expect("read");
        assert_eq!(u32::from_le_bytes(last), 1, "the guest filled it");
        let steady = vm.clock_is_steady();
        vm.unmap_raw(AT, LEN as usize).expect("unmap");
        drop(ram);
        (counters.read().expect("counters").exits, steady)
    };
    let ((without, clock), (with, clock_with)) = (exits(false), exits(true));
    assert!(without >= 256, "{without} exits");
    // AMD's KVM has no such parameter, and always has the bits.
    let accessed_bits = std::fs::read_to_string("/sys/module/kvm_intel/parameters/eptad").map_or(true, |on| on.trim() == "Y");
    let as_expected = if accessed_bits { with < 64 } else { with >= 256 };
    assert!(as_expected, "{with} exits with the pages there, {without} without; accessed bits: {accessed_bits}");
    assert_eq!(clock_with, clock, "whether kvm-clock is steady");
}

/// Taking a slot away leaves the guest its other memory's mappings, where this kernel can.
#[test]
#[ignore = "needs /dev/kvm (x86_64)"]
fn a_slot_that_goes_takes_only_its_own_mappings() {
    let (vm, _vcpus, _ram) = long_mode_vm(1, &[0xf4], |_| ());
    let known = vm.keep_mappings_of_other_slots().expect("asked");
    assert!(known, "Linux 6.12 or newer");
}
