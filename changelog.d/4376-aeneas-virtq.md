---
kind: added
---
Proofs with Aeneas (#4376): the virtio split ring's guest-controlled arithmetic moved into
`simee-emu-virtq`, and `verify/` proves in Lean that its ring addresses never panic or overflow,
that `need_event` matches its window, and that a descriptor chain a guest loops is refused after
`size` reads. `scripts/verify.sh` checks the Lean model is current and the proofs hold
(docs/verification.md). `Queue::add_used` no longer divides by zero on a queue of size 0.
