---
kind: changed
---
`screenshot_compare` (#3146): on a dark-mode surface above black (CIELAB L* 10 to 18, such as iOS #1C1C1E) a region under one just-noticeable step is noise, so a faint tint there is the same screen; a card appearing on Android's dark surfaces (#121212 to #1E1E1E) is still a change. A luma pre-check keeps the color math off pixels far from black.
