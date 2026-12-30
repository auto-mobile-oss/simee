# Which x86-64 instructions an Android guest executes, the decoder and the CPU model

For simee's own CPU translator (epic #4827), issue #4832: what has to be decoded, with which decoder,
and which CPU the guest is told it has. The interpreter (#4833) and the code generator (#4836) take
their lists from here.

## Answer

- **Decoder: `iced-x86`** (MIT), behind `crates/emu-x86dec`. Writing one was not worth it: the crate
  decodes everything two booted guests ran, and agrees with a second decoder.
- **CPU model: x86-64-v2, no AVX, and SHA, AES and PCLMULQDQ where the host has them.** API 36 boots and runs apps on it. In 440 billion executed
  instructions there was no AVX instruction, nothing else outside the model, and no SIGILL in the log.
- **Coverage, executed, API 36:** 758 instruction forms over a first boot and a boot with use.
  70 forms make up 90% of the executions, 197 make up 99%, 367 make up 99.9% and 488 make up 99.99%.
- **API 30 has static counts only.** Its image did not boot in this setup (see Limits), so which of its
  instructions run is not measured.

A form is an operation with its operand kinds and sizes (`Mov_r64_rm64`), as `iced-x86` names them;
the same form with `lock` or `rep` counts as another.

## Executed counts

API 36 `default` x86_64 image (`BE2A.250530.026.D1`, kernel 6.6.66), 4 vCPUs, 3 GB, software mode, on a
GitHub-hosted x86_64 runner, 2026-12-24, one run of each. `v2` is QEMU's `Nehalem` model; `max` is
every feature QEMU has, AVX2 included. The numbers are instructions after the kernel starts.

| Run | Instructions | Forms | 90% | 99% | 99.9% | 99.99% |
| --- | --- | --- | --- | --- | --- | --- |
| v2, first boot | 177,915,011,878 | 721 | 60 | 170 | 307 | 417 |
| v2, second boot and use | 262,447,357,885 | 758 | 74 | 210 | 378 | 495 |
| max, first boot | 89,183,964,165 | 841 | 82 | 210 | 357 | 480 |
| max, second boot and use | 209,782,412,115 | 913 | 82 | 238 | 437 | 579 |

"Use" is the launcher, each app with an icon opened, scrolled and typed into, Settings, an app compiled
ahead of time, checksums, gzip, a screenshot and `dumpsys`.

[x86-coverage/executed.tsv](x86-coverage/executed.tsv) has a row per form: the CPUID feature it needs,
whether the kernel, user code or the other vCPUs' real-mode start ran it, and its count in each run.

What the list says to a translator, for the `v2` runs:

- No MMX instruction ran, and 12 x87 forms did.
- 52 forms ran only in the kernel, and 21 only in the 16- and 32-bit start of the other vCPUs.
- 46 forms have a `lock` prefix, and 12 a `rep` or `repne`.
- `tzcnt` ran 140 million times with BMI1 not offered. Compilers emit it where `bsf` gives the same
  answer: to a CPU without BMI1 those bytes are `bsf`. The decoder has to answer the same way.
- `endbr64` ran, and is a NOP without CET.

## CPU model

Android's x86_64 ABI requires SSE4.2 and POPCNT, which x86-64-v2 has. `Model::ANDROID` offers that,
and INVPCID, FSGSBASE, SMAP and RDTSCP for the kernel ([the design](../design/x86-translator.md), section 6); an instruction it lacks is #UD, or the older instruction with the same bytes.

AVX can be left out of CPUID for the image measured:

- With `max`, 125 VEX-encoded forms ran (AVX, AVX2, BMI and others). With `v2`, none did, and the crash log was
  empty. So the code that ran tests for AVX first.
- Statically, 18 files of the API 30 image and 20 of the API 36 one hold AVX instructions
  ([x86-coverage/static-avx.tsv](x86-coverage/static-avx.tsv)). Each native library among API 30's holds a
  CPUID instruction as well. In API 36, five Rust libraries hold none (`libaho_corasick`, `libmemchr`,
  `librand_chacha`, `libregex`, `libukey2_jni`); Rust's detection lives in its standard library, a
  file of its own. In ART's compiled code (`.oat`, `.odex`) the few hits, 1 to 24 in up to 6 million
  instructions, look like constants between functions: thousands of bytes there decode as nothing.
  A static count can't show that a test guards each use. The executed counts are the evidence.

**SHA and AES halve a first boot.** `v2` was booted again beside two models that add features, API 36, one run of each in one
workflow run (2026-12-24, instructions in billions):

| Model | First boot | of them kernel | of them user | Second boot and use |
| --- | --- | --- | --- | --- |
| v2 | 179.0 | 98.3 | 80.6 | 267.1 |
| v2 with SHA and AES | 88.2 | 34.8 | 53.3 | 209.4 |
| the same with PCLMULQDQ, MOVBE, BMI1 and BMI2 | 88.6 | | | 206.3 |

`Sha256rnds2` ran 820 million times in the first boot, a little over half of it in the kernel, and `Aesenc` 571 million times, nearly all in the kernel. Both boots
had no SIGILL and an empty crash log. So the guest is offered both where the host has them
(`Model::ANDROID_SHA_AES`, `CpuModel::with_sha_aes`), and not the others. QEMU's software mode in emu already
offers them: its model is `max`.

PCLMULQDQ is offered with them since 2026-12-30 although it saves nothing here: API 29's kernel (4.14) takes it for
granted on a CPU with AES and doesn't boot without it (#6112).

## Decoder

| | `iced-x86` 1.22.0 | `yaxpeax-x86` 2.2.1 |
| --- | --- | --- |
| License | MIT | 0BSD |
| Last release | 2026-10-31 | 2026-11-17 |
| Dependencies | `lazy_static` | `yaxpeax-arch`, `num-traits`, `cfg-if` |
| RFLAGS bits an instruction reads, writes, clears, sets or leaves undefined | each bit | whether it reads or writes RFLAGS |
| CPUID features per instruction form | yes | only as decoder settings |

`iced-x86` is used with `default-features = false` and `std`, `decoder`, `instr_info`, `no_evex`, `no_xop`,
`no_d3now`. The instruction information is what decided it: a code generator needs each flag
an instruction touches, and the model needs each form's features, and writing a decoder means writing those tables too. The crate has `unsafe` code of its own; `emu-x86dec` has none.

Cost of the trimmed `iced-x86` on an Apple silicon Mac that was busy with other builds (rough figures, one machine,
2026-12-24): a debug build in 1.7 s, `cargo check` in 1.2 s, 183 KB more in a stripped release binary than an empty
program. Decoding 166,496 instructions of x86-64 `dyld` took 13 ns each in a row and 21 ns each when every one starts a
new decoder, as `emu-x86dec` does. Leaving EVEX, XOP and 3DNow! out saves 33 KB and 6 ns of that second figure.
`yaxpeax-x86` is faster: 8 ns each over the same code. A translator decodes an instruction when it translates it, not each time it
runs, so this didn't decide the choice; an interpreter that decodes every time would feel it.

What `emu-x86dec` adds: one `decode` of up to 15 bytes with the CPU's faults (more bytes needed, #UD, not
offered, too long), one shape for every memory operand, and flags in RFLAGS' layout.

## Checks

- `tests/agree.rs` compares it with `yaxpeax-x86` in 64-, 32- and 16-bit code: every opcode of the four
  legacy maps, with prefix sets, REX prefixes and addressing forms. It fails if a form that ran on `v2` is not among them.
- The differences left are the second decoder's, each named with its reason in `tests/second/mod.rs`:
  for example a register named by another width, or no direct far jump. Where only a width differs, `src/tests.rs` pins ours to Intel's manual.
- `x86_coverage record` makes the same comparison on every distinct instruction a guest ran: 1.34 million
  in each API 36 boot with use. Every one is the same instruction to both, but for differences that are the second decoder's or were the
  comparison's: 720 name a register by another width; about 320 were `tzcnt`, `lzcnt`, `prefetchw` and `endbr64` compared under
  the wrong name, since corrected; 30 are `call` with a 66 prefix in 16-bit code, and the rest, under 30, are 16-bit code and far jumps.
  `tests/second/mod.rs` names each kind, and `tests/agree.rs` covers it. The runs weren't repeated with the corrected comparison.
- 400,000 random inputs in each mode, with three models, never panic.

## Method

[`scripts/bench/x86-coverage.sh`](https://github.com/auto-mobile-oss/simee/blob/v0.6.0/scripts/bench/x86-coverage.sh), last in v0.6.0, booted a new AVD under an unmodified QEMU 11.1.3, run as a program, with
its own `-d in_asm` log and the `hotblocks` plugin it ships. The log has each translated block's bytes and
the plugin how often each block ran. `x86_coverage record` joins the two and keeps counts only: no bytes of the image are stored.

Static counts decode the executable sections of an image's files one after another. **They are not
executions.** [x86-coverage/static.tsv](x86-coverage/static.tsv) has them for both images. 99.7% of the
instructions in API 30's files (kernel 5.4, 1,152 files) and 99.6% in API 36's are forms that ran in API 36's `v2` runs.

## Limits

- One image, one run of each kind. Google Play images, third-party apps and games were not run. An app
  that uses AVX without asking would crash on this model, as on any CPU without it.
- API 30 draws with the host's GL, which simee had none of on Linux when this was measured (it has since #6013), and didn't
  finish booting without it (#2270). Its 32-bit code was not counted either way.
- API 36's static count lacks the APEX and vendor libraries, ART among them: `adb pull` as the shell user returned nothing for them.
- Addresses that held different code at different times (1 to 3% of executions) are split by how often
  each version was translated.
- On `v2`, 10.6% of the first boot and 2.7% of the use run were in blocks where the disassembler in QEMU's log
  put an instruction boundary elsewhere than `iced-x86`; on `max`, under 0.03%. The cause was not found. In every counted block the
  number of instructions is the one QEMU's translator had.
- Counts of instructions, not time. Nothing here says how fast a translator would be.

## Repeat it

The script and its workflow went with emu's QEMU, so start from a branch at tag v0.6.0:

```bash
gh workflow run x86-coverage.yml --ref <branch> -F images='[36]' -F models='["Nehalem", "max"]'
gh run download <run>       # x86-coverage-36-Nehalem/{first-boot,use,static}.tsv and facts.txt
cargo run --release -p simee-emu-x86dec --example x86_coverage -- merge v2-use=use.tsv ... > executed.tsv
cargo run --release -p simee-emu-x86dec --example x86_coverage -- head executed.tsv
cargo run --release -p simee-emu-x86dec --example x86_coverage -- static FILE...
```

Or run that tag's `scripts/bench/x86-coverage.sh` on an x86_64 Linux host.
