---
kind: fixed
---
Android: adb no longer loses its connection in the middle of a large copy or a long log on guests with a Linux kernel before 6.17
(before 6.12.68 in that series), such as API 35 and 36. `adb pull` is slower on these guests; others are as fast as before (#5894).
