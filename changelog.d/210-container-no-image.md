---
kind: added
---
`emu -create-avd NAME -backend container` makes an AVD for a container with no system image installed, a container boots
any API 35 AVD without its image, and `-dry-run -backend container` prints the plan (it used to boot) (#210).
