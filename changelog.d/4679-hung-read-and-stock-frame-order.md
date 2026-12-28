---
kind: fixed
---
`wait_idle {criterion: jank}` says "the read of the app's frame report didn't finish" when a read hung (it was given over a second and over four times the longest read that finished, and still never answered), on the first read or a later one, instead of "no frame report" or "kept janking"; an app that janks to the end of the wait still reads "kept janking", and a real adb failure is still reported as one (#4679). A stock `tap` or `swipe` carrying a `frame` read before two overlapping views swapped their drawing order is refused as `stale`; `retry_if_no_change` and `wait_settled` still ignore the draw order (#4660).
