---
kind: fixed
---
`plan_run` waits after `launchApp` until the app's window shows and holds still, and after a swipe until the screen does, so the next step no longer acts on the screen before it (#4982). `wait_settled: false` turns it off.
