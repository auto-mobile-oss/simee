---
kind: fixed
---
`wait_idle {criterion: jank}` says "the read of the app's frame report didn't finish" when a read hangs, on the first read or a later one, instead of "no frame report" or "kept janking"; a real adb failure is still reported as one (#4679). A stock `tap` or `swipe` carrying a `frame` read before two overlapping views swapped their drawing order is refused as `stale`; `retry_if_no_change` and `wait_settled` still ignore the draw order (#4660).
