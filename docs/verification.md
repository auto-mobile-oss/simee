# Verification with Aeneas

simee proves some of its Rust correct with [Aeneas](https://github.com/AeneasVerif/aeneas).
[Charon](https://github.com/AeneasVerif/charon) reads a crate's compiled MIR, Aeneas translates it
into a pure functional model in Lean, and the theorems in `verify/` are about that model. Rust's
type system already rules out memory errors, so the proofs aim at what it does not rule out: a
panic or overflow an input can trigger (a guest can crash the emulator thread), an address or
offset computed wrong (the host reads or writes the wrong bytes), and a loop that never ends.

## What is proved

| Crate | Called from | Proved (`verify/Simee/<Module>/Proofs.lean`) |
|---|---|---|
| `crates/sim-aapframe` | `sim-aap`'s `frame::FrameReader` (where every frame from the phone ends) and `frame::Assembler` (every first frame's announced size and every later frame of a message) | Nothing panics or overflows for any byte the phone sends. `has_total` holds exactly for "first, not last" flags, and `frame_end` calls a frame complete exactly when its header (8 bytes with a total size, 4 without) and payload are buffered, its payload running from `head` to `head + size` inside the buffer. `start` admits a message exactly when it is at most 4 MiB, all unfinished messages stay within 8 MiB together, and the first frame fits it. `more` refuses a frame before its bytes are kept when they would pass the announced size, and completes exactly at that size; `feed_spec`: over a message's frames, the bytes held never pass the announced size, equal what the frames brought, and a message completes only with exactly its size (#4386). |
| `crates/emu-adbframe` | `emu-proto`'s `adb_wire` decoders: every adb message, `shell,v2` packet and `sync:` reply a device sends | Nothing panics or overflows for any byte the device sends, on a 32-bit `usize` too (the website's wasm build). `magic_ok` holds exactly when the magic is the command's complement. `framed` refuses exactly the lengths over the maximum and calls a frame complete exactly when header and payload are buffered, ending at `header + len` inside the buffer, so the decoders' slices never read past it. `sum_byte` adds a byte modulo 2^32, and `checksum_fold`: folding it over a payload gives adb's checksum; `checksum_ok` holds exactly when checking is off or the sums match (#4384). |
| `crates/emu-blockmath` | `emu-sparse`'s `zero_runs` (which runs `compact` punches out of an AVD image) and `emu-ext4`'s formatter, reader and editor (bitmap bits, the editor's block groups and free-block search, every extent tree leaf entry) | Nothing panics or overflows for any image byte or superblock field. `scan_zero_only`: walked over a file's blocks as `zero_runs` walks them, `scan_block` and `close_run` punch only runs of at least 16 blocks, every byte of which is in a block read as all zero. `bit` is byte `i / 8` and mask `2^(i % 8)`, inside a bitmap of `n` bytes for every `i < 8n`, and `bit_injective`: two blocks never share a bit, so setting bits `first..first + n` marks exactly those blocks. `group_span` gives a group that starts where it should, holds at most a group's blocks and ends inside the filesystem, whatever the superblock says. `search_spec`: the free-block search returns a first block whose `n` blocks were all free, inside the group. `leaf_run` accepts a leaf entry only when it is not empty, starts at or after the previous one's end and maps nothing past the filesystem, as the kernel checks, and `leaves_spec`: the runs a walk accepts never overlap. EROFS editing is not covered yet (#4385). |
| `crates/emu-diskmath` | `emu-vmm`'s `disk` (every bounds check, the chunk loops of ephemeral and shadowed disks, hole punching) and `virtio::blk` (request offsets, DISCARD and WRITE_ZEROES segments) | `range_end` accepts a range exactly when all of it lies inside the disk. `dwz_segment` accepts a segment exactly when its flags are allowed, it is no longer than advertised and its sectors (and their bytes) fit, and then returns exactly those bytes, inside the disk's whole sectors. `piece` names a non-empty slice inside one aligned chunk that starts at the cursor, so `chunk[start..start + len]` never panics; `cover_spec`: the chunk loops cover exactly the requested range and end. `aligned_interior` gives block-aligned bounds inside the range, leaving less than a block at each edge, and `None` only when no whole block fits, so a punched hole frees nothing outside the range (#4377). |
| `crates/emu-vsockcredit` | `emu-vmm`'s `virtio::vsock` (the host's send credit, the receive check, the forward count it advertises) | The 32-bit counters wrap and the guest sets `buf_alloc` and `fwd_cnt` to anything, and nothing panics. `tx_credit` is the peer's buffer less the bytes in flight, counted across a wrap, and 0 rather than a wrapped huge credit when the guest claims more in flight than its buffer holds. `send_len` is the least of the credit, the packet limit, what is pending and the guest's room, and `send_keeps_credit`: sending it adds exactly that to what is in flight, which stays within the guest's buffer. `rx_fits` accepts a packet exactly when it fits the buffer advertised to the guest. `forwarded` holds back exactly the bytes still queued and never moves the forward count backwards or past the receive count (#4378). |
| `crates/emu-ioapic` | `emu-vmm`'s `x86::ioapic`, on every hypervisor the x86 machine runs on: each register access, each change of a device's line and each end of interrupt | Nothing panics or overflows for any index, entry or vector the guest writes. `register` names an input exactly for the two indices of one that exists, so the lookup is in bounds. `write_half` changes only the half written, and the guest can't set delivery status or remote IRR. `masked_never_sends`: a masked entry sends nothing, whatever its line does and whichever EOI arrives. `level_sends`, `level_waits` and `level_eoi_resends`: a level input sends when its line rises, not again until the EOI of its own vector, and then exactly when the line is still raised. `edge_sends_once` and `masked_edge_is_kept`: an edge is sent once, and one that arrives while the entry is masked is sent when a write unmasks it. |
| `crates/emu-lapic` | Nothing yet: it is the local APIC of the software CPU (#4827) and of Intel Macs (#242), to sit behind `emu-vmm`'s `x86::inject` | Nothing panics or overflows for any state, offset, MSR, value or time, and every loop ends. `highest_spec`: the search of a 256-bit register finds the highest vector set. `pending_spec`: the vector to deliver is exactly the highest requested one while the APIC is enabled, when its class is above the task priority's and that of everything in service. `acknowledge_spec` and `acknowledge_eoi`: taking it moves it and nothing else into service, and the next EOI ends it and nothing else, telling the I/O APICs of it exactly when it was level-triggered and the broadcast isn't suppressed. `Keeps`: no register access, tick, interrupt or EOI loses a request, requests a vector below 16 or puts one into service. `raise_spec` and `lint0_again`: level-triggered LINT0 is requested whenever it is unmasked and waits for no EOI, never twice before one, and the EOI of its vector clears its remote IRR and says so even with the broadcast suppressed; `Waiting` and `Told`: that vector stays requested or in service until then, and no register write clears the remote IRR without saying so. `accept_pending`: a fixed interrupt for an enabled, idle APIC reaches the CPU. `decode_spec`: no fixed IPI is sent with a vector below 16, and no lowest-priority one in x2APIC mode. `write_svr_spec`: disabling the APIC masks every LVT entry. `wakes_on_time`, `one_shot_once` and `periodic_goes_on`: the timer has expired exactly when the time reaches the wakeup given (short of the 64-bit clock's end), once in one-shot mode, and runs on in periodic mode. IPIs between several APICs aren't modeled here (#4831). |
| `crates/emu-pciaddr` | `emu-vmm`'s `devices::pci` (every config access on the x86 board and vfio-user), `virtio::pci` (each MSI-X table and pending bit access, each doorbell store) and `x86::layout` (where a slot's BARs go) | The guest picks every address, offset and width, and nothing panics or overflows. `config_target` selects a function exactly when the address is enabled and on bus 0, with its own device (below 32), function (below 8) and dword (below 256). `config_byte` and `device_byte` answer exactly for the bytes inside the 256, so an access that starts near the end never indexes past it. `merge_spec`: a narrow write changes the bytes it names and no other. `msix_byte` names an entry the table has, a byte of the pending word, or nothing, at any offset and width, even where the sum wraps. `doorbell` names a queue exactly when the store is to that queue's doorbell and the device has it. `slots_disjoint`: no address belongs to two slots' BARs, and none leaves the window, which `x86::layout` checks ends below the APICs' and HPET's registers (#4814). |
| `crates/emu-rammap` | `emu-hvf`'s `GuestRam` (the bounds check behind every device's access to guest memory, on every board, and RAM split around a hole) and `emu-vmm`'s `x86::boot` (the e820 map, where the kernel and initrd go) | For any address and length, `ram_offset` accepts a range that isn't empty exactly when every byte of it is RAM: nothing wraps, nothing touches the hole or passes the end. The offset it returns is the address's distance from the base, so two addresses never share one, and the range stays inside the reservation. `split`'s hole is between two pieces that aren't empty. The e820 map is in order without overlap, and an address is in it exactly when the board has it. `loader_apart`: whatever a kernel image's header says, what the loader accepts starts at or above 1 MiB, past everything it puts below, and the kernel's bytes and the memory it asks for end before the initrd, which ends in low RAM (#4815). |
| `crates/emu-ticks` | `emu-vmm`'s `x86::hpet`, `x86::pit` and `x86::pm` (the x86 board's timers) | For any register values, clock rate and uptime, nothing divides by zero or overflows, and ticks never go back as time goes on. `ticks_to_ns` names the first nanosecond at which that many ticks have passed. An HPET comparator fires exactly when the counter stepped onto it since the last look, wherever 32 or 64 bits wrap; a periodic one moves on by whole periods to the first after the counter. The HPET's deadline is after now, or past the last nanosecond, and so is the PIT's while its period hasn't ended: the timer thread can't spin. For a period under 100 µs, down to the one tick a guest may ask for, it is at least 100 µs off; otherwise the counter reaches the comparator at that nanosecond and not before. The PM timer stays in 24 bits. |
| `crates/emu-x86walk` | nothing yet: the software x86 CPU (#4827) will, on every load, store and instruction fetch that misses its TLB | No register, address, table entry or memory panics the walk. `walk_watched`: whatever other vCPUs write meanwhile, it ends after at most one read and one compare-and-swap per level, reads only entries for the address in tables CR3 or a present entry it read names, only adds accessed and dirty bits to an entry it read present, and answers `Again` when a swap fails. `walk_spec`: in memory nobody else writes, it returns exactly the page, the right to it or the fault and error code that the tables state, for 4 KiB, 2 MiB and 1 GiB pages and 4 or 5 levels, and sets no bit but those. `flush_lookup`: after an invalidation no lookup, of any address under any PCID, finds an entry it drops, and it misses only when every entry for the address was dropped. `invlpg_gone`, `invpcid_spec`, `mov_cr3_spec`, `mov_cr4_spec` and `mov_cr0_spec` say what each instruction drops. Not proved: that a translation is right when another vCPU rewrites the tables during the walk. |
| `crates/emu-gpumath` | `emu-vmm`'s `virtio::gpu`: every `SET_SCANOUT` and `SET_SCANOUT_BLOB`, and the buffer of every `RESOURCE_FLUSH` | `scanout_layout` never panics or overflows for any width, height and stride the guest names. It accepts a scanout exactly when both sides are at most 16384 pixels, its stride (the packed row for 0) holds a whole row of 4-byte pixels and fits `u32`, and the buffer is at most 1 GiB, and then returns exactly `stride * height` bytes; `rows_fit`: every row the renderer writes ends inside that buffer. Transfer boxes go to gfxstream as the guest wrote them: checking them is gfxstream's C++, outside what Aeneas translates (#4380). |
| `crates/emu-guestclock` | `emu-proto`'s `guest_time::GuestTime` (every `clock freeze`, `step` and `rate`, and `emu-vmm`'s `clock` runtime that programs the counter offset from it) | Nothing panics or overflows for any host time, anchor or rate. `guest_at_mono`: guest time never goes backwards as host time moves on, at any rate, short of the guest's 64-bit counter wrapping. `reanchor` starts each new schedule at the later of what the old one reached and what the guest read, so no freeze, rate change or step moves the counter back, and `release_offset` makes the counter read exactly the schedule's time on release. `guest_quantum` is `quantum * rate`, at least 1. `next_change` and `host_reaching` are never before now, and `None` only when frozen (or at real time) (#4381). |
| `crates/emu-netpkt` | `emu-vmm`'s `net::packet`, for every frame the guest sends and every IPv4 packet the NAT builds for it | Nothing panics for any header bytes the guest writes. `ipv4_span` accepts an IPv4 header exactly when its IHL and total length are consistent and fit the frame, and `udp_end` a UDP length exactly when it covers the header and fits, so the slices `parse` takes are in bounds; `ipv4_clamped`, `tcp_no_payload` and `ip_payload_start` likewise for `is_control` and ICMP socket reads. `fragment` takes at most 1480 bytes, sets "more fragments" exactly when bytes remain and writes the exact total length and, for any datagram up to 64 KiB, the exact fragment offset; `fragment_walk`: `fragments` steps cover the payload once. `fold` is the Internet checksum of its sum, 0 only for a zero sum. The checksum's summing loop (`packet::sum`) is not proved yet (#4379). |
| `crates/emu-pipeframe` | `emu-vmm`'s `devices::goldfish_pipe` (every command a guest pipe sends: its page, buffers and the signaled-pipes buffer) and the `qemud`, `clipboard` and `misc` pipe services' framing | Nothing panics or overflows for any address, count, size or message byte the guest writes. `page_fits` holds exactly when the command page lies below 2^64, so every field address is exact. `buffer_count` is at most 336 and `add_transfer` refuses exactly the buffer that takes a command past 336 pages, so no command allocates more than 1.3 MiB and its byte counts fit the `i32` it reports. `split` cuts a read into two parts that add up to it, the first within the queue's front slice; `offset` and `signal_slot` are exact or `None`, never wrapped; `signal_batch` is at most 64. `length_prefixed` refuses exactly the lengths over the limit and calls a message complete exactly when prefix and body are buffered, ending at `4 + len`; `hex4` accepts exactly four hex digits, below 2^16 (#4382). |
| `crates/emu-peermem` | `emu-vmm`'s `vhost_user` (each memory table region, ring address and RAM mapping a frontend sends) and `vfio_user` (each region read and write) | Nothing panics or overflows for any value the peer sends. `region_ok` accepts exactly the non-empty regions whose guest and frontend ranges end below 2^64. `translate` returns a guest address only when the whole range (a ring's full size from `ring_lens`) lies in one region, and its guest range never wraps, so no ring straddles regions or the hole between them. `covered` holds exactly when a region lies inside a mapped span at the same file offset; `fits_file` and `access` exactly when `offset + len` is within the bound; `round_up` is the least page multiple at or above its input, or `None` past 2^64. Overlapping regions are not refused: QEMU's aliases of RAM share frontend addresses, and a lookup takes the first region that holds the whole range (#4383). |
| `crates/emu-virtq` | `emu-vmm`'s `virtio::queue`, for every virtio device | Ring addresses (`desc_addr`, `avail_slot`, `used_elem`, `used_event_addr`, `avail_event_addr`) never panic, a size of 0 included, and return `base + offset` or `None` exactly when that overflows 64 bits; a slot stays inside its ring; with a power-of-two size the 16-bit indices wrap onto the next slot. `need_event` is true exactly when the index moved past `event`. The descriptor-chain walk, against a guest that may rewrite any descriptor at any time, reads at most `size` descriptors, each inside the table, so a looping chain ends in `LoopOrTooLong`. |

Every theorem uses Aeneas's `f x ⦃ r => P r ⦄` form: `f x` returns (no panic, no overflow, no
division by zero) and its result satisfies `P`. The guest picks every input, and no theorem assumes
anything of one except the power-of-two queue size, which `virtio::mmio` and `virtio::pci` enforce
before a queue exists.

Moving this code into `emu-virtq` fixed one real bug: `Queue::add_used` computed
`next_used % size` and would divide by zero for a queue of size 0; `used_elem` returns `None`
there. Writing the specs also corrected a comment: `need_event`'s window is `[old, new)`, not
`(old, new]`.

## How it fits together

```
crates/emu-virtq/src/lib.rs     the Rust the VMM runs (no dependencies, no_std)
        │ charon cargo --preset=aeneas
        ▼
        .llbc                   Charon's translation of the crate's MIR
        │ aeneas -backend lean
        ▼
verify/Simee/Virtq/Code/        the generated Lean model, committed, never edited by hand
verify/Simee/Virtq/Proofs.lean  the theorems, checked by `lake build`
```

`scripts/verify.sh` runs the whole chain. It translates each verified crate again, fails when the
committed model differs (so a Rust change without `--regen` can't leave the proofs about old
code), then builds the Lean project. `.github/workflows/verify.yml` runs it on pull requests that
touch a verified crate, `verify/` or the script, on main, and nightly.

```bash
scripts/verify.sh              # translate, compare, prove
scripts/verify.sh --regen      # after changing a verified crate: rewrite verify/<Module>/Code/
scripts/verify.sh --no-lean    # translate and compare only
```

Tools: Charon and Aeneas come from the Aeneas nightly release in `verify/aeneas-release` (SHA-256
checked, cached in `target/tools/`); Charon needs the nightly Rust that release names, which the
script installs with rustup. Lean comes from `verify/lean-toolchain` through
[elan](https://github.com/leanprover/elan). The first `lake build` fetches Mathlib's prebuilt files
with `lake exe cache get` and builds Aeneas's Lean library (a few minutes); without that cache
Mathlib builds from source, which took about 45 minutes on a four-core Linux VM. `repo-rules.toml`'s `aeneas`
rule keeps the release and `verify/lakefile.lean`'s Aeneas commit the same.

To bump Aeneas: set `verify/aeneas-release` to a newer nightly tag, the checksums in
`scripts/verify.sh`, `verify/lakefile.lean`'s commit and `verify/lean-toolchain` to that commit's
`backends/lean/lean-toolchain`, then `scripts/verify.sh --regen` and fix the proofs that break.

## Writing a verified crate

Keep the verified part small and pure, and have the production code call it: a proof about a copy
proves nothing about the code that runs.

- No dependencies, `#![no_std]` where it can be. Guest memory, files, locks and FFI stay in the
  caller; the crate gets the values read and returns what to do.
- Inside the Rust Aeneas translates: integers and their `wrapping_*` and `checked_*` operations,
  `as` casts, structs and enums, `Option` and `Result`, `&mut self` methods, loops, slices and
  arrays. Avoid closures, iterator chains, trait objects, traits of the crate's own and
  `core::fmt` beyond derives. `?` on `Option` has no model either: spell the match out
  (`emu-diskmath` allows `clippy::question_mark` for this). `scripts/verify.sh` fails when
  Aeneas would need an axiom for something the crate calls. When Charon or Aeneas refuses something, restructure the Rust before
  reaching for `--opaque`: an opaque function is an assumption, not a proof.
- Aeneas names an enum's Lean instances by its last name alone, outside the crate's namespace: no two
  verified crates may have an enum of the same name, or `verify/Simee.lean` can't import both. A
  parameter named like a module of the crate (`bits`, `ipi`) breaks the generated Lean too.
- Unit tests in the crate state the same properties on sampled inputs, so `cargo t` catches a
  regression before `verify.sh` runs.
- In `verify/<Module>/Proofs.lean`, give each public function a `⦃ ⦄` theorem whose postcondition
  says what its doc comment says, and state a whole-loop property (like `rounds_spec`) where the
  caller loops.

## Next targets

Ranked by what a wrong answer costs and how much a guest or peer controls the input (epic #4376).
Each has an issue; the first step for each is the same as for `emu-virtq`: move the arithmetic into a pure
crate the caller uses, then prove it.

1. **EROFS editing** (#4533) (`emu-ext4`'s `erofs`): inode and block addresses read from the image.

Pure, well-tested logic with no untrusted input (gestures, key maps, pixel conversion, geometry in
`sim-core`) is a poor fit: a property test buys most of what a proof would, at a fraction of the
cost.
