---
kind: fixed
---
Common mistakes no longer come back as the catch-all `failed`: an app that isn't installed is `app_not_installed`, a node or window that is gone is `stale`, a host too busy to admit work is `host_hold` or `host_backoff`, and a refused parameter is `bad_request` (#4845).
