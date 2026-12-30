---
kind: added
---
A recording can stand as a regression test: `simee plan-run --screens DIR` compares the screen after each step with the ones `record-calls --screens` or `plan-run --write-screens` kept, and exits 4 at the first that differs, saying what was expected and what was there, with a picture of both. Rules leave out text that changes on its own (#5476).
