---
kind: fixed
---
The libraries simee puts into iOS simulators no longer carry the path of the machine that built them. Homebrew rewrote
that path and signed them again; they now install as released. For 0.6.0, `brew upgrade` to `0.6.0_1` fixes "Failed
changing dylib ID" and the broken signature of `simee.app`.
