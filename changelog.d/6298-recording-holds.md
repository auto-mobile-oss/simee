---
kind: added
---
A program can hold a recording while it copies it, with `recording_hold` or `record_start {hold_s}` (`simee recording hold`, `simee record start --hold`): until `recording_release` or the end of the hold (1 hour unless it asks for another length, 7 days at most), the recording isn't pruned, reclaimed or deleted, and a transcode leaves the segments it replaced. `recording_delete {force: true}` deletes a held one. Segments that a crash left beside a finished WebM are now removed too. (#6298)
