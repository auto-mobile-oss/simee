---
kind: fixed
---
`plan_run`: a cancel now reaches the reads inside a tap, swipe or other call (the alert check before and the settle wait after), not only the lookup and `waitFor` observes, so cancelling no longer waits for a UI server start in software mode (part of #4511). A step a cancel cuts is `interrupted`, never `passed`, and its error says whether the call was already sent. Recording: the server's exit waits up to 600 s for stops that are running (a stock stop can take more than 135 s; it waited 60 s), and a stop that panics no longer leaves its take in the being-stopped list (part of #4481).
