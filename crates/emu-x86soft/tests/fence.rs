//! A search, not a test: which programs show a load that passed an older store in the interpreter.
mod rig;

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

type Asm = Result<(), IcedError>;

const AT: u64 = 0x40_0000;
const PAGES: u64 = 1 << 14;
const PROGRESS: u64 = 0x1c_4000;
/// Lines that others keep taking away.
const HOT: u64 = 0x1d_0000;
/// Where a round's page has each one's variable. Not at the same place in a page's worth, or a CPU takes one for the other.
const VAR: [i32; 2] = [1024, 3072];
const RESULT: i32 = 2048;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Before {
    /// Nothing: the store alone.
    None,
    /// As many words before the variable, up to it, in lines that nobody has.
    Cold(i32),
    /// Lines that the others write all the time: one `rep stosq` over this many words.
    Hot(i32),
}

#[derive(Clone, Copy, Debug)]
enum Gap {
    None,
    Nop,
    Mfence,
    Wbinvd,
    Invlpg,
    Cr3,
    Cpuid,
}

const GAPS: [Gap; 7] = [Gap::None, Gap::Nop, Gap::Mfence, Gap::Wbinvd, Gap::Invlpg, Gap::Cr3, Gap::Cpuid];

fn sync(a: &mut CodeAssembler) -> Asm {
    a.inc(r14d)?;
    a.mov(dword_ptr(r13), r14d)?;
    let mut wait = a.create_label();
    a.set_label(&mut wait)?;
    // The other one's.
    a.cmp(dword_ptr(r12), r14d)?;
    a.jb(wait)
}

/// `apart`: the variable has a `mov` of its own, after the string.
fn go(before: Before, hammers: usize, apart: bool, gap: Gap, rounds: u32) -> (usize, usize) {
    let mode = Mode { engine: Engine::Interpret, mixed: false };
    let g = smp(mode, Size { cpus: 2 + hammers, ram: 128 << 20, ..Size::default() }, |a| {
        let (mut hammer, mut end) = (a.create_label(), a.create_label());
        a.mov(rax, u64::MAX)?;
        a.cmp(r15d, 2)?;
        a.jae(hammer)?;
        a.xor(r14d, r14d)?;
        a.lea(r13d, dword_ptr(r15 * 8))?;
        a.shl(r13d, 5)?;
        a.add(r13d, PROGRESS as i32)?;
        a.mov(r12d, r13d)?;
        a.xor(r12d, 256)?;
        for me in 0..2usize {
            let mut other = a.create_label();
            a.cmp(r15d, me as i32)?;
            a.jne(other)?;
            let (mine, theirs) = (VAR[me], VAR[1 - me]);
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // The round's page: not one after the other, or the CPU fetches them ahead.
            a.imul_3(ebx, r14d, 0x9e5)?;
            a.and(ebx, PAGES as i32 - 1)?;
            a.shl(ebx, 12)?;
            a.add(ebx, AT as i32)?;
            // Its load will find this line at once.
            a.mov(dword_ptr(rbx + theirs + 8), 1)?;
            a.mov(rax, u64::MAX)?;
            match before {
                Before::None => a.lea(rdi, qword_ptr(rbx + mine))?,
                Before::Cold(words) => a.lea(rdi, qword_ptr(rbx + mine - 8 * words))?,
                Before::Hot(_) => a.mov(edi, HOT as i32)?,
            }
            let words = match before {
                Before::None => 0,
                Before::Cold(words) | Before::Hot(words) => words,
            };
            let own = apart || matches!(before, Before::Hot(_) | Before::None);
            a.mov(ecx, words + i32::from(!own))?;
            sync(a)?;
            // One or the other a little later, by the round.
            let mut turn = a.create_label();
            a.mov(edx, r14d)?;
            a.shr(edx, 1 + 2 * me as i32)?;
            a.and(edx, 3)?;
            a.set_label(&mut turn)?;
            a.dec(edx)?;
            a.jns(turn)?;
            if words > 0 {
                a.rep().stosq()?;
            }
            if own {
                a.mov(qword_ptr(rbx + mine), rax)?;
            }
            match gap {
                Gap::None => {}
                Gap::Nop => a.nop()?,
                Gap::Mfence => a.mfence()?,
                Gap::Wbinvd => a.wbinvd()?,
                Gap::Invlpg => a.invlpg(byte_ptr(0x10_0000))?,
                Gap::Cr3 => {
                    a.mov(rdx, cr3)?;
                    a.mov(cr3, rdx)?;
                }
                Gap::Cpuid => {
                    a.push(rbx)?;
                    a.xor(eax, eax)?;
                    a.cpuid()?;
                    a.pop(rbx)?;
                }
            }
            a.mov(rdx, qword_ptr(rbx + theirs))?;
            a.mov(qword_ptr(rbx + RESULT + 64 * me as i32), rdx)?;
            a.cmp(r14d, rounds as i32)?;
            a.jb(again)?;
            a.jmp(end)?;
            a.set_label(&mut other)?;
            a.nop()?;
        }
        a.set_label(&mut hammer)?;
        a.mov(edi, HOT as i32)?;
        a.mov(ecx, 64)?;
        a.rep().stosq()?;
        a.cmp(dword_ptr(PROGRESS), rounds as i32)?;
        a.jb(hammer)?;
        a.set_label(&mut end)?;
        a.nop()?;
        finish(a, 2 + hammers)
    });
    // There already, and then out of the caches.
    for page in 0..PAGES {
        g.ram.write(AT + page * 4096, &[0; 4096]).expect("in RAM");
    }
    std::hint::black_box(vec![1u8; 160 << 20]);
    g.run();
    let mut weak = 0;
    let mut both = 0;
    for r in 0..u64::from(rounds) {
        let at = AT + ((r * 0x9e5) & (PAGES - 1)) * 4096 + RESULT as u64;
        let seen = [0, 64].map(|n| g.peek(at + n) == u64::MAX);
        weak += usize::from(seen == [false; 2]);
        both += usize::from(seen == [true; 2]);
    }
    (weak, both)
}

#[test]
fn search() {
    let rounds = 16_000;
    let shapes: Vec<(Before, usize, bool)> = [
        (Before::None, 0, true),
        (Before::Cold(1), 0, false),
        (Before::Cold(1), 0, true),
        (Before::Cold(9), 0, false),
        (Before::Cold(17), 0, false),
        (Before::Cold(17), 0, true),
        (Before::Cold(33), 0, false),
        (Before::Cold(64), 0, false),
        (Before::Hot(8), 0, true),
        (Before::Hot(32), 0, true),
        (Before::Hot(8), 1, true),
        (Before::Hot(16), 1, true),
        (Before::Hot(32), 1, true),
        (Before::Hot(64), 1, true),
        (Before::Hot(8), 2, true),
        (Before::Hot(16), 2, true),
        (Before::Hot(32), 2, true),
        (Before::Hot(64), 2, true),
    ]
    .into();
    println!("found {:28} {}", "", GAPS.map(|g| format!("{:>13}", format!("{g:?}"))).join(""));
    for (before, hammers, apart) in shapes {
        let t = std::time::Instant::now();
        let counts = GAPS.map(|gap| {
            let (weak, both) = go(before, hammers, apart, gap, rounds);
            format!("{:>13}", format!("{weak}/{both}"))
        });
        println!(
            "found {:28} {}  {:.1?}",
            format!("{before:?} +{hammers} {}", if apart { "apart" } else { "" }),
            counts.join(""),
            t.elapsed()
        );
    }
}
