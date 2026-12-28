---
kind: added
---
Android observe frames carry `primary_window` (AutoMobile's pick of the app in front), `foreground_activity` (`package/class`, from the reader's last window-state event, `window_state`) and `a11y_focus` (the node with accessibility focus) (#4469), and the diffs that change them.
