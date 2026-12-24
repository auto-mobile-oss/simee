---
kind: fixed
---
iOS `a11y_tree`, `a11y_element` and `a11y_audit` with `backend: stock` (#4264) mark a row scrolled out
of its list `visible: false`, so a point over one answers the control drawn there. On both backends
what is inside a hidden list row is hidden with it (#4190).
