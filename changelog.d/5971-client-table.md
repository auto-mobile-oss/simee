---
kind: added
---
A client says when the server has another method table (#5971): `identity` answers `table_hash`, a hash of what every method takes and answers, and the Go and Python clients compare it with the one they were generated from when they first connect. They warn once, on stderr (`Options.Warn` in Go, `simee.TableMismatchWarning` in Python), and never fail a call; `Options.SkipTableCheck` and `Client(table_check=False)` turn it off. A fake server in your tests sees that one `identity` request. A release's `methods.json` has the same `table_hash`.
