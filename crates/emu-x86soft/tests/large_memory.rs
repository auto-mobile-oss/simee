//! A guest that goes all over more memory than the second TLB has entries for at first (`emu_x86run`'s `Second`).

mod rig;

use iced_x86::code_asm::*;
use rig::*;
use simee_emu_x86soft::Engine;

/// Numbers from random pages of 32 and of 64 MiB, 16 for each page there is: all are right, and once the table is larger translated code
/// walks no more. In 32 MiB about half of the pages are in the smaller table, so that only some accesses say that it is too small.
#[test]
fn a_guest_that_uses_many_pages_walks_for_each_only_at_first() {
    const TABLES: u64 = 0x20_0000;
    const FROM: u64 = 0x80_0000;
    const SEED: u32 = 0x1234_5677;
    let number = |page: u64| (page * 0x9e37) & 0xffff;
    let size = Size { cpus: 1, ram: 0x500_0000, code_cache: 8 << 20 };
    for pages in [8192u64, 16384] {
        let loads = 16 * pages as u32;
        let code = assemble(64, CODE, |a| {
            a.mov(r12, 0x4000_0000u64)?;
            a.xor(r8d, r8d)?;
            a.mov(ebx, SEED)?;
            a.mov(r15d, loads)?;
            let mut again = a.create_label();
            a.set_label(&mut again)?;
            // Marsaglia's xorshift.
            a.mov(ecx, ebx)?;
            a.shl(ecx, 13)?;
            a.xor(ebx, ecx)?;
            a.mov(ecx, ebx)?;
            a.shr(ecx, 17)?;
            a.xor(ebx, ecx)?;
            a.mov(ecx, ebx)?;
            a.shl(ecx, 5)?;
            a.xor(ebx, ecx)?;
            a.mov(ecx, ebx)?;
            a.and(ecx, (pages as i32 - 1) << 12)?;
            a.add(r8, qword_ptr(r12 + rcx))?;
            a.dec(r15d)?;
            a.jnz(again)?;
            rig::say(a, r8d)?;
            exit(a)
        });
        let mut x = SEED;
        let sum = (0..loads).fold(0u64, |sum, _| {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            sum + number(u64::from(x) >> 12 & (pages - 1))
        });
        for engine in engines() {
            let guest = Guest::with(engine, size, &code);
            guest.word(LARGE - 0x1000 + 8, TABLES | 7);
            for n in 0..pages / 512 {
                let table = TABLES + 0x1000 * (n + 1);
                guest.word(TABLES + 8 * n, table | 7);
                for i in 0..512 {
                    let page = n * 512 + i;
                    guest.word(table + 8 * i, (FROM + (page << 12)) | 0x67);
                    guest.word(FROM + (page << 12), number(page));
                }
            }
            let ran = guest.run();
            assert_eq!(ran.said, [sum as u32], "{engine:?}");
            if engine == Engine::Translate {
                let walks = ran.counters.walks;
                assert!((pages..3 * pages).contains(&walks), "{walks} walks for {pages} pages");
            }
        }
    }
}
