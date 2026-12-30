# arm64 Android without KVM

A plan, not built. It is the arm64 counterpart of [x86-translator.md](x86-translator.md); measurements are in
[research/arm64-translator.md](../research/arm64-translator.md).

## Hosts

An arm64 Linux host without `/dev/kvm`: GitHub's arm64 runners, non-metal Graviton, Azure Cobalt, Google Axion,
Hetzner's arm64 servers, and containers on them. The guest is an unmodified arm64 system image on emu's own arm64 board
(`crates/emu-vmm/src/layout.rs`), the one HVF and KVM use. No QEMU.

x86-64 hosts running arm64 guests are not planned. x86-64 images of API 30 and later translate ARM apps themselves, and
it would need a second code generator.

## Shape

1. **A whole-system CPU in emu:** decoder, interpreter, then a translator for hot code. It runs any exception level. It
   is the reference for everything after it, and it can test itself against a real CPU, since the host runs the same
   instructions.
2. **Native user code:** each guest address space gets a host process. Its threads run the guest's EL0 code directly. A
   seccomp filter turns `svc` into a signal, and page faults arrive as SIGSEGV; both go to the guest's kernel, which emu
   translates. The host process's mappings follow the guest's page tables, over one file that holds guest RAM.

Step 2 is what makes app code run at the host's speed. Step 1 is needed for the guest's kernel anyway, so nothing is
thrown away if step 2 fails its measurement.

## What the board needs from software

With KVM and HVF the hypervisor provides these; here emu does:

- a GICv3 (distributor, redistributors, `ICC_*` registers, SGIs),
- the generic timer (`CNTV_*`, its interrupt, guest time),
- PSCI and `wfi` (today inside `hv/hvf.rs`),
- system and ID registers, and the stage 1 page walk.

The hypervisor seam (`hv/`) is a module chosen at compile time. On arm64 Linux it has to choose at run time between KVM
and this CPU, as `hv/x86.rs` does.

## Known problems of native user code

| Problem | Intended answer |
|---|---|
| A host with 16 KiB or 64 KiB pages can't map 4 KiB guest pages | Run 16 KiB images there, or translate everything |
| Pointer authentication keys belong to the host process | Start a guest's forked process by forking the host's, which keeps the keys; `exec` needs new ones: open |
| The host kernel answers ID register reads, with the host's features | Offer the guest kernel no feature the host lacks, and accept that an app sees host features the guest hides |
| `cntvct_el0` is read without a trap | The guest's virtual time is the host's counter less an offset; pausing needs more: open |
| The vDSO and the guest's own `svc` in trampolines | The filter traps by address range, so only the stub's own calls reach the host |
| Guest code must not make host system calls | The seccomp filter is a security boundary: allow by the stub's address only, and test it as one |

The last row matters most: a guest that reaches the host's kernel has escaped the emulator.

## Pieces, in order

Epic simee#6227; each piece is an issue under it (#6228 to #6235). Pure code a guest controls goes in dependency-free crates with proofs in `verify/`.

1. Stage 1 page walk (`emu-a64walk`, proved).
2. Decoder (`emu-a64dec`), measured against what an Android image holds
   ([research/arm64-coverage.md](../research/arm64-coverage.md)); what a boot executes is still to be counted.
3. Interpreter: integer, system, exceptions; then floating point and Advanced SIMD.
4. Comparison of the interpreter with the host CPU on random instructions.
5. GICv3 and the generic timer (register state proved where pure).
6. The arm64 Linux seam: choose KVM or this CPU at run time.
7. Boot: kernel to `/init`, then `sys.boot_completed`, on a hosted arm64 runner.
8. Native user code: stubs, filter, mappings.
9. Translator for the kernel's hot code.

## Targets

On `ubuntu-24.04-arm` without KVM, API 36:

1. The kernel reaches `/init` with the interpreter.
2. `sys.boot_completed=1`.
3. With native user code: a CPU benchmark inside the guest takes at most 1.3 times its time on the host, and Settings
   cold starts at least twice as fast as `qemu-system-aarch64` with TCG on the same runner (measured beside it as a
   baseline only).

Piece 8 starts with a gate: a static arm64 program running in a stub, its system calls answered by emu, with the signal
and mapping costs of the research document. If a trapped call costs much more there, or the filter can't be made tight,
we stop and translate everything.
