---
kind: added
---
Android `observe` and `watch` take `view: automobile` and `display` (#4462): AutoMobile's tree of one display, with its extractor's pruning, nodes 95% covered gone and nodes covered in part marked (`native.occlusion_state`, `occluded_by`, `occluded_by_key`), windows bottom first and the reader's node keys kept, so `act` still names them. A view lists what it dropped as covered, with what covers it (`covered`), and says which API level's rules it used (`view.api`). A watch of a view diffs one view against the next. The default stays the frame as the reader read it. `simee observe --view automobile`.
