//! A guest that goes all over more memory than the second TLB has entries for at first (`emu_x86run`'s `Second`).

mod rig;

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

/// 64 MiB of addresses at 1 GiB, in small pages.
const PAGES: u64 = 16384;
const PASSES: u32 = 8;

/// A number from each page, eight times over: all are right, and translated code walks for each page only until the table is larger.
#[test]
fn a_guest_that_uses_many_pages_walks_for_each_only_at_first() {
    const TABLES: u64 = 0x20_0000;
    const FROM: u64 = 0x80_0000;
    let number = |page: u64| (page * 0x9e37) & 0xffff;
    let code = assemble(64, CODE, |a| {
        a.mov(r12, 0x4000_0000u64)?;
        a.xor(r8d, r8d)?;
        a.xor(ebx, ebx)?;
        a.mov(r15d, PASSES)?;
        let mut again = a.create_label();
        a.set_label(&mut again)?;
        a.add(r8, qword_ptr(r12 + rbx))?;
        a.add(ebx, 0x1000)?;
        a.and(ebx, (PAGES as i32 - 1) << 12)?;
        a.jnz(again)?;
        a.dec(r15d)?;
        a.jnz(again)?;
        rig::say(a, r8d)?;
        exit(a)
    });
    let size = Size { cpus: 1, ram: 0x500_0000, code_cache: 8 << 20 };
    for engine in engines() {
        let guest = Guest::with(engine, size, &code);
        guest.word(LARGE - 0x1000 + 8, TABLES | 7);
        for n in 0..PAGES / 512 {
            let table = TABLES + 0x1000 * (n + 1);
            guest.word(TABLES + 8 * n, table | 7);
            for i in 0..512 {
                let page = n * 512 + i;
                guest.word(table + 8 * i, (FROM + (page << 12)) | 0x67);
                guest.word(FROM + (page << 12), number(page));
            }
        }
        let ran = guest.run();
        let sum = (0..PAGES).map(number).sum::<u64>() * u64::from(PASSES);
        assert_eq!(ran.said, [sum as u32], "{engine:?}");
        if engine == Engine::Translate {
            let walks = ran.counters.walks;
            assert!((PAGES..3 * PAGES).contains(&walks), "{walks} walks for {PAGES} pages");
        }
    }
}
