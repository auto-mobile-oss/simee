---
kind: added
---
The web player shows a recording in 3D: the device folds as it did, each screen has its picture, and the touches are drawn on the glass. The camera follows the hinge, turns with a drag, a pinch or keys, looks from a named side, goes where a page sets it by `scene_set`'s fields (`setCamera({yaw, zoom, …})`), or plays a script like `scene_record`'s (`cameraScript`). The 3D part is fetched only when it is first shown and gives its graphics memory back out of sight; without WebGPU or a graphics card the picture is flat and the player says why. A pause right after a fold now shows the same pictures as a seek there, and playing no longer stops for good where a slow machine decodes too late. (#6293)
