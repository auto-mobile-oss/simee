---
kind: added
---
`simee serve` and `simee mcp` log each failed API call as a warning, and each one's start and success at `debug`, with `method`, `device`, `session` or `lease`, the error `code` and `elapsed_ms`; never a parameter's value. With any `--log-*` setting given they also log a heartbeat every 30 seconds, with the calls in flight and the oldest one's age. With `--log-format json` panics, shutdown messages and a server's last error are JSON lines too, and `simee --log-dir DIR` moves an auto-started server's `serve.log` (#4242).
