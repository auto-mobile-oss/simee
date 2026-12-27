---
kind: added
---
The Python client types every method's result (`simee.results`), follows the live feeds (`client.follow(client.logs_watch, device=...)`), starts a server when none answers (`simee.Client(start=True)`), and its errors carry the server's code, class and retry hint. `clients/methods.json` has each method's output schema and toolsets, the shared types and the error codes, and is attached to each release with the method table's hash added.
