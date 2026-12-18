# Verification with Aeneas

simee proves some of its Rust correct with [Aeneas](https://github.com/AeneasVerif/aeneas).
[Charon](https://github.com/AeneasVerif/charon) reads a crate's compiled MIR, Aeneas translates it
into a pure functional model in Lean, and the theorems in `verify/` are about that model. Rust's
type system already rules out memory errors, so the proofs aim at what it does not rule out: a
panic or overflow an input can trigger (a guest can crash the emulator thread), an address or
offset computed wrong (the host reads or writes the wrong bytes), and a loop that never ends.

## What is proved

| Crate | Called from | Proved (`verify/Simee/Virtq/Proofs.lean`) |
|---|---|---|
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
  `core::fmt` beyond derives. When Charon or Aeneas refuses something, restructure the Rust before
  reaching for `--opaque`: an opaque function is an assumption, not a proof.
- Unit tests in the crate state the same properties on sampled inputs, so `cargo t` catches a
  regression before `verify.sh` runs.
- In `verify/<Module>/Proofs.lean`, give each public function a `⦃ ⦄` theorem whose postcondition
  says what its doc comment says, and state a whole-loop property (like `rounds_spec`) where the
  caller loops.

## Next targets

Ranked by what a wrong answer costs and how much a guest or peer controls the input (epic #4376).
Each has an issue; the first step for each is the same as for `emu-virtq`: move the arithmetic into a pure
crate the caller uses, then prove it.

1. **virtio-blk request bounds** (#4377) (`emu-vmm` `virtio/blk.rs`, `disk.rs`): sector to byte offset,
   `offset + len <= capacity` for reads, writes, discard and write-zeroes ranges. A wrong check
   lets a guest write past its disk image.
2. **vsock credit accounting** (#4378) (`virtio/vsock.rs`): `buf_alloc`, `fwd_cnt` and `rx_cnt` with
   wrapping 32-bit counters; the peer's free space never goes negative and never exceeds what it
   advertised.
3. **The userspace network stack's header math** (#4379) (`emu-vmm` `net/packet.rs`): IPv4/TCP/UDP header
   lengths, total lengths and checksums on guest frames; every slice stays inside the frame.
4. **virtio-gpu rectangles and strides** (#4380) (`virtio/gpu.rs`): transfer and flush rectangles against
   resource sizes, `stride * height` and offset math; no overflow, every copy inside both buffers.
5. **The guest clock** (#4381) (`emu-proto` `guest_time.rs`): guest time never goes backwards under
   freeze, step and rate changes, and each transition's offset keeps it continuous.
6. **Goldfish pipe and the pipe services' framing** (#4382) (`emu-vmm` `pipe/`, `devices/goldfish_pipe.rs`):
   command buffer offsets and lengths from the guest.
7. **vhost-user and vfio-user message parsing** (#4383) (`vhost_user.rs`, `vfio_user.rs`): peers on a Unix
   socket send region tables and ring addresses; region lookups and address translation stay in
   bounds.
8. **adb's wire format** (#4384) (`emu-proto` `adb_wire.rs`): header length and checksum, `shell,v2` and
   `sync:` packet lengths.
9. **Sparse images and ext4/EROFS editing** (#4385) (`emu-sparse`, `emu-ext4`): hole and zero-run ranges
   cover exactly the zero bytes; block and inode bitmap math; extent ranges never overlap. A wrong
   range here loses user data in an AVD image.
10. **Android Auto frames** (#4386) (`sim-aap` `frame.rs`): fragment reassembly lengths from a network
    peer.

Pure, well-tested logic with no untrusted input (gestures, key maps, pixel conversion, geometry in
`sim-core`) is a poor fit: a property test buys most of what a proof would, at a fraction of the
cost.
