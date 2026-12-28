# KVM's paravirtual features on the x86 board (#4808)

What each feature KVM offers an Android guest is worth on simee's own x86_64 board, measured 2026-12-24
by hiding one at a time. Summary: **keep them all on**, as they are. Two matter a great deal once the
host has fewer CPUs than the guests have, which is normal on a device farm: without steal time or the
paravirtual TLB flush, changing a page's protection takes 12 ms instead of 0.07. Cheaper EOIs
and the TSC-deadline timer save 4 to 7 µs on every wake-up of another CPU. The rest measured the same on
and off.

## What the guest gets

emu passes on every feature the host's KVM reports (`KVM_GET_SUPPORTED_CPUID`, leaf `0x40000001`), which
was `0x1007efb` on the host below, and the TSC-deadline timer (`emu-kvm`'s `x86.rs`).

## What QEMU and the stock emulator give it

Read from the same image's kernel log on hosted runners, 2026-12-25 (API 36 `default`, kernel 6.6.66; the
stock emulator is 37.3.10):

| The guest's kernel | simee's board | QEMU, `-cpu host` | Stock emulator |
|---|---|---|---|
| kvm-clock | offered | in use | in use |
| Clock it settles on | the TSC | kvm-clock | kvm-clock |
| The TSC | steady | not said to be steady | "unstable due to TSCs unsynchronized" |
| Timer | TSC deadline | TSC deadline | the APIC's own counter |
| PV EOI | yes | yes | yes |
| PV TLB flush | yes | yes | no |
| PV IPIs | yes | yes | no |
| PV yield | yes | yes | no |

So a comparison with QEMU is fair: the one difference is that emu tells the guest its TSC is steady, and
it then reads the TSC itself. The stock emulator leaves out both features that matter most on a crowded
host.

## Results

API 36 `default`, 4 vCPUs, hosted GitHub runners (4 CPUs, kernel 7.0, KVM itself in a VM), arms taking
turns, medians of 3 rounds. One job left emu all 4 host CPUs; the other, on another machine, held it to 2
with `taskset`, so compare within a table only. These aren't quiet hosts, so none of this is a
[benchmark](../benchmarks.md).

Four vCPUs on four host CPUs:

| Hidden from the guest | Boot, ms | Idle, ms/s | Swiping, ms/s | Thread switch, ns | Wake another CPU, ns | Protect a page, ns |
|---|---|---|---|---|---|---|
| nothing | 10,896 | 80 | 3,138 | 4,283 | 20,392 | 53,259 |
| kvm-clock | 10,653 | 77 | 3,131 | 4,256 | 18,751 | 54,307 |
| async page faults | 10,772 | 81 | 3,173 | 4,293 | 19,131 | 53,728 |
| steal time | 10,781 | 75 | 3,132 | 4,283 | 19,310 | 53,089 |
| PV EOI | 11,052 | 81 | 3,198 | 4,314 | **27,065** | **77,574** |
| PV unhalt | 10,689 | 81 | 3,199 | 4,269 | 19,188 | 53,889 |
| PV TLB flush | 10,734 | 77 | 3,160 | 4,300 | 19,353 | 53,697 |
| PV IPIs | 10,722 | 81 | 3,186 | 4,332 | 19,043 | 54,299 |
| PV yield | 10,842 | 80 | 3,121 | 4,293 | 18,738 | 54,047 |
| TSC deadline | 11,031 | 83 | 3,162 | 4,320 | **24,653** | 54,587 |

Four vCPUs on two host CPUs:

| Hidden from the guest | Boot, ms | Idle, ms/s | Swiping, ms/s | Thread switch, ns | Wake another CPU, ns | Protect a page, ns |
|---|---|---|---|---|---|---|
| nothing | 17,664 | 76 | 1,951 | 3,708 | 20,778 | 71,892 |
| kvm-clock | 17,471 | 73 | 1,948 | 3,693 | 20,805 | 70,456 |
| async page faults | 17,485 | 71 | 1,949 | 3,709 | 19,954 | 66,071 |
| steal time | 17,865 | 74 | 1,953 | 3,659 | 19,231 | **12,031,486** |
| PV EOI | 17,882 | 80 | 1,953 | 3,664 | **27,732** | **100,316** |
| PV unhalt | 18,037 | 75 | 1,952 | 3,678 | 20,463 | 68,002 |
| PV TLB flush | 18,185 | 77 | 1,958 | 3,637 | 19,512 | **11,255,934** |
| PV IPIs | 18,423 | 75 | 1,954 | 3,716 | 18,956 | 70,962 |
| PV yield | 18,597 | 75 | 1,954 | 3,682 | 19,646 | 70,731 |
| TSC deadline | 17,915 | 73 | 1,950 | 3,704 | **25,121** | 68,570 |

Bold: every round of that arm was worse than every round with nothing hidden, by more than 3%. "Idle" and "swiping" are
emu's CPU time. "Protect a page" makes a page read-only, then writable, then writes it, while the other
three CPUs run the same process, so each has to flush its TLB.

- **Steal time and the TLB flush go together.** Linux uses the paravirtual flush only when it has steal time,
  which is how it knows that another vCPU isn't running. Then it leaves that vCPU a note to flush when it
  next runs; without it, it waits for the host to schedule that vCPU.
- **Boot times don't tell the arms apart.** Rounds of one arm differ by up to 2.2 s on two CPUs, and by 1.5 s
  on four.
- **Hiding kvm-clock changes nothing** because the guest reads the TSC itself either way (a clock read is
  27 ns on one machine, 23 on the other).
- **The clock never went backwards**: in every run, four CPUs compared their readings for 3 seconds and none
  saw a time older than one already published.

## Not measured

- Several devices sharing a host, rather than one with fewer host CPUs than vCPUs.
- A host whose KVM isn't in a VM itself, where exits and interrupts cost less.
