---
kind: added
---
`prototype` sends video, audio and WebVTT files (`assets` on `show`) to an iOS simulator too, up to 64 MiB
each (#4053): through the app's container, checked there by size, type and SHA-256. On both platforms a
media file is read and sent 1 MiB at a time instead of being held in memory, and a refused one says why in
the same words, such as `(sha256_mismatch)` or, for a full device, `(count_limit)` and `(total_limit)`.
