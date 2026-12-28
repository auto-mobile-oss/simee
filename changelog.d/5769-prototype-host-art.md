---
kind: added
---
`prototype` with `device: host-art` shows a spec with no device at all: it runs the spec's own app on this Mac's ART and keeps it running, so a patch changes the running app, keeps its state and says when the new frame was drawn.
