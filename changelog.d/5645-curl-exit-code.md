---
kind: fixed
---
On macOS 27.3.1 a failed download no longer counts as a finished one (#5645). That release's `curl` exits 0 after its last retry failed, so a cut-short package list could stay in the SDK's cache for a day. simee now retries by itself and keeps a list only when all of it is there; a broken one already in the cache is fetched again.
