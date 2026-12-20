---
kind: changed
---
`tap`'s `retry_if_no_change` (#4639) decides and retries as AutoMobile's `retryIfNoChange` does: it judges on one read 300 ms after the tap, also with `wait_settled` (a screen that changes at 400 ms is "unchanged", as there), and that read, bounded at 1500 ms, is the wait's first read when the tap isn't retried; a read that runs out is no retry, never a failed tap; a cancel before the retry sends nothing more and says the tap was sent (`retried: false`). `plan_run`: a `doubleTap` with the retry on (`ensureTap`, `retryIfNoChange`, or the call's `retry_if_no_change`) retries the whole pair, and an Android `tapOn` with a selector reads `retryIfNoChange` by itself.
`plan_run`'s `doubleTap` on Android now puts 100 ms between its two taps, counted from the end of the first (#4655): they came under 40 ms apart, which `GestureDetector` takes for two single taps. The pair sent again by the retry has the same gap.
