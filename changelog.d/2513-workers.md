---
kind: added
---
`jobs` on Android knows WorkManager: `workers: true` lists an app's work by worker class, state, tags and unique name, and
`run_worker` runs a worker's job by any of them. Jobs in a namespace, which is all of WorkManager's on API 34 and later,
are listed and can be run; they were missing before (#2513).
