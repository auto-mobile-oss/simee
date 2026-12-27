---
kind: added
---
`observe` and `watch` take `screenshot: true`: the main display's picture taken right after the read, with the frame's `seq` and how far apart the two were (`skew_ms`). Every `screenshot` says `captured_ns`. Over MCP, an answer with a picture also has a `uri` in `structuredContent` that `resources/read` returns as the image, for a client that keeps only the structure.
