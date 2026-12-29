---
kind: added
---
`SIMEE_CALL_SPANS=<file>` has `simee serve` write where each request's time went, step by step; `prototype_stamp` and `host_app` name theirs, the app's process included. `scripts/bench/prototype-frame.py` turns them into a table from a prototype's spec to its first frame.
