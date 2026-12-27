---
kind: added
---
`session_open` records a `reset` baseline on a device that has none (#5570), one made with `simee create` or booted
by the open, so `session_close` returns it to that state instead of failing. The receipt's `reset_baseline` says
where the baseline came from, or `no_baseline` and why.
