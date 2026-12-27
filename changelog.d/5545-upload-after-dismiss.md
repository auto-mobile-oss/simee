---
kind: fixed
---
`prototype` on Android (#5545): files uploaded right after a `dismiss` are no longer deleted when the dismissed
window's exit animation ends, so `dismiss` followed at once by `show` with `assets` works. The dismissed prototype's
own files still go, and while they wait they don't count against the limits on uploads.
