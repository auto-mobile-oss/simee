---
kind: fixed
---
`retry_if_no_change`, `ensureTap` and `wait_settled` no longer read a pressed Android button's changed `drawing-order` as a screen change (#4660): a missed tap is retried, and a screen whose only difference is draw order counts as settled; text, bounds, `checked` and `selected` still count. `wait_idle {criterion: jank}` ends with "the app kept janking" when its last frame report read is cut short by the wait's own time, whatever was left (#4653); a real adb failure is still reported as one.
