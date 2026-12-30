---
kind: fixed
---
A project's `.xcode-version`, or `xcode` in its `.simee/tooling.toml`, now selects the Xcode simee uses there, after `DEVELOPER_DIR` and before simee's own pin. A newer minor of the same major stands in for a release that isn't installed, with a warning. `simee tooling xcode` always looks from the directory it is run in (#3662).
