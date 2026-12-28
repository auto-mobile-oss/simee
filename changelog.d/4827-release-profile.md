---
kind: changed
---
The release's `emu` for Linux x86_64 (#4827) is compiled with a profile of an API 36 boot on simee's own x86-64 CPU, so Android
starts faster without KVM.
`cargo install` builds it without a profile.
