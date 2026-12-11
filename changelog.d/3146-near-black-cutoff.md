---
kind: changed
---
`screenshot_compare` (#3146): the near-black cutoff of the just-noticeable rule is now CIELAB L* 18 (was 10), so a faint tint or gray lift on the iOS dark surface #1C1C1E is noise like one on black, and a luma pre-check keeps the color math off pixels far from black.
