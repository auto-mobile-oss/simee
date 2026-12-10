---
kind: changed
---
On iOS, `a11y_tree` and `a11y_element` now read through simee's in-device accessibility helper (the one `observe` uses) instead of Apple's host-side AXPTranslator. Warm reads are faster on app screens, there is no 1 to 3 s translator load after a host boot, and the tree keeps the containers AXPTranslator folded away (more nodes, `source: "axserver"`, the application root has no label, some list items are `list_item` rather than `button`). `backend: "stock"` selects AXPTranslator, and `auto` falls back to it when the helper can't run.
