# Applies the deliberate mistakes, each behind SIMEE_X86_MUTANT=n. With a second argument one in the stubs, which has no switch.
import sys
root=sys.argv[1]
files={}
def r(f,a,b):
    p=f'{root}/crates/{f}'
    s=files.get(p) or open(p).read()
    assert s.count(a)==1,(f,s.count(a),a)
    files[p]=s.replace(a,b)
L='emu-x86run/src/lib.rs'; A='emu-x86run/src/area.rs'; S='emu-x86run/src/second.rs'
files[f'{root}/crates/{L}']=open(f'{root}/crates/{L}').read()+'''
/// Which deliberate mistake to make.
pub(crate) fn mutant(n: u32) -> bool {
    static MUTANT: std::sync::LazyLock<u32> =
        std::sync::LazyLock::new(|| std::env::var("SIMEE_X86_MUTANT").ok().and_then(|n| n.parse().ok()).unwrap_or(0));
    *MUTANT == n
}
'''
# 1, 2: a page's jumps are dropped from the first way, or the second, alone, 3: from half of its sets
r(A,"""                for [va, _] in set.iter_mut().filter(|[va, _]| goes(*va)) {
                    *va = empty""","""                for (_, [va, _]) in set.iter_mut().enumerate().filter(|(way, [va, _])| {
                    goes(*va) && !(crate::mutant(1) && *way == 1) && !(crate::mutant(2) && *way == 0) && !(crate::mutant(3) && n >= 16)
                }) {
                    *va = empty""")
# 4: a cleared jump cache keeps its second ways
r(A,'''        self.zero(view, jumps, area::JUMPS * 16);
''','''        if crate::mutant(4) {
            for set in 0..area::JUMPS / 2 {
                self.zero(view, jumps + 32 * set, 16);
            }
            self.put_in(view, jumps, empty_jump(0));
            self.code_pages(table).jumps = false;
            return;
        }
        self.zero(view, jumps, area::JUMPS * 16);
''')
# 5: only half of it is cleared
r(A,'self.zero(view, jumps, area::JUMPS * 16);\n        for','self.zero(view, jumps, area::JUMPS * if crate::mutant(5) { 8 } else { 16 });\n        for')
# 6: what a new number replaces keeps its jump in the second way
r(A,'            self.drop_jumps(table, old & PAGE_MASK);','''            if crate::mutant(6) {
                let (view, _, jumps) = self.code_tables(table);
                for line in 0..256 {
                    let set = area::jump_offset((old & PAGE_MASK) + 16 * line);
                    if (self.jump_set(view, jumps + set)[0][0] ^ old) & PAGE_MASK == 0 {
                        self.put_in(view, jumps + set, empty_jump(set));
                    }
                }
            } else {
                self.drop_jumps(table, old & PAGE_MASK);
            }''')
# 7: a block is found for another mode, by `run_known`
r(A,'*tag == va && *block as u32 == mode.0)','*tag == va && (*block as u32 == mode.0 || crate::mutant(7)))')
# 8: what the first way had moves to the second under the new one's mode
r(A,'self.put_in(view, at + 24, was);','self.put_in(view, at + 24, if crate::mutant(8) { was & !0xffff_ffff | u64::from(key.mode.0) } else { was });')
# 9: a view that is taken over keeps the numbers and the jumps
r(A,'                self.clear_view(oldest);','''                if crate::mutant(9) {
                    self.clear_tlb(oldest, area::USER_TLB);
                    self.clear_both(oldest);
                } else {
                    self.clear_view(oldest);
                }''')
# 20: a 2 MiB page's pieces are looked for in one set, 21: in half of theirs
r(S,'!= 0 { PIECES } else { 1 };','!= 0 && !crate::mutant(20) { if crate::mutant(21) { PIECES / 2 } else { PIECES } } else { 1 };')
# 22: an invalidation looks at three ways, 23: and not for a 1 GiB page's pieces
r(S,'first * WAYS..(first + sets) * WAYS','first * WAYS..(first + sets) * WAYS - usize::from(crate::mutant(22))')
r(S,'if self.huge[bucket(va, Size::Huge, HUGE_BITS)] != 0 ||','if self.huge[bucket(va, Size::Huge, HUGE_BITS)] != 0 && !crate::mutant(23) ||')
# 24: a flush misses the upper half's local kernel entries, 25: all but the last of a word
r(S,'let mut bits = self.local.get(from / 64)?','let mut bits = self.local.get(if crate::mutant(24) && from >= SLOTS / 2 { SLOTS } else { from } / 64)?')
r(S,'self.local[i / 64] |= u64::from(slot.is_kernel_local()) << (i % 64);','''if crate::mutant(25) {
            self.local[i / 64] = u64::from(slot.is_kernel_local()) << (i % 64);
        } else {
            self.local[i / 64] |= u64::from(slot.is_kernel_local()) << (i % 64);
        }''')
# 26: write tags are taken in the first half only
r(S,'        while at < SLOTS {','        while at < if crate::mutant(26) { SLOTS / 2 } else { SLOTS } {')
for p,s in files.items(): open(p,'w').write(s)
if len(sys.argv)>2:
    p=f'{root}/crates/emu-x86run/src/enter.rs'; s=open(p).read()
    a,b={
      # the second way's mode isn't looked at
      'mode':('    "cmp ecx, r10d",\n    "je 76b",\n    "jmp 70f",','    "jmp 76b",'),
      # nor its address
      'tag':('    "cmp gs:[2 * rax + {KERNEL_JUMPS} + 16], r11",\n    "jne 70f",\n    "cmp ecx','    "cmp ecx'),
      # the second table's stub looks in half of it
      'sets':('(second::SETS - 1) * 128','(second::SETS / 2 - 1) * 128'),
    }[sys.argv[2]]
    assert s.count(a)==1; open(p,'w').write(s.replace(a,b))
