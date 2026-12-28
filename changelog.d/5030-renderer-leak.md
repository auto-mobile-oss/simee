---
kind: fixed
---
The pinned gfxstream fork renderer is now `simee-2026.12.25`. An app killed while it was sending the renderer a large transfer left a renderer thread running for good, and after that nothing an app had used on the GPU was freed: the emulator grew by hundreds of MB a minute until it was restarted (#5030).
