---
kind: changed
---
Recordings and their background transcode are a crate of their own (`simee-api-record`, #4336), so a change to the rest of the API no longer rebuilds them. Nothing a caller sees changed.
