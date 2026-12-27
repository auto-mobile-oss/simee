---
kind: added
---
`pinch`, `multi_touch`, `drag_path` and `drag_and_drop`'s points take `coordinate_space` (`normalized` or
`percent`), as `tap` and `swipe` do; distances stay pixels (#5468). The CLI has `--coordinate-space` for them.
