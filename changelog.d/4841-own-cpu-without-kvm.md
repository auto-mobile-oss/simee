---
kind: changed
---
On x86_64 Linux without a usable KVM, and with `-accel off`, `emu` now runs the guest on simee's own x86-64 CPU, in its own
process, where it used QEMU (#4841). `emu -provision` no longer downloads a QEMU. `EMU_X86_BOARD=qemu` brings QEMU back for
one release: `EMU_X86_BOARD=qemu emu -provision 36` fetches it, and `emu` needs the variable at each start. A host whose CPU
can't run simee's gets QEMU as before, and `emu` says why. On GitHub's hosted runners, against the patched QEMU, first and
second boots, frames while scrolling, file transfers, installs and `dex2oat` were faster, and memory and idle CPU lower.
Slower were: starting programs from `adb shell` (`echo`, `getprop`, `pm`, `am`, `dumpsys`) and the stock path of `observe`,
the first run of new code, random memory loads and setting memory, page faults and `mprotect`, and some Java work (maps,
sorting, first runs). Most of those runs included a further change to the translator that isn't in this release, and no
quiet host has measured either side yet. Known problems (#5377): in 345 rounds of continuous use, the API 36 Play Store image had three
crashes that are not explained: in WebView, in Google Maps, and in the garbage collector of Android's runtime, in the Google app;
KVM beside it had none in 401 rounds. The API 35 image with 16 KB pages crashes now and then, on KVM too. Automotive images of API 34 and 35 boot and draw, but on a slow host their car and audio services can time out and take apps down (#5402).
`simee doctor` no longer calls a host without KVM unable to run Android: it warns that guests are slower. The console's `clock` changes and `profile start` don't work on this CPU, as they didn't in
QEMU.
