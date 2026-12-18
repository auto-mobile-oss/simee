# crates/emu-netpkt: module map

<!-- One bullet per module, one module per line, sorted by file name: add a new module as its own line. scripts/check-map.py checks this file against `src/`. -->

The length math of the frames the userspace network stack reads from the guest and builds for it,
whose header fields the guest writes, with no I/O and no dependencies, so Charon and Aeneas
translate it to Lean and `verify/` proves it (docs/verification.md). `emu-vmm`'s `net::packet`
calls it before it slices a frame and for every fragment it builds.

- `lib.rs` (`ipv4_span`, `ipv4_clamped`, `ihl_bytes`: an IPv4 header's bounds; `tcp_no_payload`; `udp_end`; `ip_payload_start`, an ICMP socket read's payload; `fragments` and `fragment`, IPv4 fragmentation to the MTU; `fold`, the Internet checksum's final step; tests in `tests.rs`)
- `tests.rs` (unit tests: the same properties the Lean proofs state, on sampled inputs)
