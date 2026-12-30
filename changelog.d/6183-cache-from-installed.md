---
kind: added
---
A shared runtime cache can be filled from a runtime that is installed. When `simee tooling stage --platform ios --cache <dir>` ends with `xcodebuild` having installed the runtime itself, with no disk image exported, the cache gets a copy of the installed runtime's own image, and `cache_fill` says `from: "installed image"`. `--source installed` makes such an entry from a runtime this Mac already has, with no download. The runtime must be `Ready`, with one image of the build asked for; the installed image is only read, and an intact entry is left alone. An `s3://` cache takes it with `--cache-write` (#6183).
