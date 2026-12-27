---
kind: changed
---
On x86_64 Linux with KVM, Android on API 34 to 36 takes another 3 to 9% less CPU in launcher swipes: its graphics driver sleeps 50 and then 100 µs while it waits for the renderer, not 1 and then 2 (#5582).
