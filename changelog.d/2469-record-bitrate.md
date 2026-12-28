---
kind: fixed
---
`record_start` answers `bitrate`, what its encoder was opened with, and `bitrate_note` when the recording joined a running encoder and the bitrate it asked for (itself or by `quality`) wasn't used (#2469). It was ignored without a word.
