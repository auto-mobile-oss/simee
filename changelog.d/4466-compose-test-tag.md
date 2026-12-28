---
kind: fixed
---
Android `observe` and selectors see a Compose `testTag` in an app that doesn't set `testTagsAsResourceId`: Compose sends a tag only to a reader that asks for it, and simee's never asked (#4466).
