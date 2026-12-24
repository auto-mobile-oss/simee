---
kind: changed
---
`plan_run`'s tap retry (#4649) judges a tap against the frame its element was found in, as AutoMobile does, not against a read just before the tap: a screen that changed between the lookup and the tap is "changed" and is not tapped a second time, and each such tap costs one read less.
