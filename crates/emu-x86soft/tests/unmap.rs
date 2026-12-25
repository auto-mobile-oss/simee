//! What [`Machine::unmap_host`] promises: once it returns, no vCPU reaches the range, and the guest's accesses are the board's.

mod rig;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use emu_hvf::{GuestRam, RamRange};
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Board, End, Machine};

const WINDOW: u64 = 0x1000_0000;
const LEN: u64 = 0x4000;
/// Where the guest reads in the window, and the page it fills.
const READ: u64 = 0x800;
const FILLED: u64 = 0x1000;
/// What the guest finds at [`READ`] while the window is mapped, and what is there afterwards.
const GOOD: u32 = 0x1234_5678;
const GONE: u32 = 0x6e6e_6e6e;

fn window(ram: &Arc<GuestRam>) -> Arc<RamRange> {
    Arc::new(RamRange::new(ram.clone(), 0, LEN as usize).expect("in RAM"))
}

/// Looks until `done`, or says that it never was.
fn until(what: &str, mut done: impl FnMut() -> Result<bool, String>) -> Result<(), String> {
    let begin = Instant::now();
    while !done()? {
        if begin.elapsed() > Duration::from_secs(20) {
            return Err(format!("{what} never came"));
        }
        std::hint::spin_loop();
    }
    Ok(())
}

/// The guest reads one word over and over and then fills a page, while another thread takes the window away. The moment the machine
/// lets go of the memory's owner, which may be the last one, something else is written there. The guest may not find that, nor
/// write over it.
#[test]
fn no_access_reaches_host_memory_after_the_unmapping() {
    let rounds = if full() { 300 } else { 30 };
    let code = assemble(64, CODE, |a| {
        let (mut again, mut read, mut fill, mut bad) = (a.create_label(), a.create_label(), a.create_label(), a.create_label());
        a.mov(r8, WINDOW)?;
        a.xor(ebx, ebx)?;
        a.set_label(&mut again)?;
        // Nothing in this loop leaves translated code by itself.
        a.mov(ecx, 10_000)?;
        a.set_label(&mut read)?;
        a.mov(eax, dword_ptr(r8 + READ as i32))?;
        a.cmp(eax, GOOD)?;
        a.jne(fill)?;
        a.dec(ecx)?;
        a.jnz(read)?;
        a.set_label(&mut fill)?;
        a.cmp(eax, GONE)?;
        a.je(bad)?;
        a.inc(rbx)?;
        a.mov(rax, rbx)?;
        a.lea(rdi, qword_ptr(r8 + FILLED as i32))?;
        a.mov(ecx, 512)?;
        a.rep().stosq()?;
        a.jmp(again)?;
        a.set_label(&mut bad)?;
        say(a, eax)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"));
        let filled = || {
            let mut page = [0; 4096];
            ram.read(FILLED, &mut page).expect("in RAM");
            page
        };
        let round = |n: u32| -> Result<(), String> {
            ram.write(READ, &GOOD.to_le_bytes()).expect("in RAM");
            ram.write(FILLED, &[0; 4096]).expect("in RAM");
            let owner = window(&ram);
            let held = Arc::downgrade(&owner);
            g.machine.map_host(owner, WINDOW).expect("nothing is there");
            until("a store to the window", || Ok(filled()[0] != 0))?;
            if n == 0 {
                // Anything but the whole mapping is refused, and stays.
                for (at, len) in [(WINDOW, LEN / 2), (WINDOW + 0x1000, LEN - 0x1000), (WINDOW, 2 * LEN), (WINDOW, 0)] {
                    assert!(g.machine.unmap_host(at, len).is_err(), "{len:#x} bytes at {at:#x}");
                }
                ram.write(FILLED, &[0; 4096]).expect("in RAM");
                until("a store after a refusal", || Ok(filled()[0] != 0))?;
            }
            // Another moment of the guest's loop each time.
            (0..n * 37 % 4000).for_each(|_| std::hint::spin_loop());
            std::thread::scope(|scope| {
                let unmapping = scope.spawn(|| g.machine.unmap_host(WINDOW, LEN));
                until("the end of the owner", || Ok(held.strong_count() == 0))?;
                ram.write(READ, &GONE.to_le_bytes()).expect("in RAM");
                ram.write(FILLED, &[0x6e; 4096]).expect("in RAM");
                unmapping.join().expect("no panic").map_err(|e| e.to_string())
            })?;

            g.ports.mmio.lock().expect("no panic").clear();
            let before = g.ports.reads.load(Ordering::SeqCst);
            // From one read to the next the guest fills the page once.
            until("the guest's reads at the board", || {
                if !g.ports.said.lock().expect("no panic").is_empty() {
                    return Err("the guest read the memory after the unmapping".into());
                }
                if filled() != [0x6e; 4096] {
                    return Err("the guest wrote the memory after the unmapping".into());
                }
                Ok(g.ports.reads.load(Ordering::SeqCst) >= before + 3)
            })?;
            let stores = g.ports.mmio.lock().expect("no panic");
            let there = |at: &u64| (WINDOW + FILLED..WINDOW + FILLED + 4096).contains(at);
            if stores.len() < 512 || !stores.iter().all(|(at, bytes)| there(at) && bytes.len() == 8) {
                return Err(format!("the board got {} stores", stores.len()));
            }
            Ok(())
        };
        let mut result = Ok(());
        let ran = g.run_beside(|| {
            result = (0..rounds).try_for_each(|n| round(n).map_err(|e| format!("round {n}: {e}")));
            g.machine.stop();
        });
        assert_eq!((result, ran.end, ran.said), (Ok(()), End::Stopped, vec![]), "{engine:?}");
    }
}

/// A board that takes the window away when the guest writes to a port, on the vCPU's own thread.
struct Unmaps {
    ports: Arc<Ports>,
    machine: Arc<Machine>,
    ram: Arc<GuestRam>,
}

const UNMAP: u32 = 0x70;

impl Board for Unmaps {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]) {
        self.ports.mmio_read(cpu, at, into);
    }
    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]) {
        self.ports.mmio_write(cpu, at, from);
    }
    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]) {
        self.ports.port_read(cpu, port, into);
    }
    fn port_write(&self, cpu: usize, port: u16, from: &[u8]) {
        if u32::from(port) == UNMAP {
            self.machine.unmap_host(WINDOW, LEN).expect("mapped");
            self.ram.write(READ, &GONE.to_le_bytes()).expect("in RAM");
        }
        self.ports.port_write(cpu, port, from);
    }
    fn eoi(&self, vector: u8) {
        self.ports.eoi(vector);
    }
}

#[test]
fn a_vcpu_can_unmap_from_its_own_thread() {
    let code = assemble(64, CODE, |a| {
        a.mov(r8, WINDOW)?;
        a.mov(ebx, dword_ptr(r8 + READ as i32))?;
        say(a, ebx)?;
        a.mov(dx, UNMAP)?;
        a.out(dx, al)?;
        a.mov(ebx, dword_ptr(r8 + READ as i32))?;
        say(a, ebx)?;
        a.mov(dword_ptr(r8 + READ as i32), ebx)?;
        exit(a)
    });
    for engine in engines() {
        let g = Guest::new(engine, &code);
        let ram = Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"));
        ram.write(READ, &GOOD.to_le_bytes()).expect("in RAM");
        g.machine.map_host(window(&ram), WINDOW).expect("nothing is there");
        let board = Unmaps { ports: g.ports.clone(), machine: g.machine.clone(), ram: ram.clone() };
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(board.machine.run(0, &board).expect("it runs once")));
        let end = wait.recv_timeout(Duration::from_secs(20)).expect("it waits for itself");
        let at = WINDOW + READ;
        assert_eq!((end, &*g.ports.said.lock().expect("no panic")), (End::Stopped, &vec![GOOD, at as u32]), "{engine:?}");
        assert_eq!(*g.ports.mmio.lock().expect("no panic"), [(at, (at as u32).to_le_bytes().to_vec())], "{engine:?}");
        let mut now = [0; 4];
        ram.read(READ, &mut now).expect("in RAM");
        assert_eq!(u32::from_le_bytes(now), GONE, "{engine:?}");
    }
}
