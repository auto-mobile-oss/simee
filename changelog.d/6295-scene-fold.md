---
kind: added
---
`scene_record` with a foldable's recording folds the 3D device as it was folded when it was recorded: the hinge takes the recorded angle, and each screen shows its own picture. A `hinge` step takes the hinge over, and a `reset` gives it back. `scene_render` takes `source: {recording, at_ms}` for one picture of a recording. A recording without the hinge or without `video.pictures` is drawn as before (#6295).
