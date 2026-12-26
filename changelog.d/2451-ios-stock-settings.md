---
kind: added
---
iOS: `location`, `appearance`, `content_size`, `push`, `open_url`, `status_bar` and `clear_status_bar` take `backend: auto|native|stock`. Stock runs `simctl`; `auto` uses it where the Xcode in use lacks the CoreSimulator call (#2451).
