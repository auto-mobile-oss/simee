# Native user code: trap cost and the hybrid (#6502, #6430)

One file for the lane that owns `EMU_ARM_NATIVE=1` (`emu-arm64stub`, `hv/soft_arm/native_el0.rs`) in the arm64 speed
campaign. Shared hosted runners, so none of these numbers is publishable (docs/benchmarks.md, docs/research/bench-protocol.md):
read them against the native-off or base boot of the same job only.

## The hybrid: a thread that traps at once runs translated for a while

Native code computes far faster than the translator (shell 11 times, dex2oat 1.7 times, before #6449 and #6478), and a trap
out of it costs a stop and a resume of the stub thread (about 33 µs for a system call, about 300 µs for a first touch of a
page, measured in the guest). The translator pays neither: a guest system call there is a function call into the
interpreted kernel. So neither mode is better for every thread.

`native_hybrid.rs` decides per address space, from what it measures at each stop of a stub: the time from resume to a stop
that is a system call or a mapped fault. Two short stints in a row (under `EMU_ARM_NATIVE_HYBRID` microseconds, 150 by
default) send the thread to the translator for a burst of instructions (the guest's kernel's included): 4096 first, doubling
for each return that again traps at once, 262,144 at most. One stint of the limit or more puts it back to native for good
and starts the bursts over. Interrupts say nothing about the thread and leave the run as it was. Nothing is shared between
modes: both already run on the guest's registers, and a burst ends where a native stint would have begun (`Ran::Interpret`).

Counters: `native user code: vcpuN: ... B bursts of translated code (I instructions)`.

Measure with `soft-arm-boot.yml`: `order` `1+native-1+hybrid-0` is today's native, `1+native-1` the hybrid, `1+native-0`
native off, `base-1+native-1` a base commit's emu (see the `boots` input).

### Results

**First try: a threshold of 150 µs and bursts of 4096 to 262,144 instructions is much worse** (run
[53094611493](https://github.com/auto-mobile-oss/simee/actions/runs/53094611493), two runners, each booting three times in
opposite orders, API 36 `default`, 4 vCPUs, translated; one boot each, shared runners). Seconds to `boot completed`:

| | native, hybrid off | native, hybrid on | native off |
|---|---|---|---|
| runner a | 175 | 520 | 166 |
| runner b | 155 | 526 | 145 |

Hybrid on made 53,931 bursts on vCPU 0 of the first runner with 10.8 G translated instructions in them, about 200,000
each. Two causes: the stint limit is far above what a trap costs (a thread that computes 100 µs between system calls
is 10 times slower translated, and it is *not* trapping at once), and a burst that is long is paid in full when the
thread turns out to compute. What translating saves is the hand-over, about 11 µs a system call and 49 µs a first touch
(docs/research/arm64-translator.md "Native user code on the board"), against 10 or more times the compute time of a
stint that is mostly native work: it pays only below a few microseconds of work, and a stint's time (resume to stop)
includes the hand-over itself. So the threshold has to be near the hand-over, and the bursts short. The default is off
until a measured threshold is not worse than both.

The same boots: native off is 6 to 7 % faster than native on at 4 vCPUs here (166 against 175, 145 against 155), a smaller
gap than #6502's, whose runs were before #6478.
