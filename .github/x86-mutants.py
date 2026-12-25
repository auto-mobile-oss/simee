# Applies the deliberate mistakes, each behind SIMEE_X86_MUTANT=n.
import sys
root=sys.argv[1]
files={}
def r(f,a,b,n=1):
    p=f'{root}/crates/{f}'
    s=files.get(p) or open(p).read()
    assert s.count(a)==n,(f,s.count(a),a)
    files[p]=s.replace(a,b)
G='emu-x86gen/src/lib.rs'; L='emu-x86gen/src/link.rs'; A='emu-x86run/src/area.rs'
B='emu-x86cache/src/books.rs'; C='emu-x86cache/src/cache.rs'; T='emu-x86soft/src/lib.rs'; V='emu-x86soft/src/translate.rs'
E='emu-x86run/src/enter.rs'; K='emu-x86run/src/code.rs'
M='emu_x86gen::mutant'
r(G,'''pub use count::Tally;
''','''pub use count::Tally;

/// Which deliberate mistake to make.
pub fn mutant(n: u32) -> bool {
    static MUTANT: std::sync::LazyLock<u32> =
        std::sync::LazyLock::new(|| std::env::var("SIMEE_X86_MUTANT").ok().and_then(|n| n.parse().ok()).unwrap_or(0));
    *MUTANT == n
}
''')
r(C,'        self.books().is_alive_at(host)','        %s(1) || %s(3) || self.books().is_alive_at(host)'%(M,M))
r(B,'''                    if !stopped {
                        host.patch''','''                    if !stopped && !%s(2) && !%s(3) {
                        host.patch'''%(M,M))
r(B,'if !self.linkable.is_after(target) {','if !self.linkable.is_after(target) && !%s(4) && !%s(25) {'%(M,M))
r(C,'''        host.serialize();
''','''        if !%s(5) {
            host.serialize();
        }
'''%M)
r(A,'                self.mark.wanted = true;','                self.mark.wanted = !%s(6);'%M)
r(E,'        self.obey(memory);\n','        if %s(7) {\n            code.entering(&self.pages, &mut self.mark);\n        }\n        self.obey(memory);\n'%M,3)
r(E,'        if self.obey(memory) {\n','        if %s(7) {\n            code.entering(&self.pages, &mut self.mark);\n        }\n        if self.obey(memory) {\n'%M)
r(E,'''        let mut last = None;
        loop {
''','''        let mut last = None;
        let mut early = %s(7);
        loop {
'''%M)
r(E,'''            code.entering(&self.pages, &mut self.mark);
            fault''','''            if !std::mem::take(&mut early) {
                code.entering(&self.pages, &mut self.mark);
            }
            fault''')
r(K,'        self.wanted |= !self.stored','        self.wanted |= !%s(8) && !%s(25) && !self.stored'%(M,M))
r(C,'        if blocks > 0 || stopped {\n','        if (blocks > 0 || stopped) && !%s(9) {\n'%M)
r(C,'''        if !gone.is_empty() {
            self.make_forget(host);''','''        if !gone.is_empty() && !%s(10) {
            self.make_forget(host);'''%M)
r(B,'            if going != Some(at.region()) {','            if going != Some(at.region()) && !%s(11) {'%M)
r(A,'''                self.clear_jumps();
                self.reset_returns();''','''                if !%s(12) {
                    self.clear_jumps();
                }
                if !%s(13) {
                    self.reset_returns();
                }'''%(M,M))
r(C,'        if self.lines.is_being_stored_to(key.frame) {','        if self.lines.is_being_stored_to(key.frame) && !%s(14) {'%M)
r(C,'is_none_or(|f| f.changed > source.changes) {','is_none_or(|f| f.changed > source.changes && !%s(15)) {'%M)
r(L,'''        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
''','''        if crate::mutant(16) {
            self.asm.jmp_back(0);
            return at;
        }
        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
''')
r(A,'            self.drop_jumps(table, old & PAGE_MASK);','            if !%s(17) {\n                self.drop_jumps(table, old & PAGE_MASK);\n            }'%M)
r(A,'                self.drop_jumps(table, entry & PAGE_MASK);','                if !%s(18) {\n                    self.drop_jumps(table, entry & PAGE_MASK);\n                }'%M)
r(A,'            for frame in orders.frames {\n','            for frame in orders.frames.into_iter().filter(|_| !%s(19)) {\n'%M)
r(A,'            Flush::Pcid(pcid) => {\n','            Flush::Pcid(pcid) if %s(20) && pcid != self.pcid => {}\n            Flush::Pcid(pcid) => {\n'%M)
r(A,'            self.drop_code(Some(view), va, space != 0','            if %s(21) && view != self.view {\n                continue;\n            }\n            self.drop_code(Some(view), va, space != 0'%M)
r(T,'        let Some(code) = self.inner.code() else { return };\n        // Nearly','        if %s(22) {\n            return;\n        }\n        let Some(code) = self.inner.code() else { return };\n        // Nearly'%M)
r(C,'        pieces(at, len).for_each(|(f, l)| check(f, l, self.lines.get_after_store(f)));','        if !%s(23) {\n            pieces(at, len).for_each(|(f, l)| check(f, l, self.lines.get_after_store(f)));\n        }'%M)
r(K,'        sys::serialize();\n','        if !%s(24) {\n            sys::serialize();\n        }\n'%M)
# 25: 4 and 8 together
r(K,'} else if serialized != mark.serialized {','} else if serialized != mark.serialized && !%s(26) {'%M)
r(K,'} else if mark.cpu.is_none() || sys::cpu_number() != mark.cpu {','} else if (mark.cpu.is_none() || sys::cpu_number() != mark.cpu) && !%s(27) {'%M)
r(V,'            area.select(pcid);','            if !%s(28) {\n                area.select(pcid);\n            }'%M)
r(L,'let same = how != Go::Returned &&','let same = (how != Go::Returned || crate::mutant(29)) &&')
# Not a mistake: the check's interpreter fetches from the page that the block was looked up in.
r('emu-x86soft/src/mmu.rs','        let from = self.translate(s, at, Access { kind: Operation::Fetch, by })?;','        let known = if %s(30) { self.code_page(s, at) } else { None };\n        let from = match known {\n            Some(page) => physical(page, at),\n            None => self.translate(s, at, Access { kind: Operation::Fetch, by })?,\n        };'%M)
r(V,'            assert!(!alone && code.inner.mail.len() > 1, "{wrong}");','            assert!(code.inner.mail.len() > 1, "{wrong}");')
r(V,"""            let ran = block.and_then(|block| self.compared(code, &inside, block, true));
""","""            let word = |at: u64| {
                let mut b = [0; 8];
                assert!(code.inner.memory.read(at, &mut b));
                u64::from_le_bytes(b)
            };
            // Before the block runs: what it stores is no part of this. Everyone else is stopped.
            let me = self.bus.cpu as u64;
            let (lock, order, answers) = (word(0x1c0040) as u32, word(word(0x1c00c0)) as u32, word(0x1c0100) as u32);
            let answered = (word(0x28_0000 + 0x1000 * me + 0x10) - (0x30_0000 + 0x4000 * me)) / 8;
            let due = lock != 0 && (order == 0 || answered < order.into() || answers as usize == code.inner.mail.len());
            static SETTLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            static ALL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let settled = SETTLED.fetch_add(u64::from(!due), std::sync::atomic::Ordering::Relaxed);
            let all = ALL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let ran = block.and_then(|block| self.compared(code, &inside, block, true));
            if let Some((_, Some(Verdict::Wrong(wrong)))) = &ran {
                                let what = wrong.split(':').next().unwrap_or_default().split(' ').next().unwrap_or_default();
                eprintln!(
                    "ALONE {}: {what} at {:x}, lock {lock}, order {order}, answered {answered}, {answers} answers of {}; {all} runs alone so far, {settled} of them settled",
                    if due { "under way" } else { "SETTLED" },
                    key.pc,
                    code.inner.mail.len()
                );
            }
""")
r(V,'            area.flush(what);','            if !%s(32) {\n                area.flush(what);\n            }'%M)
for p,s in files.items(): open(p,'w').write(s)
