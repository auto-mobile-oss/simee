# simee's x86-64 CPU translator

Design for epic [#4827](https://github.com/auto-mobile-oss/simee/issues/4827): a CPU in Rust that runs an Android x86_64
guest on an x86_64 Linux host without KVM, in place of QEMU's. It plugs into the board of
[x86-machine-model.md](x86-machine-model.md).

**Status (2026-12-26).** `emu` runs x86_64 guests on it by default on x86_64 Linux without a usable KVM, and with `-accel off`
([section 10](#10-choosing-between-kvm-and-the-translator)). That is the owner's decision in
[#4841](https://github.com/auto-mobile-oss/simee/issues/4841), taken before all of that issue's goals were met: some work is slower than in
patched QEMU, and three crashes were unexplained then ([where it stands](#where-it-stands)). QEMU stayed behind an option until v0.6.0, the last release with it. Pieces 1 to
14 of section 9 are built, but for the group checks of section 2; piece 15 is still open.

Each claim is one of:

- **Measured**: in [research/x86-translator.md](../research/x86-translator.md) ("the lab", one hosted runner per CPU
  model) or another simee document, which is named.
- **Estimated**: arithmetic from measurements, or how these CPUs are known to behave. It says so.
- **Unknown**: listed in [What isn't known](#what-isnt-known), with the piece that finds out.

## The decisions

| # | Question | Choice |
|---|---|---|
| 1 | Guest registers | 13 of 16 stay in host registers, 12 of them in their own; the translator keeps 3 host registers and GS |
| 2 | Guest flags | Real host flags, exact wherever the guest could see them; never a lazy copy in memory |
| 3 | Guest memory | A software TLB in line, one check for neighboring accesses, one kept entry for the stack. Not `mmap` |
| 4 | Next block | Patched direct jumps, host `call`/`ret` for returns, a per-process jump cache for the rest |
| 5 | Interrupts | A word polled at least every 4,096 guest instructions. No signals |
| 6 | Changing code | Writes to a page that holds translated code take the slow path, tracked by 64-byte line |
| 7 | vCPUs | A host thread each; guest atomics are host atomics |
| 8 | Semantics | The interpreter and the generator are written separately, and a real CPU decides between them |

## 1. Registers, flags, SSE and faults

### Registers

| Host register | Holds |
|---|---|
| rax rcx rdx rbx rbp rsi rdi r8 r9 r12 r14 r15 | the same guest register |
| r13 | guest rsp |
| r10, r11 | the translator's scratch |
| rsp | the host's stack of return addresses ([section 3](#3-finding-the-next-block)) |
| GS base | the vCPU's area: state, TLB, jump cache |

Guest r10, r11 and r13 live in the area, and an instruction uses them as a memory operand or through scratch.

- **One fixed map** for every block, so linked blocks need no moves between them. Registers with a fixed role (`mul`,
  shifts, `cmpxchg`, string instructions) are already where the instruction wants them.
- **GS rather than a register for the area.** Linux leaves GS to the program, and the area's base would cost a fourth
  guest register. Measured: the same speed on two AMD models, and 2 cycles more on a dependent load on the Intel one.
- **What would change it**: #4832's operand counts. If r10, r11 or r13 is among the 13 most used, swap it. If host
  registers are the bottleneck, `rsp` goes back to the guest and returns use the jump cache, at 0.4 to 68 ns a call (measured).

### Flags

The six arithmetic flags live in the host's flags, across memory accesses and links. The other bits of RFLAGS live in
the area: they select code, not results.

A TLB check, a poll and a page check all write flags. The generator knows, at every host instruction, where the guest's
flags are, and picks the cheapest of:

1. **Move the check up.** `cmp`/`test` before a store changes no register, so the check goes before it.
2. **Recompute.** After `cmp`, `test`, an add or subtract of a constant, or a logic operation, the flags follow from
   registers that still hold their values. The generator records how, and only a fault or an exit pays.
3. **Test without flags.** For a poll or page check: `jrcxz`, 2.5 to 2.8 cycles against 0.9 to 1.5 (measured).
4. **Save and restore** (`lahf`, `seto`, `sahf`): 0.5 to 1.6 ns on top of a check (measured).

Flags the block overwrites before reading are still recorded (2) or saved (4), so a page fault between the two pushes
the right RFLAGS. No choice here trades exactness for speed. How often each is needed is unknown; piece 5 reports it.

### SSE, x87

- Guest xmm0 to xmm15 are the host's, and the guest's MXCSR is the host's while its code runs. Rounding, flush-to-zero,
  NaNs and the sticky exception flags then come from the CPU itself. A call into Rust saves and restores all of it: 7 to
  11 ns (measured).
- A memory operand goes through the TLB, then the same instruction runs on the host address.
- x87 and MMX state is in the host's x87 registers from a block's first instruction that uses it, which calls a stub to load it, until
  the code leaves for Rust. Loading and storing cost over 100 cycles, and most runs need neither. The CPU's pointers to the last x87
  instruction and its operand are host addresses then, and the guest never sees them: they read as 0 after translated code,
  and as the guest's own after the interpreter. `fxsave`, `fnstenv` and their kind run in the interpreter.
- `CR0.TS`, `CR0.EM` and `CR4.OSFXSR` are part of the block's mode: where they forbid an instruction, a block ends before it, and
  the interpreter raises #NM or #UD.

### Back to an exact guest instruction

**An instruction changes guest state in one host instruction, its last that can fail.** `push` stores first and moves rsp after;
nothing after the store can fail. So at any point that can fault, registers and memory are as they were before the guest
instruction, and the flags are where the record says.

- **Page faults aren't host faults.** The TLB check fails, the slow path walks, and a real fault leaves the block with
  the guest instruction's number.
- **Four host faults can happen**: `div` (SIGFPE), an unmasked SSE exception (SIGFPE), an unmasked x87 exception at the next
  x87 or MMX instruction (SIGFPE), and a misaligned 16-byte operand (SIGSEGV; the host address has the guest's low
  12 bits, so the host checks alignment for free). The handler puts a landing address in RIP and returns; 1.4 to 2.9 µs
  (measured), paid only by a guest that faults.
- Each block has a table from host offset to guest instruction and flags record, read only on these paths. A SIGSEGV
  outside the code cache goes to the handler that was installed before, since the renderer's libraries have their own.
- Whatever the generator doesn't handle, it doesn't half-handle: it ends the block before the instruction and the
  interpreter runs it.

## 2. Memory

### The choice

**A software TLB in line.** Measured:

| | Software TLB | Guest pages mapped into the host |
|---|---|---|
| Independent load that hits | 0.2 to 0.3 ns more | nothing |
| Dependent load that hits | 8 to 10 cycles more | nothing |
| First touch of a page | 6 to 9 ns for the walk | 2.9 to 8.6 µs |
| Process switch | 5 to 14 ns, keeping both TLBs | 0.2 to 1.1 ms to map 128 pages again, or a window for each process |
| Stop writes to a page of code | clear entries in memory | 2.3 to 5.6 µs on AMD, 0.5 to 4.1 on Intel |

A mapped page has to serve 12,000 to 33,000 independent loads, or 1,100 to 3,500 dependent ones, to repay its first
SIGSEGV: in every process, each time the guest maps it. Four more reasons:

- **It doesn't fit.** A guest has 48 bits of addresses and a host process 47 (no runner reports `la57`), so every process
  needs a compressed window and a range check, which costs 1 to 2 of the cycles saved.
- **Each scattered 4 KiB page is a mapping of its own**, and Linux allows 65,530 by default.
- **Accessed and dirty bits, MMIO and watched pages** all become page protections and signals, on every vCPU's window.
- **Isolation.** With the TLB, translated code only dereferences addresses the TLB gave it. A base plus a guest register can
  reach emu's own memory.

**What would change it**: piece 11's counters showing that pages with over 30,000 loads per mapping carry most of the loads. Then
hot user pages get a window as a second kind of memory operand. The operand kinds below are chosen per instruction, so
that is an addition, not a redesign.

### The check

```text
lea  r10, [guest address]
mov  r11, r10
shr  r11, 7
and  r11d, 0x3fe0                  ; 512 entries of 32 bytes
xor  r10, gs:[r11 + TABLE]         ; the read or the write tag
cmp  r10, 4096 - size              ; another page, or an access that crosses its end
ja   slow
mov  r11, gs:[r11 + TABLE + 16]    ; the host page
mov  rax, [r10 + r11]
```

An entry is `{read tag, write tag, host page, what the walk said}`. A tag is the page's address. One compare
finds a wrong page, an empty entry and an access that crosses pages. `emu-x86math` proves it, and that no single value is empty in
every slot: all ones is the last page of memory's tag. An empty tag is a page that belongs to another slot
(`emu_x86math::empty_tag`): all ones in slot 0, zero elsewhere, so clearing a table is zeroing it and writing slot 0.

**512 entries** hold: in a traced boot and use of Android 36, 0.7 to 0.9% of accesses missed and 0.08 to 0.18% needed a walk
(measured). 1,024 would save a third of the misses and take a whole 32 KiB first-level cache for each table; the size is one
constant, so piece 11 can try it on real code.

Three kinds of operand, chosen when the block is translated:

| Kind | When | Cost over native |
|---|---|---|
| **Group** | several accesses in a block off one unchanged register, at constant distances inside 512 bytes | one check, then nothing measurable for each |
| **Stack** | the base is rsp, less than 4 KiB from it: a third of all accesses hit it (measured) | one kept entry at a fixed place in GS: 2 cycles on a dependent load |
| **Table** | everything else | the check above |

- A group's rules are below, in "One check for several accesses".
- The stack entry is refilled from the table. It has no slot, so no tag of its own is safely empty. Its empty tag is
  `0x8000_0000_0000_0000`, a page that is never canonical, and its host page then points at a guard page: an access that
  matches faults on the host, and the interpreter runs the instruction, which raises #GP or #SS. Not tested yet.
- Later, if counts support it: one range entry for reads through the kernel's direct map (2 cycles, measured).

### One check for several accesses

**A group** is the accesses of one block off the same register at constant distances, as long as the register has the value it had at
the first. `push`, `pop`, `call` and `add` or `sub` with a constant move rsp by a known distance, so they don't end a group of the stack.
All of it lies within 512 bytes. The first access checks for all, the **covered** ones after it check nothing:

```text
first:   lea  r10, [base + low]            ; the group's lowest address
         ...                               ; the check, against 4096 - (high - low), for a write if one of them writes
         lea  r11, [r10 - low]             ; not for the stack: its kept entry has the difference already
         sub  r11, base                    ; the host's address less the guest's
         mov  gs:[SLOT], r11
covered: mov  r10, gs:[SLOT]
         mov  rax, [r10 + base + disp]     ; its own point: it can fault on the host
```

It keeps the flags, so what stands before a covered access needs no `lahf`.

**Not in a group:** a locked access, which has to look at its cache line anyway; one with ah to bh, during which the host's registers are
exchanged; one with an index, a segment or a 32-bit address; a bit that a register numbers; the strings. No group begins right behind an `sti`,
or where `stac` has changed the mode since the block's start: its way out below is an exit, and neither place may have one.

**Slots.** A block may have several groups at a time, and each has a slot of its own from its first access to its last, four in the area. A group that
finds none free is no group: each of its accesses has its own check. The stack has one group at a time, and no slot: an access off rsp that its group
doesn't cover may put another page in the kept entry, so it ends the group. A block fills a slot before it reads it, so what an earlier block left there
is never used.

**Why one check is enough.** No translation is for less than 4 KiB, and `emu_x86walk` decides by page, mode and direction, never by the
address inside the page. All of a group is in one page, so what the first access was allowed, the others are, as long as three things stay the same: the
translation (c), the rights (h) and the register (g). What could go wrong, one by one:

- **(a) A fault.** The guest has to see it at the same instruction, with the same address, error code and registers. The group's check itself raises
  nothing. When it fails, the slow path calls `MISS` for the *first access alone*, with its own address, size and direction, as without a group: a fault
  is that access's. When `MISS` comes back, the group's check is made once more. If it fails again (the page may be read but
  not written, it has code, or no entry can hold it), the block leaves at this instruction, which has done nothing yet, for a **block without groups**
  at the same address (below). A range that crosses a page goes there at once, without `MISS`. There each access has its own check, and so its own fault, at its own instruction. A covered access can't fault for the guest:
  same page, same direction, and nothing between has changed the translation, or (c) has taken the difference away.
  Where `MISS` finds no page, the interpreter runs the instruction, and the fault is what it raises.
- **(b) Reads and writes.** One write makes the first check one for a write, also when the first access is a read. That needs the page's dirty bit
  set, which only a write may do: the slow path asks `MISS` for a read, so nothing is set too early. The second check then fails, and the block
  without groups makes the write, which sets the bit. The next run finds the write tag. An access that reads and writes counts as a write.
- **(c) An invalidation.** *Its own*: `invlpg`, a CR write and `invpcid` are the interpreter's and end the block, and so does an interrupt, which is
  taken at a poll by leaving. *Another vCPU's* reaches this one as an interrupt, so the same holds, and until then the old translation may be
  used (SDM volume 3A, 5.10.4 and 5.10.5). *The host's own* removals (a page gets watched, memory is unmapped, an entry has to make room) are made by the
  vCPU itself, on its own area, in a stub that a block calls. **So the difference is never kept in a register over an
  instruction.** It is in the area, and whatever takes the page's entry away puts one there that no access gets through: 2^62, which makes any
  canonical address one that isn't. The covered access then faults on the host at its point, and the interpreter runs that instruction with
  the state before it. That is microseconds. "What takes a difference away" says why none is forgotten.
- **(d) Code.** A page with code has no write tag, so a group that writes never gets past its check there. That goes for the block's own page and for a
  page that is watched. A page that gets its first code while the group runs: the translator waits until this vCPU has polled or left, and it takes the
  write tag away on its way, so with (c) no covered store comes after the bytes were read. A store beside code, which `MISS` allows once and
  without an entry, fails the second check and is made by the block without groups.
- **(e) Devices and memory of the host.** A device's page has no entry, so `MISS` doesn't come back and the interpreter runs the first access.
  Memory that the machine maps for the guest has an entry like RAM. Taking it away again needs every vCPU to drop it first, which is (c).
- **(f) The end of a page.** The check compares the lowest address's place in the page with 4096 less the whole range, so a range over a boundary fails it, though
  each access by itself may be fine, and the block without groups runs. No access of a group crosses a page.
- **(g) The register.** An instruction that writes it ends the group after its own access (`mov rbx, [rbx]`, `xadd`, `leave`), but for the known moves of rsp.
  A covered access is made before its instruction changes anything, as every access is. The sum is without an index, a segment or a 32-bit address, and
  wraps at 2^64 on both sides alike: guest base plus distance, plus the difference. An address that isn't canonical is in no entry, so the first access
  misses, and its #GP or #SS is its own. The others are in the same page, so not canonical either, and are never reached. The host's instruction has r10
  as its base, never rbp or rsp, so what the host raises is #GP.
- **(h) Rights.** Besides page and direction they depend on the CPL, on AC with SMAP, and on CR0.WP, CR4.SMAP and protection keys. The CPL changes only
  where a block ends. `stac` and `clac` end every group, as the code after them uses another table. A `popfq` that changes AC is the interpreter's, and so
  is every write to CR0 and CR4: the block ends. (No entry depends on WP: where a page may be read but not written there is no write tag, whatever WP
  is.) The guest is offered no protection keys: CR4.PKE is a reserved bit, and `wrpkru` an invalid opcode.

**What takes a difference away.** Every entry that a check can pass with is a copy of one in the second table (`emu_x86run`'s `Second`), the kept entries and
the slots included. Only four of its functions take something from an entry: `remove` (a new entry needs the place, `invlpg`, a flush of a PCID or of what
isn't global), `make_read_only` (a page is watched), `make_all_read_only` (too many are) and `clear` (a flush of everything, memory that was unmapped,
the last space used up). Each returns a `Gone`, `#[must_use]`, and the one thing that takes a `Gone` is **`Area::gone`**, which drops the copies: from the first tables, the
kept entries and the slots. So a new way to take an entry away doesn't build without it. Two functions hide entries that stay in the second table: `Area::select`,
for another PCID, and `renew_view`, which gives a flushed PCID a new space. Both empty all slots, though no block goes on after either.

`gone` knows the entry's guest page and host page, and so its difference. It puts 2^62 into **every slot that has this difference**, and into all of them for
`make_all_read_only` and `clear`. Not into all of them each time: the second table is full most of the time, so nearly every miss with a walk takes some
entry's place, and each would cost every group around it a host fault. A slot that was filled through the entry has the entry's difference, so none is missed.
Another page may have the same one, all of the kernel's direct map does: then a group faults for nothing, which costs time only.

**What runs between two accesses of a group.** Rust runs and comes back to a block from two stubs only, `MISS` and `POLL`, both in `Area::go`, and whatever
they drop goes through `gone`. `Area::resume` goes back in after a miss that the machine saw to, and drops the same way before it. `STRING` and `COMPARE` run on what the first table has and
take nothing out of it; for a page that isn't there they come back to the block, which calls `MISS`. What they fault on is theirs, with their own point.
`X87` only moves registers. An instruction for the interpreter ends the block, so none runs in the middle of a group.

**A block without groups** is a block of its own for the same address, whose key has `CodeMode::ALONE` in its mode, which no state has. The group's block goes there through an
exit of a kind of its own, linked once it was taken like any other, so a check that fails for good costs that check and a jump. No jump cache has such a block, and it has no outer entry: only
that exit, in its own page, leads to it. Its own exits lead to the usual blocks.

**A group that keeps failing** pays that at every run: a range over a page's end some fifteen host instructions, out of line, and no stub; a store beside code or to a page
that is only read the miss stub besides, but such a store calls it anyway. So nothing counts failures to make the block anew. With `EMU_X86_COUNT=1` the ways out are counted.

**Measured** (#4840), Android 36's boot, main without groups against the same with them:

| | without | with | on |
|---|---|---|---|
| Host instructions in line, a run of a kernel block | 33.4 | 28.5 | Xeon 6975P-C, 4 vCPUs, one boot each |
| Bytes in line, a run of a kernel block | 173 | 147 | the same |
| Boot, 4 vCPUs | 99.6 s | 97.7 s | EPYC 7763, medians of 8 boots each |
| Boot, 1 vCPU | 154.2 s | 153.1 s | the same |
| A call that saves 5 registers and has 4 locals | 13.4 ns | 9.1 ns | a hosted runner, medians of 5 |
| Translating a block of a C library | 585 ns | 655 ns | an Apple silicon Mac, medians of 3 |

By round the boot took 2.0% less with 4 vCPUs (from 2.8% less to 2.3% more) and 2.2% less with 1 (from 4.9% less to 2.1% more), so for 1 it is hardly
more than noise. Part of what the shorter blocks save goes into finding the groups: an eighth more for each of some six million blocks. With an
earlier search that took longer, the boot with 1 vCPU took 0.9% more (6 boots each). Where the rest goes wasn't measured. On vCPU 0 of a boot,
2.9 thousand million accesses were covered, against 4.8 with a check, and a check failed for good in 0.3% of the blocks run.

**What a host fault means.** The handler can't tell a slot without a difference from a misaligned operand of 16 bytes: both are #GP. So the interpreter runs the instruction for
either, and raises the guest's #GP where there is one, instead of the runtime.

**`EMU_X86_CHECK`** compares a covered access like any other, by what it read or wrote. One that faults on the host stops the block before its instruction, as an access through an empty kept
entry does now: the two are compared up to there, and it is no mismatch. An access that always did so would never be compared, so the report has how many did.

### A miss

1. A hand-written stub probes a second table of 4,096 entries, 4 ways, tagged with the PCID. No Rust, no XMM saves.
   Estimated at 20 to 30 cycles.
   The table grows to 16,384 entries for a guest that goes all over tens of MiB: when more than two in five of the accesses that the first
   table lacked put an entry out of the second, asked once in 4,096 of those. Growing empties it, and a flush of everything makes it small
   again. Random loads over 64 MiB took 116 ns in place of 208, over 32 MiB 80 in place of 149, over 16 MiB and less the same (medians of
   3 alternated rounds, Xeon 6975P-C). First boots of API 36 with 4 vCPUs took as long: 1.001 of before, from 0.96 to 1.07 by round, four rounds each
   on an EPYC 7763 and a Xeon 8573C (run 52555752370, 2026-12-29).
2. Then Rust walks with `emu_x86walk::walk`, which sets the accessed and dirty bits and names the fault. At least 6 to 9
   ns for the walk and 7 to 11 for the call (measured, tables in cache).
   The vCPU keeps what is behind 64 pieces of 2 MiB at hand, a table of the last level or a large page's entry, so most walks read
   one entry or none. Any flush drops them, as `invlpg` has to drop the upper levels of the whole PCID (SDM 5.10.4.1), and a fault is
   only believed after a walk from the root.
3. The entry goes in the first and the second table and the instruction runs again. An access that crosses a page is interpreted.
   The `movdqu` stores left to the interpreter are those: up to 0.7 million in a boot to zygote, about 0.1 s.

**The write tag is set only if** the page is writable, its dirty bit is set, and it holds no translated code. So the first
write to a clean page walks and sets the bit, as the manuals require.

MMIO never gets an entry. The interpreter runs the instruction and calls the bus on the vCPU's thread; there is no
"exit and resume" protocol. Host memory the machine maps later (the renderer's blobs) is RAM to the TLB, with write tags
that nobody has to take away: no block is made from it, so the cache isn't asked.

After such an access the interpreter goes on until it jumps or finds a block. The block that was left covers those instructions already, and
making another one from the next instruction on cost far more than the access (#5367). Every fourth time that it gets to one of them it does make a block
there, so a place that is reached often has one. An access that faults, or that is left for another reason than a missing entry, has none of
this.

### Repeated string instructions

`rep movs`, `rep stos`, `repe cmps`, `repne scas` with 64-bit addresses run in two stubs, a page's piece at a time, on what the first-level
TLB has. The host's own instruction does each piece, so its element size, overlaps and flags are right without more code. rcx, rsi and rdi
move with each piece. DF, an element across a page's end and a request leave the rest to the interpreter; a TLB miss comes back to the
block, which calls the miss stub and tries again, twice at most. A comparison's flags change only when it is done: until then a fault or an
exit has the ones from before it, as the interpreter does.

ART compares strings with `jecxz` and `repe cmpsb`: 11.2 of the 12.2 million times that a load of Java maps, sorting and trees left its
blocks for the interpreter were those two, most with 1 to 7 bytes (counted, API 36). Measured on one hosted runner (EPYC 9V45, 3 rounds,
medians; QEMU without KVM, then the translator before and after): `repe cmpsw` of 16 characters 50, 788 and 20 ns;
sorting strings in Java 20, 83 and 48 ms; its maps 16, 32 and 30 ms, where the spread hides the difference.

### Processes, kernel and user

- **The kernel's table and each process's are separate**, and the generator knows which to use: user code has only user pages, and
  kernel code touches user pages only between `stac` and `clac`, because the guest is offered SMAP. Between those it is code of
  another mode, with a third table that has pages of both kinds. While CR4.SMAP is off, all kernel code runs in that mode.
- **A PCID gets a view**: the area's pages (state, kernel table, kernel jump cache) mapped at one more address, followed
  by that process's own table and jump cache. Changing process is one `wrgsbase`, and every offset stays the same. Eight
  views a vCPU, reused oldest first; Linux keeps six PCIDs a CPU.
- **Dropping entries** follows `emu_x86walk::tlb::drops` for every slot, in both tables. An entry remembers the size of the guest page
  it came from, so `invlpg` in a 2 MiB page drops all of its 4 KiB pieces, and the jump cache's entries for them. Stock QEMU
  missed that ([tcg-performance.md](../research/tcg-performance.md) section 3).
- **An invalidation scans no table.** Nearly all of them are for one small page, about 580,000 in a boot of Android 36 with one vCPU, and
  a look at every slot cost more than everything else they do. So each table says where a page's entries can be: counts of the 4 KiB
  pieces of large pages by the page's number, apart for the kernel's half of the addresses, whose memory is in large pages at any time;
  the set of filled slots; and for each page of code the lines of the jump cache that have jumps to it. The interpreter's TLB has a
  table for each page size, so it looks at three slots. What these miss would be a stale translation or stale code, so a model with
  the plain scan is compared with them after each of thousands of random operations (`area/model.rs`, `mmu/tlb/tests.rs`).
- **CR0.WP and CR4.SMAP drop nothing**, because `emu_x86walk` reads both at every access, so `Env::flush` brings a change of either as
  `Flush::Nothing`. The inline tables need nothing either: only a page that its entries let everyone write who may read it gets
  a write tag, so with WP off the interpreter makes the kernel's writes to read-only pages; and a change of SMAP changes the
  code mode, which picks the table and is worked out again after every interpreted instruction.
- Kernel entries that aren't global are counted, and a CR3 write looks for them only when there are some.
- **Shootdown between vCPUs is the guest's own**: it sends an IPI and each vCPU runs `invlpg`. Nothing is added.

## 3. Finding the next block

QEMU spent 27% of boot vCPU time here ([software-mode-profile.md](../research/software-mode-profile.md)).

**A block** is up to 64 guest instructions inside one page. Its key is the virtual address, the physical page and the
mode (code size, CPL, whether the kernel may touch user pages, alignment checks, flat segments, CR0.TS, EM and MP, CR4.OSFXSR, TSD and
FSGSBASE: `emu_x86cpu::CodeMode`). Physical, so processes that share a library at one
address share its code, as everything forked from zygote does. Virtual too, so RIP-relative addresses are constants.

**An instruction that goes on in the next page** is a block of its own, of its first page. Nobody watches the second page for it or tells
it of a new mapping there. It looks each time it runs: the next page has to have the number it had, in the area's table, and the
instruction's bytes there, read from RAM, have to be the same. If not, the interpreter runs it this time, and first puts the next page's
number back in the table. Another page in the same place (16 MiB away, say) or the same page under another mode takes it, and jumps to a
page that was put aside still work, so nothing else need bring it back: without this, one `mov` in a guest kernel was interpreted every
time, 15 % of all a load had interpreted. The page keeps its number as long as the block is there, as a block's own page does. When those
bytes have changed for good, the instruction stays the interpreter's
until the block goes, with its first page or by eviction. Such instructions are few in the code and
many in its time: a boot to completed ran 12 to 15 million (interpreted instructions with and without these blocks, 1 and 4 vCPUs).
Such a block is never copied (section 4): at another address of its page another page may come next.

| Exit | How | Cycles, measured |
|---|---|---|
| Same page, forward | a patched `jmp` or `jcc` | 0.6 to 1.1 |
| Same page, backward | the same, after a poll | 0.9 to 1.5 |
| Another page | poll, jump, then compare the target page's number at its outer entry | adds 0.1 to 0.4 for the compare |
| Call | as above, but the host's `call` | |
| Return | the host's `ret`, then compare the guest's return address and the page | 0.4 to 68 ns less than a lookup |
| Other indirect | compare with the target seen last, in line, then the jump cache | 1.1 to 2.1 |

- **The page number** makes links survive process switches. Each (virtual page, physical page, mode) that holds code has a 32-bit
  number, never reused. The guest makes up as many of these pages as it likes, so once 65,536 have a number, those without
  blocks lose theirs, and get a new one when they are asked for again. An old number left in a vCPU's table equals no block's, so
  the vCPU looks the block up and learns the new one. The area has a table of the numbers current in this process, filled by a fetch walk and dropped
  with the TLB. A link from another page arrives at the target's outer entry, which compares one word with the target's own
  number. If the process maps something else there, they differ. (Comparing before the jump would need the constant and
  the displacement patched as one: a vCPU between the two could pass with the old number and take the new jump.)
- **Two pages in one place.** The table has 4,096 places, and a page's is its number modulo 4,096. A page that another one puts out keeps its jumps until
  a third one comes, so a link to it finds no number of its own and then its jump in the jump cache. Before, its jumps went with its number,
  and two busy pages with one place took each other's at every change between them, each time a lookup and a walk: 196 ns a call in place
  of 21 (EPYC 7763, `speed_of_calls_between_pages_that_share_a_place`, medians of 3; three pages in one place still take 248, 231 before). Addresses are
  random, so this struck about one of 20 of Android's shells, whose own code and `libc`'s are the busy ones, until it ended. On API 36
  with 4 vCPUs a loop in such a shell took 1.27 times as long as in others (1.22 to 1.34, at most 2.7, 100 of 1,920 calls), and takes 1.01 times
  (1.00 to 1.02, at most 1.2, 93 of 1,920). The other shells take what they took (0.998), and a first boot too (0.987, from 0.941 to 1.015 by
  round). EPYC 9V45 and 9V74, four alternated rounds on each, 2026-12-29, run 52463879437.
- **Inside a page nothing is checked**: a vCPU running the page already has the mapping, and may use it until it
  executes an invalidation, which ends its block.
- **The jump cache** is 4,096 entries of (guest address, host address) in each view, and one for the kernel.
  With 1,024, finding blocks took 8% of the vCPU's time in a boot to zygote, with 4,096 it takes 6% (EPYC 7763, one job).
  The entry for an address follows from its bits 15:4, with bits 27:16 mixed in. If that place is another address's, it has another of the
  four in the same 64 bytes, or of the four in its other line, which follows from its bits 5:0, and never two. The first place is looked at
  first, and the other line last. A new address goes in its first line. When that is full it gets its first place, and one of the four that
  were there goes to the other of its own two lines, by chance: the addresses that run then all find places in the end, whatever was there before. A page
  keeps note of the lines that have had entries of it, not of the entries, so what drops a page's jumps looks at all of those lines.
  A bytecode interpreter's operations are why: a call to 8 addresses in one line in turn took 123 ns with one line for each, and takes 17,
  to 5 addresses 71 and 16. Up to 4 addresses in a line took 0.97 to 1.03 of the time before, and an address that has no place at all 164 ns in
  place of 158 (medians of 7 alternated rounds, EPYC 9V74, run 52565164486, 2026-12-29).
- **What the four places gained.** Two functions in the same 16 bytes, called in turns through a register: 13.3 ns a call in place of 115. A hit in
  any place and a miss cost what they did. Five addresses or more in one line still put each other out, about as often as before (Xeon 6973P-C,
  `speed_of_calls_into_one_line`, run 51898288344). API 36 with 4 vCPUs, four alternated rounds, 2026-12-26: a first boot looked for 31.5
  million blocks in place of 42.4 million and took 71.1 s (70.1 to 71.9) in place of 74.0 (73.1 to 74.7) on an EPYC 9V74 (run 51899397298), and on
  a Xeon 6975P-C 63.4 (62.2 to 65.1) in place of 65.5 (62.8 to 67.5), inside the spread (run 51899392832). `dex2oat` of the launcher took 11.7 s
  in place of 12.1, and 10.9 in place of 11.5, both outside it. Second boots, and boots with 1 vCPU, stayed inside the spread.
- **What no link takes** in such a boot, beside 508 million arrivals from another page: 3.6 million first arrivals at an exit, 6.1
  million jumps that the smaller jump cache lacked, and 0.3 million misses (counted, Xeon 8573C). So blocks aren't joined into larger
  units: that would save little.
- **Returns.** A guest call pushes the guest's return address on the guest's stack and runs a host `call`. A return
  reads the guest's, checks that it is canonical (a guest `ret` to another address is #GP before RIP changes; the same check goes with an
  indirect `jmp` and `call`), runs `ret`, and compares at the landing. A mismatch (a context switch, `longjmp`) goes to the jump
  cache. The host stack is 64 KiB for each vCPU with a guard page; running off either end resets it.
- **Patching.** A link's 32-bit displacement is aligned to 4 bytes (blocks start at multiples of 16, so an offset in the block is enough) and stored in one write through the writable mapping.
  Intel's manual doesn't promise that another CPU can execute a jump while it is patched without
  synchronizing; other JITs rely on it. A build option links through pointers in data instead, which is
  defined, costs 0.2 to 0.4 cycles more warm (measured) and more when cold (estimated). The soak in piece 15 runs both.

### Tried, and left out

The branches have the code. The first three were booted: API 36 to completed on an EPYC 9V74, each added to the one before it, five alternated
rounds, `EMU_TIMEOUT_MULTIPLIER=10` everywhere (run 51845725312, 2026-12-25). Medians in seconds, with the lowest and highest:

| vCPUs | Before | SYSCALL's registers | and the miss | and `iretq`, `cld`, `std` | Patched QEMU |
| --- | --- | --- | --- | --- | --- |
| 1 | 70.7 (65.6 to 78.1) | 67.0 (66.4 to 72.2) | 68.5 (66.4 to 70.1) | 70.0 (66.0 to 72.5) | 145.3 (120.5 to 165.1) |
| 4 | 43.5 (42.7 to 44.6) | 43.3 (42.9 to 44.6) | 44.3 (42.7 to 45.0) | 44.0 (42.7 to 44.4) | 60.5 (59.1 to 67.9) |

- **What decides SYSCALL compared register by register** at each of 52 million entries into translated code: 34 cycles to 12 in a loop (Xeon
  6975P-C). No gain in a boot. `work/4837-learn-calls`.
- **A miss that goes on right behind its call** once its entry is there, without the stub's second look: 87 ns to 74 for a miss with a walk
  (Xeon 8573C). A boot has 20 million, so 0.25 s by arithmetic, and no gain could be measured. `work/4837-hand-over`. Rust called from the stub,
  so that the block isn't left at all, would save part of the same, and needs a second `&mut Area` and a way for a panic across assembly.
  Not booted.
- **`iretq`, `cld` and `std` without the interpreter:** 0.7 million fewer interpreted instructions of 17 million. No gain in a boot.
  `work/4837-iretq`.
- **The outer entry right before the block**, so that it goes on without a jump: 0.2 to 1.3 cycles less for a link from another page (Xeon
  6975P-C and EPYC 9V45), and 4 to 9 bytes more a block. The cache's records, and copies of blocks, would have to tell a block's first byte
  from its start. Not booted. `work/x86-links-fall-final`.
- **A second table twice as large** (2,048 sets of 4): about 20% fewer misses in a model of a boot's accesses. But loads scattered over 2,048
  pages went from 72 to 83 cycles (EPYC 9V74), and a flush of everything from 10,400 to 18,700 (EPYC 7763). Not booted. So it grows only for a
  guest that needs it ("A miss", above).
  `work/x86-links-ways-final`.
- **A jump cache index that mixes in higher address bits**, so that fewer addresses take each other's place: 1.2 to 1.5 cycles more for a hit
  (EPYC 7763), and in a count of a boot 0.9 million lookups that found another address instead of 7.0 million. API 36 with 4 vCPUs on a Xeon
  6975P-C, four alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51848914956, 2026-12-25): the first boot took 70.7 s (70.0 to 72.5)
  against 72.0 (71.2 to 72.7), the second 36.6 (36.5 to 37.7) against 37.2 (36.3 to 38.0). That is inside the spread, and starting programs
  took as long. `work/4837-jump-index`.
- **Regions emptied while the vCPUs run**, where an eviction stops them all: no gain in a boot. API 36 to completed on an EPYC 9V74, five alternated
  rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51857899337, 2026-12-25): with 4 vCPUs 47.0 s (46.7 to 47.8) against 47.1 (46.4 to 48.0), with 1 vCPU 77.6
  (75.9 to 78.8) against 77.8 (76.4 to 80.4). The stops it saves take all vCPUs together 0.12 s. But a region has to be cleared out sooner, 20 blocks in
  one hold of the lock in place of 8, and the vCPUs waited 7.1 s for the lock in place of 5.6. Not booted again since links that have to wait take no
  lock, and never with more than 4 vCPUs, where stopping them all may cost more. It is 260 lines more in the sources and 370 in tests and models. A split lock needs a way to stop everybody anyway. `work/4840-evict`.
- **A chunk of 64 KiB for each vCPU's new code**, filled without the cache's lock: a boot with 4 vCPUs gained 3%, and one with 1 vCPU lost 3%. API 36
  to completed on an EPYC 9V74, five alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51857899337, 2026-12-25): with 4 vCPUs 45.6 s (45.0 to
  46.1) against 47.0 (46.7 to 47.8), with 1 vCPU 79.9 (79.7 to 83.2) against 77.6 (75.9 to 78.8). An EPYC 7763 and a Xeon 8573C showed the same two
  signs. Most of the gain isn't the lock but where the code is. On an EPYC 7763 with 4 vCPUs (run 51863034736, five rounds) the chunks took 49.4 s,
  chunks written under the lock 50.3, and one place for all 51.9. That two vCPUs' code shares cache lines is not why: another's code from the next
  line on took 51.9 too. It is 335 lines more in the sources and 660 in tests and models, for records that no longer come in the order of their addresses. `work/4838-chunks`.
- **One block of user code for all addresses of its page** (a shared block), where the page's code turns up at a second address, as libraries do in
  each program that adb starts: programs start faster than with anything else tried, and boots with 1 vCPU got slower on AMD. The block's own
  address is a word in the vCPU's area, it has links only inside its page, and one run in 512 asks for a block of its address. API 36 to completed,
  four alternated rounds, 2026-12-26, against four places in the jump cache alone:

  | | EPYC 9V74 (run 51899397298) | Xeon 6975P-C (run 51899392832) |
  | --- | --- | --- |
  | First boot, 1 vCPU, s | 133.7 (128.4 to 137.1) to 155.5 (140.7 to 166.2) | 105.2 (103.3 to 113.1) to 105.0 (102.0 to 113.3) |
  | First boot, 4 vCPUs, s | 71.1 (70.1 to 71.9) to 68.7 (67.4 to 71.1) | 63.4 (62.2 to 65.1) to 59.7 (58.9 to 60.7) |
  | `echo` through adb, 4 vCPUs, ms | 68 to 48 | 63 to 40 |

  On an EPYC 7763 the same build took 143.5 s (140.6 to 148.9) with sharing off and 153.7 (153.7 to 159.2) with it on, 1 vCPU, three rounds under
  `perf` (run 51921415808). A boot makes half the blocks, and what that saves goes on lookups. The rest is in translated code itself: 77.1 s of
  the vCPU's time without and 83.4 with, the means of three first boots on an EPYC 9V45 (run 51926738617). Why isn't known: 1 in 100 block runs is a
  shared one. `work/4837-shared-blocks`.
- **Links in a checked boot**, once a block's first N runs were compared (`EMU_X86_CHECK=N` links nothing): a first boot of API 36 with N=3 and 4
  vCPUs took 715 s (663 to 737) in place of 3,792 (3,632 to 4,091), three alternated rounds on a Xeon at 3.60 GHz, a cloud VM, 2026-12-26. But it
  compared 4.76 runs for each block made in place of 5.08, 93.7%, and the rule fixed before the run asked for 95%. Neither found a mismatch.
  A higher N with links wasn't tried. `work/4837-check-links`.
- **A larger code cache.** Evictions are the largest reason why blocks are translated again. A first boot of API 36 with 4 vCPUs made 3.27 million
  for 1.51 million places in the guest's memory (counted, one boot, EPYC 7763, with user code at several addresses in shared blocks, run
  51888021550):

  | Why a block was made | Blocks | |
  | --- | --- | --- |
  | The first at its place | 1,507,924 | 46.1% |
  | Evicted, and needed again: by the same key | 902,607 | 27.6% |
  | by another key | 108,335 | 3.3% |
  | One for its address, beside a shared one | 347,950 | 10.6% |
  | At another address, without a shared one | 251,807 | 7.7% |
  | A shared one, beside one for an address | 142,632 | 4.4% |
  | In another mode | 6,213 | 0.2% |
  | A store took the last one away | 2,409 | 0.1% |
  | The place has other bytes now | 1,444 | 0.04% |

  All of them, each made once a key, are 845 MiB, so 1 GiB evicts nothing. That saves 0.90 million translations of 6.8 µs, 2.1 s of the boot's
  100 by arithmetic. Booted before blocks were shared, four alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51862017687, 2026-12-25), it
  gained nothing outside the spread: with 4 vCPUs 94.3 s (94.0 to 95.4) with 256 MiB and 93.5 (91.7 to 94.4) with 1 GiB (EPYC 7763), with one
  172.5 (166.6 to 175.3) and 167.0 (160.3 to 183.0) (Xeon 8370C). At the end of the boot all processes together had 3.9 GB in place of 2.7
  (proportional set).
  Apps gain more than boots. API 36 with 4 vCPUs, 512 MiB against 256, 6 alternated rounds on each of two hosts, geometric means with their 95%
  intervals (run 52695589319, 2026-12-30):

  | | EPYC 9V74 | EPYC 7763 |
  | --- | --- | --- |
  | a cold start of Settings | 0.906 (0.887 to 0.926) | 0.897 (0.882 to 0.912) |
  | cold starts of three apps in turn | 0.823 (0.790 to 0.856) | 0.850 (0.841 to 0.861) |
  | first boot | 0.992 (0.978 to 1.007) | 0.982 (0.962 to 1.003) |
  | `emu`'s memory (proportional set) | 3,102 to 3,534 MiB | 3,055 to 3,510 MiB |

  The limit set before the run was 0.90 for Settings on both hosts, and one missed it. The three apps had none. simee's owner took 512 MiB as the
  default for what the apps gain (2026-12-30). 1 GiB gave 0.872 for Settings and
  took 1.45 times the memory (run 52686206440, an EPYC 7763, 4 rounds).
- **Jump caches emptied less often.** For every 500 retired blocks each vCPU empties all of its jump caches (`TELL`), some 300 times in a cold start of
  Settings, and half of that start's 1.05 million lookups are for addresses that were there before (counted, Xeon 6975P-C, run 52717882285).
  Yet once for 4,000 blocks gave 0.986 (0.974 to 0.998) and 0.998 (0.957 to 1.041) of the time for cold starts of Settings and three apps, and
  once a region 0.996 and 0.994, where the limit was 0.98 (two hosts with an EPYC 7763, 5 alternated rounds, run 52720462638, 2026-12-30). Boots, swipes
  and starts of `true` stayed within 2%.
- **The seldom-used paths at a cold end of the region**, so that the in-line code of blocks lies closer together: counted, not built. In a first boot
  of API 36 with 4 vCPUs (3.88 million blocks, EPYC 7763, run 51891635028, 2026-12-25), 90% of the fetches come from 402,000 cache lines. They still
  need 402,000 if the entry for other pages stays in line, and 335,000 (17% fewer) if it moves away too. A model of the caches gives 0 to 1% fewer L1I
  misses and 0 to 4% fewer L2 misses. The cache's records, point tables and removal would have to take a block as two ranges.
- **Each vCPU's thread on a hardware thread of its own:** nothing gained, nothing built. API 36 with 4 vCPUs takes 36.1 s free and 36.4 s pinned on
  a Xeon 6975P-C, and 52.3 s and 53.0 s on an EPYC 7763 (means of seven alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10`, run 51906745775,
  2026-12-26). Translated code misses the L2 as often (3.17 and 3.16 billion, run 51902678521): a boot moves a vCPU to another hardware thread only
  about 3,800 times.
- **MXCSR always loaded at an entry**, not only when it isn't there already: neither built nor measured in a boot.

### Interrupts

Every link that goes backward or leaves the page, and every indirect jump, polls one word. Between polls, guest
addresses only go up inside one page, so **at most 4,096 guest instructions run before an interrupt, stop or
stop-the-world request is seen**. A string instruction polls every page. An access whose page has to be walked for looks too, and
leaves when somebody waits: a page of loads that all miss would take a millisecond. The interpreter comes back after every
instruction, and after 128 elements of a string instruction that go one at a time. A signal would cost 2.5 to 4.8 µs and could land between any two
host instructions; a poll reaches a running thread in 52 to 158 ns (measured).

**How long an interrupt waits**, from another thread's call until that thread sees the handler's first store, for guests that never halt
(`crates/emu-x86soft/tests/delay.rs`, 20,000 interrupts each, three runs on each of two hosted runners, a Xeon Platinum 8573C and an EPYC
9V74, 2026-12-28, run 52379045121). The limits, fixed before the first run: 99.9 % within 1 ms, the longest within 1 ms and the host's own
longest pause, a short loop's median within 1 µs.

| Guest | Median | 99.9 % | Longest |
|---|---|---|---|
| A short loop | 0.83 to 0.93 µs | 7.7 to 12.2 µs | 46 µs |
| A page of loads or `pop rsp` that all miss the TLB | 2.0 to 3.2 µs | 40 to 49 µs | 584 µs |
| A page of locked accesses over two lines | 13 to 15 µs | 61 to 81 µs | 532 µs |
| A page of `nop` that is written before each pass | 3.1 to 3.4 µs | 35 to 64 µs | 552 µs |
| `rep movsb` to the next byte | 17 to 20 µs | 40 to 52 µs | 111 µs |

Before misses looked, `pop rsp` waited up to 0.6 ms in the median and 3.8 ms at most, and `rep movsb` to the next byte 0.3 to 0.4 ms in the median.
These longest waits are of 20,000 interrupts, not a bound. Of 2.4 million on two EPYC 9V74 (2026-12-28, run 52387222275), the page that is
written each time had 11 waits over 0.3 ms, and 104 before a removed block's links were taken back with it (section 4). Five were over 1 ms, the
longest 3.0 ms, as many as before, and none on the same page unwritten. Those were the kernel making a large page of the code cache (section 4) in
the vCPU's own call. In 40 rounds of 20,000 interrupts with an 8 MiB cache (EPYC 7763, 2026-12-29, run 52479714878), all 18 waits over 1 ms and 64
of the 65 over 0.3 ms had such a call in them that took at least half of the wait. Without large pages there was none over 0.3 ms, and one with
the next page made ahead by another thread, as it is now.

With interrupts off, the interrupt request is put aside, and `sti`, `popf` and `iret` raise it again. `cli`, `sti`, `pushfq` and
`popfq` run in generated code; an `sti` or `popfq` that would let a waiting interrupt in leaves for the interpreter instead.

`syscall`, `sysretq` and `swapgs` run there too. What the first two load is worked out when an MSR or control register they depend on changes.
A `sysretq` that loads RFLAGS.TF is the interpreter's, and has its #DB before the user's first instruction. That is measured on AMD's EPYC
7763 and 9V74. For Intel's CPUs, one of which the guest has, it is an assumption, as the manual doesn't say: `emu-x86diff`'s `tests/calls.rs`
fails on the first Intel host that does otherwise.

**An instruction for the interpreter** leaves by a stub that takes its address, so no point is looked up, and what follows it is
entered by the jump cache when that has it.

## 4. The code cache

- **Two mappings** of one `memfd`: writable, and executable. No page is ever both. If `vm.memfd_noexec` forbids it, emu
  says so and names the setting.
- **In large host pages** (#4840): each 2 MiB are made one page by the kernel, in both mappings (`MADV_COLLAPSE`, Linux
  6.1), by a thread of their own when the 2 MiB before them get their first block, since it takes about a millisecond, whatever the host's settings for large pages say. A kernel that refuses leaves small ones. API 36 to completed on an EPYC 7763, ten
  alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51874130590, 2026-12-26), median (range): 50.9 s (50.4 to 52.1) to 49.6 (48.5 to 50.6) with
  4 vCPUs, and 77.7 (75.8 to 80.0) to 75.0 (73.9 to 79.3) with one. Five rounds each before that gave 51.3 to 50.4 and 80.3 to 77.2 (run
  51867730812, EPYC 7763), and 51.9 to 50.4 with 4 vCPUs on top of another change (run 51863034736, EPYC 7763). On an EPYC 9V74 both took 39.3 with
  4 vCPUs, where one also had that other change (run 51866874972). Memory is the same, as a boot fills the cache anyway. Guest RAM has large pages
  already, from `-thp`: with `-thp off` a boot with 4 vCPUs took 52.3 s in place of 51.3 (run 51867730812).
- **512 MiB** by default (`EMU_X86_CODE_CACHE_MB`, 64 to 1024), committed as used, in 16 regions. It was 256 until 2026-12-30; "Tried, and left out" has the comparison. QEMU translated 1.65 million blocks in a boot, about 1 GB
  (software-mode-profile.md section 4). At 266 bytes a block (measured over a libc, 4.0 instructions a block, half of the bytes in line), 256 MiB holds a million.
- **Eviction**: the oldest region, whole. Everything stops, links into it are removed, return stacks and jump caches are
  cleared, and it is reused. No flush of everything. Forgetting its 80,000 blocks takes 17 ms (measured), so that is done
  8 at a time, after every 4th new block, once the newest region is half full, while the vCPUs run (`Cache::retire`). Of the vCPUs that find
  the cache full at the same time, the first evicts, and the others find that somebody has.
- **One lock, held briefly.** Who changes something takes it. Many short holds in a row keep the others out as long as one long hold does, for who
  unlocks and locks again is there before who has to wake up (measured), so the retirement is spread over the new blocks. The vCPUs are told to
  forget once for 500 retired blocks, since that costs each its jump cache. Until then the blocks' pages keep their marks, and a store to one of
  them finds that its page is owed an order, gives it, and waits for who is in translated code, though it removes nothing itself
  (`Removed::has_told`). Shorter holds yet didn't help: 2 blocks after every new one, or in the hold that adds it, made a boot with 4 vCPUs
  no faster than 8 after every 4th.
- **What is only read takes no lock**: a block by its key (a table), and by a host offset its number, its points, whether it is still there, and its
  page's number (`Index`). That one is only added to, for each region: records and points in segments of `OnceLock`, and a count that is stored
  last. A removed block's record stays, marked dead before `removals` changes and before a mark goes. A region is emptied only when nobody is inside.
- **A removed block's own links are taken back with it**, not when its region is emptied. Code that is rewritten each time it runs left a link per
  copy in the list of the block it goes on to: up to 98,280, which took about 0.75 ms to patch in one hold of the lock when that block went.
- **Copies**: a library's code is at another address in each process, and 68 to 78% of the user blocks made on the way to zygote are the same
  code (page of RAM, offset, mode) as a block that lives at another address (counted). `Cache::copy` makes those from that block's bytes:
  the generator lists the fields that depend on the address (`generate_movable`), and the copy gets them for its own, or is refused and
  generated where an encoding would have another length. The result is byte for byte what the generator makes. Nothing is waited for and no guest
  byte is read, since a living block is up to date: its lines are marked as long as it lives, and a store takes the lock and removes it first.
  The block is found and its code read without the lock, as its region isn't emptied while the vCPU is inside; under the lock the vCPU looks
  whether it still lives, moves the code and publishes it. A model in Tear lets others in between, and plants a version that doesn't look.
  They pay where a program starts, whose blocks other processes have already. API 36, four alternated rounds, 2026-12-26, the median with the
  lowest and highest, without copies and with:

  | | EPYC 9V74 (run 51953754805) | Xeon 6973P-C (run 51953749697) |
  | --- | --- | --- |
  | `true`, 50 times in a shell, 1 vCPU, ms | 3261 (3204 to 3355), 2737 (2713 to 2937) | 3627 (3592 to 3660), 3095 (3057 to 3136) |
  | the same, 4 vCPUs, ms | 3007 (2968 to 3113), 2518 (2489 to 2721) | 3335 (3290 to 3409), 2875 (2828 to 2902) |
  | `getprop` through adb, 4 vCPUs, ms | 130 (126 to 137), 113 (109 to 122) | 142 (140 to 143), 124 (122 to 127) |
  | first boot, 1 vCPU, s | 121.3 (117.4 to 127.8), 123.0 (115.5 to 126.2) | 135.0 (128.9 to 138.5), 134.5 (129.8 to 138.6) |
  | first boot, 4 vCPUs, s | 69.2 (68.1 to 72.2), 68.4 (66.1 to 71.8) | 73.8 (73.3 to 74.7), 72.8 (71.9 to 73.3) |
  | memory after the first boot, 4 vCPUs, MB | 2708, 2743 | 2707, 2742 |

  Boots don't tell the two apart, nor does `dex2oat`. Beside patched QEMU (EPYC 7763, 4 vCPUs, 2026-12-25, run 51862017687) `getprop` took 146 ms
  with copies, 173 without and 145 on QEMU, and a first boot 92, 94 and 149 s.

  About half of the blocks made in a boot are copies. Doing all of a copy under the lock boots as fast, but 4 vCPUs then wait 13% longer for the
  lock: 12.7 s against 11.2 s, all vCPUs together, means of 6 boots of each (Intel Xeon 6973P-C, 2026-12-25).
- **A copy brings the blocks that its original leads to** (`Vcpu::copy_ahead`): a link shows that another program went that way. Each would be left
  for, looked up and linked by itself otherwise. The vCPU copies them one by one with `Cache::copy_ways`, the lock taken for each, and theirs after them,
  up to 128, and stops when somebody asks for it. The new links go with those that wait for the next `link_all`. In another page the target is a
  guess, as this address space may have another page there: nobody finds that block, and a link to it arrives where the page's number is compared.
  Main against it, 6 alternated rounds on each of two hosts with an EPYC 9V74 (run 52657339422, 2026-12-29), geometric means with their 95% intervals:

  | | one host | the other |
  | --- | --- | --- |
  | a start of `true` | 0.859 (0.833 to 0.885) | 0.890 (0.824 to 0.960) |
  | a start of `ls` | 0.875 (0.843 to 0.908) | 0.891 (0.849 to 0.935) |
  | first boot, 4 vCPUs | 0.985 (0.960 to 1.011) | 0.983 (0.939 to 1.029) |
  | first boot, 1 vCPU | 1.011 (0.984 to 1.040) | 0.995 (0.936 to 1.058) |

  Boots don't tell the two apart. With 8 blocks instead of 128, or none from other pages, starts gained 5 to 8% (run 52648281907, one host, 3 rounds).
  The same two builds and rounds on three hosts with an Intel CPU (run 52682046744, 2026-12-30):

  | | Xeon 6975P-C | another Xeon 6975P-C | Xeon Platinum 8370C |
  | --- | --- | --- | --- |
  | a start of `true` | 0.843 (0.809 to 0.878) | 0.862 (0.841 to 0.882) | 0.894 (0.802 to 0.997) |
  | a start of `ls` | 0.850 (0.824 to 0.876) | 0.849 (0.818 to 0.880) | 0.850 (0.781 to 0.926) |
  | first boot, 4 vCPUs | 0.984 (0.967 to 1.001) | 0.990 (0.973 to 1.007) | 0.997 (0.973 to 1.021) |
  | first boot, 1 vCPU | 0.974 (0.945 to 1.003) | 0.990 (0.962 to 1.019) | 1.027 (0.965 to 1.093) |

  The limits, set before the run for the first two Intel hosts it got, were 0.95 for `true`, 1.01 for boots with 4 vCPUs and 1.02 with 1: both met them.
  The Xeon Platinum 8370C was a third, and its boots with 1 vCPU were over the limit. Whether that is this CPU or noise, six rounds don't show.
- **One block for all addresses** starts programs faster than copies do, but boots with 1 vCPU got slower with it on AMD: "Tried, and left out"
  has the figures.
- **New code, and links taken away**: a CPU may have old bytes of the code cache, fetched ahead, until it executes a serializing instruction
  (SDM volume 3A, 11.1.3; APM volume 2, 7.6.1). Section 4.1 is how every way to new code has one.
- **Translate at first execution.** Interpreting first would need to win back more than a translation costs, and how
  many blocks run once is unknown. More than half running once, with translation over 5% of boot, would change it.
- Slow paths sit apart from hot code: five bytes for each check, and the return address says which one it was.

### 4.1 Old bytes in a CPU

Every block counts, one in a region that never held code too: blocks begin at multiples of 16, so a CPU that runs one may have fetched the
bytes behind it before the next is stored there. To stop every CPU for each block was 3.6 million `membarrier` calls and 15.8 s in a boot with
4 vCPUs (measured), under the cache's lock. So **a vCPU sees to its own CPU**, on its way into translated code, and only links stop the others.

- **Publish**: store the code, raise `stored` to the block's number (release), then insert the block in the table (release).
- **Enter**, the last thing before translated code: load `serialized`, and go in if it is as the vCPU remembers, the CPU is the one it remembers, and
  nothing is `wanted`. If not: load `stored` (acquire), serialize, and remember the two numbers from before the instruction and the CPU's from after it.
- **Leave**, the first thing after translated code: on another CPU than the remembered one, forget which it was. The vCPU was moved inside, and the first CPU
  hasn't serialized for what it reached since.
- `wanted`: the vCPU found a block that isn't from before the `stored` it remembers, or took an order to forget blocks.
- **Forget**: take the links away, then give the orders, then clear the marks. The order is taken before the vCPU serializes.
- **Link**: whoever comes through a link hasn't looked the target up. So one is made only to a block from before the last time that every CPU
  serialized. Links to newer ones wait in a list of the vCPU's; when it has 64, or one of them was taken 8 times, the vCPU notes the newest block's
  number, raises `serialized`, calls `membarrier(SYNC_CORE)` without the lock, and links what is still there.
  That a link has to wait is said without the lock, from a copy of the number that it goes by. A copy that is behind has a link wait for longer, and one is
  made only after another look, under the lock. In a second boot of API 36 with 4 vCPUs 6.2 of 7.7 million asked for one that had to wait (counted, Xeon
  8573C, run 51896388254). Without the lock for those, boots to completed, in alternated rounds with `EMU_TIMEOUT_MULTIPLIER=10` (2026-12-26), medians
  and ranges: with 4 vCPUs 34.0 s (31.5 to 34.3) against 34.7 (34.3 to 34.8), and 4.1 s in place of 5.7 of waiting for the lock, summed over the vCPUs
  (Xeon 6975P-C, 5 rounds, run 51897172739). With one vCPU no difference: 86.1 s both (80.7 to 91.0, and 81.1 to 95.6; Xeon 8573C, 20 rounds, run
  51899408360), after 53.5 against 52.9 in the first run's 5.

Why a vCPU can't find a block and go in with a `stored` from before it: the block's number is `stored`'s value when it was published, less one. It remembers a
smaller one, so the block isn't from before it.

| Way in | Why its CPU has serialized since the code was stored |
|---|---|
| A block that was looked up | its number |
| The jump cache | filled only by the vCPU, with a block it found: `wanted` from then on |
| The return stack, a landing, a stub | in a block that the vCPU was in, and an order to forget empties the stack |
| Back in after an access that missed, or a poll | the test is on this way too |
| A link | `membarrier` for a thread that was running; `serialized` for one that slept, as it is raised before the call |
| A link that was taken away, fetched before | leads to the old block, which stays until everybody was out; the next poll takes the order |
| A thread on another CPU | outside translated code the CPU's number; inside there is no system call, so it moves by an interrupt or a fault and comes back by `IRET`, which serializes |

- **The CPU's number is read after the instruction.** Moved from A to B between a read and the instruction, a thread would serialize on B and remember A. It
  comes from the thread's `rseq` area, as `sched_getcpu` may be a system call, from which a thread returns without serializing. Without that area it serializes each time.
- **The instruction** is SERIALIZE where the CPU has it, or an IRETQ to the next instruction. CPUID would leave a VM.
- **An assumption**: a kernel that uses FRED returns by ERETU, which orders no more than SYSRET does (SDM volume 3A, 8.4.2.4). AMD has a CPUID bit
  for FRED (APM volume 3), and says nothing about ERETU there or in volume 2. On such a host nothing says that a thread that is moved inside translated
  code serializes.
- **Another assumption**: where the host is a VM, its hypervisor may move a virtual CPU to another physical one. No number in the guest tells. We take it that
  the physical CPU then has nothing old of the code: that the way into a guest serializes, or the hypervisor sees to it. Neither maker says that the way in or
  out serializes what is fetched. AMD calls #VMEXIT serializing only for the write buffer (APM volume 2, 7.5).
- **A third, which nothing rests on while links wait on AMD hosts too**: the APM lets a CPU go to new code without serializing, if one aligned store that leads to it
  comes after the code's stores, since the CPU's fetches see stores in program order (volume 2, 7.6.1). That order is one processor's. For code
  that one vCPU stored and another linked, after it saw it published, the same is our inference. A link made at once on an AMD host would need it. It would also
  need a vCPU that comes out on another CPU, or by a fault, to serialize on its next way in: the Tear model found that, below.
- **A signal's handler** returns by a system call, maybe on another CPU. So it never goes back into translated code: a fault leaves through a stub, as does a `call` that
  found the return stack full, which then goes in again through the test above.

### Code that changes

x86 guests don't say when they write code. Each RAM page has a word of 64 bits, one for each 64-byte line that some
block was translated from. A page with any bit set gets no write tag, so writes to it take the slow path:

- **Before either**, a store that the interpreter makes counts itself in for its page, and out again when it has looked at the bits a second time. No block is published from
  the page meanwhile: its bytes may have been read before the store, which others can see before that second look.
- **No bit under the write**: store, and go on. Data beside code costs a slow store, never an invalidation. The block makes the store
  itself (`Cache::allow_store`): the vCPU writes down which lines it is about to store to, reads the bits, and goes back into its block
  with the page's address and no TLB entry. This is the protocol of a write tag, below, for some lines and one store: a
  translator that sets a bit reads what the vCPUs have written down, and waits as it does for a tag. `rep movs` and `rep stos` look
  their pages up in the TLB, so there they are the interpreter's, a page at a time. Measured: 145 ns (Xeon 8573C, where a miss with a
  walk takes 100) and 117 (Xeon 6975P-C, 82), against 415 ns through the interpreter (EPYC 9V74, where that miss takes 74). The goal was 60 ns, which takes a look at the
  bits in the miss stub. It is gone: a boot to `completed` has 86,000 such stores, with one vCPU or four, 12 ms of 78 s, and the stub's
  look would save 7 of them.
  A bit can outlive its line's blocks while the page has others: only the page's last one takes all bits away. The first store
  to the line then finds nothing to remove, and clears it.
- **A bit under it**: remove every link into the blocks from that line, order every vCPU to forget its jump cache and
  return stack, clear the bit, then store. Each does what it was ordered to, and serializes, on its next way into translated code; the bit
  doesn't wait for that. In that order: a vCPU that finds no bit goes on at once, and must not find the old block in its own tables. A block that wrote its own bytes ends after that instruction. To know, the vCPU
  looks its block up again after every slow store it made from inside one, and after it got a write tag there. What the store
  removed doesn't tell: the block may have been retired before, and nobody watches a retired block's bytes.

**The race that matters** is a vCPU storing to a page while another translates from it for the first time. The store may
have passed its check with the old write tag. So, before the translator reads the first byte of a page:

1. set the page's bits;
2. clear every vCPU's write tags for that page, in both tables and the stack entry (skipped if none was ever given out since the last clear),
   and read which lines the vCPUs have named for a store beside code;
3. wait until every other vCPU has polled, or is outside translated code (skipped if there was no tag to clear and no vCPU has named one of
   these lines);
4. read the bytes.

After 3, any store that saw the old tag, or no bit for its line, has landed: a vCPU makes both kinds only in translated code, and checks again
after each poll. The others are the interpreter's. A second translator of the page does the same while the first still waits: a bit
that is already set doesn't mean that step 3 is over. Once it was, and only a line is new, there are no tags to
clear, but a store beside code may be on its way to that very line, whose bit it didn't find. So the translator looks at the named lines
after every step 1, and if a vCPU has named one of these it does step 3 though there are no tags. The interpreter's
stores need no wait: the translator sets the bit and then reads, and a slow store stores and then reads the bits again, with a fence between in
both, so one of them sees the other. A line written between 4 and publishing the block refuses the block.

**Devices write RAM too**, without a TLB: a page that held code can be
reused for a disk read. `Machine::ram_written` does the same for them, and has to be called before the guest is told
that a transfer finished. `GuestRam::on_write` calls it (section 10). The device's store comes first and the look at the
page's bits second, so `ram_written` starts with a fence, as a slow store has one, and then tests the bits: nearly every call
is a ring entry on a page without code. It may find none because another store has just removed the blocks, and still waits for a vCPU that
is in one. So it waits for every removal that nobody has waited for yet (`Cache::settle`), not only for its own.

**What the manuals ask.** Intel wants a jump or a serializing instruction before a CPU runs what it stored itself, and a serializing one
when it stored through another linear address or another CPU stored (SDM volume 3A, 9.1.3 and 12.6). AMD needs nothing for a CPU's own stores, through
any address, and allows a store inside an aligned 8 bytes under a CPU that runs them (APM volume 2, 7.6.1). A page's bits are by physical
address, and a store that removed blocks returns when nobody is in one, which is more than either asks. It doesn't wait for who is still in a
block that was retired, and that the vCPUs were told to forget, before the store. No guest that serializes can
tell whether the store waited: its serializing instruction ends the block. One that only watches for a flag can.

**What Android does.** ART's JIT writes code through a second mapping of the same memory, then publishes a pointer, and other threads jump through it.
Both orders are safe: code that was never run has no translation, and code that was run is watched. Methods begin at 16 bytes and
the allocator keeps its sizes between them, so a new method is mostly stores beside code, and sometimes to a line of its
neighbor's. The kernel changes running code behind an `int3`, through a mapping of its own. A page that is used again is the one case where one write
of the guest's can take 64 removals, a line at a time; a `rep stos` takes one. It is rare: a boot removes 30,000 blocks in 6,800
stores, about 4.5 µs each with the block's next translation, so 30 ms.

**An app whose hot code is compiled at each start** (API 36 `default`, 2 vCPUs, `EMU_TIMEOUT_MULTIPLIER=10`, a hosted runner with an EPYC 7763, 2026-12-28,
run 52406303661): 100 of 100 cold starts gave the right checksum of 200 methods that two threads run hot, and nothing crashed. ART compiled at
least 3,324 methods in each new process, and at most 1,279 in one of the same app that does nothing. Over the 25 minutes with the boot, both vCPUs
together, stores removed 233 blocks a second in 10 stores, and 1,789 stores a second went beside code, of which translated code made all but 7 itself.
The same test passed 100 of 100 on KVM.

## 5. vCPUs, time and idle

- **One host thread for each vCPU.** An x86 host orders memory as an x86 guest expects, so generated loads and stores need no
  fences. `lock` instructions run as they are, on the host address, inside a cache line. The interpreter has to add what its own
  code doesn't have: a fence after each serializing instruction (`mov cr3`, `invlpg`, `cpuid`), an exchange also for a `cmpxchg` that
  fails, and one host `mov` for each access of 2, 4 or 8 bytes without alignment, which nobody may see in halves inside a line.
- **The only shared state** is the code cache, the pages' code bits and the interrupt mailboxes. TLBs, jump caches, registers and the
  local APIC belong to one thread.
- **Grace and exclusion** (`emu_x86cache::Grace`): each vCPU says when it is in translated code. `wait` returns once
  every other vCPU has been seen outside it or has polled; `exclusive` keeps them out until it is dropped. A vCPU that
  waits counts as outside, so two that wait don't deadlock. Calls to the bus and halts are outside.
- **A locked access over the end of a cache line** never becomes a locked instruction of the host's: that stops every CPU there, and
  Linux may end the process for it (`split_lock_detect=fatal`). Generated code leaves it to the interpreter, whose `Env::update`
  takes an exclusive step and reads and writes plainly, over the end of a page too. All of a guest's own accesses are made between
  `enter` and leaving, so none comes between. A device that writes the same bytes at that moment can. `Counters::split_locks`
  counts them.
- **A poll that finds a request** is the same everywhere, after `enter` too: take the bits, do what they ask, call
  `Inside::point`, and repeat until the word is 0. Who waits pokes once, so bits taken without a `point` could leave it waiting
  for ever. `point` says whether an exclusive step waits, and then the vCPU leaves: a poll isn't enough for that one. And a
  request that came between the swap and `point` is from somebody whose wait that `point` ended, so the vCPU has to see it first.
- **Interrupts.** Each vCPU owns an `emu_lapic::Lapic`. Others leave vectors in an atomic mailbox and set the
  request word; the owner moves them into the local APIC. Each vector has two bits there, one for an edge and one for a level: with one for the
  vector and another for the mode, a level could be taken as an edge, and its I/O APIC would wait for the end for ever. NMI, INIT and startup
  IPIs share one word that keeps their order, as an INIT undoes what came before it. Senders read a small published copy of each APIC's address. No locks.
- **Time.** `rdtsc` is the host's, in line, plus the vCPU's offset: 9.5 to 12 ns (measured), against 1 to 1.8 µs for a
  clock read on the HPET under QEMU (tcg-performance.md). The guest is told the TSC is invariant, only on a host with
  `constant_tsc` and `nonstop_tsc`. Otherwise, or with the guest clock frozen or rated, `rdtsc` calls
  `GuestClock`; switching between the two empties the code cache.
  The board's timers (HPET, PIT, PM timer, RTC) count the same counter. On `CLOCK_MONOTONIC`, which the host's time daemon
  slews, the HPET ran 0.72 and 0.83 ms ahead of the TSC in half a second in 2 of 10 boots; Linux then gave up the TSC for the HPET.
  With the host's clock set 1% fast 12 s into a boot, Linux gave up the TSC in 4 of 4 boots on `CLOCK_MONOTONIC` and in
  0 of 4 on the counter, with 1 and 4 vCPUs (EPYC 9V74, 2026-12-25).
- **Host CPUs whose counters are apart** (`emu-x86run`'s `apart.rs`). In a virtual machine they can be: on GitHub's with an EPYC 7763 or 9V45, by up to
  68 counts, where a word from one CPU to another takes 50 to 100, and by how much changed every 15 to 30 s. A guest that reads its TSC on one
  vCPU and then on another can see it go back there, on KVM too, and Linux then gives the TSC up. So while the counter's rate is measured, for
  20 ms, two threads pass the counter from each CPU to each. Where a word takes longer one way than the other, a read that the guest has ordered
  (`rdtscp`, or `rdtsc` after a fence in its block or first in it) lets 64 counts pass before it takes its value: what the guest knows of
  another vCPU is that much older then. Every other read, and every other host, keeps its code. With the boot vCPU set 100 counts ahead, Linux found
  a warp in 30 of 30 boots without the wait and in 0 of 30 with it (EPYC 9V74 and 9V45, Xeon 8370C). `rdtscp` takes 57 ns in place of 19 on the
  9V74. A boot of API 36 with 4 vCPUs has 1.95 million ordered reads, so 0.09 s more of the 155 s its vCPUs are busy (2026-12-25). What is left:
  - It is only found out at the start. A host whose CPUs agree then and drift apart later isn't noticed, and its guest can see time go back. So
    the wait comes on where two CPUs are uneven by 20 counts or more, also where no word was near nothing yet: on two of three EPYC 9V45 the
    difference moved while they ran, once from a pair that looked safe to 13 counts below nothing.
  - 64 counts and the time a word takes cover about 100. With the boot vCPU 200 ahead, Linux still found a warp in 29 of 30 boots.
  - A busy host is looked at for up to 60 ms, and CPUs of which nothing was found out count as alike.
  - An `lfence` in one block doesn't order a `rdtsc` in the middle of a later one.
  - A vCPU's own time is safe without a wait: moving its thread takes thousands of counts.
  - With more than 16 CPUs, only the threads of each core are compared, and each CPU with the first.
  - Where a word was more than 32 counts faster than nothing, 64 isn't enough, and the guest gets a clock in place of the counter.
- **The timer while the guest runs.** A poll sees the request word and no clock, so somebody else has to ring: one thread
  for the machine sleeps until the earliest expiry of a running vCPU and sets its bit. A halted vCPU keeps its own time.
- **Idle.** `hlt` waits on the request word with a futex, until the local APIC timer's next expiry. No second thread and
  no spinning: the wake costs 7 to 15 µs (measured), and spinning to hide it would cost the idle CPU this exists to
  save. Target: 0.05 host cores idle, against 0.14 to 0.21 for patched QEMU (tcg-performance.md).
- **More vCPUs than CPUs.** A run of `pause` in one loop gives up the CPU after 64 rounds. On KVM, the
  paravirtual TLB flush made a protection change over 150 times faster there ([kvm-paravirt.md](../research/kvm-paravirt.md));
  offering the guest the same comes after the first boot.
- **Where a vCPU's time went** (`Counters::spent`, in the line `emu -verbose` ends with): halts, CPUs given up, and each kind of
  wait (a grace period, an exclusive step, another's exclusive step, the cache's lock, `membarrier`) with how often. A wait that is over
  at once reads no clock and isn't counted. With `EMU_X86_COUNT=1` also translated code, translating, the interpreter, the devices and
  all of a loop around a `pause`: that reads the clock twice for each way into translated code and each interpreted instruction. The
  rest is one number.

## 6. The CPU the guest sees

x86-64-v2 (`emu_x86dec::Model::ANDROID`), which is what Android's ABI requires.

| Offered | Why |
|---|---|
| PCID, INVPCID, PGE, 1 GiB pages, NX | fewer entries dropped, shorter walks |
| SMEP, SMAP | SMAP is what separates the kernel's table from the user's |
| FSGSBASE, x2APIC, TSC deadline, invariant TSC | cheaper switches, timers and clocks |
| SHA, AES and PCLMULQDQ, where the host has all three | with SHA and AES a first boot takes half the instructions: 88 billion instead of 179 ([x86-coverage.md](../research/x86-coverage.md)). PCLMULQDQ comes with AES: API 29's kernel (4.14) uses it for AES-GCM whenever there is AES, and without it dies of an invalid opcode early in the boot (#6112). Android 10 still doesn't finish booting there: [android.md](../android.md#api-29-to-33-on-x86-64-linux) |
| RDRAND, RDSEED, each where the host has it | the kernel's random number generator is ready at once. Without them it waits for the timing of interrupts, and init waits for it |
| ERMS, FSRM | the kernel's copies become `rep movsb`, which runs as one `memcpy` for each page |
| `RDCL_NO` and the other "not affected" bits, enhanced IBRS (`IA32_SPEC_CTRL`) | no page-table isolation or retpolines in the guest, which the translator would pay for on every system call |

| Not offered | Why |
|---|---|
| AVX, XSAVE | 256-bit state, VEX forms and XSAVE's layouts, for nothing the ABI needs |
| TSX, MPX, PKU, CET, LAM, UMIP, nested virtualization | nothing on Android needs them, and `emu-x86walk` leaves their paging rules out |
| MWAIT | idle goes through `hlt` |

**The translator is not a security boundary against speculation.** A CPU that guesses past a TLB check can read an address the
check would have refused, emu's own memory included. Architecturally the check holds. Masking every address
would cost cycles on every load; a host that runs untrusted guests should use KVM.

SHA, AES and PCLMULQDQ run as they are. MOVBE and BMI would too, but offering them and PCLMULQDQ as well saved nothing in a
first boot of a newer image and 1.5% in use, so MOVBE and BMI stay out.

**32-bit code is translated where it is a program's** (#6113): compatibility mode, CPL 3, flat CS, SS, DS and ES, alignment checks
off. A block of it differs from a 64-bit one in that `40` to `4F` are `inc` and `dec`, `A0` to `A3` are `mov`s with the accumulator,
the stack moves in slots of 4 bytes, and every address is cut to 32 bits, FS's and GS's base included. It has no access groups.
`arpl`, `pushf`, `popf`, `pop` to memory, a selector's read, a store through CS and `syscall` are the interpreter's there, as is
all 16-bit code, all 32-bit code of the kernel or with other segments, and a block in the last 64 KiB below 4 GiB. Before this,
API 30's first boot, most of whose time went to 32-bit programs, took about 650 s on a hosted runner, and about 50 s after.

**Random numbers are the host's and no other.** The interpreter runs the host's instruction once (`emu_x86run::rdrand`, `rdseed`) and gives the
guest its number and its CF, or 0 and a clear CF when there was none: the guest tries again, as on any CPU. A host without the instruction
doesn't offer it. All sizes take a 64-bit number and cut it, as RDSEED's other two forms return 0 for a random number on some Zen 5
CPUs (AMD-SB-7055). Generated code leaves both to the interpreter, as they are rare: 1,264 RDRAND and 56 RDSEED in a boot of API 36 with
4 vCPUs. On a hosted EPYC 9V45 (2026-12-25, second boots, 4 vCPUs, medians of 3 in turns) the kernel's generator is ready 2.48 s after
launch without the two and 0.37 s with them, and init starts zygote at 13.64 and 12.09 s.

## 7. The interpreter, the generator and the truth

**They don't share a definition of semantics.** They share the decoder, and nothing else that says what an instruction does.

- The interpreter is plain Rust, builds on every host, and handles every instruction in the coverage list. The generator mostly re-encodes the
  guest's own instruction with other operands: its semantics are the host CPU. A shared description would add a language to
  design, and would make one mistake in both.
- Vector and x87 instructions are the exception. On an x86-64 host the interpreter runs each on the CPU, in a stub with fixed
  operands. Writing 80-bit and packed arithmetic in Rust would be the largest part of the interpreter and its least
  checked. On another host they are `Unsupported`, and their tests don't run.
- **Three answers**: `emu-x86diff` makes a state and up to 8 instructions, and runs them in the interpreter, in generated
  code, and on the CPU through `emu-kvm`. It compares registers, memory, faults and the flags the manual defines, and
  shrinks what differs. **A random number may differ too**: of RDRAND and RDSEED it compares everything but the number and CF, so the
  other flags, how many bits were written, and what became of the rest of the register; and nothing in a case may use the two.
  The CPU is right, except where KVM emulated the instruction instead of running it; those are marked
  and reported apart. A run also fails when an engine panics, when one gives no answer for a reason that isn't listed, and when
  it covers a form and compares no case of it.
- `EMU_X86_CHECK=1` runs every block twice, interpreted, on a copy of the state with its stores kept aside, and generated,
  and compares them. It finds what random states don't reach. In any build: it takes a kernel to use it on, and a debug
  build is too slow for one. `EMU_X86_CHECK=100` does it for each block's first 100 runs, with which a kernel boots.
  A mismatch ends the vCPU with what tells a stale TLB entry from a wrong block: the block's key, what it is a copy of, what the tables lead to now,
  what each TLB has, and the last invalidations.
  Of one repeated string instruction it checks the first pages only, or a long one would take minutes. A block is checked up to its first
  access to host memory that is mapped for the guest, which the renderer writes to as well, and up to what no two
  runs agree on, a clock or a random number. The counters that `emu` prints at the end have how many runs it compared (`checked`), and
  of how many not the end (`checked_in_part`, and `in_part` by reason). A log without a mismatch says nothing where `checked` is 0.
  The renderer writes to host memory that is mapped for the guest, and may do so between the two runs. So where they differ it follows
  what was read there through the block: that, and what was made of it, may be another value, which counts as compared in part. All else
  still has to agree.
  A CPU may use a page until its `invlpg`, also when another CPU has changed its entry in memory by then. The interpreter and
  generated code don't throw out the same pages, so one alone would find such a change. While blocks are checked a vCPU therefore
  remembers every page until an instruction drops it, for both. One that generated code uses after that is still found.
- `EMU_X86_COUNT=1` has blocks count how they end and what they check, and the machine what it interprets and why:
  `Machine::profile`. "Counted" above means by this, in boots of API 36 to zygote on one vCPU with piece 14's branch merged in.

## 8. The crates

```text
emu-x86dec    decoder (#4832)                         emu-x86walk  page walk, TLB rules (#4835)
emu-lapic     local APIC (#4831)                      emu-x86math  the proved arithmetic
emu-x86cpu    state, modes, CPUID, exceptions         emu-x86interp  the interpreter
emu-x86gen    decoded block to host bytes             emu-x86cache   blocks, links, code pages, grace
emu-x86run    everything unsafe                       emu-x86soft    the machine: threads, interrupts, idle
emu-x86diff   the comparison with a real CPU (not published)
```

| Crate | Depends on | `unsafe` | Builds on | Checked by |
|---|---|---|---|---|
| `emu-x86math` | nothing | no | all | Lean: the TLB check, line masks, displacements, table codecs |
| `emu-x86cpu` | walk | no | all | unit tests; CPUID and mode bits |
| `emu-x86interp` | cpu, dec, walk | no | all | `emu-x86diff` |
| `emu-x86gen` | cpu, dec, math | no | all | bytes decoded again on every host; `emu-x86diff` |
| `emu-x86cache` | cpu, gen, math | no | all | Tear: link, invalidate, evict, grace |
| `emu-x86run` | cpu, dec, gen, cache, walk, math | **yes, only here** | x86-64 Linux | `emu-x86diff`, planted faults |
| `emu-x86soft` | all above, lapic, emu-hvf's `GuestRam` | no | all; `Machine::new` is `Unavailable` off x86-64 Linux | Tear: mailboxes, stop; litmus tests |

`emu-x86run`'s `unsafe`: mapping the cache and the areas, entering generated code, the signal handler, raw guest RAM, and
stubs that run one vector instruction. The generator emits bytes and can't run them, so its tests run on a Mac.

### Interfaces

These are the contract. Piece 1 lands them, so the other pieces can start against this text. A change to one goes through a pull request of its own.

```rust
// ---- emu-x86cpu ----
/// One vCPU's registers. The generator addresses fields by offset, so the layout is C's.
#[repr(C, align(64))]
#[derive(Clone)]
pub struct CpuState {
    /// In encoding order: rax rcx rdx rbx rsp rbp rsi rdi r8 to r15.
    pub gpr: [u64; 16],
    pub rip: u64,
    /// All of RFLAGS.
    pub rflags: u64,
    /// An FXSAVE64 image.
    pub fpu: Fpu,
    /// es cs ss ds fs gs.
    pub seg: [Segment; 6],
    pub ldt: Segment,
    pub tr: Segment,
    pub gdt: Table,
    pub idt: Table,
    pub cr0: u64,
    pub cr2: u64,
    pub cr3: u64,
    pub cr4: u64,
    pub dr: [u64; 8],
    pub msr: Msrs,
    pub blocked: Blocked,
    pub activity: Activity,
}
#[repr(C, align(16))]
#[derive(Clone)]
pub struct Fpu(pub [u8; 512]);
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Segment { pub selector: u16, pub attrs: u16, pub limit: u32, pub base: u64 }
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Table { pub base: u64, pub limit: u16 }
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Msrs {
    pub efer: u64, pub star: u64, pub lstar: u64, pub cstar: u64, pub sfmask: u64, pub kernel_gs_base: u64,
    pub sysenter_cs: u64, pub sysenter_esp: u64, pub sysenter_eip: u64, pub pat: u64, pub tsc_aux: u64,
    /// Added to the host's counter.
    pub tsc_offset: u64,
    /// `IA32_SPEC_CTRL`, for the guest to read back.
    pub spec_ctrl: u64,
}
/// What holds interrupts back for one instruction, or until `iret`.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Blocked { pub after_sti: bool, pub after_mov_ss: bool, pub nmi: bool }
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity { Running, Halted, WaitForSipi, Shutdown }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exception { pub vector: u8, pub code: Option<u32>, /** For CR2. */ pub address: Option<u64> }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event { Exception(Exception), /** `int n`, and the length of the instruction. */ Software(u8, u8), Interrupt(u8), Nmi }
/// Everything besides the bytes that decides what a block's code is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CodeMode(pub u32);
/// The CPUID answers and the instructions that go with them.
#[derive(Clone, Debug)]
pub struct CpuModel { pub leaves: &'static [Leaf], pub physical_bits: u8, pub tsc_hz: Option<u64>, pub sha_aes: bool, pub rdrand: bool, pub rdseed: bool }
#[derive(Clone, Copy, Debug)]
pub struct Leaf { pub leaf: u32, pub subleaf: Option<u32>, pub out: [u32; 4] }

impl CpuState {
    pub fn reset(bsp: bool) -> CpuState;
    pub fn cpl(&self) -> u8;
    pub fn code_mode(&self) -> CodeMode;
    pub fn paging(&self, model: &CpuModel) -> emu_x86walk::Paging;
}
impl CpuModel {
    pub fn android(physical_bits: u8, tsc_hz: Option<u64>) -> CpuModel;
    /// For a host that has both, which `emu_x86run::sha_aes` says. The decoder's model is then `Model::ANDROID_SHA_AES`.
    pub fn with_sha_aes(self) -> CpuModel;
    /// Each for a host that has it: `emu_x86run::has_rdrand` and `has_rdseed`. The decoder's model then has the feature too.
    pub fn with_rdrand(self) -> CpuModel;
    pub fn with_rdseed(self) -> CpuModel;
    pub fn cpuid(&self, leaf: u32, subleaf: u32, cpu: u32, cpus: u32) -> [u32; 4];
}
```

```rust
// ---- emu-x86interp ----
/// What an instruction reaches outside the registers. Addresses are linear. An error leaves memory as it was.
///
/// No other CPU may see part of an aligned access of 1, 2, 4 or 8 bytes (SDM 11.1.1). A longer one is many elements
/// of a string instruction: every aligned 8 bytes in it are copied whole, and at its ends the largest aligned pieces.
pub trait Env {
    /// How many bytes at `at` could be fetched, up to 15 and at least 1.
    fn fetch(&mut self, s: &CpuState, at: u64, into: &mut [u8; 15]) -> Result<usize, Exception>;
    fn read(&mut self, s: &CpuState, at: u64, by: By, into: &mut [u8]) -> Result<(), Exception>;
    fn write(&mut self, s: &CpuState, at: u64, by: By, from: &[u8]) -> Result<(), Exception>;
    /// Reads `size` bytes, stores what `f` returns if anything, as one atomic step when `locked`. Faults as a write
    /// before `f` runs. `f` runs again if another CPU got in between. When `locked` it is a full barrier, also when
    /// `f` returns `None`: a `lock cmpxchg` that doesn't match orders memory like any other (SDM 11.2.2).
    fn update(&mut self, s: &CpuState, at: u64, by: By, size: usize, locked: bool, f: &mut dyn FnMut(u128) -> Option<u128>) -> Result<(), Exception>;
    /// Whether the page at `at` is plain memory that such an access may touch. A string instruction then
    /// reads or writes many elements at once in it, up to the page's end. Where the answer is no, which is always safe,
    /// it makes one access for each element: a device sees them as the guest made them, and a fault is that element's.
    fn plain(&mut self, _s: &CpuState, _at: u64, _write: bool) -> bool { false }
    fn port_read(&mut self, port: u16, into: &mut [u8]);
    fn port_write(&mut self, port: u16, from: &[u8]);
    /// The MSRs that aren't in `CpuState::msr`: the local APIC's and the TSC deadline.
    fn msr_read(&mut self, msr: u32) -> Result<u64, Exception>;
    fn msr_write(&mut self, msr: u32, value: u64) -> Result<(), Exception>;
    fn cr8(&mut self) -> u8;
    fn set_cr8(&mut self, value: u8);
    /// Comes with every load of CR0, CR3 and CR4, `Flush::Nothing` too: a change of CR0.WP or CR4.SMAP is that (section 2).
    fn flush(&mut self, s: &CpuState, what: Flush);
    fn tsc(&mut self) -> u64;
    /// The guest wrote its counter: an armed TSC deadline comes at another time.
    fn set_tsc_offset(&mut self, offset: u64);
    /// One number of the host's RDRAND or RDSEED, or `None` when that has none now. Never from anywhere else.
    fn random(&mut self, from: Random) -> Option<u64>;
    fn cpuid(&mut self, leaf: u32, subleaf: u32) -> [u32; 4];
    /// Runs one SSE, MMX or x87 instruction on `s.fpu` and `s.gpr`. `memory` is its operand, read
    /// before and written after by the caller.
    fn vector(&mut self, s: &mut CpuState, insn: &Insn, memory: Option<&mut [u8]>) -> Result<(), Exception>;
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step { Next, /** A string instruction with more to do; RIP hasn't moved. */ Repeat, Halt, /** Nothing ran: this CPU doesn't have it. */ Unsupported }
/// Why a CPU can't go on: a fault while delivering a double fault, or a task switch or an instruction that isn't built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop { Shutdown, Unsupported }

/// Runs `insn`, which is at RIP. After an error `s` is as before it. A repeated string instruction is the
/// exception: its registers are as after its last whole iteration, its flags as before it, and RIP still on it. With 32-bit
/// addresses in 64-bit code the upper half of RCX, and for `movs` and `stos` of RSI and RDI, is gone even if no iteration ended.
pub fn step<E: Env>(s: &mut CpuState, env: &mut E, insn: &Insn) -> Result<Step, Exception>;
/// Delivers `event` through the IDT, turning faults on the way into the exceptions the manual names.
pub fn deliver<E: Env>(s: &mut CpuState, env: &mut E, event: Event) -> Result<(), Stop>;
```

```rust
// ---- emu-x86gen ----
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Key { pub pc: u64, /** The physical page's address. */ pub frame: u64, pub mode: CodeMode }
/// Host instructions the generator may use besides x86-64-v2.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostCpu { pub bmi2: bool, /** The guest's TSC is the host's plus an offset. */ pub tsc: bool, /** An ordered read of it waits. */ pub waits: bool, /** Blocks count their runs. */ pub count: bool }
/// A block's host code, before it has an address. The fields are private, with getters: only the generator fills one (#5011).
#[derive(Clone, Debug, Default)]
pub struct Unit {
    code: Vec<u8>,
    /// Bytes of guest code it came from, from `Key::pc` on.
    source_len: u16,
    exits: Vec<Exit>,
    /// In order of `host`: from here on, a fault belongs to this guest instruction.
    points: Vec<Point>,
    /// Where links from another page arrive: compares the number of the block's own page, then goes on to its start.
    outer: Option<u32>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit { /** Offset of the 32-bit displacement to patch, a multiple of 4. */ pub at: u32, pub kind: ExitKind, pub target: u64 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitKind { SamePage, OtherPage, Return, Indirect, /** The block for this place without groups. */ Alone }
/// With an exit's number in r10: it is of kind `Alone`.
pub const ALONE_EXIT: u32 = 1 << 30;
pub use emu_x86math::{FlagsAt, Point, Term};
/// The first instruction can't be translated: interpret it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Interpret;

/// Translates from `key.pc`, whose bytes up to the end of the page are `source`.
pub fn generate(host: HostCpu, model: &emu_x86dec::Model, key: &Key, page: Option<u32>, source: &[u8], out: &mut Unit) -> Result<(), Interpret>;
/// Offsets in a vCPU's area that generated code uses.
pub mod area {
    /// The current process's part, first: an instruction names the fields of its TLB's first entry in one byte.
    pub const USER: usize = 0;
    pub const USER_TLB: usize = USER;
    pub const USER_PAGES: usize = USER + 0x4000;
    pub const USER_JUMPS: usize = USER + 0x8000;
    pub const BOTH_TLB: usize = USER + 0x1_8000;
    /// What all processes share.
    pub const SHARED: usize = USER + 0x1_c000;
    pub const STATE: usize = SHARED;
    pub const REQUEST: usize = SHARED + 0x400;
    pub const SAVED_FLAGS: usize = SHARED + 0x808;
    pub const GROUP: usize = SHARED + 0x820;
    pub const GROUPS: usize = 4;
    pub const NOWHERE: u64 = 1 << 62;
    pub const STACK_ENTRY: [usize; 2] = [SHARED + 0x840, SHARED + 0x860];
    pub const KERNEL_TLB: usize = SHARED + 0x1000;
    pub const KERNEL_PAGES: usize = SHARED + 0x5000;
    pub const KERNEL_JUMPS: usize = SHARED + 0x9000;
    pub const LEN: usize = SHARED + 0x1_9000;
}
```

```rust
// ---- emu-x86cache ----
/// The number of a (virtual page, physical page, mode) that holds code. Never 0, never reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageId(pub u32);
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);
/// Which cache something is of. Only a cache makes the next three, and its code memory refuses another's (#5011).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CacheId(/* private */);
/// A published block. `entry` is its offset in the cache. Good until the vCPU that found it polls or leaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Block { /* private, with getters: */ of: CacheId, id: BlockId, entry: u32 }
/// Point the displacement at offset `at` to offset `to`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Patch { /* private, with getters: */ of: CacheId, at: u32, to: u32 }
/// A new block's code.
#[derive(Clone, Copy, Debug)]
pub struct NewCode<'a> { /* private, with getters: */ of: CacheId, id: BlockId, at: u32, code: &'a [u8] }
/// The code's memory and the vCPUs' tables. `write`, `patch` and `forget` are called with the cache's lock held, which keeps them in order.
pub trait Host {
    fn write(&self, new: NewCode<'_>);
    /// Without the lock, beside `patch`.
    fn read(&self, at: u32, into: &mut [u8]);
    fn patch(&self, patch: Patch);
    /// Every CPU that runs code. Without the lock.
    fn serialize(&self);
    /// `cpu` drops its jump cache and return stack before it next runs translated code, and at its next poll.
    fn forget(&self, cpu: usize);
    fn clear_write_tags(&self, cpu: usize, frame: u64);
    fn poke(&self, cpu: usize);
}
/// How many evictions there had been.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Evictions(u32);
pub enum Refused {
    /// The bytes may have changed, or the page's number has: translate again.
    Changed,
    /// `evict` first, with this.
    Full(Evictions),
    /// Interpret.
    Broken,
}
pub enum Copied {
    Block(Block),
    /// No such block, or no room: translate.
    Nothing,
    /// Its code has another form at this address: translate.
    Unfit,
}
/// Which blocks exist, where, and what links to what. Holds no code and touches none. Every method may be called
/// from any thread.
pub struct Cache { /* private */ }
impl Cache {
    pub fn new(bytes: u32, ram_pages: usize, cpus: usize) -> Option<Cache>;
    /// A page without blocks may have another number the next time.
    pub fn page(&self, key: &Key) -> Option<PageId>;
    pub fn find(&self, inside: &Inside<'_>, key: &Key) -> Option<Block>;
    /// A translation: `watch(..).clear(..).wait(..)` gives the `Source` that `publish` asks for. Read the bytes once there is one.
    /// Panics without a line, or when `frame` isn't a page's address.
    pub fn watch(&self, frame: u64, lines: u64) -> Watched;
    /// `page` is the number that `unit` compares at its outer entry. With `moves` it can be copied to other addresses.
    pub fn publish(&self, source: &Source, key: &Key, page: Option<PageId>, unit: &Unit, moves: Option<&Moves>, host: &dyn Host) -> Result<BlockId, Refused>;
    /// For a block that goes on in the next page: that page and its number. It can't be copied.
    pub fn publish_across(&self, source: &Source, key: &Key, page: Option<PageId>, next: (&Key, PageId), unit: &Unit, host: &dyn Host) -> Result<BlockId, Refused>;
    /// Copies a living block of the same guest code from another virtual address to `key`'s.
    pub fn copy(&self, inside: &Inside<'_>, key: &Key, host: &dyn Host) -> Copied;
    /// And adds to `ways` which exits of the original are linked, and the keys that the copy's own lead to.
    pub fn copy_ways(&self, inside: &Inside<'_>, key: &Key, host: &dyn Host, ways: &mut Vec<Way>) -> Copied;
    /// The lines of the page that hold code.
    pub fn watched(&self, frame: u64) -> u64;
    /// `insert` gives a TLB entry a write tag. False: the page holds code, take the tag away again. A tag is checked and used only
    /// between `enter` and the next `point` or leave.
    pub fn allow_writes(&self, frame: u64, insert: impl FnOnce()) -> bool;
    pub fn link(&self, link: Link, host: &dyn Host) -> Linked;
    pub fn link_all(&self, links: &[Link], host: &dyn Host) -> usize;
    /// Every store that isn't made through a write tag. Forgets the blocks translated from those bytes. A vCPU that made it from
    /// inside a block goes on there only if `find` still has the block.
    pub fn store<T>(&self, at: u64, len: u64, host: &dyn Host, write: impl FnOnce() -> T) -> (T, Removed);
    pub fn written(&self, frame: u64, lines: u64, host: &dyn Host) -> Removed;
    /// Forgets up to `most` blocks of the region that goes next, so that `evict` stops everyone for less time.
    pub fn retire(&self, most: usize, host: &dyn Host) -> usize;
    /// Whether `find` still has the block whose code holds a host offset.
    pub fn still_has(&self, inside: &Inside<'_>, host: u32) -> bool;
    pub fn evictions(&self) -> Evictions;
    /// Empties the oldest region. Nothing, if there was another eviction since `seen`.
    pub fn evict(&self, stopped: &Exclusive<'_>, seen: Evictions, host: &dyn Host) -> Removed;
    /// The guest instruction and flags at a host offset.
    pub fn point(&self, inside: &Inside<'_>, host: u32) -> Option<(Key, Point)>;
}
impl Watched { pub fn clear<'a>(self, cache: &Cache, grace: &'a Grace, cpu: Option<usize>, host: &dyn Host) -> Settling<'a>; }
impl<'a> Settling<'a> {
    pub fn wait(self, cache: &Cache, host: &dyn Host) -> Source;
    /// The same without waiting or poking: the caller pokes `left`, once.
    pub fn done(self, cache: &Cache) -> Result<Source, Settling<'a>>;
    pub fn left(&self) -> impl Iterator<Item = usize>;
}
/// Blocks that are gone. Once `start(..).wait(..)` returns, no vCPU is in one or gets into one.
impl Removed { pub fn gone(&self) -> &[Range<u32>]; pub fn start<'a>(&self, grace: &'a Grace, cpu: Option<usize>) -> Waiting<'a>; }
/// Which vCPUs are in translated code.
pub struct Grace { /* private */ }
impl Grace {
    pub fn new(cpus: usize) -> Grace;
    /// `None` when an exclusive step waits: `park`, and try again. Dropping `Inside` leaves. Then look at the request word.
    pub fn enter(&self, cpu: usize) -> Option<Inside<'_>>;
    pub fn park(&self, cpu: usize);
    /// Notes who is in translated code now. `cpu` is the caller's own, which is outside.
    pub fn start(&self, cpu: Option<usize>) -> Waiting<'_>;
    /// `start(cpu).wait(poke)`: returns when every other vCPU has been outside, or polled, since the call. `poke` sets a vCPU's
    /// request word, once for each that is waited for.
    pub fn wait(&self, cpu: Option<usize>, poke: &dyn Fn(usize));
    pub fn exclusive(&self, cpu: Option<usize>, poke: &dyn Fn(usize)) -> Exclusive<'_>;
}
/// The vCPUs that were in translated code, and haven't polled or left since.
pub struct Waiting<'a> { /* private */ }
impl Waiting<'_> {
    pub fn wait(self, poke: &dyn Fn(usize));
    /// Whether it is over, without waiting or poking: the caller pokes `left`, once.
    pub fn done(&mut self) -> bool;
    pub fn left(&self) -> impl Iterator<Item = usize>;
}
#[must_use]
pub enum Polled { /** Look at the request word again. */ GoOn, /** An exclusive step waits: drop `Inside`. */ Leave }
impl Inside<'_> {
    pub fn cpu(&self) -> usize;
    /// The vCPU took its request bits and did what they ask. Repeat until the word is 0.
    pub fn point(&self) -> Polled;
}
```

```rust
// ---- emu-x86run ----
#[derive(Debug, thiserror::Error)]
pub enum Error { #[error("{0}")] Unavailable(String), #[error("{0}: {1}")] Os(&'static str, std::io::Error) }
/// The code cache's memory: written through one mapping, run through another.
pub struct CodeMemory { /* private */ }
impl CodeMemory {
    /// For the code of one cache, which has no other.
    pub fn for_cache(cache: &Cache) -> Result<CodeMemory, Error>;
    pub fn write_block(&self, new: NewCode<'_>);
    pub fn patch(&self, p: Patch);
    /// Returns when no thread can still run what was there before.
    pub fn serialize(&self);
}
/// Guest physical memory as the TLB sees it: RAM, and host memory mapped since.
pub struct Memory { /* private */ }
/// One vCPU's area and its views. Belongs to one thread, except through `remote`.
pub struct Area { /* private */ }
/// What other threads may do to a vCPU.
#[derive(Clone)]
pub struct Remote { /* private */ }
impl Remote {
    /// Sets bits in the request word and wakes the vCPU if it waits.
    pub fn request(&self, bits: u32);
    pub fn clear_write_tags(&self, frame: u64);
}
impl Area {
    /// For blocks generated for this model. An error where the host lacks some of it.
    pub fn new(offered: &Model) -> Result<Area, Error>;
    pub fn remote(&self) -> Remote;
    pub fn state(&mut self) -> &mut CpuState;
    /// Makes `pcid`'s view current.
    pub fn select(&mut self, pcid: u16);
    pub fn insert(&mut self, entry: Entry, host: HostPage, writable: bool);
    pub fn flush(&mut self, what: Flush);
    pub fn set_page(&mut self, va: u64, id: PageId);
    pub fn set_jump(&mut self, va: u64, block: Block);
    pub fn reset_returns(&mut self);
    /// Waits until a request bit is set or `until`.
    pub fn wait(&mut self, until: Option<std::time::Instant>);
    /// Runs from `at` until generated code needs something. `state` is exact when it returns.
    pub fn run(&mut self, code: &CodeMemory, memory: &Memory, at: Block) -> Left;
}
/// A page of guest memory's place in the host; only `Memory` makes one.
#[derive(Clone, Copy, Debug)]
pub struct HostPage(usize);
/// Why generated code stopped. RIP is the instruction to go on with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Left {
    /// No TLB entry allows this access, by the instruction at RIP. If the page tables don't either, the interpreter runs the
    /// instruction: something else may be its first fault.
    Miss { va: u64, access: Access },
    /// RIP has no block yet, or this exit isn't linked to it.
    NoBlock { from: Option<(BlockId, u16)> },
    /// A group's check can't pass: RIP goes on in its block without groups, to which this exit isn't linked.
    Alone { from: Option<(BlockId, u16)> },
    Request,
    Interpret,
    /// A host fault that is the guest's.
    Exception(Exception),
}
```

```rust
// ---- emu-x86soft ----
/// The machine around the CPUs. Called on a vCPU's thread, which counts as out of the guest meanwhile.
pub trait Board: Send + Sync {
    fn mmio_read(&self, cpu: usize, at: u64, into: &mut [u8]);
    fn mmio_write(&self, cpu: usize, at: u64, from: &[u8]);
    fn port_read(&self, cpu: usize, port: u16, into: &mut [u8]);
    fn port_write(&self, cpu: usize, port: u16, from: &[u8]);
    /// The guest ended a level-triggered interrupt.
    fn eoi(&self, vector: u8);
}
pub trait Clock: Send + Sync {
    /// The guest's counter, when it isn't the host's plus an offset.
    fn now(&self) -> Option<u64>;
}
/// `Interpret` runs on every host, for comparison and where there is no generator.
pub enum Engine { Translate, Interpret }
pub struct Config { pub cpus: usize, pub ram: Arc<GuestRam>, pub model: CpuModel, pub engine: Engine, pub code_cache: u32, pub clock: Arc<dyn Clock> }
/// An interrupt message from an I/O APIC or an MSI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message { pub vector: u8, pub dest: u8, pub logical: bool, pub delivery: u8, pub level: bool }
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End { Stopped, /** A triple fault, with the registers. */ Shutdown(String) }
/// The CPU to offer a guest here: with the SHA, AES and PCLMULQDQ instructions where the host has them.
pub fn host_model(physical_bits: u8) -> CpuModel;
pub struct Machine { /* private */ }
impl Machine {
    pub fn new(config: Config) -> Result<Arc<Machine>, Error>;
    /// Where the boot CPU starts. The others wait for a startup IPI. An error once it runs.
    pub fn set_boot_state(&self, state: CpuState) -> Result<(), Error>;
    /// Runs one vCPU on the calling thread until `stop` or a triple fault.
    pub fn run(&self, cpu: usize, board: &dyn Board) -> Result<End, Error>;
    /// Whether a vCPU takes it: an I/O APIC sets Remote IRR only then.
    pub fn interrupt(&self, message: Message) -> bool;
    pub fn stop(&self);
    /// A device wrote guest RAM. Before the guest can learn that it did.
    pub fn ram_written(&self, at: u64, len: u64);
    /// Keeps `owner`, which keeps the memory mapped (`emu_hvf::HostMemory`), until `unmap_host`.
    pub fn map_host(&self, owner: Arc<dyn HostMemory>, at: u64) -> Result<(), Error>;
    /// No vCPU reaches the range once this returns.
    pub fn unmap_host(&self, at: u64, len: u64) -> Result<(), Error>;
    pub fn counters(&self, cpu: usize) -> Counters;
    /// What `EMU_X86_COUNT=1` counted, as text, once the vCPU has ended.
    pub fn profile(&self, cpu: usize) -> String;
}
/// Counted always: each is one add on a slow path.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counters {
    pub tlb_misses: u64, pub walks: u64, pub blocks: u64, pub refused: u64, pub lookups: u64, pub entries: u64, pub interpreted: u64,
    pub polls_taken: u64, pub invalidated: u64, pub watched_writes: u64, pub return_misses: u64, pub evictions: u64, pub split_locks: u64,
    pub spent: Spent,
}
```

### What is proved, and what is modeled

- **Lean** (`emu-x86math`): the TLB check passes exactly when the whole access lies in the tagged page; a line mask covers exactly
  the lines a range touches; a displacement reaches its target or is refused; the point table's encoding reads back.
  Not that the instructions the generator emits compute `emu_x86math::check`: a test on a real CPU does that.
- **Tear**: link, unlink, write, evict and run on 3 vCPUs (no jump lands in freed code; after a store to code and grace, no vCPU enters
  the old block); grace and exclusion (nobody waits for ever for vCPUs that answer their requests, nobody runs during an
  exclusive step); the mailbox and `hlt` (no lost wake). `x86-serialize-*` has the rules of section 4.1, with host CPUs that keep old code until they
  serialize and threads that move between them: no vCPU gets to code that is newer than its CPU's last serializing instruction. Leaving out any one of
  16 parts of the rules is found. The runtime's side is a copy there, a load or a store at a time, so a change to `CodeMemory::entering`, `left` or
  `Area::obey` changes the model too. `tear/x86-serialize.py` tries every order of steps of a smaller form. Not modeled: the three assumptions, and memory orderings.
- **A real CPU**: `crates/emu-x86run/tests/serialize.rs` leaves the same protections out in turn, and counts how often stale code runs. With all of them it never may.
  A zero without them says only that this CPU wasn't caught. It is a copy of the rules as well.
- **Neither**: the generator and `emu-x86run`. The differential tests are all that stands behind them.

## 9. The pieces

Each piece owns its files; none edits another's. "Runner" numbers are from the lab's workflow on the CPU models above, in one job with their
comparison. Where the lab has an arm, the target is that arm plus about 20%, for code that has to do the job rather than show it. The other targets are goals.

| # | Piece (issue) | Files | Needs | Done when | Number to reach |
|---|---|---|---|---|---|
| 1 | Types | `crates/emu-x86cpu/**`, and empty crates with section 8's signatures for the others | walk | every crate builds on all hosts with the signatures above; CPUID and mode tests | none |
| 2 | Interpreter: integer, control flow, strings (#4833) | `crates/emu-x86interp/src/{lib,alu,mov,flow,string,atomic}.rs` | 1, dec | its groups pass piece 3; runs on a Mac | 100 ns an instruction |
| 3 | Comparison with a real CPU (#4834) | `crates/emu-x86diff/**`, `crates/emu-kvm/src/state.rs`, `.github/workflows/x86-diff.yml` | 1, dec | finds a planted wrong flag; 10,000 cases a form nightly | 20,000 cases a second |
| 4 | Host runtime (#4836) | `crates/emu-x86run/src/{lib,code,area,enter,fault,ram}.rs` | 1 | runs hand-written blocks: miss, poll, `div` by zero and misaligned `movaps` each return the exact state | in and out 40 cycles; view switch 50 cycles |
| 5 | Generator: registers, flags, integer, memory (#4836) | `crates/emu-x86gen/src/{lib,emit,regs,flags,mem,alu,flow}.rs` | 1, dec | golden bytes on every host; piece 3 passes with generated code once 4 lands | check at most 14 cycles dependent on AMD and 17 on Intel, 0.65 ns independent; 2 µs to translate a block of 10 |
| 6 | Blocks, links, grace (#4837, #4838) | `crates/emu-x86cache/**`, `tear/src/x86cache.rs` | 1 | the Tear models pass and each finds its planted bug | lookup 50 ns with 4 threads |
| 7 | Proved arithmetic | `crates/emu-x86math/**`, `verify/Simee/X86math/**` | none | `scripts/verify.sh` | none |
| 8 | Interpreter: system (#4833) | `crates/emu-x86interp/src/{system,deliver,msr,segment}.rs` | 1, 2's `lib.rs` | piece 3's ring 0 cases: `iret`, `syscall`, faults in delivery | none |
| 9 | SSE, MMX, x87 (#4839) | `crates/emu-x86run/src/vector.rs`, `crates/emu-x86gen/src/vector.rs`, `crates/emu-x86interp/src/vector.rs` | 4, 5 | bit for bit in piece 3, all four rounding modes | a register form costs what it does natively |
| 10 | Machine on one vCPU (#4830, #4835) | `crates/emu-x86soft/src/{lib,vcpu,mmu,irq,time}.rs` | 2, 4, 6, 8, lapic | the interpreter alone reaches the boot probe's line on a bus stub; then with generated code | miss with a walk 60 ns; null system call 150 ns (QEMU: 571 to 674) |
| 11 | Links, returns, groups, counters (#4837) | `crates/emu-x86gen/src/{link,group}.rs`, `crates/emu-x86run/src/link.rs`, `crates/emu-x86soft/src/link.rs` | 5, 6, 10 | finding blocks under 5% of vCPU time in a boot; longest poll gap measured | block exit 1.8 cycles; a return within 10% of the lab's `ret` arm |
| 12 | Several vCPUs (#4840) | `crates/emu-x86soft/src/{smp,mailbox,idle}.rs`, `tear/src/x86smp.rs` | 10, 6 | litmus tests, `mmstress`, the Tear models | IPI to a running vCPU 1 µs; idle 0.05 cores |
| 13 | Code that changes (#4838) | `crates/emu-x86soft/src/smc.rs`, tests in the manner of [tcg-coherence.c](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/scripts/qemu/tcg-coherence.c) | 6, 12 | all seven coherence tests with 0 wrong answers; 100 app launches | a write beside code 150 ns (60 isn't worth another check in the miss stub: section 4) |
| 14 | Behind the seam (#4830) | `crates/emu-vmm/src/hv/soft_x86.rs` and the choice in section 10, by that crate's owner | 10 | the stub test on every host; the boot probe in `linux-x86-boot.yml` without KVM | zygote before uemulator's 12.4 s |
| 15 | Android (#4841) | bench and soak scripts | 9 to 14 | 200 boots, 8 hours, the image matrix, both kinds of link | below |

**Reached with piece 11:** a miss with a walk takes 65 ns instead of 117 on an EPYC 9V74 (57 to 87 on the other CPUs), and a null system call
13 ns instead of 347. Finding blocks takes 6% of a boot, not yet under 5%. The longest poll gap is in section 3,
"Interrupts". The measurements of a block's exit and a return come in a later change.

**Start at once: 1 to 5.** Piece 1 is types only and lands first. 2, 3, 4 and 5 then share no file, and each
has a test that needs none of the others: 3 checks KVM against itself, 4 runs bytes written by hand, 5 compares and
decodes bytes. 6 and 7 need only piece 1, or nothing, and can start as soon as there are people.

### Speed to reach, on the runner of [uemulator.md](../research/uemulator.md)

| | QEMU, patched | uemulator | Must | Aim |
|---|---|---|---|---|
| Launch to zygote | 21.8 s | 12.4 s | under 12.4 s | 8.5 s |
| Shell loop, 100,000 steps | 5.85 s | 1.41 s | under 1.41 s | 1.0 s |
| 4 md5sums at once | 0.82 s | 0.63 s | under 0.63 s | 0.5 s |

QEMU's and uemulator's columns are measured, in one job. "Aim" is a goal, not an estimate. The best estimate there is: in QEMU's boot the guest's own code
took 31% of vCPU time, so removing half of finding blocks, address translation and other work gives 1.5 times
the speed, and removing all of it 2.7 times (#4827). If piece 14 isn't ahead of patched QEMU at zygote, stop and profile before piece 15.

### Where it stands

Against patched QEMU on GitHub's hosted runners, 2026-12-25 and 26, 4 vCPUs, medians of 3 rounds. None of these is a row in
[benchmarks.md](../benchmarks.md), which has a later run on 6 runners, and most of the runs had blocks that are copied, a change merged on 2026-12-26 (#5526).

- **Boots.** API 36 on an EPYC 7763, first and second boot to `sys.boot_completed`: 113 and 57.7 s, against QEMU's 158 and 83.4 s
  ([run 51850924050](https://github.com/auto-mobile-oss/simee/actions/runs/51850924050)).
- **The build before copied blocks**, 5 rounds behind the quiet gate on [hosted runners](https://github.com/auto-mobile-oss/simee/actions/runs/51993431363) (EPYC 7763 and 9V74), and
  all but boots, frames, app starts, idle CPU and memory on a cloud VM (Xeon at 3.6 GHz) too:
  - **Faster:** boots, frames while scrolling and swiping, app starts, file transfers, installs, `dex2oat`, floating point, copying and setting memory, page faults,
    system calls, `mprotect`. Memory and idle CPU are lower.
  - **Slower on both:** code that another process has run before, loaded by a new one at another address (what copied blocks are for; code that nothing has run
    since the boot is faster than in QEMU); random loads in 64 MiB; a bytecode interpreter's step where the operations are close together.
  - **Slower on the EPYC only:** starting programs from `adb shell` (`echo`, `getprop`, `pm`, `dumpsys`), SHA-256 in C, four `md5sum` at once.
- **Crashes:** three in 345 rounds of soak on the API 36 Play Store image, in WebView, in ART's garbage collector in the Google app and in Google Maps;
  none in 401 rounds on KVM beside it ([#5377](https://github.com/auto-mobile-oss/simee/issues/5377)). The soaks of API 36 `default` and Google TV had none.
  The fault that each points to is a race in the guest that KVM has too ([which, and the runs](../android.md#limits-of-simees-own-cpu)). ART's comes more often here because
  the guest is slower. Why the Vulkan driver refuses more binds here isn't known ([#6134](https://github.com/auto-mobile-oss/simee/issues/6134)). API 35 `google_apis_ps16k` loses
  `system_server` in 1 of 18 first boots, and on KVM in 3 of 18, with crashes of the same kind in other programs, so that isn't particular to this CPU
  ([run 51962252818](https://github.com/auto-mobile-oss/simee/actions/runs/51962252818)).
- **Images:** every image of `x86-images.yml` that `emu` accepted on 2026-12-26 boots twice in a row and draws, but for `google_atd`, which draws nothing on KVM either
  ([the table](../android.md#images-tried-on-simees-own-cpu)). On a slow host the car and audio services of Automotive API 34 and 35 can miss time
  limits that `emu` can't change; KVM with its vCPUs slowed misses them too ([#5402](https://github.com/auto-mobile-oss/simee/issues/5402)).

So #4841's "faster on every row" and "no crash" are not reached. The numbers of 6 runners are in
[benchmarks.md](../benchmarks.md#linux-without-kvm-simees-own-x86-64-cpu-and-patched-qemu-4841); six rows are slower.

### A release with a profile

The release's `emu` for Linux x86_64 is compiled with a profile of one first boot of API 36 on this CPU, made anew for each release
(`scripts/release/pgo.sh`, [release.yml](../../.github/workflows/release.yml)). API 36 to completed on a hosted runner with a Xeon 6975P-C, one commit with
and without the profile, second boots, six alternated rounds, `EMU_TIMEOUT_MULTIPLIER=10` (run 51958854562, 2026-12-26), median (range):

| vCPUs | Without | With | vCPU threads' CPU time, mean |
|---|---|---|---|
| 4 | 35.5 s (35.4 to 35.8) | 33.5 s (32.9 to 34.0) | 97.8 s to 92.0 |
| 1 | 60.7 s (58.3 to 64.2) | 55.4 s (54.3 to 58.1) | 60.5 s to 55.2 |

On KVM, where the translator doesn't run, nothing changes: the same two builds take 7.4 s each with 4 vCPUs (7.2 to 7.7 s without the profile, 7.3 to 7.5 with
it), also in six alternated rounds, on a hosted runner with an EPYC 9V45 (run 51984405716, 2026-12-26).

The profile came from the image that was booted, so what another image gains isn't known. `cargo install` builds without one. What didn't run in that boot
(30,054 of 32,947 functions) is compiled as code that seldom runs.

## 10. Choosing between KVM and the translator

- `hv/` picks a backend when emu is built, but on x86_64 Linux it has two. There `Hypervisor` is an enum (`hv/x86.rs`),
  `Kvm(kvm_x86::Hypervisor)` or `Soft(soft_x86::Hypervisor)`, with the methods the machine calls. The machine,
  the board and `Cpus` are the same on both.
- **`-accel` chooses** (`apps/emu/src/software.rs`, #4841): `on` is KVM or an error, `off` is the translator, and `auto` is KVM when
  `/dev/kvm` is usable and the translator when it isn't. emu says which, and why it isn't KVM.
- **QEMU is gone** (#5252); v0.6.0 was the last release with it. `EMU_X86_BOARD=qemu`, or anything in `EMU_QEMU`, ends the start.
  `EMU_X86_BOARD=native` is KVM or an error. A host without KVM that can't run the translator (`emu_x86soft::usable`: its CPU lacks an
  instruction that the guest is offered, or the system won't let a process make code) gets an error with both reasons.
- **`EMU_X86_CPU`** names the CPU for `emu` and the `x86_boot` example, whether or not KVM is usable: `soft` is the
  translator, `interpreter` its interpreter alone. Both contradict `-accel on`, which ends the start. `kvm` is KVM or an error.
- A guest that has started never moves to another CPU. The caller names the CPU to the machine, `x86::android::run_on`
  or `x86::machine::start_with`; `Hypervisor::new` is KVM.

| The seam's | On the translator |
|---|---|
| `new(cpus)`, `map_ram` | `Machine::new` at the first `map_ram`, since `injector` is asked for before `start_vcpus`; `map_host` for the goldfish address space, mapped after it |
| `guest_phys_bits` | the CPU model's: 40, for the graphics window above RAM |
| `interrupt_controller` | `in_hypervisor: true`: the local APIC is the backend's |
| `injector` | `Machine::interrupt`; `route` does nothing, since EOIs come back for every level-triggered vector |
| `start_vcpus` | a thread for each that calls `Machine::run` with a `Board` over `Cpus::{mmio,pio}_{read,write}` |
| `serve_notifies` | a lookup of the address before the bus, ringing the bell on the vCPU's thread |
| `map_memory`, `unmap_memory` | `map_host`, `unmap_host`, with an owner that keeps the memory: a blob's is `BlobWindow`'s own mapping of its descriptor, which goes once `unmap_host` has returned |
| `map_pages` | refused with an error: the renderer's own pages, for a blob it doesn't export, have no owner that keeps them mapped |
| `use_clock`, `use_profiler` | nothing yet: the guest's time is the host's, and nobody samples its CPUs. The console's `clock` changes and `profile start` answer `KO` |
| `ForceExit` | `Machine::stop`: every vCPU sees it at its next poll |

**One addition the seam needs**: devices have to report what they wrote to RAM. `GuestRam` does it, not
`virtio::queue::add_used`: every device's copies go through its methods, so a new device can't forget, and the bytes are
reported before the used index is stored, which goes through them too. `GuestRam::on_write` sets the one listener before the
devices start. Without one, as on KVM, HVF and WHPX, a write costs one more branch. What it doesn't see:

- **The renderer** writes a resource's guest memory through host pointers when the guest asks for a transfer from the host. The
  GPU device reports all of that memory (`GuestRam::wrote_host`) before it answers.
- **The renderer's DMA pointers** (`graphics.rs`) can't be reported. The renderer asks for a guest address, without a length,
  and writes there from its own threads when it likes. So such memory must never hold translated code. The address space
  device's area is a `GuestRam` of its own, and the GPU window isn't RAM, so code there is to be interpreted; `emu-x86soft` still
  translates it, though no API 36 boot runs any. An address in the main RAM gets one to empty memory elsewhere while a
  translator runs (`graphics::dma_pointer`; the renderer doesn't check for a null pointer), and `-verbose` says how often that happened: never, in first and second boots of API 36 to `sys.boot_completed`.
- **Another process**, the peer of a vhost-user or vfio-user device, writes RAM without a word to emu. It can only do that to
  shared memory, where `on_write` is an error and `GuestRam::is_shared` says why: the translator refuses to start.
- **The translator's own writes**, by the interpreter and the page walk, are the guest's. They take the slow store above.

## What isn't known

Riskiest first.

1. **Code size.** 266 bytes a block, 66 for each guest instruction, measured over a libc; 33 of the 66 are in line, the rest is slow paths. The lab's loops fit in the
   instruction cache; Android's million blocks don't. Piece 11 measures front-end stalls in a boot.
2. **How often flags need saving** at a check, poll or link. Piece 5 counts it over #4832's corpus.
3. **Whether a device path that writes RAM is missed.** Section 10 lists those that don't go through `GuestRam`'s methods. A missed
   one runs stale code. In a debug build, each block lookup compares a checksum of the guest's bytes.
4. **Executing a jump while it is patched**: relied on by others, not promised by Intel. Hence the pointer option.
5. **How many blocks run once**, which decides whether interpreting first is worth it.
6. **Processes that map a library at different addresses** each translate it. If that is over a third of translations,
   blocks need position-independent code.
7. **A CPU without BMI2**: the lab had none.

## Sources

Read for this design:

- simee's own measurements, linked above, and the code and issues they name.

To write the pieces from, with permissive code only:

- Intel 64 and IA-32 Architectures Software Developer's Manual, volumes 2 (instructions) and 3 (paging, local APIC, self- and
  cross-modifying code, memory ordering); AMD64 Architecture Programmer's Manual, volumes 2 to 5.
- System V ABI for x86-64; Linux's `membarrier(2)`, `futex(2)`, `sigaction(2)`, `memfd_create(2)`, `madvise(2)` and `arch_prctl(2)` manual pages.
- [iced-x86](https://github.com/icedland/iced) (MIT) for decoding and encoding.

No source of QEMU, KVM, uemulator, Bochs or another GPL or LGPL project was opened for this. Numbers for QEMU and uemulator come from simee's
own runs of them as separate programs. Nobody who works on these crates may read or port their source.
