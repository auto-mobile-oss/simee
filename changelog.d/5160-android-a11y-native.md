---
kind: changed
---
Android: `a11y_tree`, `a11y_element` and `a11y_audit` read through simee's own UI reader by default, several times faster than `uiautomator dump`. The tree now holds every window on the display, so element ids change and a saved audit baseline may need recording again; `backend: stock` keeps the dump (#5160).
