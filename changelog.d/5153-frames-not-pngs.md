---
kind: changed
---
Methods that take a screenshot to work on its pixels (a part of the screen, `highlight`, `screenshot_compare` and `screen_compare`, thumbnails, scenes) and scaled or JPEG screenshots on Android, no longer encode the screen as a PNG and decode it again (#5153).
