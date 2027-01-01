# How much work the guest does to boot (simee#6233)

Lane: the guest's work at boot on simee's own arm64 CPU (`EMU_ARM_CPU=interpreter`, `EMU_ARM_TRANSLATE=1`, no KVM), measured
2027-01-01 on GitHub's hosted `ubuntu-24.04-arm` runners, API 36 `default` arm64 image, `dist` build, 4 vCPUs, native user
code off. **These are shared-runner numbers: not publishable, not for `docs/benchmarks.md` or the README.** The same code
boots in about 160 s on one runner and 290 s on another, so every comparison below is between boots of one job on one runner.
Times are `emu: boot completed`, polled every 5 s (so ±5 s).

## Answer

What a user waits on a runner of the fast kind (the slow kind takes about 1.6 times as long):

| Boot | `boot completed` | Saves against a first boot |
|---|---|---|
| first boot of a new AVD (`-no-golden`: /data formatted and encrypted, 47 APEX files decompressed, packages scanned) | 160 s (245 to 290 s on the slow kind) | |
| second boot of the same AVD, after the guest powered itself off | 90 s (140 to 150 s) | 44 % |
| a new AVD cloned from a settled AVD's disks (what a golden gives) | 90 to 95 s (140 to 150 s) | 44 % |
| the same with `-profile software-lite` | no different: 145 against 145 s, 166 against 165 s, in two jobs | none |
| a second boot with `kpti-off` | 75 s (105 to 115 s) | a further 15 to 25 % |

- **The golden is the largest lever, and it works on this CPU now.** `emu -create-avd` refused to build one on arm64 Linux;
  with that lifted (#6534, #6504) the build took 455 and 488 s once (two boots, two settles, a power off), the next
  `-create-avd` took 0.1 s and its first boot 90 and 95 s. It is a clone of disks, so it boots like a second boot.
- **What a second boot still does is guest kernel and Java work, not waiting.** The guest's CPUs are 88 % busy from
  power-on to `boot completed`; about 40 G instructions, 55 % of the busy time in the guest kernel. No setting a boot can make
  without changing the image or the CPU took a measurable share of it (below), except KPTI, which costs the emulator, not
  the guest.
- **Software-lite does not help a boot** (it helps what runs after, #1655).

## What a first boot costs that a second doesn't

`ps` in the guest right after `boot completed` (`SOFT_ARM_PS=1`), CPU seconds summed over four vCPUs, one job
([run 53110628676](https://github.com/auto-mobile-oss/simee/actions/runs/53110628676), `l1`, slow kind):

| | first boot | second boot |
|---|---|---|
| all CPUs: user / system / idle | 299 / 399 / 451 (incl. settle) | 146 / 250 / 203 |
| `system_server` | 170 | 92 |
| `surfaceflinger` | 40 | 30 |
| `zygote64` | 39 | 23 |
| `apexd` | 27 | 4 |
| kernel threads (total) | 33 | 6 |
| `vold` | 7 | |
| System UI, Settings, composer HAL, `logd` | 18, 18, 17, 13 | 16, 18, 13, 10 |

The later boot also lacks what exited before the list (about 20 `dex2oat` processes, `e2fsck`, the encryption setup), so the
table understates the first boot. `odrefresh` finds the image's own artifacts valid in both.

Where a second boot's time goes (guest clock, fast runner): kernel and first stage 5 s; `apexd` bootstrap, `vold`,
`keystore` to post-fs-data 9 s; `bpfloader` (BPF programs, 8 s) and the `odsign` check to `netd` 25 s; zygote starts at 26 s
and `system_server` at 40; System UI at 67 s, the launcher at 78 s and `sys.boot_completed` at 85 s (the first three on the logcat's clock, a few seconds behind the kernel's). About 40 HAL
services start in 5 s, each under a second of CPU in a whole boot.

## Kernel arguments tried (second boot, same disks, same runner)

`scripts/soft-arm-boot-seq.sh`: `fresh`, a settling `again`, then `again@<trim>` steps in both orders, the guest powered off
by `adb shell reboot -p` between boots (4 to 9 s). `boot completed`, seconds, one figure for each order and runner
([run 53098977730](https://github.com/auto-mobile-oss/simee/actions/runs/53098977730)):

| argument | fast runner | slow runner | decision |
|---|---|---|---|
| none (two baselines each) | 90, 90, 90, 90 | 140, 140, 141, 150 | |
| `kpti=0` | 75, 75 | 105, 115 | trim `kpti-off`, off by default (owner) |
| `mitigations=off` | 70, 70 | 115, 110 | no more than `kpti=0`: not a trim |
| `rcupdate.rcu_expedited=1` | 90, 90 | 135, 146 | no effect |
| `audit=0` | 90, 90 | 140, 151 | no effect |
| `init_on_alloc=0` | 90, 90 | 150, 140 | no effect (owner's choice anyway) |
| `hardened_usercopy=off` | 90, 90 | 150, 145 | no effect (owner's choice anyway) |
| no `-show-kernel` (quiet console, as a user's boot) | | 145, 156 against 145, 145 | no effect |

The kernel says `kernel page table isolation forced ON by KASLR`: the image's kernel turns it on because the CPU's ID
registers don't say it is free of Meltdown. The instruction count doesn't fall with `kpti=0` (40.5 G to 43.2 G over four
vCPUs) but the interpreter runs 116 against 135 million instructions a second, so it is the emulator's cost of each
page-table switch (a TLB flush on a `TTBR` write). Two ways to take it, neither needing the guest to weaken anything the
owner hasn't chosen: **a TLB tagged by ASID that survives a `TTBR` write** (the translator's own list, item 2; it helps
every guest, and with it KPTI costs little), or the CPU saying `CSV3` (truthful on this CPU, not because nothing speculates: EL0's
views of the TLB hold only pages the tables give EL0, filled after the permission check, and a native stub doesn't map
guest kernel memory, so KPTI protects nothing here). `kpti-off` stays opt-in until the owner picks.

## Owner choices (measured here or in a comparable run, none turned on)

| Choice | Measured gain | What a user loses | Recommendation |
|---|---|---|---|
| `kpti=0` (trim `kpti-off`) | 15 to 25 % of a second boot | the guest's Meltdown defense against its own programs; moot on this CPU | claim `CSV3` or keep the flush cheap instead; don't default it |
| `mitigations=off` | nothing beyond `kpti=0` | Spectre defenses | no |
| `init_on_alloc=0`, `hardened_usercopy=off` | nothing | hardening | no |
| `/data` encryption, `dm-verity`, SELinux off | not measured here: the golden already pays them once | each is a security feature | no |

## What did not help (so it isn't a trim)

- **`software-lite`**, a quiet console, `rcu_expedited`, `audit=0` (tables above).
- **Dropping unneeded HAL services** (NNAPI samples, contexthub, CAS, rebootescrow, authsecret, thread network, UWB): each
  costs under a second of CPU in a whole boot. Not built.
- **`dalvik.vm.disable-art-service-dexopt`** for a first boot: it is a property of the ramdisk, and leaving it on disables
  install-time dexopt too (apps would start slower: the app-start lane's number). It adds nothing on top of a golden; not built.
  Earlier: `pm.dexopt.first-boot=extract` and `ro.zygote.disable_gl_preload` changed nothing
  ([research](../arm64-translator.md#where-an-android-first-boots-time-goes-6233)).

## Preparing a golden elsewhere, or hosting one: a choice for the owner

| | Cost | Risk |
|---|---|---|
| **A. Build on the host that uses it** (shipped in #6534): the first `-create-avd` of an image takes 455 to 488 s, once per image and AVD shape | none to host | none: same CPU, same image, same features |
| B. Build on a Mac or a KVM host, carry the `.simee-golden/<id>` directory | a prepared artifact per image and shape, hosted and downloaded | the data holds ART's compiled files, whose headers record the CPU features they were compiled for; a different host CPU's may be refused. Not tested (no such host here) |
| C. Offline editing with `emu-ext4`/`emu-erofs` | a lot of new code | the data is encrypted and keyed in the guest's keystore: offline editing can't make it |

Recommendation: A only. Nothing is published or hosted.

## Left, ranked by expected gain on a second boot (4 vCPUs)

1. **Keep the TLB and jump caches across address-space changes, tagged by ASID** (CPU lane): up to 15 to 25 % (what
   `kpti-off` bought; 1.3 of 2 million flushes a boot are `TTBR` writes).
2. **Claim `CSV3`** in `emu-a64cpu`'s ID registers (CPU lane): the same 15 to 25 % without a flag, if the owner agrees.
3. **Faster system calls and binder in the translator** (CPU lane): the guest kernel is 55 % of the busy time.
4. **A golden for the image, built in CI or by the release and fetched** (choice B above): saves the one-time 455 to 488 s
   of the first `-create-avd` per image; only worth it if the risk is measured.
5. **`bpfloader` (8 s, 10 % of a second boot) and zygote's preload (14 s)**: no switch found that doesn't change the
   image; both are the guest's own work.

## Reproduce

```bash
gh workflow run soft-arm-boot.yml -f boots='[{"name":"a","native":"0","cores":"4","trims":"default",
  "seq":"fresh again again@- again@kpti-off golden-clone"}]'
# steps: fresh, fresh-lite, again, clone, golden, golden-clone, and again@trim+trim (scripts/soft-arm-boot-seq.sh)
```
Runs: 53094304919 (first, second, clone, lite), 53098977730 (kernel arguments), 53104071978 (console, `kpti-off`),
53108183071 (golden), 53110628676 (lite against default with `ps`).
