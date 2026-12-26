---
kind: added
---
On iOS, `network_flows` and `network_stats` take `bundle_id`: only that app's requests, with its extensions' and its web views'. Each flow says its `bundle_id` beside its `process` (#4228).
