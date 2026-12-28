---
kind: added
---
Plans check `elementAbsent`, `textEquals` and `textContains`, `observe` waits for an element to go (`waitFor: {absent: ...}`), and an expectation type nobody evaluates is noted instead of failing the step, as in AutoMobile (#4855).
A plan's `text: No`, `Yes`, `On` or `Off` is that word, not a boolean.
