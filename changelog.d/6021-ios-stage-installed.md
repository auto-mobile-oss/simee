---
kind: fixed
---
`tooling_stage {platform: ios}` no longer reports a runtime as `failed` when `xcodebuild` installed it and then exited with an error: the item is `installed`, with xcodebuild's error as a warning and a line in the tooling history (#6021).
