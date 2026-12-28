---
kind: added
---
`plan_run`: `ensureTap: true` on an Android `tapOn` (#4630) is `preTapStability` and `retryIfNoChange` together, as in AutoMobile (it wins over either set to `false`): the step waits for the element to hold still, and the tap asks for `retry_if_no_change`. iOS and a tap at `x`, `y` ignore the key and list it in `ignored`. A `doubleTap` takes the wait and no retry. A pre-tap read cut at 800 ms now says so (`within 800ms`) instead of naming the 15 s limit.
