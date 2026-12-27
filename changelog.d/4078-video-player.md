---
kind: added
---
The `videoPlayer` node plays an uploaded MP4 inside a prototype (#4078): with Media3's ExoPlayer on Android (CtrlProxy and the stamped app shell) and with `AVPlayer` in the iOS agent. Play, pause, seek, rate, volume, mute, loop, autoplay, the position in a state key, the playback state and the end and error events follow the contract. A URL is refused for now, and iOS refuses WebM and Ogg and says why. ProtoViewer has no player. The real players take the place of the fake ones, so in CtrlProxy's debug build and the iOS agent a media queue (`prototype_platform_media_queue_v1`) is refused, and `prototype {action: simulate}` can send `media.ended` and `media.error` but no longer moves a player's clock with `advanceMs`.
