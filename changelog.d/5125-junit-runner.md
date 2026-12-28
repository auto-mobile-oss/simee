---
kind: fixed
---
JUnit runner: a test past its `timeout` cancels its plan and gives its device back, a plan whose `simee serve` went away mid-run is retried up to `maxRetries` once a server answers, and run ids no longer repeat when a process id does (#5125, #5126, #5127).
