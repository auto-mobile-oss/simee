---
kind: added
---
`simee serve` and `simee mcp` log each failed API call as a warning, and each that works at `debug`, with `method`, `device`, `session` or `lease`, the error `code` and `elapsed_ms`; never a parameter's value. With `--log-format json` panics, shutdown messages and a server's last error are JSON lines too, and `simee --log-dir DIR` moves an auto-started server's `serve.log` (#4242).
