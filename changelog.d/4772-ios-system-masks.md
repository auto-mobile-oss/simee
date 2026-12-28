---
kind: fixed
---
`screenshot_compare` with an iOS `frame` no longer answers that any two screens are the same. iOS's system windows are each as large
as the screen, and masking them hid all of it; now only the status bar's band and a shown keyboard are masked (#4772).
