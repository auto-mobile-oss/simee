---
kind: changed
---
Unpacking an Xcode `.xip` decodes its xz chunks about 1.4 times as fast (#5160), with `lzma-rust2` in place of `lzma-rs`. Still pure Rust with no unsafe code.
