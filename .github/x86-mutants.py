# Applies the deliberate mistakes, each behind SIMEE_X86_MUTANT=n.
import sys
root=sys.argv[1]
files={}
def r(f,a,b,n=1):
    p=f'{root}/crates/{f}'
    s=files.get(p) or open(p).read()
    assert s.count(a)==n,(f,s.count(a),a)
    files[p]=s.replace(a,b)
G='emu-x86gen/src/lib.rs'; L='emu-x86gen/src/link.rs'; A='emu-x86run/src/area.rs'; S='emu-x86run/src/second.rs'
B='emu-x86cache/src/books.rs'; C='emu-x86cache/src/cache.rs'; T='emu-x86soft/src/lib.rs'; V='emu-x86soft/src/translate.rs'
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
# 1: no page number check at the outer entry
r(L,'''        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
''','''        if crate::mutant(1) {
            self.asm.jmp_back(0);
            return at;
        }
        let table = if self.key.mode.cpl() == 3 { area::USER_PAGES } else { area::KERNEL_PAGES };
''')
# 2, 3: a return's landing doesn't look at the address, or the mode
r(L,'''        self.asm.lea(RCX, Address { base: Some(SCRATCH), index: None, disp: away }, 4);
''','''        self.asm.lea(RCX, Address { base: Some(SCRATCH), index: None, disp: away }, 4);
        if crate::mutant(3) {
            self.asm.constant(RCX, 0);
        }
''')
r(L,'''        self.asm.bytes(&[0xe3, 0]);
        let here = self.asm.here() - 1;
''','''        if crate::mutant(2) {
            self.asm.constant(RCX, 0);
        }
        self.asm.bytes(&[0xe3, 0]);
        let here = self.asm.here() - 1;
''')
# 4: nor at the page
r(L,'let same = how != Go::Returned &&','let same = (how != Go::Returned || crate::mutant(4)) &&')
# 5: a block that changed the mode links as before
r(L,'if self.mode != self.key.mode && how','if !crate::mutant(5) && !crate::mutant(52) && self.mode != self.key.mode && how')
# 10, 11: the jump cache keeps a page's jumps when its number changes, or goes
r(A,'            self.drop_jumps(table, old & PAGE_MASK);','            if !%s(10) {\n                self.drop_jumps(table, old & PAGE_MASK);\n            }'%M)
r(A,'                self.drop_jumps(table, entry & PAGE_MASK);','                if !%s(11) {\n                    self.drop_jumps(table, entry & PAGE_MASK);\n                }'%M)
# 12, 13: a view taken over, or a flushed one, keeps the numbers and jumps
r(A,'                self.clear_view(oldest);','''                if %s(12) {
                    self.clear_tlb(oldest, area::USER_TLB);
                    self.clear_both(oldest);
                } else {
                    self.clear_view(oldest);
                }'''%M)
r(A,'        self.clear_view(self.view);','''        if %s(13) {
            self.clear_tlb(self.view, area::USER_TLB);
            self.clear_both(self.view);
        } else {
            self.clear_view(self.view);
        }'''%M)
# 53: the code behind stac and clac is as before them
r('emu-x86gen/src/alu.rs','                self.mode.0 = if on { self.mode.0 | CodeMode::USER_PAGES }','                self.mode.0 = if crate::mutant(53) { self.mode.0 } else if on { self.mode.0 | CodeMode::USER_PAGES }')
# 14: drop_page forgets the second table; 15: the other views' and this one's numbers; 16: the kernel's
r(A,'''        for i in self.second.candidates(va, space) {
            if self.second.get(i)''','''        for i in self.second.candidates(va, space) {
            if !%s(14) && self.second.get(i)'''%M)
r(A,'            self.drop_code(Some(view), va, space != 0','            if %s(15) {\n                break;\n            }\n            self.drop_code(Some(view), va, space != 0'%M)
r(A,'        self.drop_code(None, va, pcid == self.pcid, global);','        if !%s(16) {\n            self.drop_code(None, va, pcid == self.pcid, global);\n        }'%M)
# 17, 18: another process gets the kernel's local numbers, or TLB entries
r(A,'''        if self.kernel.local {
            self.clear_code(None);
        }
    }
''','''        if self.kernel.local && !%s(17) {
            self.clear_code(None);
        }
    }
'''%M)
r(A,'        if self.second.kernel_local != 0 {\n','        if self.second.kernel_local != 0 && !%s(18) {\n'%M)
# 19, 20: a flush of one PCID, or of all that isn't global, leaves the kernel's local numbers
r(A,'''                    if self.kernel.local {''','''                    if self.kernel.local && !%s(19) {'''%M)
r(A,'''                self.spaces.fill(0);
                if self.kernel.local {''','''                self.spaces.fill(0);
                if self.kernel.local && !%s(20) {'''%M)
# 21: only the piece of a large page that INVLPG names; 22: not global numbers
r(A,'.min(area::PAGES);\n','.min(if %s(21) { 1 } else { area::PAGES });\n'%M)
r(A,'if entry & flag::GLOBAL != 0 { global } else { mine }','if entry & flag::GLOBAL != 0 { global && !%s(22) } else { mine }'%M)
# 23, 24: forgetting leaves the jump caches, or the return stack
r(A,'''                self.clear_jumps();
                self.reset_returns();''','''                if !%s(23) {
                    self.clear_jumps();
                }
                if !%s(24) {
                    self.reset_returns();
                }'''%(M,M))
# 25: the end of the spaces clears nothing
r(A,'''                self.clear_tables();
            }
            // Clearing''','''                if %s(25) {
                    self.next_space = 1;
                } else {
                    self.clear_tables();
                }
            }
            // Clearing'''%M)
# 26: write tags stay when a page gets code
r(A,'            for frame in orders.frames {\n','            for frame in orders.frames.into_iter().filter(|_| !%s(26)) {\n'%M)
# 27: what is dropped from the second table stays in the first ones
r(A,'''    fn drop_copies(&mut self, slot: crate::second::Slot) {
''','''    fn drop_copies(&mut self, slot: crate::second::Slot) {
        if %s(27) {
            return;
        }
'''%M)
# 28: INVLPG looks for a large page's pieces in one set
r(S,'if pieces || lower(va) && self.scattered != 0 {','if (pieces || lower(va) && self.scattered != 0) && !%s(28) {'%M)
# 29: the jump cache leads to the other mode's block
r(A,'u64::from(key.mode.0) | u64::from(block.entry) << 32','u64::from(key.mode.0 ^ if %s(29) { CodeMode::USER_PAGES } else { 0 }) | u64::from(block.entry) << 32'%M)
# 54: drop_page looks at the current view only
r(A,'            if %s(15) {\n                break;\n            }\n'%M,'            if %s(15) || %s(54) && view != self.view {\n                continue;\n            }\n'%(M,M))
# 55: a flush of another PCID than the current one is forgotten
r(A,'            Flush::Pcid(pcid) => {\n','            Flush::Pcid(pcid) if %s(55) && pcid != self.pcid => {}\n            Flush::Pcid(pcid) => {\n'%M)
# 40: links to a block that is gone stay
r(B,'            if going != Some(at.region()) {','            if going != Some(at.region()) && !%s(40) {'%M)
# 41, 42: nobody forgets after an eviction, or a store
r(C,'        if blocks > 0 || stopped {\n','        if (blocks > 0 || stopped) && !%s(41) {\n'%M)
r(C,'''        if !gone.is_empty() {
            self.make_forget(host);''','''        if !gone.is_empty() && !%s(42) {
            self.make_forget(host);'''%M)
# 43: a store over a page's end counts for the first page
r(C,'''        pieces(at, len).for_each(|(f, l)| check(f, l, self.lines.get(f)));
        let value = write();
        pieces(at, len).for_each''','''        let most = if %s(43) { 1 } else { usize::MAX };
        pieces(at, len).take(most).for_each(|(f, l)| check(f, l, self.lines.get(f)));
        let value = write();
        pieces(at, len).take(most).for_each'''%M)
# 44: links to other pages go past the check; 45: or to another mode
r(B,'=> to.outer,','=> if %s(44) { Some(to.entry) } else { to.outer },'%M)
r(B,'if from.key.mode() == to.key.mode() =>','if from.key.mode() == to.key.mode() || %s(45) || %s(52) =>'%(M,M))
# 52: both 5 and 45
# 46: a vCPU goes on in a block that is gone
r(C,'        self.books().is_alive_at(host)','        %s(46) || self.books().is_alive_at(host)'%M)
# 47: only the evicted region's incoming links are put back, not its own exits
r(B,'''                    if !stopped {
                        host.patch''','''                    if !stopped && !%s(47) {
                        host.patch'''%M)
# 50: a device's writes go unnoticed
r(T,'        let Some(code) = self.inner.code() else { return };\n        // The length','        if %s(50) {\n            return;\n        }\n        let Some(code) = self.inner.code() else { return };\n        // The length'%M)
# 51: a CR3 load that keeps entries keeps the view too
r(V,'            area.select(pcid);','            if !%s(51) {\n                area.select(pcid);\n            }'%M)
for p,s in files.items(): open(p,'w').write(s)
