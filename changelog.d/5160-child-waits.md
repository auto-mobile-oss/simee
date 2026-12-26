---
kind: changed
---
Calls that run a short tool (`sqlite3`, `adb`, `codesign`, host ART) notice that it ended within about an eighth of its run time, not up to 10 to 100 ms later (#5160).
