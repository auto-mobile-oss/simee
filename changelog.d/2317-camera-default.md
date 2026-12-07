---
kind: fixed
---
An AVD with no `hw.camera.back` or `hw.camera.front` key (every one `emu -create-avd` makes) now gets stock's defaults, an `emulated` back camera and no front, so the Camera app no longer crashes at launch; an explicit `none` still turns a camera off.
