#!/usr/bin/env bash
# The linker CI gives cargo for x86_64-unknown-linux-gnu (`.github/actions/mold`, #1656): `cc`,
# told last to use mold. Rust's own `-fuse-ld=lld` comes earlier in the arguments (its bundled
# rust-lld is the default since 1.90) and the last `-fuse-ld` wins, so mold links.
exec cc "$@" -fuse-ld=mold
