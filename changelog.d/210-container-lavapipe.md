---
kind: added
---
`emu -backend container -gpu lavapipe` (#210): Android in the container draws with simee's build of Mesa's lavapipe instead of the
image's SwiftShader. `-container-pull` downloads it the first time (about 21 MB).
