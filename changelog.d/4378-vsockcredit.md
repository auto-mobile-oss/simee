---
kind: added
---
virtio-vsock's credit accounting proved with Aeneas (#4378): the credit arithmetic moved into
`simee-emu-vsockcredit`, and `verify/` proves in Lean that no counter a guest sets can make it
panic, that the host never sends more than the guest's buffer has room for (across a 32-bit wrap,
and with no wrapped huge credit when the guest's counters are inconsistent), that a received
packet is accepted exactly when it fits the advertised buffer, and that the forward count never
moves backwards (docs/verification.md).
