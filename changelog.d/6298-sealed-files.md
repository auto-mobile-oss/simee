---
kind: added
---
`recording_files` (`simee recording files`) says which files of a recording can be copied, while it still records or after, each with its size and, once it won't change, its SHA-256. `final: true` says that a copy is whole, and a cursor brings only what is new. Sound and attachments are ready while it records, the other tracks after the stop, the video once in its final form and the manifest last. A copy loop is in docs/recording-format.md. (#6298)
