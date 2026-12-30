---
kind: changed
---
On a Mac, `simee serve` sends large replies faster: its sockets hold 128 KB instead of macOS's 8 KB, so a screen's elements or a picture sent in the reply no longer goes over in 8 KB steps. (#202)
