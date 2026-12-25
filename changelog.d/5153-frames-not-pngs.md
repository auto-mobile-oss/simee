---
kind: changed
---
Methods that take a screenshot to work on its pixels (a part of the screen, `highlight`, `screenshot_compare` and `screen_compare`, thumbnails, scenes) no longer encode it as a PNG and decode it again on iOS, and skip a base64 round trip on both platforms (#5153).
