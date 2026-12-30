---
kind: fixed
---
With TalkBack or VoiceOver on, `tap {selector}`, `ensure_checked`, `type {selector}` and a plan's `tapOn` press their element instead of only moving the reader to it, and a long press on iOS holds it; each says so when nothing was pressed. On Android, `tap` and `type` with `selector` and an explicit `backend: stock` are `unsupported` while TalkBack is on, because the stock screen read restarts it (#6066).
