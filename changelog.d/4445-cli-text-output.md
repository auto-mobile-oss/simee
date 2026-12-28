---
kind: changed
---
The CLI prints text where it printed JSON or nothing (#4204, #4442, #4445): `connectivity`, `display-profile`, `screen-lock` and `hit-test` print what they read back as lines, and `--json` keeps the method's result; `kill`, `write`, `rm`, `clear_container`, `ca_debug`, `reset_keychain`, `select` and `type` say what they did. A script that parsed those commands' JSON adds `--json`.
