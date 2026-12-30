---
kind: added
---
A project can pin its Android settings per kind of host: `[android.host.linux-x86_64]` (and `linux-arm64`, `macos-arm64`) in `simee.toml` takes `accel`, `gpu`, `renderer_source`, `external_memory`, `huge_pages`, `memory_mb` and `cores`. `emu`, `boot` and `boot_many` use them where no flag or variable says otherwise, and `doctor --recommend` shows a pin that differs from what simee would pick (#6174).
