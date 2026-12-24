---
kind: added
---

`screenshot_compare` takes `baseline`: `mode: record` keeps the live screen, or one element of it (`target`), under a name, and `compare` checks the screen against it later, listing the text that changed and drawing the changed pixels to `diff_path`. Baselines are kept per screen size, density, text size and theme (#4772).
