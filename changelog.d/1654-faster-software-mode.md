---
kind: changed
---
Software mode on x86_64 Linux hosts without KVM (#1654): simee's patched QEMU finds the next translated block, walks page
tables and reads the guest's clock with less work, and is built with `-O3` and LTO. `scripts/qemu-build.sh` builds it now; the
prebuilt QEMU follows with its next pinned release. Measurements are in docs/research/tcg-performance.md.
