---
kind: added
---
A recording's folder has a `files.jsonl`: which of its files are written and won't change, each with its size and SHA-256. Sound and attachments get their line while it records, the other tracks after the stop, the video once in its final form and the manifest last. Nothing reads it for you yet. (#6298)
