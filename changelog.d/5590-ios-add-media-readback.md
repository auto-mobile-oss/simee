---
kind: fixed
---
iOS: a video the simulator can't read (a damaged one, or a VP9 `.mp4`) no longer ends simee when `add_media` is given it. `add_media` now reads the Photos library back and answers `indexed` and `asset_id` for each file, with the reason for one the device refused (#5590).
