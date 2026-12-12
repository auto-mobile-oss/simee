---
kind: added
---
`logs_watch` (#3574, part of #2469): Android logcat as a cursor long poll beside `failures_watch`. The cursor is the newest timestamp seen and how many lines carry it, so a same-millisecond burst is delivered once and a read across New Year's Eve goes on. `bundle_id`, `tag` and `min_level` filter as in `logs`, on API 30 too.
