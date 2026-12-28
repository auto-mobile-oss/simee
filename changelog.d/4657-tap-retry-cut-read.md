---
kind: fixed
---
`tap` with `retry_if_no_change` and `wait_settled` (#4657): a judging read that failed or was cut at 1.5 s no longer ends the wait. The wait reads on by itself inside its own `timeout_ms`, which the judging read's time counts against, and `retry.error` says why the tap wasn't judged.
