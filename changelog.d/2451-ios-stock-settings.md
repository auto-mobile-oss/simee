---
kind: added
---
iOS: `location`, `appearance`, `content_size` and `push` take `backend: auto|native|stock`. Stock runs `simctl`; `auto` uses it where the Xcode in use lacks the CoreSimulator call (#2451).
