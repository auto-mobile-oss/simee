//! Blocks that were copied to another address (docs/design/x86-translator.md section 4) go when their code does: at a device's store and at
//! an eviction. And host memory that goes away is gone for them too.

mod rig;

use std::sync::{Arc, Mutex};

use emu_hvf::{GuestRam, RamRange};
use iced_x86::IcedError;
use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::{Board, End, Engine, Machine};

/// One page directory and page table for all the addresses here, a multiple of 1 GiB each.
const DIRECTORY: u64 = 0x18_0000;
const PTES: u64 = DIRECTORY + 0x1000;
const FRAME: u64 = DIRECTORY + 0x2000;
const FUNCTION: u64 = 0x40;
/// High enough for blocks to be copied from one to the other.
const HERE: u64 = 8 << 30;
const THERE: u64 = 16 << 30;
/// Where the same page tables have [`WINDOW`]'s first page.
const IN_WINDOW: u64 = 0x1000;

/// A small guest, whose page of code is at both addresses.
fn guest(engine: Engine, code_cache: u32, function: &[u8], write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Guest {
    let code = assemble(64, CODE, write);
    assert!(code.len() < 0x4_0000);
    let g = Guest::with(engine, Size { code_cache, ..Size::default() }, &code);
    for at in [HERE, THERE] {
        g.word(ROOT + 0x1000 + 8 * (at >> 30), DIRECTORY | 7);
    }
    g.word(DIRECTORY, PTES | 7);
    g.word(PTES, FRAME | 7);
    g.word(PTES + 8 * (IN_WINDOW >> 12), WINDOW | 7);
    g.ram.write(FRAME + FUNCTION, function).expect("in RAM");
    g
}

/// Calls it and says what it answers.
fn ask(a: &mut CodeAssembler, at: u64) -> Result<(), IcedError> {
    a.mov(rax, at)?;
    a.call(rax)?;
    say(a, eax)
}

/// `mov eax, n; lea rcx, [rip]; shr rcx, 30; add eax, ecx; ret`: `n`, and which address it is at.
fn numbered(n: u32) -> Vec<u8> {
    let [a, b, c, d] = n.to_le_bytes();
    vec![0xb8, a, b, c, d, 0x48, 0x8d, 0x0d, 0, 0, 0, 0, 0x48, 0xc1, 0xe9, 30, 0x01, 0xc8, 0xc3]
}

fn answer(n: u32, at: u64) -> u32 {
    n + (at >> 30) as u32
}

/// A device writes the function anew. Whichever of the two addresses ran first, and has the block that the other's is a copy of.
#[test]
fn a_devices_store_takes_a_copy_away_too() {
    const ROUNDS: u32 = 24;
    let number = |n: u32| 0x100 * (n + 1);
    let order = |n: u32| if n % 4 < 2 { [HERE, THERE] } else { [THERE, HERE] };
    let mut right = Vec::new();
    for n in 0..ROUNDS {
        right.extend(order(n).map(|at| answer(number(n), at)));
        // And once more, by what the lookups have.
        right.extend(order(n + 1).map(|at| answer(number(n), at)));
    }
    for engine in engines() {
        let g = guest(engine, 8 << 20, &numbered(0), |a| {
            for n in 0..ROUNDS {
                a.mov(eax, n)?;
                a.mov(dx, DEVICE)?;
                a.out(dx, eax)?;
                for at in order(n).into_iter().chain(order(n + 1)) {
                    ask(a, at + FUNCTION)?;
                }
            }
            exit(a)
        });
        // Only the number, or all of the function, or the page.
        let write = |n: u32| match n % 3 {
            0 => (FRAME + FUNCTION + 1, number(n).to_le_bytes().to_vec()),
            1 => (FRAME + FUNCTION, numbered(number(n))),
            _ => {
                let mut page = vec![0xcc; 4096];
                page[FUNCTION as usize..][..numbered(0).len()].copy_from_slice(&numbered(number(n)));
                (FRAME, page)
            }
        };
        assert!(g.ports.writes.set((g.ram.clone(), (0..ROUNDS).map(write).collect())).is_ok());
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, right.clone()), "{engine:?}");
        assert!(engine == Engine::Interpret || ran.counters.copied >= u64::from(ROUNDS), "{:?}", ran.counters);
    }
}

/// The function goes on in a second block, and one address runs it until the first block's exit is linked to that. The copy's exit isn't.
#[test]
fn a_copy_of_a_linked_block_goes_to_its_own_next_one() {
    const ROUNDS: u32 = 16;
    let number = |n: u32| 0x100 * (n + 1);
    // As `numbered`, with a jump over three bytes after the first instruction.
    let function = |n: u32| {
        let mut bytes = numbered(n);
        bytes.splice(5..5, [0xeb, 0x03, 0xcc, 0xcc, 0xcc]);
        bytes
    };
    let order = |n: u32| if n.is_multiple_of(2) { [HERE, THERE] } else { [THERE, HERE] };
    let right: Vec<u32> =
        (0..ROUNDS).flat_map(|n| [order(n), order(n)].concat().into_iter().map(move |at| answer(number(n), at))).collect();
    for engine in engines() {
        let g = guest(engine, 8 << 20, &function(0), |a| {
            for n in 0..ROUNDS {
                a.mov(eax, n)?;
                a.mov(dx, DEVICE)?;
                a.out(dx, eax)?;
                // The second block alone, so that the first of the two is made after it, and the copies the other way round: with the same
                // distance between them a link that was kept would lead to the right one.
                a.mov(rax, order(n)[0] + FUNCTION + 10)?;
                a.call(rax)?;
                for at in [order(n), order(n)].concat() {
                    // More often than a link waits.
                    a.mov(ebx, 1000)?;
                    let mut again = a.create_label();
                    a.set_label(&mut again)?;
                    a.mov(rax, at + FUNCTION)?;
                    a.call(rax)?;
                    a.dec(ebx)?;
                    a.jnz(again)?;
                    say(a, eax)?;
                }
            }
            exit(a)
        });
        let writes = (0..ROUNDS).map(|n| (FRAME + FUNCTION, function(number(n)))).collect();
        assert!(g.ports.writes.set((g.ram.clone(), writes)).is_ok());
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, right.clone()), "{engine:?}");
        assert!(engine == Engine::Interpret || ran.counters.copied >= u64::from(2 * ROUNDS), "{:?}", ran.counters);
    }
}

/// Between two calls of the function other code fills a part of a small cache, from none of it to more than all. So the regions of either
/// address's block go while the other's stays, and their places are other blocks' then. Now and then the function changes as well: what is
/// left of the two has to go, though the block that it was copied from went before.
#[test]
fn an_eviction_takes_a_block_and_leaves_its_copy() {
    const ROUNDS: u32 = 96;
    const FILL: u64 = 2 << 20;
    const BLOCKS: u32 = 1024;
    let number = |n: u32| 0x100 * (n / 3 + 1);
    // Up to a quarter more than all of the chain's blocks, in steps that have nothing to do with a region's size.
    let blocks = |n: u32| (n * 293) % BLOCKS;
    let mut right = Vec::new();
    for n in 0..ROUNDS {
        right.extend([answer(number(n), HERE), blocks(n), answer(number(n), THERE), blocks(n + 1), answer(number(n), HERE)]);
    }
    for engine in engines() {
        let g = guest(engine, 64 << 10, &numbered(0), |a| {
            let fill = |a: &mut CodeAssembler, blocks: u32| {
                a.xor(ebp, ebp)?;
                a.mov(eax, (FILL + 8 * u64::from(BLOCKS - blocks)) as u32)?;
                a.call(rax)?;
                say(a, ebp)
            };
            for n in 0..ROUNDS {
                if n % 3 == 0 {
                    a.mov(eax, n / 3)?;
                    a.mov(dx, DEVICE)?;
                    a.out(dx, eax)?;
                }
                ask(a, HERE + FUNCTION)?;
                fill(a, blocks(n))?;
                ask(a, THERE + FUNCTION)?;
                fill(a, blocks(n + 1))?;
                ask(a, HERE + FUNCTION)?;
            }
            exit(a)
        });
        // inc ebp; jmp to the next, and at last: ret
        let mut chain = [0xff, 0xc5, 0xeb, 0x04, 0xcc, 0xcc, 0xcc, 0xcc].repeat(BLOCKS as usize);
        chain.push(0xc3);
        g.ram.write(FILL, &chain).expect("in RAM");
        let writes = (0..ROUNDS.div_ceil(3)).map(|n| (FRAME + FUNCTION + 1, number(3 * n).to_le_bytes().to_vec())).collect();
        assert!(g.ports.writes.set((g.ram.clone(), writes)).is_ok());
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, right.clone()), "{engine:?}");
        let c = ran.counters;
        assert!(engine == Engine::Interpret || c.copied >= 16 && c.evictions >= 64, "{c:?}");
    }
}

// ---- host memory that is mapped for the guest

const WINDOW: u64 = 0x1000_0000;
const LEN: u64 = 0x4000;
const READ: u64 = 0x800;

/// Writes there without a word, as the renderer does.
const WRITE: u32 = 0x71;
const UNMAP: u32 = 0x72;
const MAP: u32 = 0x73;

/// A board that does so when the guest writes to those ports, on the vCPU's own thread.
struct Host {
    ports: Arc<Ports>,
    machine: Arc<Machine>,
    /// It stays when the window goes: who still reads it finds what was written last.
    memory: Arc<GuestRam>,
    /// What each write to a port of these leaves, and where in the window.
    writes: Mutex<std::vec::IntoIter<Write>>,
}

impl Host {
    fn map(&self) {
        let window = Arc::new(RamRange::new(self.memory.clone(), 0, LEN as usize).expect("in RAM"));
        self.machine.map_host(window, WINDOW).expect("nothing is there");
    }
}

impl Board for Host {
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
        let port_is = u32::from(port);
        if port_is == UNMAP {
            self.machine.unmap_host(WINDOW, LEN).expect("mapped");
        }
        if [WRITE, UNMAP, MAP].contains(&port_is) {
            let (at, bytes) = self.writes.lock().expect("no panic").next().expect("one for each");
            self.memory.write(at, &bytes).expect("in the window");
        }
        if port_is == MAP {
            self.map();
        }
        self.ports.port_write(cpu, port, from);
    }
    fn eoi(&self, vector: u8) {
        self.ports.eoi(vector);
    }
}

fn out(a: &mut CodeAssembler, port: u32) -> Result<(), IcedError> {
    a.mov(dx, port)?;
    a.out(dx, al)
}

/// Runs it with the window mapped and `writes` there, the first before it starts.
fn run_with_window(g: &Guest, writes: Vec<Write>) -> (End, Vec<u32>) {
    let memory = Arc::new(GuestRam::new(0, 1 << 20).expect("RAM"));
    let mut writes = writes.into_iter();
    let (at, bytes) = writes.next().expect("the first");
    memory.write(at, &bytes).expect("in the window");
    let host = Host { ports: g.ports.clone(), machine: g.machine.clone(), memory, writes: Mutex::new(writes) };
    host.map();
    let (done, wait) = std::sync::mpsc::channel();
    // A guest that went astray is left to itself.
    std::thread::spawn(move || done.send(host.machine.run(0, &host).expect("it runs once")));
    let end = wait.recv_timeout(g.patience).expect("it ends");
    (end, g.ports.said.lock().expect("no panic").clone())
}

/// A block in RAM and its copy read the window, which goes away and comes back. Each finds the board there meanwhile.
#[test]
fn host_memory_goes_away_for_a_copy_too() {
    // mov eax, [r8 + READ]; ret
    let function = [0x41, 0x8b, 0x80, 0x00, 0x08, 0x00, 0x00, 0xc3];
    const { assert!(READ == 0x800) }
    let [first, gone, second] = [0x1234_5678u32, 0x6e6e_6e6e, 0x2345_6789];
    // What the board of these tests answers: the address.
    let board = (WINDOW + READ) as u32;
    for engine in engines() {
        let g = guest(engine, 8 << 20, &function, |a| {
            a.mov(r8, WINDOW)?;
            let both = |a: &mut CodeAssembler| {
                // The second time each has its page in the TLB.
                [HERE, THERE, HERE, THERE].into_iter().try_for_each(|at| ask(a, at + FUNCTION))
            };
            both(a)?;
            out(a, UNMAP)?;
            both(a)?;
            out(a, MAP)?;
            both(a)?;
            exit(a)
        });
        let writes = [first, gone, second].map(|v| (READ, v.to_le_bytes().to_vec())).to_vec();
        let ran = run_with_window(&g, writes);
        let right = [first, board, second].into_iter().flat_map(|v| [v; 4]).collect();
        assert_eq!(ran, (End::Stopped, right), "{engine:?}");
        assert!(engine == Engine::Interpret || g.machine.counters(0).copied > 0, "{engine:?}");
    }
}

/// Code in the window itself. Whoever has that memory writes there without a word, so no block is made of it, and none is copied: it
/// would run what was there.
#[test]
fn code_in_host_memory_is_never_copied() {
    let (here, there) = (HERE + IN_WINDOW + FUNCTION, THERE + IN_WINDOW + FUNCTION);
    let numbers = [0x100, 0x200, 0x300, 0x400];
    for engine in engines() {
        let g = guest(engine, 8 << 20, &numbered(0), |a| {
            let both = |a: &mut CodeAssembler| [here, there, here, there].into_iter().try_for_each(|at| ask(a, at));
            both(a)?;
            out(a, WRITE)?;
            both(a)?;
            // The next write is made while nothing is mapped, and the one after that before it is mapped again.
            out(a, UNMAP)?;
            out(a, MAP)?;
            both(a)?;
            exit(a)
        });
        let ran = run_with_window(&g, numbers.map(|n| (FUNCTION, numbered(n))).to_vec());
        let right =
            [numbers[0], numbers[1], numbers[3]].into_iter().flat_map(|n| [here, there, here, there].map(|at| answer(n, at))).collect();
        assert_eq!(ran, (End::Stopped, right), "{engine:?}");
        assert_eq!(g.machine.counters(0).copied, 0, "{engine:?}: the rest of the guest is at low addresses");
    }
}
