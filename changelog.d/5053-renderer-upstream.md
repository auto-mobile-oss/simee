---
kind: changed
---
The pinned gfxstream fork renderer is now `simee-2026.12.27`, built on Google's gfxstream of December 23, 2026. It checks a graphics buffer's size and lifetime against the memory behind it, and memory that can't be shared on a Mac is an error the app gets instead of the end of the emulator (#5053).
