---
kind: added
---
`simee-recording` builds for `wasm32-unknown-unknown`, with readers that take the bytes a page fetched: the video's encoded frames by time (WebM and H.264 segments), the timeline's lanes and the details of every row, within limits for recordings from somebody else. The web player will be built on them; there is none to use yet. (#6293)
