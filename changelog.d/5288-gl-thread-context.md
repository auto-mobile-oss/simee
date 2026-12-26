---
kind: fixed
---
An app on an API 33 device draws again when the thread that made its GL context or window
surface has ended and another thread uses them (#5288). It drew nothing, without an error, because
the renderer freed those objects with the thread.
