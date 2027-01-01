---
kind: added
---
`simee mcp --http` serves a recording's files to a player in a page: an answer of `recording_files` over HTTP has a `url` that each listed file is under, with byte ranges and an `ETag`, for up to an hour. It opens the video, the sound, the redacted manifest, the device states and the samples; `reveal: true`, which a person confirms, opens the other tracks and the attachments too. (#6293)
