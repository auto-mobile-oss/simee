---
kind: added
---
`simee tooling stage --platform ios --cache s3://bucket/prefix --cache-write` (`tooling_stage {cache_write: true}`) stores a runtime it fetched from Apple in the shared bucket, so the next host stages it from there: the image first, in parts, and the manifest last. A failed or canceled upload is removed from the bucket, two hosts that store one build at once leave one good entry, and an entry with another image is reported and never replaced. When the runtime can't be stored it is staged all the same, and `cache_fill` says why. Without the option nothing is written to a bucket; `cache_write: false` leaves a cache directory alone too (#6104).
