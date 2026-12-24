---
kind: fixed
---
`privacy` with `action: read` answers `granted: true` when every permission it lists is granted (#2470); it always
said `false`. On iOS a read or a change for an app that isn't installed says `installed: false`.
