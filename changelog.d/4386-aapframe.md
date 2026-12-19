---
kind: fixed
---
Android Auto: a message's later frames are checked against its announced size before their bytes
are kept, so a phone can't grow a message past the size it announced, even by one frame. Frame
lengths and message reassembly bounds are proved in Lean with Aeneas (`sim-aapframe`).
