---
kind: added
---
`plan_run` runs `lookFor` in a `swipeOn` or `scroll` step (#4461, part of #4456): it swipes across the scroll container (the one `container` selects, else the innermost scrollable at the screen's center, else the screen) until the element shows, on Android and iOS alike, as AutoMobile's scroll search does. The end of the list is a swipe that moves nothing (`lookFor.maxUnchangedSwipes`, default 2); the search then sweeps back with half-container swipes, and a miss says it reached the end in both directions. `lookFor.maxTime` (15000 ms), `lookFor.maxSwipes` and `plan_cancel` stop it earlier. A step's `maxSwipes` no longer defaults to 10: with no cap the time limit ends the search. The loop is `sim_core::selector::scroll_search`, tested over a fake device.
