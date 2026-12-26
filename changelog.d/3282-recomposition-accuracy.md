---
kind: added
---
`ui_updates` on Android is checked against an app that counts its own recompositions, where one change recomposes up to 1,008 composables, in a debug build and in a release build minified by R8: every count matched (docs/research/compose-inspector.md)
