---
kind: fixed
---
`simee tooling xcode install`: simee's own `.xip` reader compresses the files it writes, as Apple's `xip --expand` does, so an installed Xcode 27.2 takes 3.6 GB on disk instead of 9.8 GB. It asks for less free space beforehand too (#6194).
