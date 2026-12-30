# Which A64 instructions an Android system image contains, and the decoder

For simee's own arm64 CPU emulator (epic #6227), issue #6229: what has to be decoded and with which decoder.

## Answer

- **Decoder: our own, `crates/emu-a64dec`.** `disarm64`'s tables come from GPL code, and `yaxpeax-arm` refuses
  instructions Android's libraries have and misreads some others.
- **It decodes 99.89% of the words in the code of an API 36 arm64 image.** On every word it decodes, it agrees with
  LLVM, operands included, but for how a few are written. The rest are data between functions (175,803 words LLVM
  refuses too), SVE and SME (32,851), and other extensions a guest would not be offered (2,906).
- **2,092 instruction forms.** 68 make up 90% of the decoded words in the files, 370 make up 99%, 887 make up 99.9%
  and 1,385 make up 99.99%.
- **These are static counts.** Nothing here was executed, so they say what a file holds and not what a boot runs.
  Code made at run time (ART's JIT, eBPF's, the kernel's patching of itself) is not in them, so the list of forms is a
  floor.

## The image

API 36 `google_apis` arm64-v8a, build `BE2A.250530.026.F3` (13894323), counted 2026-12-30. A form is an operation with
the shape and sizes of its operands (`Ldr D x Offset`), as the tool's `forms` names them;
[arm64-coverage/forms.tsv](arm64-coverage/forms.tsv) has each one's feature and its count in each source.

| Source | Files | Words | Not decoded | Forms | 90% | 99% | 99.9% | 99.99% |
|---|---|---|---|---|---|---|---|---|
| Kernel | 1 | 4,440,064 | 48,714 | 814 | 50 | 133 | 277 | 531 |
| Kernel modules | 157 | 1,489,620 | 6,346 | 674 | 54 | 159 | 341 | 549 |
| ELF files of the partitions and APEXes | 1,598 | 78,668,294 | 12,798 | 1,725 | 60 | 307 | 792 | 1,236 |
| Libraries inside APKs | 246 | 98,542,285 | 35,711 | 1,772 | 75 | 396 | 879 | 1,302 |
| ART's compiled code (`.oat`, `.odex`) | 183 | 11,306,302 | 107,991 | 269 | 21 | 58 | 132 | 188 |
| All | | 194,446,565 | 211,560 | 2,092 | 68 | 370 | 887 | 1,385 |

- A file's words are those of its executable sections (`SHF_EXECINSTR`). The kernel `Image` has no sections: its code
  is taken to be the 64 KiB pieces that hold both calls and landing pads (0x10000 to 0x1080000 and 0x1c80000 to
  0x1d00000).
- Read: `system.img`'s `system`, `system_ext`, `product`, `vendor` and `system_dlkm` (`vendor.img` is another copy of
  `vendor`), the APEX payloads in them, the `lib/arm64-v8a` entries of APKs, the ramdisk's modules and `kernel-ranchu`.
- Code sections hold data too, and some of it decodes: the rare end of the list is not evidence that an instruction is
  used. ART puts a header before each method and constants between them, which is most of its 1% not decoded.

Words by feature, all sources:

| Feature | Forms | Words |
|---|---|---|
| Armv8.0 general and system | 298 | 181,921,865 |
| Armv8.0 floating point and Advanced SIMD | 1,550 | 12,124,887 |
| DotProd | 7 | 67,416 |
| FP16 | 58 | 36,208 |
| AES | 4 | 30,205 |
| LSE | 91 | 21,313 |
| I8MM | 8 | 15,143 |
| PMULL, SHA-512, SHA-256, SHA-1 | 16 | 16,661 |
| CRC32, LRCPC2, LOR, SHA-3, SB, FCMA, RDM, PAuth, FHM, SM3, SM4, BF16 | 60 | 1,307 |

PACIASP, AUTIASP and BTI are hints, counted as Armv8.0: a CPU without pointer authentication runs them as NOPs.
Android asks no more than Armv8.0 of a CPU, so what is above it in a library is behind a check of the features the
kernel reports. That was not verified library by library, and a static count can't show it.

**Not decoded on purpose** (the CPU takes them as undefined): SVE, SME, MTE, MOPS, CSSC, CHK, compare and branch,
BC.cond, the 128-bit and translation hardening instructions, LRCPC3, LSFE, LSUI, FP8, FPRCVT, WFET and WFIT. The image
has code for several: SVE in Google's libraries, and SVE, SME, MTE and MOPS in the kernel, each chosen at run time by a
feature register. The interpreter must not offer a guest a feature the decoder lacks.

## The decoder

| | `disarm64` 0.2.0 | `yaxpeax-arm` 0.5.0 | `emu-a64dec` |
|---|---|---|---|
| License | declared Unlicense or MIT, see below | 0BSD | Apache-2.0 |
| Of words LLVM decodes, refused (not SVE or SME) | 696 | 16,436 | 2,906, all of extensions not offered |
| Of words LLVM decodes, refused (SVE and SME) | 0 | 32,851 | 32,851 |
| Words LLVM refuses, accepted | 4,188 | 2,072 | 0 |
| `no_std` | yes | yes | yes, no dependencies, no `unsafe` |

Counts are words of the image, from the table above.

**`disarm64` is not usable without the owner's approval.** Its decision tables are generated from a JSON description
that comes out of [`opcodes-lab`](https://github.com/kromych/opcodes-lab), whose `aarch64-insn-dump.cpp` includes GNU
binutils' `opcodes/aarch64-tbl.h` and serializes `aarch64_opcode_table`. That header is GPL-3.0-or-later (copyright
Free Software Foundation). The crate says Unlicense or MIT; whether tables taken from that file can be is at best open.
It was run once outside the repository to get the counts above and is not a dependency of any kind. Its refusals
outside SVE are mostly exclusive and ordered loads (STXRB, LDAXR, LDAR) whose unused fields are not all ones, which
LLVM accepts and so do we.

**`yaxpeax-arm`** is permissive and does not panic on any of the 2^32 words. On this image it:

- refuses SMMLA, UMMLA, USMMLA and USDOT (15,140 words), LDTNP, STTNP, ADDG, SUBG, and all of SVE and SME;
- prints LDTP, STTP and STGP (606 words) as `invalid` or with the wrong registers;
- reads FMLAL2 and FMLSL2 as FMLAL and FMLSL, which is a wrong result and not a refusal;
- accepts 2,072 words that are reserved, such as a 32-bit AND shifted by 55.

Its operands were not compared one by one (its syntax is its own); the names were, and it names 60,274 words otherwise
than LLVM does, 59,360 of them a vector DUP written as MOV.

It also gives operands for a disassembler's text, not for running them. So the choice was between wrapping and patching
it, or writing the decoder. A64 is regular enough that writing it took about 2,300 lines, and it now says what an
interpreter needs: whether register 31 is the stack pointer, which way an FMOV goes, expanded immediates, one shape for
every address.

## Checks

The reference is `llvm-objdump` (Apple LLVM 21, `--mattr=+all`), run as a program: its listing with and without
`-M no-aliases`. Each decoded instruction is written out as LLVM writes it (`tests/text/`) and compared as a whole
line, so a wrong register, size or immediate shows.

| Words | Distinct | Read the same | We accept, LLVM doesn't | We refuse, LLVM accepts |
|---|---|---|---|---|
| The image's | 8,921,027 | all we decode, but how some are written | 0 | extensions not offered |
| 12,000,000 random words we decode | 12,000,000 | all, but how some are written | 0 | not measured |
| Every word one bit from a sample of the image's | 10,976,036 | all we decode, but how some are written | 0 | extensions not offered |

What is written otherwise: a shift of zero by a non-zero amount (`add x0, x0, #0, lsl #12`, `movz w0, #0, lsl #16`)
is not kept, since the value is the same; a PRFM whose operation is 24 to 31 with a register offset is RPRFM to a CPU
that has it, and a prefetch hint to one that doesn't; TSB is a hint; PLBI is a SYS. Where LLVM has a name for a number
(system registers and operations), the names are not compared.

`decode` was also run on all 2^32 words: it takes 1,346,684,826 and does not panic (`yaxpeax-arm` takes
1,567,750,468).

In the tests, without LLVM: `tests/llvm.tsv` holds one word of each of 2,955 forms (made from random words, none from
the image) with LLVM's reading of it, and `tests/llvm.rs` compares every operand.

## Limits

- Static counts of one image. No boot was traced, so #6229's "every instruction form seen in a boot decodes" rests on
  the files: an executed count needs the interpreter, or a trace from a hardware-virtualized guest.
- Code made at run time is not counted: ART's JIT, the kernel's alternatives and jump labels, eBPF. The JIT emits what
  ART's compiler emits, much of which is in the `.oat` files, but that is an expectation and not a measurement.
- API 36 only, `google_apis`. No third-party apps or games.
- Whether a word is allowed on the guest's CPU (ID registers, exception level, UNPREDICTABLE register combinations) is
  the interpreter's to decide. `Insn::feature` names the extension.

## Repeat it

On a Mac with the image installed and the command line tools. `$OUT` is any directory outside the repository; it
receives words and counts, about 150 MB, and LLVM's listings, about 700 MB.

```bash
cargo build --release -p simee-emu-a64dec --example a64_coverage
B=target/release/examples/a64_coverage
$B extract ~/Library/Android/sdk/system-images/android-36/google_apis/arm64-v8a $OUT
$B object $OUT
xcrun llvm-objdump -d --no-show-raw-insn --mattr=+all -M no-aliases $OUT/all.o > $OUT/plain.txt
xcrun llvm-objdump -d --no-show-raw-insn --mattr=+all $OUT/all.o > $OUT/alias.txt
$B forms $OUT docs/research/arm64-coverage/forms.tsv
$B compare $OUT $OUT/plain.txt $OUT/alias.txt     # emu-a64dec beside LLVM
$B yaxpeax $OUT $OUT/plain.txt $OUT/alias.txt     # yaxpeax-arm beside LLVM
$B sweep 4                                        # all 2^32 words, both decoders
$B random $OUT/rnd 12000000 1                     # or: $B neighbors $OUT $OUT/near 12000000
```

`random` and `neighbors` write a directory that `object` and `compare` take as they take an image's; `corpus` makes
`tests/llvm.tsv` from a `random` one.
