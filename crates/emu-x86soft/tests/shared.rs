//! User code that is at three addresses, where one block is for all but the first of them (docs/design/x86-translator.md section 4): it goes
//! when its code does, at a device's store and at an eviction. And host memory that goes away is gone for it too.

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
/// The first one that runs gets a block of its own, the second one a shared block, and the third one the same.
const AT: [u64; 3] = [8 << 30, 16 << 30, 24 << 30];
/// Where the same page tables have [`WINDOW`]'s first page.
const IN_WINDOW: u64 = 0x1000;

/// A small guest in user mode, whose page of code is at all three addresses.
fn guest(engine: Engine, code_cache: u32, function: &[u8], write: impl Fn(&mut CodeAssembler) -> Result<(), IcedError>) -> Guest {
    let code = assemble(64, CODE, |a| {
        let mut user = a.create_label();
        a.mov(rax, rsp)?;
        a.push(i32::from(UDATA))?;
        a.push(rax)?;
        // It may use the ports.
        a.push(0x3002)?;
        a.push(i32::from(UCODE))?;
        a.lea(rax, qword_ptr(user))?;
        a.push(rax)?;
        a.iretq()?;
        a.set_label(&mut user)?;
        write(a)
    });
    assert!(code.len() < 0x4_0000);
    let g = Guest::with(engine, Size { code_cache, ..Size::default() }, &code);
    for at in AT {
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

/// The three, another one first each time.
fn order(n: u32) -> [u64; 3] {
    let mut all = AT;
    all.rotate_left(n as usize % 3);
    all
}

/// A device writes the function anew, whichever of the addresses ran first.
#[test]
fn a_devices_store_takes_shared_blocks_away_too() {
    const ROUNDS: u32 = 24;
    let number = |n: u32| 0x100 * (n + 1);
    let mut right = Vec::new();
    for n in 0..ROUNDS {
        right.extend(order(n / 2).map(|at| answer(number(n), at)));
        // And once more, by what the lookups have.
        right.extend(order(n + 1).map(|at| answer(number(n), at)));
    }
    for engine in engines() {
        let g = guest(engine, 8 << 20, &numbered(0), |a| {
            for n in 0..ROUNDS {
                a.mov(eax, n)?;
                a.mov(dx, DEVICE)?;
                a.out(dx, eax)?;
                for at in order(n / 2).into_iter().chain(order(n + 1)) {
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
        let c = ran.counters;
        assert!(!shares(engine) || c.shared.min(c.shared_found) >= u64::from(ROUNDS), "{c:?}");
    }
}

/// The function goes on in a second block, and each address runs it until the first block's exit is linked to that, and until the shared
/// ones have asked for blocks of its own.
#[test]
fn linked_blocks_stay_at_their_address() {
    const ROUNDS: u32 = 18;
    let number = |n: u32| 0x100 * (n + 1);
    // As `numbered`, with a jump over three bytes after the first instruction.
    let function = |n: u32| {
        let mut bytes = numbered(n);
        bytes.splice(5..5, [0xeb, 0x03, 0xcc, 0xcc, 0xcc]);
        bytes
    };
    let right: Vec<u32> =
        (0..ROUNDS).flat_map(|n| [order(n), order(n)].concat().into_iter().map(move |at| answer(number(n), at))).collect();
    for engine in engines() {
        let g = guest(engine, 8 << 20, &function(0), |a| {
            for n in 0..ROUNDS {
                a.mov(eax, n)?;
                a.mov(dx, DEVICE)?;
                a.out(dx, eax)?;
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
        let c = ran.counters;
        assert!(!shares(engine) || c.shared.min(c.promoted) >= u64::from(ROUNDS), "{c:?}");
    }
}

/// Four blocks that lead to each other round and round. One in so many runs of a shared block asks for its own, and that mustn't be the same
/// one each time.
#[test]
fn every_block_of_a_loop_gets_its_own() {
    // mov ecx, 20000; again: jmp to the next; jmp to the next; jmp to the next; dec ecx; jnz again; lea eax, [ecx + 7]; ret
    let function = [0xb9, 0x20, 0x4e, 0, 0, 0xeb, 0, 0xeb, 0, 0xeb, 0, 0xff, 0xc9, 0x75, 0xf6, 0x8d, 0x41, 7, 0xc3];
    for engine in engines() {
        let g = guest(engine, 8 << 20, &function, |a| {
            ask(a, AT[0] + FUNCTION)?;
            ask(a, AT[1] + FUNCTION)?;
            exit(a)
        });
        let ran = g.run();
        assert_eq!((ran.end, ran.said), (End::Stopped, vec![7, 7]), "{engine:?}");
        // With a run in one or two, the first block that asks makes the page this address's before the others are there.
        let many = std::env::var_os("EMU_X86_SHARED").is_none();
        assert!(!(shares(engine) && many) || ran.counters.promoted >= 4, "{:?}", ran.counters);
    }
}

/// Starts and return addresses that are in the same 16 bytes, at an address that has shared blocks: each time round the vCPU has to find all
/// of them without Rust.
#[test]
fn addresses_beside_each_other_are_found_together() {
    const ROUNDS: u32 = 100;
    /// Where the page of the callers is, from the first one: at one address alone, so that its blocks are that address's.
    const CALLERS: u64 = 0x2000;
    let call = |at: u64, to: u64| [vec![0xe8], (to.wrapping_sub(at + 5) as u32).to_le_bytes().to_vec()].concat();
    // Four functions that only return, and one that calls the first and returns, behind the call in the same 16 bytes as its start.
    let leaves = [0x40, 0x44, 0x48, 0x4c];
    let nested = 0xc0;
    let mut page = vec![0xcc; 4096];
    leaves.iter().for_each(|&at| page[at as usize] = 0xc3);
    page[nested as usize..][..6].copy_from_slice(&[call(nested, leaves[0]), vec![0xc3]].concat());
    let mut callers = vec![0xcc; 4096];
    let calls: Vec<u8> = (0..4).flat_map(|i| call(CALLERS + 5 * i, leaves[i as usize])).chain([0xc3]).collect();
    callers[..calls.len()].copy_from_slice(&calls);
    for (what, start) in [("calls from another page", CALLERS), ("a call in a call", nested)] {
        for engine in engines() {
            let g = guest(engine, 8 << 20, &[0xc3], |a| {
                for at in leaves.into_iter().chain([nested]) {
                    a.mov(rax, AT[0] + at)?;
                    a.call(rax)?;
                }
                a.mov(ebx, ROUNDS)?;
                let mut again = a.create_label();
                a.set_label(&mut again)?;
                a.mov(rax, AT[1] + start)?;
                a.call(rax)?;
                a.dec(ebx)?;
                a.jnz(again)?;
                exit(a)
            });
            g.ram.write(FRAME, &page).expect("in RAM");
            g.ram.write(FRAME + 0x1000, &callers).expect("in RAM");
            g.word(PTES + CALLERS / 512, (FRAME + 0x1000) | 7);
            let ran = g.run();
            assert_eq!(ran.end, End::Stopped, "{what}, {engine:?}");
            let c = ran.counters;
            // Not with a number of runs that has them ask for their own at once.
            if shares(engine) && std::env::var_os("EMU_X86_SHARED").is_none() {
                assert!(c.shared >= 2 && c.lookups < u64::from(ROUNDS), "{what}: {c:?}");
            }
        }
    }
}

/// Between two calls of the function other code fills a part of a small cache, from none of it to more than all. So the regions of either
/// address's block go while the shared one stays, or the other way round, and their places are other blocks' then. Now and then the function
/// changes as well: what is left of the two has to go.
#[test]
fn an_eviction_takes_a_block_and_leaves_the_shared_one() {
    const ROUNDS: u32 = 96;
    const FILL: u64 = 2 << 20;
    const BLOCKS: u32 = 1024;
    let number = |n: u32| 0x100 * (n / 3 + 1);
    // Up to a quarter more than all of the chain's blocks, in steps that have nothing to do with a region's size.
    let blocks = |n: u32| (n * 293) % BLOCKS;
    let mut right = Vec::new();
    for n in 0..ROUNDS {
        let [first, second, third] = order(n / 2).map(|at| answer(number(n), at));
        right.extend([first, blocks(n), second, third, blocks(n + 1), first, third]);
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
                let [first, second, third] = order(n / 2).map(|at| at + FUNCTION);
                ask(a, first)?;
                fill(a, blocks(n))?;
                ask(a, second)?;
                ask(a, third)?;
                fill(a, blocks(n + 1))?;
                ask(a, first)?;
                ask(a, third)?;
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
        assert!(engine == Engine::Interpret || c.evictions >= 64, "{c:?}");
        assert!(!shares(engine) || c.shared.min(c.shared_found) >= 16, "{c:?}");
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

/// The blocks read the window, which goes away and comes back. Each address finds the board there meanwhile.
#[test]
fn host_memory_goes_away_for_shared_blocks_too() {
    // mov eax, [r8 + READ]; ret
    let function = [0x41, 0x8b, 0x80, 0x00, 0x08, 0x00, 0x00, 0xc3];
    const { assert!(READ == 0x800) }
    let [first, gone, second] = [0x1234_5678u32, 0x6e6e_6e6e, 0x2345_6789];
    // What the board of these tests answers: the address.
    let board = (WINDOW + READ) as u32;
    for engine in engines() {
        let g = guest(engine, 8 << 20, &function, |a| {
            a.mov(r8, WINDOW)?;
            let all = |a: &mut CodeAssembler| {
                // The second time each has its page in the TLB.
                [AT, AT].concat().into_iter().try_for_each(|at| ask(a, at + FUNCTION))
            };
            all(a)?;
            out(a, UNMAP)?;
            all(a)?;
            out(a, MAP)?;
            all(a)?;
            exit(a)
        });
        let writes = [first, gone, second].map(|v| (READ, v.to_le_bytes().to_vec())).to_vec();
        let ran = run_with_window(&g, writes);
        let right = [first, board, second].into_iter().flat_map(|v| [v; 6]).collect();
        assert_eq!(ran, (End::Stopped, right), "{engine:?}");
        assert!(!shares(engine) || g.machine.counters(0).shared > 0, "{engine:?}");
    }
}

/// Code in the window itself. Whoever has that memory writes there without a word, so no block is made of it, shared or not: it would run
/// what was there.
#[test]
fn code_in_host_memory_is_never_shared() {
    let at = AT.map(|at| at + IN_WINDOW + FUNCTION);
    let numbers = [0x100, 0x200, 0x300, 0x400];
    for engine in engines() {
        let g = guest(engine, 8 << 20, &numbered(0), |a| {
            let all = |a: &mut CodeAssembler| [at, at].concat().into_iter().try_for_each(|at| ask(a, at));
            all(a)?;
            out(a, WRITE)?;
            all(a)?;
            // The next write is made while nothing is mapped, and the one after that before it is mapped again.
            out(a, UNMAP)?;
            out(a, MAP)?;
            all(a)?;
            exit(a)
        });
        let ran = run_with_window(&g, numbers.map(|n| (FUNCTION, numbered(n))).to_vec());
        let right = [numbers[0], numbers[1], numbers[3]]
            .into_iter()
            .flat_map(|n| [at, at].concat().into_iter().map(move |at| answer(n, at)))
            .collect();
        assert_eq!(ran, (End::Stopped, right), "{engine:?}");
        assert_eq!(g.machine.counters(0).shared, 0, "{engine:?}: the rest of the guest is at one address");
    }
}

/// How long a run of a shared block takes, with `EMU_X86_SHARED` so large that none asks, or of the address's own, with 0.
#[test]
#[ignore = "a measurement"]
fn speed_of_shared_blocks() {
    const N: u32 = 5_000_000;
    // In page 0: at 0x40 a loop of four blocks, at 0x80 a leaf, at 0xc0 a function that calls the leaf of page 2, at 0x100 one that calls
    // 0x80, and from 0x400 on 128 leaves. Page 2 is a page of its own frame, with a leaf at 0x80.
    let mut page = vec![0xccu8; 4096];
    let looped = [0xb9, 0x40, 0x4b, 0x4c, 0, 0xeb, 0, 0xeb, 0, 0xeb, 0, 0xff, 0xc9, 0x75, 0xf6, 0xc3];
    page[0x40..][..looped.len()].copy_from_slice(&looped);
    let leaf = [0x8d, 0x41, 7, 0xc3];
    page[0x80..][..4].copy_from_slice(&leaf);
    let call = |at: i32, to: i32| [vec![0xe8], (to - at - 5).to_le_bytes().to_vec(), vec![0xc3]].concat();
    page[0xc0..][..6].copy_from_slice(&call(0xc0, 0x2080));
    page[0x100..][..6].copy_from_slice(&call(0x100, 0x80));
    for i in 0..128 {
        page[0x400 + 16 * i..][..4].copy_from_slice(&leaf);
    }
    let calls = |a: &mut CodeAssembler, at: u64, n: u32, to: Option<u64>| {
        a.mov(ebx, n)?;
        a.mov(r12d, 0x1234_5677)?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        a.mov(rax, at + to.unwrap_or(0x400))?;
        if to.is_none() {
            // xorshift32
            for (left, by) in [(true, 13), (false, 17), (true, 5)] {
                a.mov(edx, r12d)?;
                if left {
                    a.shl(edx, by)?
                } else {
                    a.shr(edx, by)?
                }
                a.xor(r12d, edx)?;
            }
            a.mov(edx, r12d)?;
            a.and(edx, 127)?;
            a.shl(edx, 4)?;
            a.add(rax, rdx)?;
        }
        a.call(rax)?;
        a.dec(ebx)?;
        a.jnz(again)
    };
    for (what, to) in [
        ("four blocks of a loop", Some(0x40)),
        ("a call and return", Some(0x80)),
        ("a call that calls another page", Some(0xc0)),
        ("a call that calls its page", Some(0x100)),
        ("calls of 128 leaves at random", None),
    ] {
        let n = if to == Some(0x40) { 1 } else { N };
        let time = |at: Option<u64>| {
            let g = guest(Engine::Translate, 8 << 20, &[0xc3], |a| {
                // The first address has them, and then no other.
                for from in [0x40, 0x80, 0xc0, 0x100].into_iter().chain((0..128).map(|i| 0x400 + 16 * i)) {
                    if from != 0x40 {
                        a.mov(rax, AT[0] + from)?;
                        a.call(rax)?;
                    }
                }
                if let Some(at) = at {
                    calls(a, at, n, to)?;
                }
                exit(a)
            });
            g.ram.write(FRAME, &page).expect("in RAM");
            g.ram.write(FRAME + 0x1000, &page).expect("in RAM");
            g.word(PTES + 16, (FRAME + 0x1000) | 7);
            let start = std::time::Instant::now();
            let ran = g.run();
            assert_eq!(ran.end, End::Stopped);
            (start.elapsed().as_secs_f64(), ran.counters)
        };
        let mut each: Vec<f64> = (0..7).map(|_| (time(Some(AT[1])).0 - time(None).0) / f64::from(N) * 1e9).collect();
        each.sort_by(f64::total_cmp);
        let c = time(Some(AT[1])).1;
        println!(
            "{what}\t{:.2} ns\t({:.2} to {:.2})\tshared {} promoted {} lookups {} entries {}",
            each[3], each[0], each[6], c.shared, c.promoted, c.lookups, c.entries
        );
    }
}
