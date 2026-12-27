---
kind: added
---
A requirement's `hardware` accepts `{family}` (#5566): `iPad mini`, `iPad Pro 13-inch`, `iPhone Pro`, `pixel_pro`.
`session_open` reuses any generation of it and creates the newest one an installed runtime runs. `device_types` lists
each type's `families`, an unknown family is `unsupported_hardware` with the known ones, and AutoMobile's `model-type`
is read as a family instead of being refused. The receipt's `device_type` says which type the device is.
