---
kind: added
---
`recording_export {touches: true}` (#6420) draws a recording's taps, swipes and drags into an `mp4` or `webm`, as the desktop's player shows them: `simee recording export <id> --format mp4 -o out.mp4 --touches`. Size, color and fade can be set. Typed text is never drawn and the recording doesn't change.
