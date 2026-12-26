---
kind: changed
---
The release's `emu` for Linux x86_64 (#4827) is compiled with a profile of an API 36 boot on simee's own x86-64 CPU. A boot of API 36
without KVM took 33.5 s in place of 35.5 with 4 vCPUs, and 55.4 s in place of 60.7 with one (a hosted runner with a Xeon 6975P-C, with
`EMU_X86_CPU=soft`). `cargo install` builds it without a profile.
